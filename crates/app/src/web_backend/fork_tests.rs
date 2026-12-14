//! The fork banner over the web client's engine worker (threat model, C4),
//! with a worker held in memory that answers through its JSON messages.

use std::cell::RefCell;
use std::rc::Rc;

use futures::future::LocalBoxFuture;
use gpui_kit::test::TestWindowExt;
use gpui_kit::{AppContext as _, TestAppContext};
use refmd_web_api::{
    Call, Fork, ForkEvidence, ForkScope, Reply as Answer, Request, WorkerMessage, Workspace,
    encode_id,
};

use super::{Transport, WebBackend};
use crate::shared::Status;
use crate::shared::workbench::Workbench;

/// A worker whose engine detected a fork of one workspace.
#[derive(Default)]
struct Worker {
    forks: Vec<Fork>,
    dismissed: Vec<ForkScope>,
}

struct Memory(RefCell<Worker>);

impl Transport for Memory {
    fn call(&self, call: Call) -> LocalBoxFuture<'static, Result<Answer, String>> {
        let text = serde_json::to_string(&Request { id: 1, call }).unwrap();
        let request: Request = serde_json::from_str(&text).unwrap();
        let mut worker = self.0.borrow_mut();
        let answer = match request.call {
            Call::Workspaces => Ok(Answer::Workspaces {
                workspaces: vec![Workspace {
                    id: encode_id(&[1; 16]),
                    name: Some("Notes".into()),
                    pending: false,
                    can_edit: true,
                    personal: true,
                    permissions: refmd_web_api::Permission::bits_of(
                        &refmd_web_api::Permission::ALL,
                    ),
                    owned_by_other: false,
                    owner_name: None,
                }],
            }),
            Call::Documents { .. } => Ok(Answer::Documents {
                documents: Vec::new(),
            }),
            Call::Forks => Ok(Answer::Forks {
                forks: worker.forks.clone(),
            }),
            Call::DismissFork { scope } => {
                worker.forks.retain(|fork| fork.scope != scope);
                worker.dismissed.push(scope);
                Ok(Answer::Done)
            }
            _ => Err("not answered in this test".to_owned()),
        };
        let text = serde_json::to_string(&WorkerMessage::Response {
            id: 1,
            result: answer,
        })
        .unwrap();
        Box::pin(async move {
            match serde_json::from_str(&text).unwrap() {
                WorkerMessage::Response { result, .. } => result,
                _ => unreachable!(),
            }
        })
    }
}

#[gpui_kit::test]
fn the_web_client_shows_a_fork_and_dismisses_it_after_confirmation(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
    });
    let scope = ForkScope::Workspace {
        id: encode_id(&[1; 16]),
    };
    let worker = Rc::new(Memory(RefCell::new(Worker {
        forks: vec![Fork {
            scope: scope.clone(),
            evidence: ForkEvidence::SecondEntry,
            sequence: 1,
        }],
        dismissed: Vec::new(),
    })));
    let backend = Rc::new(WebBackend::new(
        worker.clone(),
        "https://refmd.test",
        Status::Online,
    ));
    let (handle, workbench) = {
        crate::shared::open_test_window(Default::default(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    let shown = cx.read(|cx| workbench.read(cx).forks.read(cx).forks().len());
    assert_eq!(shown, 1);

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("fork-review").is_some(), "banner shown");
        window.click("fork-review", cx);
        window.render_frame(cx);
        window.click("fork-dismiss-0", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(
        worker.0.borrow().dismissed.is_empty(),
        "asking is not dismissing"
    );

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("ok", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(worker.0.borrow().dismissed, vec![scope]);
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("fork-review").is_none(), "banner gone");
    })
    .unwrap();
}
