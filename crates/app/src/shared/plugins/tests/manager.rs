use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use refmd_plugins::capability::Capability;
use refmd_plugins::manifest::Manifest;

use crate::shared::plugins::manager::{
    Official, PluginStore, Record, Registry, SETTING, hash_hex, module_setting,
};

/// What a test store was told: its settings, and the plugins stopped.
type Told = (HashMap<String, Vec<u8>>, Vec<String>);

/// A store that remembers what it was told.
#[derive(Clone, Default)]
struct Memory(Rc<RefCell<Told>>);

impl PluginStore for Memory {
    fn write(&self, name: &str, value: Option<&[u8]>) {
        let settings = &mut self.0.borrow_mut().0;
        match value {
            Some(value) => settings.insert(name.to_owned(), value.to_vec()),
            None => settings.remove(name),
        };
    }

    fn delete_secrets(&self, _: &str) {}

    fn stop(&self, plugin: &str) {
        self.0.borrow_mut().1.push(plugin.to_owned());
    }
}

fn manifest(id: &str) -> Manifest {
    Manifest::from_json(
        format!(
            r#"{{"id":"{id}","name":"Plugin","version":"1.0.0","publisher":"Example","format":1,"capabilities":["documents:read"]}}"#
        )
        .as_bytes(),
    )
    .unwrap()
}

/// A module that holds only a manifest.
fn module(id: &str) -> Vec<u8> {
    let json = serde_json::to_string(&serde_json::json!({
        "id": id, "name": "Plugin", "version": "1.0.0", "publisher": "Example", "format": 1,
        "capabilities": ["documents:read"],
    }))
    .unwrap();
    let mut section = vec![b"refmd-plugin".len() as u8];
    section.extend_from_slice(b"refmd-plugin");
    section.extend_from_slice(json.as_bytes());
    let mut module = b"\0asm\x01\0\0\0".to_vec();
    module.push(0);
    let mut length = section.len();
    loop {
        let byte = (length & 0x7f) as u8;
        length >>= 7;
        if length == 0 {
            module.push(byte);
            break;
        }
        module.push(byte | 0x80);
    }
    module.extend_from_slice(&section);
    module
}

#[test]
fn tasks_run_at_their_intervals() {
    use std::time::Duration;

    use crate::shared::plugins::manager::TaskSchedule;

    let minute = Duration::from_secs(60);
    let tasks = vec![
        ("org.example.a".to_owned(), "sync".to_owned(), minute),
        ("org.example.b".to_owned(), "tick".to_owned(), minute * 5),
    ];
    let mut schedule = TaskSchedule::default();
    // First seen: each waits its interval.
    assert!(schedule.due(Duration::ZERO, &tasks).is_empty());
    assert_eq!(
        schedule.due(minute, &tasks),
        vec![("org.example.a".to_owned(), "sync".to_owned())]
    );
    assert!(
        schedule
            .due(minute + Duration::from_secs(30), &tasks)
            .is_empty()
    );
    let due = schedule.due(minute * 5, &tasks);
    assert_eq!(due.len(), 2, "{due:?}");
    // A plugin turned off is forgotten, and waits again when back.
    assert!(schedule.due(minute * 6, &tasks[..1]).len() == 1);
    assert!(
        schedule
            .due(minute * 7, &tasks)
            .iter()
            .all(|(plugin, _)| plugin != "org.example.b")
    );
    assert!(
        schedule
            .due(minute * 12, &tasks)
            .iter()
            .any(|(plugin, _)| plugin == "org.example.b")
    );
}

