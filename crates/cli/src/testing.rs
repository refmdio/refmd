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
