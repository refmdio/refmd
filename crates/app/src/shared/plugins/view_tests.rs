//! Plugin views drawn from templates: events with the fields' values,
//! updates by identifier, what the user did kept across answers, menus,
//! moving by the keyboard, and the plugin's stylesheet with the view's
//! width.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};
use gpui_kit::{AppContext as _, Bounds, TestAppContext, WindowBounds, WindowOptions, px, size};
use refmd_plugins::PluginError;
use refmd_plugins::manifest::Manifest;
use serde_json::{Value, json};

use super::PluginView;
use super::markup::element_by_id;
use crate::shared::plugins::{PluginHost, PluginInfo, PluginReply};

/// A plugin that records its requests and answers each with the answers
/// it is given in turn.
struct Recorder {
    requests: RefCell<Vec<(String, Value)>>,
    answers: RefCell<Vec<Value>>,
    manifest: Manifest,
}

impl PluginHost for Recorder {
    fn installed(&self) -> Vec<PluginInfo> {
        vec![PluginInfo {
            id: self.manifest.id.clone(),
            manifest: self.manifest.clone(),
            enabled: true,
            personal_enabled: true,
            workspace_scoped: false,
            grants: Default::default(),
            official: false,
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
        let mut answers = self.answers.borrow_mut();
        let answer = if answers.len() > 1 {
            answers.remove(0)
        } else {
            answers.first().cloned().unwrap_or(Value::Null)
        };
        Box::pin(async move { Ok::<_, PluginError>(answer) })
    }

    fn take_wrote(&self) -> bool {
        false
    }
}

const TEMPLATES: &[(&str, &str)] = &[
    (
        "board",
        r#"<div class="board">
             <input id="title" value="{{ title }}" aria-label="Title">
             <button id="sort-button" popovertarget="sort">Sort</button>
             <refmd-menu id="sort"><button id="sort:title">By title</button></refmd-menu>
             {% for lane in lanes %}
             <section id="lane:{{ lane.id }}" class="lane" data-drop="card" aria-label="{{ lane.title }}">
               {% for card in lane.cards %}
               <div id="card:{{ card }}" class="card" draggable="true" data-drag="card" data-events="click">{{ card }}</div>
               {% endfor %}
             </section>
             {% endfor %}
             <aside id="side" class="side">Side</aside>
           </div>"#,
    ),
    (
        "card",
        r#"<div id="card:{{ card }}" class="card" draggable="true" data-drag="card">{{ card }}</div>"#,
    ),
];

fn manifest() -> Manifest {
    let mut manifest = Manifest::from_json(
        br#"{"id":"org.example.sample","name":"Sample","version":"1.0.0","publisher":"Example","format":1}"#,
    )
    .unwrap();
    let templates: BTreeMap<&str, &str> = TEMPLATES.iter().copied().collect();
    manifest
        .set_views(
            Some(serde_json::to_vec(&templates).unwrap().as_slice()),
            Some(b".side { display: none } @media (min-width: 900px) { .side { display: block } } .card { font-weight: 600 }"),
        )
        .unwrap();
    manifest
}

fn board(title: &str) -> Value {
    json!({ "template": "board", "data": {
        "title": title,
        "lanes": [{ "id": "todo", "title": "To do", "cards": ["plan"] },
                  { "id": "done", "title": "Done", "cards": ["ship"] }],
    } })
}

#[gpui_kit::test]
fn template_views_send_events_and_keep_what_the_user_did(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
    });
    let recorder = Rc::new(Recorder {
        requests: RefCell::default(),
        answers: RefCell::new(vec![board("Plan")]),
        manifest: manifest(),
    });
    let host: crate::shared::plugins::Host = recorder.clone();
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: Default::default(),
            size: size(px(1000.), px(700.)),
        })),
        ..Default::default()
    };
    let (handle, view) = {
        crate::shared::open_test_window(options, cx, |window, cx| {
            cx.new(|cx| {
                PluginView::new(
                    host,
                    "org.example.sample",
                    "board",
                    board("Plan"),
                    window,
                    cx,
                )
            })
        })
        .unwrap()
    };
    cx.run_until_parked();
    let frame = |cx: &mut TestAppContext| {
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
    };
    frame(cx);
    cx.read(|cx| {
        let view = view.read(cx);
        assert!(view.text().contains("plan") && view.text().contains("ship"));
        assert!(element_by_id(view.markup(), "lane:todo").is_some());
    });

    // A click sends the element's identifier, with the fields typed since.
    cx.update_window(handle, |_, window, cx| {
        window.click("plugin-title", cx);
        window.press("ctrl-a", cx);
        window.input("Ship", cx);
        window.click("plugin-card:plan", cx);
    })
    .unwrap();
    cx.run_until_parked();
    let events: Vec<Value> = recorder
        .requests
        .borrow()
        .iter()
        .filter(|(method, _)| method == "view.event")
        .map(|(_, params)| params["event"].clone())
        .collect();
    let click = events
        .iter()
        .find(|event| event["type"] == "click")
        .expect("a click");
    assert_eq!(click["target"], "card:plan");
    assert_eq!(click["fields"]["title"], "Ship");

    // Having received "Ship", the plugin answers "Plan", which the field
    // takes; a field typed in since it was sent would keep its text.
    frame(cx);
    let shown = cx
        .update_window(handle, |_, window, _| {
            window.find_by_label("Title").value().map(str::to_owned)
        })
        .unwrap();
    assert_eq!(shown.as_deref(), Some("Plan"));

    // Moving a card from the keyboard, through its menu: a drop on a lane.
    let destinations = cx.read(|cx| view.read(cx).destinations("card", "card:plan"));
    assert!(
        destinations
            .iter()
            .any(|(lane, index, _)| lane == "lane:done" && *index == 1),
        "{destinations:?}"
    );
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.event(
                "lane:done",
                "drop",
                json!({ "drag": "card:plan", "index": 1 }),
                cx,
            )
        })
    });
    cx.run_until_parked();
    let drop = recorder
        .requests
        .borrow()
        .iter()
        .rev()
        .find(|(method, params)| method == "view.event" && params["event"]["type"] == "drop")
        .map(|(_, params)| params["event"].clone())
        .unwrap();
    assert_eq!(drop["value"], json!({ "drag": "card:plan", "index": 1 }));

    // Updates change parts of the view by identifier.
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.answer(
                json!({ "updates": [
                    { "action": "append", "target": "lane:todo", "template": "card", "data": { "card": "new" } },
                    { "action": "remove", "target": "card:ship" },
                    { "action": "remove", "target": "missing" },
                ] }),
                cx,
            )
        })
    });
    cx.read(|cx| {
        let view = view.read(cx);
        assert!(element_by_id(view.markup(), "card:new").is_some());
        assert!(element_by_id(view.markup(), "card:ship").is_none());
        assert!(
            view.report.iter().any(|line| line.contains("missing")),
            "{:?}",
            view.report
        );
    });

    // The stylesheet's width rules follow the view's width, and its rules
    // name classes.
    cx.read(|cx| {
        let view = view.read(cx);
        let side = super::Step {
            tag: "aside".into(),
            attributes: vec![("class".into(), "side".into())],
            states: crate::shared::theme_style::States::NONE,
        };
        view.size.set((1000., 700.));
        let wide = view.style_of(std::slice::from_ref(&side), 14., cx);
        view.size.set((600., 700.));
        let narrow = view.style_of(std::slice::from_ref(&side), 14., cx);
        use crate::shared::theme_values::Display;
        assert_eq!(wide.display, Some(Display::Block));
        assert_eq!(narrow.display, Some(Display::None));
        let card = super::Step {
            tag: "div".into(),
            attributes: vec![("class".into(), "card".into())],
            states: crate::shared::theme_style::States::NONE,
        };
        assert_eq!(view.style_of(&[card], 14., cx).font_weight, Some(600.));
    });
}