#[test]
fn records_read_later_apply_to_official_and_installed_plugins() {
    let memory = Memory::default();
    let official = vec![Official {
        manifest: manifest("org.refmd.mermaid"),
        hash: "00".into(),
        module: None,
        enabled: true,
    }];
    let registry = Registry::load(Box::new(memory.clone()), official, HashMap::new(), |_| None);
    assert!(registry.plugin("org.refmd.mermaid").unwrap().record.enabled);

    // What another session of this browser recorded.
    let installed = module("org.example.board");
    let hash = hash_hex(&installed);
    let records = HashMap::from([
        ("org.refmd.mermaid".to_owned(), Record::default()),
        (
            "org.example.board".to_owned(),
            Record {
                enabled: true,
                module: Some(hash.clone()),
                ..Record::default()
            },
        ),
    ]);
    registry.restore(records, |wanted| {
        (wanted == hash).then(|| installed.clone())
    });
    assert!(!registry.plugin("org.refmd.mermaid").unwrap().record.enabled);
    assert!(
        registry
            .plugin("org.example.board")
            .unwrap()
            .module
            .is_some()
    );

    // Changes are written to the store and stop the running instance.
    registry
        .set_grant("org.example.board", Capability::ReadDocuments, true)
        .unwrap();
    let (settings, stopped) = memory.0.borrow().clone();
    let saved = Registry::parse_records(settings.get(SETTING).map(Vec::as_slice));
    assert!(
        saved["org.example.board"]
            .grants
            .allows(&Capability::ReadDocuments)
    );
    assert_eq!(stopped, vec!["org.example.board".to_owned()]);
    registry.uninstall("org.example.board", false);
    assert!(!memory.0.borrow().0.contains_key(&module_setting(&hash)));
}

/// Records whose module is not the one they name, or names another
/// plugin, are not loaded, so that no module runs with another plugin's
/// grants.
#[test]
fn records_load_only_the_module_they_name() {
    let registry = Registry::load(
        Box::new(Memory::default()),
        Vec::new(),
        HashMap::new(),
        |_| None,
    );
    let board = module("org.example.board");
    let other = module("org.example.other");
    let granted = |hash: &str| Record {
        enabled: true,
        grants: refmd_plugins::capability::Grants(
            [Capability::ReadDocuments].into_iter().collect(),
        ),
        module: Some(hash.to_owned()),
        ..Record::default()
    };
    let records = HashMap::from([
        // Its stored module was swapped for another plugin's.
        ("org.example.board".to_owned(), granted(&hash_hex(&board))),
        // It names another plugin's module.
        ("org.example.renamed".to_owned(), granted(&hash_hex(&other))),
    ]);
    let (board_hash, other_hash) = (hash_hex(&board), hash_hex(&other));
    // Both hashes find the other plugin's module.
    registry.restore(records, |wanted| {
        (wanted == board_hash || wanted == other_hash).then(|| other.clone())
    });
    assert!(registry.plugins().is_empty());
}

#[test]
fn older_versions_from_the_same_address_are_downgrades() {
    let registry = Registry::load(
        Box::new(Memory::default()),
        Vec::new(),
        HashMap::new(),
        |_| None,
    );
    let versioned = |version: &str| {
        let mut candidate = registry.inspect(module("org.example.board")).unwrap();
        candidate.manifest.version = version.to_owned();
        candidate.source = Some("https://plugins.example/board.wasm".into());
        candidate
    };
    registry.install(versioned("1.4.0")).unwrap();
    assert!(registry.is_downgrade(&versioned("1.3.9")));
    assert!(registry.is_downgrade(&versioned("0.9.0")));
    assert!(!registry.is_downgrade(&versioned("1.4.0")));
    assert!(!registry.is_downgrade(&versioned("1.10.0")));
    assert!(!registry.is_downgrade(&versioned("not a version")));
    // From another address it is another plugin, not a downgrade.
    let mut elsewhere = versioned("1.0.0");
    elsewhere.source = Some("https://elsewhere.example/board.wasm".into());
    assert!(!registry.is_downgrade(&elsewhere));
}

