//! Plugin views: boards whose cards move by dragging or with the keyboard,
//! menus, cards, the theme in requests, and plugins' stylesheets.

use std::cell::RefCell;
use std::rc::Rc;

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AppContext as _, Bounds, TestAppContext, WindowBounds, WindowOptions, px, size};
use refmd_plugins::PluginError;
use refmd_plugins::manifest::Manifest;
use serde_json::{Value, json};

use super::{Lanes, PluginView, destinations, landing};
use crate::shared::plugins::{PluginHost, PluginInfo, PluginReply};

#[test]
fn cards_land_where_they_are_dropped_or_chosen() {
    let lanes: Lanes = vec![
        ("todo".into(), "To do".into(), vec!["a".into(), "b".into()]),
        ("done".into(), "Done".into(), vec!["c".into()]),
    ];
    // Before another card, or at the end, counted without the card itself.
    assert_eq!(
        landing(&lanes, "a", "todo", Some("b")),
        Some(("todo".into(), 0))
    );
    assert_eq!(landing(&lanes, "a", "todo", None), Some(("todo".into(), 1)));
    assert_eq!(
        landing(&lanes, "a", "done", Some("c")),
        Some(("done".into(), 0))
    );
    assert_eq!(landing(&lanes, "a", "done", None), Some(("done".into(), 1)));
    assert_eq!(landing(&lanes, "a", "nowhere", None), None);

    // Every position but the card's own.
    let places: Vec<(String, usize)> = destinations(&lanes, "a")
        .into_iter()
        .map(|(lane, index, _)| (lane, index))
        .collect();
    assert_eq!(
        places,
        vec![("todo".into(), 1), ("done".into(), 0), ("done".into(), 1),]
    );
    assert_eq!(destinations(&lanes, "a")[0].2, "To do, position 2");
}

/// A plugin that records its requests and answers with the same view.
struct Recorder {
    requests: RefCell<Vec<(String, Value)>>,
    tree: Value,
    manifest: Manifest,
}

impl PluginHost for Recorder {
    fn installed(&self) -> Vec<PluginInfo> {
        vec![PluginInfo {
            id: self.manifest.id.clone(),
            manifest: self.manifest.clone(),
            enabled: true,
            grants: Default::default(),
        }]
    }

    fn request(
        &self,
        _: &str,
        method: &str,
        params: Value,
        _: Vec<String>,
        _: &gpui_kit::App,
    ) -> PluginReply {
        self.requests.borrow_mut().push((method.to_owned(), params));
        let tree = self.tree.clone();
        Box::pin(async move { Ok::<_, PluginError>(tree) })
    }

    fn take_wrote(&self) -> bool {
        false
    }
}

fn board() -> Value {
    let card = |id: &str, title: &str| {
        json!({ "type": "card", "id": id, "draggable": true, "children": [
            { "type": "text", "name": "card-title", "text": title },
            { "type": "text", "variant": "badge", "text": "Open" },
        ] })
    };
    json!({ "type": "column", "children": [
        { "type": "menu", "id": "sort", "label": "Sort",
          "items": [{ "id": "title", "label": "By title" }] },
        { "type": "board", "id": "board", "lanes": [
            { "id": "todo", "title": "To do", "cards": [card("plan", "Write the plan")] },
            { "id": "done", "title": "Done", "cards": [card("ship", "Ship it")] },
        ] },
    ] })
}

#[gpui_kit::test]
fn boards_menus_and_cards_send_their_events_with_the_theme(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
    });
    let mut manifest = Manifest::from_json(
        br#"{"id":"org.example.sample","name":"Sample","version":"1.0.0","publisher":"Example","format":1}"#,
    )
    .unwrap();
    manifest
        .set_views(
            None,
            Some(br#"plugin-view[id="org.example.sample"] card-title { font-weight: 600 }"#),
        )
        .unwrap();
    let recorder = Rc::new(Recorder {
        requests: RefCell::default(),
        tree: board(),
        manifest,
    });
    let host: crate::shared::plugins::Host = recorder.clone();
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: Default::default(),
            size: size(px(1000.), px(700.)),
        })),
        ..Default::default()
    };
    let (handle, view) = cx.update(|cx| {
        gpui_kit::open_window(options, cx, |window, cx| {
            cx.new(|cx| PluginView::new(host, "org.example.sample", "board", board(), window, cx))
        })
        .expect("open test window")
    });
    cx.run_until_parked();
    // The plugin's stylesheet is read from its manifest, within its views.
    assert!(cx.read(|cx| {
        view.read(cx)
            .sheet
            .as_ref()
            .is_some_and(|sheet| !sheet.is_empty() && sheet.report().is_empty())
    }));

    // A card moves with its "Move to…" menu, without a pointer.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        crate::shared::choose_menu_item(window, "plugin-move-plan", "Done, position 2", cx);
    })
    .unwrap();
    cx.run_until_parked();
    // A menu sends the chosen item, and a card its activation.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        crate::shared::choose_menu_item(window, "plugin-sort", "By title", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("plugin-card-ship", cx);
    })
    .unwrap();
    cx.run_until_parked();

    let requests = recorder.requests.borrow();
    let events: Vec<(String, Value)> = requests
        .iter()
        .filter(|(method, _)| method == "view.event")
        .map(|(_, params)| {
            (
                params["control"].as_str().unwrap().to_owned(),
                params["value"].clone(),
            )
        })
        .collect();
    assert_eq!(
        events,
        vec![
            (
                "board".to_owned(),
                json!({ "move": "plan", "lane": "done", "index": 1 })
            ),
            ("sort".to_owned(), json!("title")),
            ("ship".to_owned(), Value::Null),
        ]
    );
    for (_, params) in requests.iter() {
        assert!(
            params["theme"]["colors"]["background"]
                .as_str()
                .is_some_and(|color| color.starts_with('#'))
        );
        assert!(matches!(
            params["theme"]["mode"].as_str(),
            Some("light" | "dark")
        ));
    }
}
