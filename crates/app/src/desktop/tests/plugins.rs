use super::super::workbench::Workbench;
use super::*;

/// A module that holds only a plugin manifest.
fn manifest_module(manifest: &str) -> Vec<u8> {
    fn leb(mut value: usize, out: &mut Vec<u8>) {
        loop {
            let byte = (value & 0x7f) as u8;
            value >>= 7;
            if value == 0 {
                out.push(byte);
                return;
            }
            out.push(byte | 0x80);
        }
    }
    let mut section = Vec::new();
    leb("refmd-plugin".len(), &mut section);
    section.extend_from_slice(b"refmd-plugin");
    section.extend_from_slice(manifest.as_bytes());
    let mut module = b"\0asm\x01\0\0\0".to_vec();
    module.push(0);
    leb(section.len(), &mut module);
    module.extend_from_slice(&section);
    module
}

/// Serves each module once, in order, over plain HTTP on the loopback
/// interface.
fn serve_modules(modules: Vec<Vec<u8>>) -> String {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for module in modules {
            let (mut socket, _) = listener.accept().unwrap();
            let mut request = [0u8; 4096];
            let _ = socket.read(&mut request);
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/wasm\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                module.len()
            );
            socket.write_all(head.as_bytes()).unwrap();
            socket.write_all(&module).unwrap();
        }
    });
    format!("http://{address}/board.wasm")
}

#[gpui_kit::test]
fn installs_a_plugin_from_an_address_and_updates_it(cx: &mut TestAppContext) {
    use refmd_plugins::capability::Capability;

    init(cx);
    let (backend, _) = local_backend();
    let first = r#"{"id":"org.example.board","name":"Board","version":"1.0.0","publisher":"Example","format":1,"capabilities":["documents:read"]}"#;
    let second = r#"{"id":"org.example.board","name":"Board","version":"1.1.0","publisher":"Example","format":1,"capabilities":["documents:read","notifications"]}"#;
    let address = serve_modules(vec![manifest_module(first), manifest_module(second)]);
    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        crate::shared::open_settings_page(window, &crate::i18n::tr("plugins.personal_title"), cx);
    })
    .unwrap();
    cx.run_until_parked();
    let panel = cx.read(|cx| workbench.read(cx).plugins_panel().unwrap().clone());
    // Install, then From address…, opens a field for the address.
    cx.update_window(handle, |_, window, cx| {
        crate::shared::reveal(window, "install-plugin", cx);
        crate::shared::choose_menu_item(
            window,
            "install-plugin",
            &crate::i18n::tr("install.from_address"),
            cx,
        );
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.input("not an address", cx);
        crate::shared::reveal(window, "plugin-address-install", cx);
        window.click("plugin-address-install", cx);
        window.render_frame(cx);
        assert!(window.try_find("plugin-address-error").is_some());
        window.click("plugin-address-input", cx);
        window.press("ctrl-a", cx);
        window.input(&address, cx);
        window.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("ok", cx);
    })
    .unwrap();
    cx.run_until_parked();
    let manager = backend.plugins();
    let installed = manager.plugin("org.example.board").unwrap();
    assert_eq!(installed.manifest.version, "1.0.0");
    assert_eq!(installed.record.source.as_deref(), Some(address.as_str()));
    manager
        .set_grant("org.example.board", Capability::ReadDocuments, true)
        .unwrap();

    // The update asks for more, which is not granted with it. (Check for
    // Update downloads from the recorded address.)
    cx.update_window(handle, |_, window, cx| {
        panel.update(cx, |panel, cx| panel.download(&address, window, cx));
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("ok", cx);
    })
    .unwrap();
    cx.run_until_parked();
    let updated = manager.plugin("org.example.board").unwrap();
    assert_eq!(updated.manifest.version, "1.1.0");
    assert!(updated.record.grants.allows(&Capability::ReadDocuments));
    assert!(!updated.record.grants.allows(&Capability::Notifications));
}