#[test]
fn personal_and_workspace_scopes_and_grants_are_isolated() {
    use refmd_plugins::manifest::Scope;

    let ws_only_manifest = Manifest::from_json(
        br#"{"id":"org.refmd.git","name":"Git","version":"0.1.0","publisher":"RefMD","format":1,"scope":"workspace","capabilities":["documents:read","network:user"]}"#,
    )
    .unwrap();
    let both_manifest = Manifest::from_json(
        br#"{"id":"org.refmd.mermaid","name":"Mermaid","version":"0.1.0","publisher":"RefMD","format":1,"scope":"both"}"#,
    )
    .unwrap();
    let legacy_records = HashMap::from([(
        "org.refmd.git".to_owned(),
        Record {
            enabled: true,
            grants: refmd_plugins::capability::Grants(
                [Capability::ReadDocuments].into_iter().collect(),
            ),
            workspaces: ["WS_A".to_owned()].into_iter().collect(),
            ..Record::default()
        },
    )]);
    let registry = Registry::load(
        Box::new(Memory::default()),
        vec![
            Official {
                manifest: ws_only_manifest,
                hash: "aa".into(),
                module: None,
                enabled: false,
            },
            Official {
                manifest: both_manifest,
                hash: "bb".into(),
                module: None,
                enabled: true,
            },
        ],
        legacy_records,
        |_| None,
    );

    // Workspace-only plugin never enters personal scope, and its legacy
    // grants migrate into per-workspace grants.
    let git = registry.plugin("org.refmd.git").unwrap();
    assert!(!git.in_personal());
    assert!(!git.personal_enabled());
    assert!(
        git.workspace_grants("WS_A")
            .allows(&Capability::ReadDocuments)
    );
    assert!(git.workspace_grants("WS_B").0.is_empty());

    // Official personal default starts in personal scope.
    let mermaid = registry.plugin("org.refmd.mermaid").unwrap();
    assert!(mermaid.in_personal());
    assert!(mermaid.personal_enabled());

    // Per-workspace grants isolate WS_A from WS_B in effective_access.
    registry
        .set_workspace_grant(
            "org.refmd.git",
            "WS_A",
            Capability::Network("https://git.a.example".into()),
            true,
        )
        .unwrap();
    registry.set_active_workspace(
        Some("WS_A".into()),
        [("org.refmd.git".to_owned(), true)].into_iter().collect(),
    );
    let access_a = registry.effective_access("org.refmd.git");
    assert!(!access_a.personal);
    assert!(access_a.workspaces.contains("WS_A"));
    assert!(!access_a.workspaces.contains("WS_B"));
    assert!(
        access_a
            .grants
            .allows(&Capability::Network("https://git.a.example".into()))
    );

    registry.set_active_workspace(
        Some("WS_B".into()),
        [("org.refmd.git".to_owned(), true)].into_iter().collect(),
    );
    let access_b = registry.effective_access("org.refmd.git");
    assert!(!access_b.personal);
    assert!(access_b.grants.0.is_empty());

    // Workspace > Personal precedence:
    // 1) Workspace unlisted + Personal ON => ON (personal scope)
    assert!(registry.is_enabled("org.refmd.mermaid"));
    assert!(registry.effective_access("org.refmd.mermaid").personal);
    // 2) Workspace OFF + Personal ON => OFF (workspace overrides personal)
    registry.set_active_workspace(
        Some("WS_B".into()),
        [("org.refmd.mermaid".to_owned(), false)]
            .into_iter()
            .collect(),
    );
    assert!(!registry.is_enabled("org.refmd.mermaid"));
    // 3) Workspace ON + Personal OFF => ON (workspace overrides personal)
    registry.set_enabled("org.refmd.mermaid", false);
    registry.set_active_workspace(
        Some("WS_B".into()),
        [("org.refmd.mermaid".to_owned(), true)]
            .into_iter()
            .collect(),
    );
    assert!(registry.is_enabled("org.refmd.mermaid"));
    assert!(!registry.effective_access("org.refmd.mermaid").personal);
    // 4) Workspace unlisted + Personal OFF => OFF
    registry.set_active_workspace(Some("WS_B".into()), std::collections::BTreeMap::new());
    assert!(!registry.is_enabled("org.refmd.mermaid"));

    // Installing a third-party module for workspace scope does not pollute personal.
    let candidate = registry.inspect(module("org.example.ws-only")).unwrap();
    assert_eq!(candidate.manifest.scope, Scope::Both);
    registry.install_for(candidate, false).unwrap();
    let installed = registry.plugin("org.example.ws-only").unwrap();
    assert!(!installed.in_personal());
    assert!(!installed.personal_enabled());
}

