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
    use refmd_engine::{Changes, DeviceAccess, Enrolling};

    // The in-memory server stores every object at time 0, and a request is
    // open for ten minutes after it was stored.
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
    device
        .lock()
        .unwrap()
        .request_enrollment("Automation", now())
        .unwrap();
    device.sync().unwrap();
    full.sync().unwrap();
    full.lock()
        .unwrap()
        .answer_enrollment_requests(now())
        .unwrap();
    full.sync().unwrap();
    device.sync().unwrap();
    let progress = device.lock().unwrap().enrollment_progress(now()).unwrap();
    assert!(
        matches!(progress, Enrolling::Compare { .. }),
        "{progress:?}"
    );
    device.sync().unwrap();
    full.sync().unwrap();
    let prompt = full
        .lock()
        .unwrap()
        .enrollment_prompts(now())
        .unwrap()
        .pop()
        .expect("a prompt");
    full.lock()
        .unwrap()
        .approve_enrollment(
            prompt.request,
            &prompt.emoji,
            DeviceAccess::Limited(scope),
            now(),
        )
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

/// Creates a second independent user account attached to the same in-memory
/// [`LocalServer`], returning `(local, account_id)`.
pub fn second_account(server: &Arc<Mutex<LocalServer>>) -> (Local, refmd_engine::Id) {
    let engine =
        Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap();
    let mut local = Local {
        engine: Arc::new(Mutex::new(engine)),
        server: server.clone(),
    };
    let account = local.lock().unwrap().create_account(now()).unwrap().account;
    local.sync().unwrap();
    (local, account)
}

/// A temporary CLI [`crate::Context`] backed by an in-memory key store and
/// an exported encrypted SQLite store in a `tempfile::TempDir`.
pub struct TempContext {
    _dir: tempfile::TempDir,
    pub context: crate::Context,
    pub profile: refmd_engine::session::Profile,
}

/// Creates a signed-in [`TempContext`] with one workspace (`Notes`) and zero
/// pending outbox entries.
pub fn temp_context() -> TempContext {
    use std::time::Duration;

    use refmd_engine::keystore::{MemoryKeyStorage, load_or_create};
    use refmd_engine::session::{Paths, Profile, Server, SessionOptions, auth};

    let dir = tempfile::tempdir().unwrap();
    let keys = Arc::new(MemoryKeyStorage::default());
    let paths = Paths::at(dir.path());
    let server = Server::parse("https://refmd.example").unwrap();

    let local = device();
    let engine = local.lock().unwrap();
    let account = engine.account().unwrap().unwrap();
    let db_path = paths.database(&server, &account);
    std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    let db_key = load_or_create(&*keys, &Paths::key_name(&server, &account)).unwrap();
    engine.store().export(&db_path, &db_key).unwrap();
    drop(engine);
    {
        let store = Store::open(&db_path, &db_key).unwrap();
        let dpop = refmd_engine::session::dpop::DpopKey::generate(
            refmd_engine::session::dpop::DpopAlg::MlDsa87,
        )
        .unwrap();
        store
            .connection()
            .execute(
                "INSERT INTO secrets (name, value) VALUES ('oauth.refresh-token', ?1), ('oauth.dpop-key', ?2)",
                (&b"test-refresh-token"[..], dpop.encode_secret().as_slice()),
            )
            .unwrap();
    }

    let profile = Profile {
        server: server.origin(),
        account,
    };
    paths.remember(&profile).unwrap();

    let context = crate::Context {
        options: SessionOptions {
            paths,
            keys,
            client: auth::CLI_CLIENT,
        },
        guest_root: dir.path().join("guests"),
        server: None,
        account: None,
        timeout: Duration::from_secs(5),
    };
    TempContext {
        _dir: dir,
        context,
        profile,
    }
}

/// Creates a fresh [`crate::Context`] with no signed-in profiles.
pub fn empty_context() -> (tempfile::TempDir, crate::Context) {
    use std::time::Duration;

    use refmd_engine::keystore::MemoryKeyStorage;
    use refmd_engine::session::{Paths, SessionOptions, auth};

    let dir = tempfile::tempdir().unwrap();
    let keys = Arc::new(MemoryKeyStorage::default());
    let paths = Paths::at(dir.path());
    let context = crate::Context {
        options: SessionOptions {
            paths,
            keys,
            client: auth::CLI_CLIENT,
        },
        guest_root: dir.path().join("guests"),
        server: None,
        account: None,
        timeout: Duration::from_secs(5),
    };
    (dir, context)
}

