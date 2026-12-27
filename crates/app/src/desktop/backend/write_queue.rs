//! Serialized background `set_text` write worker (and deterministic test write
//! queue) for the desktop [`super::Backend`].

#[cfg(test)]
use std::cell::RefCell;
use std::sync::{Arc, Mutex};

#[cfg(not(test))]
use refmd_engine::Error;
use refmd_engine::{Engine, Id};

#[cfg(test)]
use super::describe;

/// Serialized FIFO worker for `Backend::set_text` so SQLCipher WAL + Loro CRDT
/// commits never block GPUI frame rendering while preserving strict ordering
/// across consecutive `set_text` calls and synchronous `Backend::engine` access.
#[cfg(not(test))]
pub(super) struct SetTextJob {
    pub(super) workspace: Id,
    pub(super) resource: Id,
    pub(super) text: String,
    pub(super) timestamp: u64,
    pub(super) waker: Option<Arc<dyn Fn() + Send + Sync>>,
    pub(super) reply: futures::channel::oneshot::Sender<Result<bool, Error>>,
}

#[cfg(not(test))]
struct SetTextQueueState {
    jobs: std::collections::VecDeque<SetTextJob>,
    busy: bool,
    closed: bool,
}

#[cfg(not(test))]
pub(super) struct SetTextWorker {
    state: Arc<(
        Mutex<SetTextQueueState>,
        std::sync::Condvar,
        std::sync::Condvar,
    )>,
    handle: Option<std::thread::JoinHandle<()>>,
}

#[cfg(not(test))]
struct SetTextWorkerGuard {
    state: Arc<(
        Mutex<SetTextQueueState>,
        std::sync::Condvar,
        std::sync::Condvar,
    )>,
}

#[cfg(not(test))]
impl Drop for SetTextWorkerGuard {
    fn drop(&mut self) {
        let (lock, _, idle_cv) = &*self.state;
        let mut st = lock.lock().unwrap_or_else(|p| p.into_inner());
        st.busy = false;
        st.closed = true;
        idle_cv.notify_all();
    }
}

#[cfg(not(test))]
impl SetTextWorker {
    pub(super) fn new(engine: Arc<Mutex<Engine>>) -> Self {
        let state = Arc::new((
            Mutex::new(SetTextQueueState {
                jobs: std::collections::VecDeque::new(),
                busy: false,
                closed: false,
            }),
            std::sync::Condvar::new(),
            std::sync::Condvar::new(),
        ));
        let worker_state = Arc::clone(&state);
        let handle = std::thread::Builder::new()
            .name("refmd-set-text".into())
            .spawn(move || {
                let _unwind_guard = SetTextWorkerGuard {
                    state: Arc::clone(&worker_state),
                };
                let (lock, work_cv, idle_cv) = &*worker_state;
                loop {
                    let job = {
                        let mut st = lock.lock().unwrap_or_else(|p| p.into_inner());
                        while st.jobs.is_empty() && !st.closed {
                            st = work_cv.wait(st).unwrap_or_else(|p| p.into_inner());
                        }
                        if let Some(job) = st.jobs.pop_front() {
                            st.busy = true;
                            job
                        } else {
                            st.busy = false;
                            idle_cv.notify_all();
                            return;
                        }
                    };
                    let result = engine
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .set_document_text(job.workspace, job.resource, &job.text, job.timestamp);
                    if matches!(result, Ok(true))
                        && let Some(wake) = &job.waker
                    {
                        wake();
                    }
                    let _ = job.reply.send(result);
                    let mut st = lock.lock().unwrap_or_else(|p| p.into_inner());
                    st.busy = !st.jobs.is_empty();
                    if !st.busy {
                        idle_cv.notify_all();
                    }
                }
            })
            .ok();
        Self { state, handle }
    }

    pub(super) fn enqueue(&self, job: SetTextJob) -> Result<(), SetTextJob> {
        if self.handle.is_none() {
            return Err(job);
        }
        let (lock, work_cv, _) = &*self.state;
        let mut st = lock.lock().unwrap_or_else(|p| p.into_inner());
        if st.closed {
            return Err(job);
        }
        st.jobs.push_back(job);
        work_cv.notify_one();
        Ok(())
    }

    pub(super) fn flush(&self) {
        let (lock, _, idle_cv) = &*self.state;
        let mut st = lock.lock().unwrap_or_else(|p| p.into_inner());
        while (!st.jobs.is_empty() && !st.closed) || st.busy {
            st = idle_cv.wait(st).unwrap_or_else(|p| p.into_inner());
        }
    }
}

#[cfg(not(test))]
impl Drop for SetTextWorker {
    fn drop(&mut self) {
        let (lock, work_cv, _) = &*self.state;
        {
            let mut st = lock.lock().unwrap_or_else(|p| p.into_inner());
            st.closed = true;
            work_cv.notify_all();
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
pub(super) struct TestSetTextJob {
    pub(super) id: u64,
    pub(super) workspace: Id,
    pub(super) resource: Id,
    pub(super) text: String,
    pub(super) timestamp: u64,
    pub(super) waker: Option<Arc<dyn Fn() + Send + Sync>>,
    pub(super) result: Option<Result<bool, String>>,
}

#[cfg(test)]
#[derive(Default)]
pub(super) struct TestSetTextQueue {
    pub(super) next_id: u64,
    pub(super) jobs: std::collections::VecDeque<TestSetTextJob>,
}

#[cfg(test)]
pub(super) fn drain_test_writes(
    queue: &std::rc::Rc<RefCell<TestSetTextQueue>>,
    engine: &Arc<Mutex<Engine>>,
    on_change: &std::rc::Rc<dyn Fn()>,
    up_to_id: Option<u64>,
) -> Option<Result<(), String>> {
    let mut target_result = None;
    loop {
        let pending = {
            let q = queue.borrow();
            let pos = q.jobs.iter().position(|j| j.result.is_none());
            match pos {
                Some(idx) => {
                    let job = &q.jobs[idx];
                    if up_to_id.is_some_and(|limit| job.id > limit) {
                        None
                    } else {
                        Some((
                            job.id,
                            job.workspace,
                            job.resource,
                            job.text.clone(),
                            job.timestamp,
                            job.waker.clone(),
                        ))
                    }
                }
                None => None,
            }
        };
        let Some((id, ws, res, text, ts, waker)) = pending else {
            break;
        };
        let res_raw = engine
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .set_document_text(ws, res, &text, ts);
        let mapped = match res_raw {
            Ok(changed) => {
                if changed {
                    if let Some(wake) = &waker {
                        wake();
                    }
                    on_change();
                }
                Ok(changed)
            }
            Err(err) => Err(describe(&err)),
        };
        {
            let mut q = queue.borrow_mut();
            if let Some(slot) = q.jobs.iter_mut().find(|j| j.id == id) {
                slot.result = Some(mapped);
            }
        }
    }
    if let Some(wanted) = up_to_id {
        let mut q = queue.borrow_mut();
        if let Some(pos) = q.jobs.iter().position(|j| j.id == wanted)
            && q.jobs[pos].result.is_some()
        {
            let removed = q.jobs.remove(pos).unwrap();
            target_result = Some(removed.result.unwrap().map(|_| ()));
        }
    }
    target_result
}