#[test]
fn grant_capabilities_reports_missing_and_isolates_workspaces() {
    let bases_manifest = Manifest::from_json(
        br#"{"id":"org.refmd.bases","name":"Bases","version":"0.1.0","publisher":"RefMD","format":1,"scope":"both","capabilities":["documents:read","documents:write"]}"#,
    )
    .unwrap();
    let git_manifest = Manifest::from_json(
        br#"{"id":"org.refmd.git","name":"Git","version":"0.1.0","publisher":"RefMD","format":1,"scope":"workspace","capabilities":["documents:read","network:user"]}"#,
    )
    .unwrap();
    let net_manifest = Manifest::from_json(
        br#"{"id":"org.example.sync","name":"Sync","version":"0.1.0","publisher":"Example","format":1,"scope":"both","capabilities":["documents:read","network:https://sync.example.com"]}"#,
    )
    .unwrap();
    let registry = Registry::load(
        Box::new(Memory::default()),
        vec![
            Official {
                manifest: bases_manifest,
                hash: "aa".into(),
                module: None,
                enabled: false,
            },
            Official {
                manifest: git_manifest,
                hash: "bb".into(),
                module: None,
                enabled: false,
            },
            Official {
                manifest: net_manifest,
                hash: "cc".into(),
                module: None,
                enabled: false,
            },
        ],
        HashMap::new(),
        |_| None,
    );
    let active = [
        ("org.refmd.bases".to_owned(), true),
        ("org.refmd.git".to_owned(), true),
        ("org.example.sync".to_owned(), true),
    ]
    .into_iter()
    .collect::<std::collections::BTreeMap<_, _>>();
    registry.set_active_workspace(Some("WS_A".into()), active.clone());

    let infos = registry.infos();
    let bases = infos.iter().find(|i| i.id == "org.refmd.bases").unwrap();
    assert!(bases.workspace_scoped);
    assert_eq!(
        bases.missing_capabilities(),
        vec![Capability::ReadDocuments, Capability::WriteDocuments]
    );
    assert!(
        bases
            .exposed_origins_after(&bases.missing_capabilities())
            .is_empty()
    );

    let git = infos.iter().find(|i| i.id == "org.refmd.git").unwrap();
    assert_eq!(git.missing_capabilities(), vec![Capability::ReadDocuments]);
    assert!(git.needs_user_network());

    let sync = infos.iter().find(|i| i.id == "org.example.sync").unwrap();
    assert_eq!(
        sync.exposed_origins_after(&sync.missing_capabilities()),
        vec!["https://sync.example.com".to_owned()]
    );

    // Granting Bases in WS_A satisfies WS_A without affecting WS_B.
    registry
        .grant_capabilities(
            "org.refmd.bases",
            Some("WS_A"),
            &[Capability::ReadDocuments, Capability::WriteDocuments],
        )
        .unwrap();
    let infos_a = registry.infos();
    let bases_a = infos_a.iter().find(|i| i.id == "org.refmd.bases").unwrap();
    assert!(bases_a.missing_capabilities().is_empty());

    registry.set_active_workspace(Some("WS_B".into()), active);
    let infos_b = registry.infos();
    let bases_b = infos_b.iter().find(|i| i.id == "org.refmd.bases").unwrap();
    assert_eq!(
        bases_b.missing_capabilities(),
        vec![Capability::ReadDocuments, Capability::WriteDocuments]
    );
}

#[test]
fn deferred_registry_suppresses_saves_until_restored() {
    let memory = Memory::default();
    let bases_manifest = Manifest::from_json(
        br#"{
            "id": "org.refmd.bases",
            "name": "Bases",
            "version": "1.0.0",
            "publisher": "RefMD",
            "format": 1,
            "scope": "both",
            "capabilities": ["documents:read", "documents:write"]
        }"#,
    )
    .unwrap();
    let registry = Registry::load_deferred(
        Box::new(memory.clone()),
        vec![Official {
            manifest: bases_manifest,
            hash: "aa".into(),
            module: None,
            enabled: false,
        }],
    );
    assert!(!registry.is_loaded());

    let active = [("org.refmd.bases".to_owned(), true)]
        .into_iter()
        .collect::<std::collections::BTreeMap<_, _>>();
    registry.set_active_workspace(Some("WS_A".into()), active.clone());

    // Early writes before `restore` must not persist empty defaults over
    // saved device records.
    registry.keep_settings("org.refmd.bases", serde_json::json!({"view": "list"}));
    assert!(memory.0.borrow().0.is_empty());

    // Restoring persisted device records marks the registry loaded and
    // preserves workspace grants.
    let mut persisted = Record::default();
    persisted.workspace_grants.insert(
        "WS_A".into(),
        refmd_plugins::capability::Grants(
            [Capability::ReadDocuments, Capability::WriteDocuments].into(),
        ),
    );
    registry.restore(
        HashMap::from([("org.refmd.bases".to_owned(), persisted)]),
        |_| None,
    );
    assert!(registry.is_loaded());
    assert!(
        registry
            .effective_access("org.refmd.bases")
            .grants
            .allows(&Capability::ReadDocuments)
    );
    assert!(
        registry
            .effective_access("org.refmd.bases")
            .grants
            .allows(&Capability::WriteDocuments)
    );

    // Once loaded, subsequent grants persist cleanly alongside restored ones.
    registry.set_active_workspace(Some("WS_B".into()), active);
    registry
        .grant_capabilities(
            "org.refmd.bases",
            Some("WS_B"),
            &[Capability::ReadDocuments],
        )
        .unwrap();
    let saved = Registry::parse_records(memory.0.borrow().0.get(SETTING).map(Vec::as_slice));
    assert!(
        saved["org.refmd.bases"]
            .workspace_grants
            .get("WS_A")
            .is_some_and(|grants| grants.allows(&Capability::WriteDocuments))
    );
    assert!(
        saved["org.refmd.bases"]
            .workspace_grants
            .get("WS_B")
            .is_some_and(|grants| grants.allows(&Capability::ReadDocuments))
    );
}