/// In-memory [`crate::share::GuestSession`] backed by [`LocalServer`].
pub struct LocalGuest {
    pub engine: refmd_engine::guest::GuestEngine,
    pub server: Arc<Mutex<LocalServer>>,
    pub url: String,
}

impl LocalGuest {
    /// Joins a share link created on `owner` and catches up with the server.
    pub fn join(owner: &mut Local, workspace: refmd_engine::Id, link: refmd_engine::Id) -> Self {
        use refmd_engine::guest::{GuestEngine, LinkSecret};
        use refmd_protocol::keys::{GuestCertificate, ShareLinkUrl};
        use refmd_protocol::sync::{AnyObject, Submission};
        use refmd_protocol::wire::decode;

        let (url, level, expires) = {
            let eng = owner.lock().unwrap();
            let url = eng
                .share_link_url(workspace, link, "https://refmd.example")
                .unwrap()
                .unwrap();
            let state = eng.workspace(&workspace).unwrap().current_state();
            let shared = &state.links[&link];
            (url, shared.level, shared.expires)
        };
        let parsed = ShareLinkUrl::parse(&url).unwrap();
        let secret = LinkSecret::new(parsed.workspace, parsed.link, *parsed.secret);
        let store = Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap();
        let engine = GuestEngine::create(store, &secret, level, expires).unwrap();
        let cert: GuestCertificate = decode(&engine.certificate_bytes()).unwrap();
        assert!(owner.server.lock().unwrap().submit(
            refmd_engine::Scope::Workspace(workspace),
            &Submission {
                objects: vec![AnyObject::GuestCertificate(cert).to_object()],
            },
        ));
        // Owner syncs to see the guest certificate and deliver link keys if needed.
        owner.sync().unwrap();
        let mut guest = Self {
            engine,
            server: owner.server.clone(),
            url: url.to_string(),
        };
        crate::share::GuestSession::sync_session(&mut guest, std::time::Duration::from_secs(5))
            .unwrap();
        guest
    }
}

impl crate::share::GuestSession for LocalGuest {
    fn engine(&self) -> &refmd_engine::guest::GuestEngine {
        &self.engine
    }

    fn engine_mut(&mut self) -> &mut refmd_engine::guest::GuestEngine {
        &mut self.engine
    }

    fn sync_session(&mut self, _timeout: std::time::Duration) -> Result<(), CliError> {
        let scope = refmd_engine::Scope::Workspace(self.engine.workspace());
        let mut server = self.server.lock().unwrap();
        for item in refmd_engine::outbox::pending(self.engine.store().connection(), scope)
            .map_err(|e| CliError::failure(e.to_string()))?
        {
            if !server.submit(scope, &item.submission) {
                return Err(CliError::failure("server refused guest submission"));
            }
            refmd_engine::outbox::remove(self.engine.store().connection(), item.id)
                .map_err(|e| CliError::failure(e.to_string()))?;
        }
        let batch = server.guest_batch(
            self.engine.workspace(),
            self.engine.link(),
            self.engine.certificate_hash(),
            self.engine
                .cursor()
                .map_err(|e| CliError::failure(e.to_string()))?,
        );
        self.engine
            .ingest(&batch)
            .map_err(|e| CliError::failure(e.to_string()))?;
        for _ in 0..4 {
            let mut accounts = self
                .engine
                .missing_accounts()
                .map_err(|e| CliError::failure(e.to_string()))?;
            accounts.extend(
                self.engine
                    .principal_record_counts()
                    .into_iter()
                    .map(|(id, _)| id),
            );
            for account in accounts {
                for record in server.account_records(account) {
                    self.engine
                        .add_account_record(&record)
                        .map_err(|e| CliError::failure(e.to_string()))?;
                }
            }
            self.engine
                .retry_pending()
                .map_err(|e| CliError::failure(e.to_string()))?;
        }
        Ok(())
    }
}
