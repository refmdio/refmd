//! An engine synchronized with the engine's in-memory server, for tests.

use std::sync::{Arc, Mutex};

use refmd_engine::Engine;
use refmd_engine::store::{DatabaseKey, Store};
use refmd_engine::testing::LocalServer;

use crate::commands::{now, workspace_create};
use crate::error::CliError;
use crate::remote::Remote;

/// An engine that synchronizes with an in-memory server.
pub struct Local {
    pub engine: Arc<Mutex<Engine>>,
    pub server: Arc<Mutex<LocalServer>>,
}

impl Remote for Local {
    fn engine(&self) -> &Arc<Mutex<Engine>> {
        &self.engine
    }

    fn sync(&mut self) -> Result<Vec<String>, CliError> {
        let mut engine = self.lock()?;
        let mut server = self.server.lock().unwrap();
        server.sync(&mut engine)?;
        server.sync(&mut engine)?;
        Ok(Vec::new())
    }
}

/// A signed-in device with one workspace named `Notes`.
pub fn device() -> Local {
    let engine =
        Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap();
    let mut local = Local {
        engine: Arc::new(Mutex::new(engine)),
        server: Arc::new(Mutex::new(LocalServer::default())),
    };
    local.lock().unwrap().create_account(now()).unwrap();
    local.sync().unwrap();
    workspace_create(&local, "Notes").unwrap();
    local.sync().unwrap();
    local
}

/// Adds a restricted device with `scope` to the account of `full`, through
/// the same code comparison as any device, on the same in-memory server.
pub fn restricted_device(
    full: &mut Local,
    scope: Vec<refmd_protocol::account::ScopeEntry>,
) -> Local {
    use refmd_engine::{AddingDevice, Changes, Enrolling};

    // The in-memory server stores every object at time 0, and enrollment
    // answers only commitments stored within its window.
    let now = || 1_000;
    let account = full.lock().unwrap().account().unwrap().unwrap();
    let mut engine =
        Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap();
    engine.prepare_device(account).unwrap();
    let mut device = Local {
        engine: Arc::new(Mutex::new(engine)),
        server: full.server.clone(),
    };
    device.sync().unwrap();
    full.lock().unwrap().start_adding_device(now()).unwrap();
    full.sync().unwrap();
    device.sync().unwrap();
    device.lock().unwrap().enrollment_progress(now()).unwrap();
    device.sync().unwrap();
    full.sync().unwrap();
    let progress = full.lock().unwrap().adding_device_progress(now()).unwrap();
    let AddingDevice::Confirm { code, .. } = progress else {
        panic!("{progress:?}");
    };
    full.sync().unwrap();
    device.sync().unwrap();
    let progress = device.lock().unwrap().enrollment_progress(now()).unwrap();
    assert!(
        matches!(progress, Enrolling::Compare { .. }),
        "{progress:?}"
    );
    full.lock()
        .unwrap()
        .approve_restricted_device(scope, &code, now())
        .unwrap();
    full.sync().unwrap();
    device.sync().unwrap();
    assert_eq!(
        device.lock().unwrap().enrollment_progress(now()).unwrap(),
        Enrolling::Enrolled
    );
    device.sync().unwrap();
    device
        .lock()
        .unwrap()
        .receive_scoped_keys(&mut Changes::default())
        .unwrap();
    device.sync().unwrap();
    device
}