fn module_from_json(json: &[u8]) -> Vec<u8> {
    let mut section = vec![b"refmd-plugin".len() as u8];
    section.extend_from_slice(b"refmd-plugin");
    section.extend_from_slice(json);
    let mut module = b"\0asm\x01\0\0\0".to_vec();
    module.push(0);
    let mut length = section.len();
    loop {
        let byte = (length & 0x7f) as u8;
        length >>= 7;
        if length == 0 {
            module.push(byte);
            break;
        }
        module.push(byte | 0x80);
    }
    module.extend_from_slice(&section);
    module
}

#[test]
fn upgrading_to_workspace_scope_never_leaks_personal_grants_or_other_workspaces() {
    let registry = Registry::load(
        Box::new(Memory::default()),
        Vec::new(),
        HashMap::new(),
        |_| None,
    );

    // 1. Install v1 (`scope: "both"`) in personal scope and grant permissions in WS_PERSONAL.
    let v1_module = module_from_json(
        br#"{"id":"org.example.outline","name":"Outline","version":"0.1.1","publisher":"Example","format":1,"scope":"both","capabilities":["documents:read","documents:write","credentials","network:user"]}"#,
    );
    let mut cand_v1 = registry.inspect(v1_module).unwrap();
    cand_v1.source = Some("https://plugins.example.com/outline.wasm".into());
    registry.install_for(cand_v1, true).unwrap();
    registry
        .grant_capabilities(
            "org.example.outline",
            Some("WS_PERSONAL"),
            &[
                Capability::ReadDocuments,
                Capability::WriteDocuments,
                Capability::Credentials,
                Capability::user_origin("https://memo.example.com").unwrap(),
            ],
        )
        .unwrap();

    // Even before upgrading, enabling the same plugin in WS_OTHER must NOT
    // borrow WS_PERSONAL's grants or workspaces.
    registry.set_active_workspace(
        Some("WS_OTHER".into()),
        [("org.example.outline".to_owned(), true)]
            .into_iter()
            .collect(),
    );
    let pre_upgrade_other = registry.effective_access("org.example.outline");
    assert!(!pre_upgrade_other.personal);
    assert!(pre_upgrade_other.grants.0.is_empty());
    assert_eq!(
        pre_upgrade_other.workspaces,
        ["WS_OTHER".to_owned()].into_iter().collect()
    );

    // 2. Upgrade to v2 (`scope: "workspace"`) in WS_OTHER.
    let v2_module = module_from_json(
        br#"{"id":"org.example.outline","name":"Outline","version":"0.1.2","publisher":"Example","format":1,"scope":"workspace","capabilities":["documents:read","documents:write","credentials","network:user"]}"#,
    );
    let mut cand_v2 = registry.inspect(v2_module).unwrap();
    cand_v2.source = Some("https://plugins.example.com/outline.wasm".into());
    registry.install_for(cand_v2, false).unwrap();

    let installed = registry.plugin("org.example.outline").unwrap();
    assert!(!installed.in_personal());
    assert!(installed.record.grants.0.is_empty());
    assert!(installed.record.workspaces.is_empty());
    assert!(
        installed
            .workspace_grants("WS_PERSONAL")
            .allows(&Capability::ReadDocuments)
    );
    assert!(installed.workspace_grants("WS_OTHER").0.is_empty());

    let access_other = registry.effective_access("org.example.outline");
    assert!(!access_other.personal);
    assert!(access_other.grants.0.is_empty());
    assert_eq!(
        access_other.workspaces,
        ["WS_OTHER".to_owned()].into_iter().collect()
    );
}