#[gpui_kit::test]
fn recommends_a_plugin_and_installs_it_only_with_its_hash(cx: &mut TestAppContext) {
    init(cx);
    let (backend, engine) = local_backend();
    let workspace = engine.lock().unwrap().create_workspace("Notes", 2).unwrap();
    backend.changed();
    let board = manifest_module(
        r#"{"id":"org.example.board","name":"Board","version":"1.0.0","publisher":"Example","format":1}"#,
    );
    let other = manifest_module(
        r#"{"id":"org.example.other","name":"Other","version":"1.0.0","publisher":"Example","format":1}"#,
    );
    let board_hash = crate::shared::plugins::manager::hash_hex(&board);
    let address = serve_modules(vec![board.clone(), board, other]);
    let (handle, workbench) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend.clone(), window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();

    // A member shares a third-party plugin in the workspace with its URL and SHA-384 hash.
    cx.update_window(handle, |_, _, cx| {
        workbench.update(cx, |wb, cx| {
            let mut cfg = wb.shared_plugins_for(workspace.into());
            cfg.set_enabled("org.example.board", true);
            cfg.set_source(
                "org.example.board",
                crate::shared::plugins::SharedPluginSource {
                    name: "Board".into(),
                    url: address.clone(),
                    hash: board_hash.clone(),
                },
            );
            wb.save_workspace_plugins(workspace.into(), cfg, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    assert!(cx.read(|cx| {
        workbench
            .read(cx)
            .missing_shared_plugins()
            .iter()
            .any(|(id, _)| id == "org.example.board")
    }));

    // Members can install it from the shared-plugins flow, verified against its SHA-384 hash.
    let workbench_backend = backend.clone();
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.install_shared_plugin(address.clone(), board_hash.clone(), window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("ok", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(
        workbench_backend
            .plugins()
            .plugin("org.example.board")
            .is_some()
    );
    assert!(!cx.read(|cx| {
        workbench
            .read(cx)
            .missing_shared_plugins()
            .iter()
            .any(|(id, _)| id == "org.example.board")
    }));

    // A module that differs from the expected hash is refused.
    let panel = cx.read(|cx| workbench.read(cx).plugins_panel().unwrap().clone());
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.install_shared_plugin(address.clone(), "01".repeat(48), window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    assert!(
        cx.read(|cx| panel.read(cx).message().map(str::to_owned))
            .unwrap()
            .contains("isn't the one the workspace recommends")
    );
    assert!(
        workbench_backend
            .plugins()
            .plugin("org.example.other")
            .is_none()
    );
}

/// Opening a workspace whose enabled plugins lack device grants shows a
/// subtle top banner, and opening a typed document shows an inline permission
/// bar that grants in place and reloads immediately.
#[gpui_kit::test]
fn pending_workspace_plugin_grants_prompt_in_banner_and_document(cx: &mut TestAppContext) {
    use crate::shared::backend::Backend as _;

    init(cx);
    let (backend, engine) = local_backend();
    let (workspace, base_doc) = {
        let mut engine = engine.lock().unwrap();
        let workspace = engine.create_workspace("Team", 1).unwrap();
        let base_doc = engine
            .create_document(workspace, "Project Base", "org.example.bases/base", None, 2)
            .unwrap();
        engine
            .set_document_text(
                workspace,
                base_doc,
                "views:\n  - type: table\n    name: All\n",
                3,
            )
            .unwrap();
        (workspace, base_doc)
    };
    let bases_mod = manifest_module(
        r#"{"id":"org.example.bases","name":"Bases","version":"1.0.0","publisher":"Example","format":1,"scope":"workspace","capabilities":["documents:read","documents:write"],"contributes":{"document_types":[{"id":"base","title":"Base","icon":"table"}]}}"#,
    );
    let canvas_mod = manifest_module(
        r#"{"id":"org.example.canvas","name":"Canvas","version":"1.0.0","publisher":"Example","format":1,"scope":"workspace","capabilities":["documents:read","documents:write"],"contributes":{"document_types":[{"id":"canvas","title":"Canvas","icon":"layout-grid"}]}}"#,
    );
    for raw in [bases_mod, canvas_mod] {
        let cand = backend.plugins().inspect(raw).unwrap();
        backend.plugins().install_for(cand, false).unwrap();
    }
    let _ = futures::executor::block_on(backend.set_workspace_plugins(
        workspace.into(),
        r#"{"plugins":{"org.example.bases":true,"org.example.canvas":true}}"#.to_owned(),
    ))
    .unwrap();
    backend.changed();
    let ws_id = refmd_engine::session::auth::encode_id(&workspace);

    let (handle, workbench) = {
        let backend = Rc::clone(&backend);
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend, window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();

    // Workspace plugins (Bases, Canvas) are enabled but ungranted on this
    // device, so the top banner lists them.
    let pending: Vec<String> = cx.read(|cx| {
        workbench
            .read(cx)
            .pending_workspace_plugin_grants()
            .into_iter()
            .map(|info| info.id)
            .collect()
    });
    assert!(pending.iter().any(|id| id == "org.example.bases"));
    assert!(pending.iter().any(|id| id == "org.example.canvas"));

    // Opening the Bases document shows the inline client-owned permission bar.
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.open_document(base_doc.into(), window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("grant-plugin-inline-org.example.bases", cx);
    })
    .unwrap();
    cx.run_until_parked();

    // Clicking the inline allow button grants Bases' capabilities for this
    // workspace immediately without navigating to Settings.
    let bases_grants = backend
        .plugins()
        .plugin("org.example.bases")
        .unwrap()
        .workspace_grants(&ws_id);
    assert!(bases_grants.allows(&refmd_plugins::capability::Capability::ReadDocuments));
    assert!(bases_grants.allows(&refmd_plugins::capability::Capability::WriteDocuments));
    assert!(!cx.read(|cx| {
        workbench
            .read(cx)
            .pending_workspace_plugin_grants()
            .iter()
            .any(|info| info.id == "org.example.bases")
    }));

    // Clicking the top banner's Review button opens the protected confirmation
    // dialog for the remaining workspace plugins (Canvas), and confirming
    // grants them and clears the banner.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("banner-review-plugin-grants", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("ok", cx);
    })
    .unwrap();
    cx.run_until_parked();

    let canvas_grants = backend
        .plugins()
        .plugin("org.example.canvas")
        .unwrap()
        .workspace_grants(&ws_id);
    assert!(canvas_grants.allows(&refmd_plugins::capability::Capability::ReadDocuments));
    assert!(cx.read(|cx| {
        workbench
            .read(cx)
            .pending_workspace_plugin_grants()
            .is_empty()
    }));
}

/// Personal plugins with missing or partially missing capabilities (such as
/// `credentials` and `network:user`) receive the same top-banner and inline
/// permission / server-origin grant UX directly inside their settings page.
#[gpui_kit::test]
fn personal_plugin_settings_shows_inline_permission_and_server_bars(cx: &mut TestAppContext) {
    use refmd_plugins::capability::Capability;

    init(cx);
    let (backend, engine) = local_backend();
    let workspace = engine
        .lock()
        .unwrap()
        .create_workspace("Personal", 1)
        .unwrap();
    let ws_id = refmd_engine::session::auth::encode_id(&workspace);
    backend.changed();

    let outline = manifest_module(
        r#"{"id":"org.example.outline","name":"Outline Sync","version":"1.0.0","publisher":"Example","format":1,"scope":"personal","capabilities":["documents:read","credentials","network:user"],"contributes":{"settings":true}}"#,
    );
    let candidate = backend.plugins().inspect(outline).unwrap();
    backend.plugins().install(candidate).unwrap();
    backend.plugins().set_enabled("org.example.outline", true);
    // Grant only documents:read in this workspace (partial grant): credentials
    // and network:user are still missing.
    backend
        .plugins()
        .set_grant("org.example.outline", Capability::ReadDocuments, true)
        .unwrap();
    backend
        .plugins()
        .set_workspace("org.example.outline", &ws_id, true);

    let (handle, workbench) = {
        let backend = Rc::clone(&backend);
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend, window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();

    // Partially granted personal plugin still prompts in the top banner and inline.
    cx.read(|cx| {
        let wb = workbench.read(cx);
        assert!(
            wb.pending_workspace_plugin_grants()
                .iter()
                .any(|info| info.id == "org.example.outline")
        );
        let (_, missing) = wb
            .pending_grants_for("org.example.outline")
            .expect("missing credentials should be reported");
        assert_eq!(missing, vec![Capability::Credentials]);
        assert!(
            wb.pending_server_origin_for("org.example.outline")
                .is_some()
        );
    });

    // Opening the plugin's settings page renders both client-owned bars in place.
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.open_settings(Some("plugin:org.example.outline"), window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window
                .try_find("plugin-permission-bar-org.example.outline")
                .is_some()
        );
        assert!(
            window
                .try_find("plugin-server-bar-org.example.outline")
                .is_some()
        );
        window.click("grant-plugin-inline-org.example.outline", cx);
    })
    .unwrap();
    cx.run_until_parked();

    // Credentials are granted in place without leaving the plugin settings page.
    let grants = backend
        .plugins()
        .plugin("org.example.outline")
        .unwrap()
        .record
        .grants;
    assert!(grants.allows(&Capability::Credentials));
    assert!(cx.read(|cx| {
        workbench
            .read(cx)
            .pending_grants_for("org.example.outline")
            .is_none()
    }));

    // Granting a server origin when documents:read is granted prompts N13 confirmation,
    // then stores the origin and clears the server bar.
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            assert!(
                wb.grant_plugin_server_origin(
                    "org.example.outline",
                    "http://bad.example",
                    window,
                    cx
                )
                .is_err()
            );
            wb.grant_plugin_server_origin(
                "org.example.outline",
                "https://memo.forse.tokyo",
                window,
                cx,
            )
            .expect("valid HTTPS origin should open N13 confirmation");
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("ok", cx);
    })
    .unwrap();
    cx.run_until_parked();

    let grants_after = backend
        .plugins()
        .plugin("org.example.outline")
        .unwrap()
        .record
        .grants;
    assert!(grants_after.allows(&Capability::user_origin("https://memo.forse.tokyo").unwrap()));
    assert!(cx.read(|cx| {
        workbench
            .read(cx)
            .pending_server_origin_for("org.example.outline")
            .is_none()
    }));
}

/// Opening a workspace-scoped plugin's settings page from the workspace dialog
/// supplies that workspace's encoded identifier to the mounted `PluginView`.
#[gpui_kit::test]
fn workspace_plugin_settings_passes_workspace_id_to_plugin_view(cx: &mut TestAppContext) {
    use crate::shared::backend::Backend as _;

    init(cx);
    let (backend, engine) = local_backend();
    let workspace = engine
        .lock()
        .unwrap()
        .create_workspace("Engineering", 1)
        .unwrap();
    let ws_id = refmd_engine::session::auth::encode_id(&workspace);
    let outline = manifest_module(
        r#"{"id":"org.example.ws-outline","name":"Outline Sync","version":"1.0.0","publisher":"Example","format":1,"scope":"workspace","capabilities":["documents:read","credentials","network:user"],"contributes":{"settings":true}}"#,
    );
    let candidate = backend.plugins().inspect(outline).unwrap();
    backend.plugins().install_for(candidate, false).unwrap();
    let _ = futures::executor::block_on(backend.set_workspace_plugins(
        workspace.into(),
        r#"{"plugins":{"org.example.ws-outline":true}}"#.to_owned(),
    ))
    .unwrap();
    backend.changed();

    let (handle, workbench) = {
        let backend = Rc::clone(&backend);
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend, window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();

    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |wb, cx| {
            wb.open_workspace_dialog(Some("plugin:org.example.ws-outline"), window, cx)
                .expect("workspace dialog should open");
        });
    })
    .unwrap();
    cx.run_until_parked();

    cx.read(|cx| {
        let wb = workbench.read(cx);
        let view = wb
            .all_plugin_views()
            .into_iter()
            .find(|v| v.read(cx).plugin() == "org.example.ws-outline")
            .expect("workspace plugin settings view should be mounted");
        assert_eq!(view.read(cx).workspace(), Some(ws_id.as_str()));
    });
}