#[test]
fn workspace_enabled_override_is_per_device_and_per_workspace() {
    let manifest = Manifest::from_json(
        br#"{"id":"org.refmd.bases","name":"Bases","version":"1.0.0","publisher":"RefMD","format":1,"scope":"workspace"}"#,
    )
    .unwrap();
    let registry = Registry::load(
        Box::new(Memory::default()),
        vec![Official {
            manifest,
            hash: "aa".into(),
            module: None,
            enabled: false,
        }],
        HashMap::new(),
        |_| None,
    );
    let ws_plugins = std::collections::BTreeMap::from([("org.refmd.bases".to_owned(), true)]);
    registry.set_active_workspace(Some("WS_A".to_owned()), ws_plugins.clone());
    assert!(registry.is_enabled("org.refmd.bases"));

    // Turning OFF in WS_A disables only WS_A on this device.
    registry.set_workspace_enabled("org.refmd.bases", "WS_A", false);
    assert!(!registry.is_enabled("org.refmd.bases"));

    // WS_B remains enabled by default.
    registry.set_active_workspace(Some("WS_B".to_owned()), ws_plugins.clone());
    assert!(registry.is_enabled("org.refmd.bases"));

    // Switching back to WS_A preserves the local OFF override until turned back ON.
    registry.set_active_workspace(Some("WS_A".to_owned()), ws_plugins);
    assert!(!registry.is_enabled("org.refmd.bases"));
    registry.set_workspace_enabled("org.refmd.bases", "WS_A", true);
    assert!(registry.is_enabled("org.refmd.bases"));
}

#[test]
fn sync_personal_membership_updates_catalog_without_forcing_device_enable() {
    let registry = Registry::load(Box::new(Memory::default()), vec![], HashMap::new(), |_| {
        None
    });
    let alpha_mod = module_from_json(
        br#"{"id":"org.example.alpha","name":"Alpha","version":"1.0.0","publisher":"Example","format":1,"scope":"both"}"#,
    );
    let beta_mod = module_from_json(
        br#"{"id":"org.example.beta","name":"Beta","version":"1.0.0","publisher":"Example","format":1,"scope":"both"}"#,
    );
    registry
        .install_for(registry.inspect(alpha_mod).unwrap(), true)
        .unwrap();
    registry
        .install_for(registry.inspect(beta_mod).unwrap(), false)
        .unwrap();
    assert!(
        registry
            .plugin("org.example.alpha")
            .unwrap()
            .personal_enabled()
    );
    assert!(!registry.plugin("org.example.beta").unwrap().in_personal());

    // Remote catalog adds `beta` and removes `alpha`.
    let mut catalog = crate::shared::plugins::PersonalPlugins {
        plugins: std::collections::BTreeMap::new(),
        sources: std::collections::BTreeMap::new(),
    };
    catalog.add("org.example.beta", None);
    registry.sync_personal_membership(&catalog);

    let beta_after = registry.plugin("org.example.beta").unwrap();
    assert!(beta_after.in_personal());
    assert!(
        !beta_after.personal_enabled(),
        "remote catalog addition must not forcibly turn ON a plugin on another device"
    );
    let alpha_after = registry.plugin("org.example.alpha").unwrap();
    assert!(!alpha_after.in_personal());
    assert!(!alpha_after.personal_enabled());
}

#[test]
fn switching_active_workspace_stops_capability_free_personal_plugins() {
    let store = Memory::default();
    let registry = Registry::load(Box::new(store.clone()), vec![], HashMap::new(), |_| None);
    let nocap_mod = module_from_json(
        br#"{"id":"org.example.nocap","name":"NoCap","version":"1.0.0","publisher":"Example","format":1,"scope":"personal"}"#,
    );
    registry
        .install_for(registry.inspect(nocap_mod).unwrap(), true)
        .unwrap();
    store.0.borrow_mut().1.clear();

    registry.set_active_workspace(Some("WS_A".into()), std::collections::BTreeMap::new());
    assert!(
        store.0.borrow().1.contains(&"org.example.nocap".to_owned()),
        "capability-free personal plugins must restart on workspace switch so active-workspace permissions re-evaluate"
    );
}
