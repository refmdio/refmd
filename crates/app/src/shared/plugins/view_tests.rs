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
use crate::shared::plugins::markup::element_by_id;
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

/// End-to-end regressions for `<button value>`, 100 ms `input` debounce
/// + commit cancellation, failed-event rollback, IME composition guard,
/// boolean attribute updates, and cross-ID `StyleMemo` sharing.
#[gpui_kit::test]
fn controls_debounce_rollback_ime_and_style_memo(cx: &mut TestAppContext) {
    use gpui_kit::EntityInputHandler as _;
    use std::time::Duration;

    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
    });

    struct ScriptedHost {
        requests: RefCell<Vec<(String, Value)>>,
        outcomes: RefCell<Vec<Result<Value, PluginError>>>,
        manifest: Manifest,
    }

    impl PluginHost for ScriptedHost {
        fn installed(&self) -> Vec<PluginInfo> {
            vec![PluginInfo {
                id: self.manifest.id.clone(),
                manifest: self.manifest.clone(),
                enabled: true,
                personal_enabled: true,
                workspace_scoped: false,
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
            let mut outcomes = self.outcomes.borrow_mut();
            let outcome = if outcomes.len() > 1 {
                outcomes.remove(0)
            } else {
                outcomes.first().cloned().unwrap_or_else(|| Ok(Value::Null))
            };
            Box::pin(async move { outcome })
        }

        fn take_wrote(&self) -> bool {
            false
        }
    }

    let mut manifest = Manifest::from_json(
        br#"{"id":"org.example.controls","name":"Controls","version":"1.0.0","publisher":"Example","format":1}"#,
    )
    .unwrap();
    let templates: BTreeMap<&str, &str> = [(
        "form",
        r#"<div class="box">
             <input id="query" value="{{ query }}" data-events="input" aria-label="Query">
             <input id="flag" type="checkbox"{% if flag %} checked{% endif %} aria-label="Flag">
             <button id="go" value="payload-42">Go</button>
             <div id="row-1" class="item">One</div>
             <div id="row-2" class="item">Two</div>
           </div>"#,
    )]
    .into_iter()
    .collect();
    manifest
        .set_views(
            Some(serde_json::to_vec(&templates).unwrap().as_slice()),
            Some(b".item { padding: 6px }"),
        )
        .unwrap();

    let page = |query: &str, flag: bool| json!({ "template": "form", "data": { "query": query, "flag": flag } });
    let host_impl = Rc::new(ScriptedHost {
        requests: RefCell::default(),
        outcomes: RefCell::new(vec![
            Ok(page("typed", false)),                    // button click
            Ok(page("abc", false)),                      // debounced input
            Err(PluginError::failed("simulated error")), // failed click -> rollback
            Ok(page("recovered", false)),                // retry click -> resends dirty field
        ]),
        manifest,
    });
    let host: crate::shared::plugins::Host = host_impl.clone();
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: Default::default(),
            size: size(px(800.), px(600.)),
        })),
        ..Default::default()
    };
    let (handle, view) = crate::shared::open_test_window(options, cx, |window, cx| {
        cx.new(|cx| {
            PluginView::new(
                host,
                "org.example.controls",
                "form",
                page("init", false),
                window,
                cx,
            )
        })
    })
    .unwrap();
    cx.run_until_parked();
    let frame = |cx: &mut TestAppContext| {
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
    };
    frame(cx);

    // 1. StyleMemo shares cached styles across distinct element IDs when CSS
    //    has no `#id` selectors (synthetic `plugin-view[id=...]` excluded).
    cx.read(|cx| {
        let view = view.read(cx);
        assert!(
            !view.style_memo.borrow().selector_attrs.contains("id"),
            "synthetic plugin-view[id] leaked into selector_attrs"
        );
        let s1 = super::Step {
            tag: "div".into(),
            attributes: vec![
                ("id".into(), "row-1".into()),
                ("class".into(), "item".into()),
            ],
            states: crate::shared::theme_style::States::NONE,
        };
        let s2 = super::Step {
            tag: "div".into(),
            attributes: vec![
                ("id".into(), "row-2".into()),
                ("class".into(), "item".into()),
            ],
            states: crate::shared::theme_style::States::NONE,
        };
        let a = view.style_of(&[s1], 14., cx);
        let b = view.style_of(&[s2], 14., cx);
        assert!(
            Rc::ptr_eq(&a, &b),
            "identical classes with different ids should share Rc<PartStyle>"
        );
    });

    // 2. Typing into a `data-events="input"` field does NOT fire immediately;
    //    clicking `<button id="go" value="payload-42">` cancels the pending
    //    debounce and carries `value: "payload-42"` + the latest field text.
    cx.update_window(handle, |_, window, cx| {
        window.click("plugin-query", cx);
        window.press("ctrl-a", cx);
        window.input("typed", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(
        host_impl.requests.borrow().len(),
        0,
        "input event should be debounced for 100 ms"
    );
    cx.update_window(handle, |_, window, cx| {
        window.click("plugin-go", cx);
    })
    .unwrap();
    cx.executor().advance_clock(Duration::from_millis(150));
    cx.run_until_parked();
    let reqs = host_impl.requests.borrow().clone();
    assert_eq!(
        reqs.len(),
        1,
        "debounce should be canceled by click: {reqs:?}"
    );
    assert_eq!(reqs[0].1["event"]["target"], "go");
    assert_eq!(reqs[0].1["event"]["type"], "click");
    assert_eq!(reqs[0].1["event"]["value"], "payload-42");
    assert_eq!(reqs[0].1["event"]["fields"]["query"], "typed");
    frame(cx);

    // 3. Typing and waiting >= 100 ms emits a single debounced `input` event.
    cx.update_window(handle, |_, window, cx| {
        window.click("plugin-query", cx);
        window.press("ctrl-a", cx);
        window.input("abc", cx);
    })
    .unwrap();
    cx.executor().advance_clock(Duration::from_millis(120));
    cx.run_until_parked();
    let reqs = host_impl.requests.borrow().clone();
    assert_eq!(reqs.len(), 2, "{reqs:?}");
    assert_eq!(reqs[1].1["event"]["type"], "input");
    assert_eq!(reqs[1].1["event"]["value"], "abc");
    frame(cx);

    // 4. Failed event rolls back optimistic checkbox AND preserves dirty text
    //    field so the next event resends it.
    cx.update_window(handle, |_, window, cx| {
        window.click("plugin-query", cx);
        window.press("ctrl-a", cx);
        window.input("unsent", cx);
    })
    .unwrap();
    cx.update(|cx| {
        view.update(cx, |v, cx| {
            v.checked
                .entry("flag".into())
                .and_modify(|s| s.local = true);
            v.event("flag", "change", Value::Bool(true), cx);
        });
    });
    cx.run_until_parked();
    cx.read(|cx| {
        let v = view.read(cx);
        assert!(v.error().is_some(), "failed event must surface error");
        assert!(
            !v.checked.get("flag").unwrap().local,
            "optimistic checkbox must roll back on error"
        );
    });
    // Next click must resend `"unsent"` because `synced` did not advance on error.
    cx.update(|cx| {
        view.update(cx, |v, cx| v.press("go", cx));
    });
    cx.run_until_parked();
    let reqs = host_impl.requests.borrow().clone();
    assert_eq!(reqs.last().unwrap().1["event"]["fields"]["query"], "unsent");
    frame(cx);

    // 5. Active IME composition protects input from incoming markup overwrite.
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, cx| {
            if let Some(super::FieldState::Line(input)) = v.fields.get("query").map(|f| &f.state) {
                input.update(cx, |state, cx| {
                    state.replace_and_mark_text_in_range(None, "にほ", None, window, cx);
                });
            }
            // Plugin sends a different value while IME is composing.
            v.answer(page("server-overwrite", false), cx);
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.read(|cx| {
        let v = view.read(cx);
        let current = v.fields.get("query").unwrap().state.value(cx);
        assert!(
            current.contains("にほ"),
            "IME composition must not be clobbered by sync_fields, got {current:?}"
        );
    });

    // 6. `Update::Attributes` coerces JSON booleans (`true` sets, `false` removes).
    cx.update(|cx| {
        view.update(cx, |v, cx| {
            v.answer(
                json!({ "updates": [
                    { "action": "attributes", "target": "go", "attributes": { "disabled": true, "data-count": 7 } }
                ] }),
                cx,
            );
        });
    });
    cx.read(|cx| {
        let v = view.read(cx);
        let btn = element_by_id(v.markup(), "go").unwrap();
        assert!(btn.has("disabled"));
        assert_eq!(btn.attribute("data-count"), Some("7"));
    });
    cx.update(|cx| {
        view.update(cx, |v, cx| {
            v.answer(
                json!({ "updates": [
                    { "action": "attributes", "target": "go", "attributes": { "disabled": false } }
                ] }),
                cx,
            );
        });
    });
    cx.read(|cx| {
        let v = view.read(cx);
        let btn = element_by_id(v.markup(), "go").unwrap();
        assert!(!btn.has("disabled"));
    });

    // 7. Dirty checkbox is included in `event.fields` when another button is
    //    clicked, and `@media (max-width: 600px)` invalidates cleanly when
    //    widened from the exact breakpoint width `600px`.
    cx.update(|cx| {
        view.update(cx, |v, cx| {
            v.checked
                .entry("flag".into())
                .and_modify(|s| s.local = true);
            v.press("go", cx);
        });
    });
    cx.run_until_parked();
    let reqs = host_impl.requests.borrow().clone();
    assert_eq!(reqs.last().unwrap().1["event"]["fields"]["flag"], true);
}

#[gpui_kit::test]
fn max_width_exact_breakpoint_and_pending_reopen_after_error(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
    });
    struct FailThenRecoverHost {
        calls: RefCell<Vec<String>>,
        manifest: Manifest,
    }
    impl PluginHost for FailThenRecoverHost {
        fn installed(&self) -> Vec<PluginInfo> {
            vec![PluginInfo {
                id: self.manifest.id.clone(),
                manifest: self.manifest.clone(),
                enabled: true,
                personal_enabled: true,
                workspace_scoped: false,
                grants: Default::default(),
            }]
        }
        fn request(
            &self,
            _: &str,
            method: &str,
            _: Value,
            _: Vec<String>,
            _: &gpui_kit::App,
        ) -> PluginReply {
            self.calls.borrow_mut().push(method.to_owned());
            let method = method.to_owned();
            Box::pin(async move {
                if method == "view.event" {
                    Err(PluginError::failed("boom"))
                } else {
                    Ok(json!({ "template": "main", "data": { "text": "recovered" } }))
                }
            })
        }
        fn take_wrote(&self) -> bool {
            false
        }
    }
    let mut manifest = Manifest::from_json(
        br#"{"id":"org.example.bp","name":"BP","version":"1.0.0","publisher":"Example","format":1}"#,
    )
    .unwrap();
    let templates: BTreeMap<&str, &str> =
        [("main", r#"<div id="box" class="box">{{ text }}</div>"#)]
            .into_iter()
            .collect();
    manifest
        .set_views(
            Some(serde_json::to_vec(&templates).unwrap().as_slice()),
            Some(b".box { display: flex } @media (max-width: 600px) { .box { display: none } }"),
        )
        .unwrap();
    let host_impl = Rc::new(FailThenRecoverHost {
        calls: RefCell::default(),
        manifest,
    });
    let host: crate::shared::plugins::Host = host_impl.clone();
    let (handle, view) = crate::shared::open_test_window(Default::default(), cx, |window, cx| {
        cx.new(|cx| {
            PluginView::new(
                host,
                "org.example.bp",
                "main",
                json!({ "template": "main", "data": { "text": "initial" } }),
                window,
                cx,
            )
        })
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .unwrap();

    // Exact breakpoint width 600.0 matches `max-width: 600px`, widening to
    // 1000.0 must invalidate `StyleMemo` and switch back to `display: flex`.
    cx.read(|cx| {
        let v = view.read(cx);
        let step = super::Step {
            tag: "div".into(),
            attributes: vec![("class".into(), "box".into())],
            states: crate::shared::theme_style::States::NONE,
        };
        v.size.set((600., 500.));
        assert_eq!(
            v.style_of(std::slice::from_ref(&step), 14., cx).display,
            Some(crate::shared::theme_values::Display::None)
        );
        v.size.set((1000., 500.));
        assert_eq!(
            v.style_of(&[step], 14., cx).display,
            Some(crate::shared::theme_values::Display::Flex)
        );
    });

    // Queue a failing `view.event` AND a `reopen()`: error must NOT strand
    // `pending_reopen`.
    cx.update(|cx| {
        view.update(cx, |v, cx| {
            v.press("box", cx);
            v.reopen(cx);
        });
    });
    cx.run_until_parked();
    cx.read(|cx| {
        let v = view.read(cx);
        assert_eq!(
            v.error(),
            None,
            "pending_reopen should recover after event error"
        );
        assert!(v.text().contains("recovered"), "{}", v.text());
    });
    assert_eq!(
        *host_impl.calls.borrow(),
        vec!["view.event".to_owned(), "view.open".to_owned()]
    );
}

#[gpui_kit::test]
fn virtual_list_store_splices_inherits_parent_context_and_scrolls_to_item(
    cx: &mut gpui_kit::TestAppContext,
) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
    });
    use crate::shared::plugins::{PluginHost, PluginInfo, PluginReply};
    use refmd_plugins::manifest::Manifest;
    use std::collections::BTreeMap;
    use std::rc::Rc;

    struct ListHost {
        manifest: Manifest,
    }
    impl PluginHost for ListHost {
        fn installed(&self) -> Vec<PluginInfo> {
            vec![PluginInfo {
                id: "org.example.list".into(),
                manifest: self.manifest.clone(),
                enabled: true,
                personal_enabled: true,
                workspace_scoped: false,
                grants: Default::default(),
            }]
        }
        fn request(
            &self,
            _: &str,
            _: &str,
            _: Value,
            _: Vec<String>,
            _: &gpui_kit::App,
        ) -> PluginReply {
            Box::pin(async { Ok(json!({})) })
        }
        fn take_wrote(&self) -> bool {
            false
        }
    }

    let mut manifest = Manifest::from_json(
        br#"{"id":"org.example.list","name":"List","version":"1.0.0","publisher":"Example","format":1}"#,
    )
    .unwrap();
    let templates: BTreeMap<&str, &str> = [
        (
            "main",
            r#"<div class="shell"><refmd-list id="feed" items="items" template="row" key="id"></refmd-list></div>"#,
        ),
        (
            "row",
            r#"<article id="entry:{{ item.id }}"><span class="prefix">{{ prefix }}:{{ index }}</span><span>{{ item.text }}</span>{% if item.editing %}<form id="edit-form"><textarea id="edit-text">{{ edit_draft }}</textarea></form>{% endif %}<button id="mbtn:{{ item.id }}" popovertarget="rmenu:{{ item.id }}">...</button><refmd-menu id="rmenu:{{ item.id }}"><button id="del:{{ item.id }}">Delete</button></refmd-menu></article>"#,
        ),
    ]
    .into_iter()
    .collect();
    manifest
        .set_views(
            Some(serde_json::to_vec(&templates).unwrap().as_slice()),
            None,
        )
        .unwrap();
    let host: crate::shared::plugins::Host = Rc::new(ListHost { manifest });
    let (handle, view) = crate::shared::open_test_window(Default::default(), cx, |window, cx| {
        cx.new(|cx| {
            PluginView::new(
                host,
                "org.example.list",
                "main",
                json!({
                    "template": "main",
                    "data": {
                        "prefix": "TAG",
                        "edit_draft": "hello",
                        "items": [
                            { "id": "a", "text": "Alpha", "editing": true },
                            { "id": "b", "text": "Beta", "editing": false }
                        ]
                    }
                }),
                window,
                cx,
            )
        })
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .unwrap();

    cx.read(|cx| {
        let v = view.read(cx);
        assert!(
            v.structural_index.has_virtual_list,
            "StructuralIndex should detect <refmd-list>"
        );
        let stores = v.vlists.stores.borrow();
        let store = stores.get("feed").expect("feed ListStore initialized");
        assert_eq!(store.keys, vec!["a", "b"]);
        assert_eq!(store.key_to_index.get("b"), Some(&1));
        assert_eq!(store.state.item_count(), 2);
        // Parent context excludes list array `items` while keeping `prefix`.
        let (parent_ctx, _) = v.parent_list_context();
        assert!(parent_ctx.get_attr("items").unwrap().is_undefined());
        assert_eq!(parent_ctx.get_attr("prefix").unwrap().as_str(), Some("TAG"));
        // Row-scoped menu, form, `:focus-within` path, and field from row `a` work.
        assert!(v.menu_for("rmenu:a").is_some());
        assert_eq!(v.form_for("edit-text"), Some("edit-form"));
        assert!(v.id_path_for("edit-text").is_some());
        assert!(v.fields.contains_key("edit-text"));
    });

    // Switching shared `edit-text` field from row `a` to row `b` must NOT
    // delete `edit-text` when row `a` re-renders without it.
    cx.update(|cx| {
        view.update(cx, |v, cx| {
            v.answer(
                json!({
                    "template": "main",
                    "data": {
                        "prefix": "TAG",
                        "edit_draft": "editing-b",
                        "items": [
                            { "id": "b", "text": "Beta", "editing": true },
                            { "id": "a", "text": "Alpha", "editing": false }
                        ]
                    }
                }),
                cx,
            );
        });
    });
    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .unwrap();
    cx.read(|cx| {
        let v = view.read(cx);
        assert!(
            v.fields.contains_key("edit-text"),
            "moving shared field ID from row `a` to row `b` must preserve it"
        );
    });

    // Incremental `prepend` + `replace` + `scroll` (including targeting the
    // `<refmd-list>` element itself!) updates.
    cx.update(|cx| {
        view.update(cx, |v, cx| {
            // Scroll away from top first so `{ action: "scroll", target: "feed" }`
            // observably resets the list scroll position back to item 0.
            v.vlists.stores
                .borrow()
                .get("feed")
                .unwrap()
                .state
                .scroll_to_reveal_item(1);
            v.apply_updates(
                json!([
                    { "target": "feed", "action": "prepend", "data": { "id": "z", "text": "Zero", "editing": false } },
                    { "target": "feed", "action": "replace", "key": "a", "data": { "id": "a", "text": "Alpha-2", "editing": false } },
                    { "target": "feed", "action": "scroll" }
                ]),
                cx,
            );
            assert_eq!(
                v.wanted_scroll.as_deref(),
                Some("feed"),
                "scroll targeting <refmd-list> itself must not be swallowed by update_list"
            );
        });
    });
    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .unwrap();
    cx.read(|cx| {
        let v = view.read(cx);
        let stores = v.vlists.stores.borrow();
        let store = stores.get("feed").unwrap();
        assert_eq!(store.keys, vec!["z", "b", "a"]);
        assert_eq!(store.items[2]["text"], json!("Alpha-2"));
        assert_eq!(
            v.wanted_scroll, None,
            "scroll targeting list itself should be fulfilled immediately"
        );
        assert_eq!(store.state.logical_scroll_top().item_ix, 0);
        // `index` in row fingerprint reflects new shifted index for `a` (`TAG:2`).
        let all_text: String = v
            .all_rendered_nodes()
            .iter()
            .map(|n| match n {
                crate::shared::plugins::markup::Node::Element(e) => e.text(),
                crate::shared::plugins::markup::Node::Text(t) => t.clone(),
            })
            .collect();
        assert!(
            all_text.contains("TAG:2"),
            "shifted list item must reflect updated index: {all_text}"
        );
    });

    // Removing row `b` cleans up its row-owned `edit-text` field.
    cx.update(|cx| {
        view.update(cx, |v, cx| {
            v.apply_updates(
                json!([{ "target": "feed", "action": "remove", "key": "b" }]),
                cx,
            );
        });
    });
    cx.read(|cx| {
        let v = view.read(cx);
        assert_eq!(
            v.vlists.stores.borrow().get("feed").unwrap().keys,
            vec!["z", "a"]
        );
        assert!(
            !v.fields.contains_key("edit-text"),
            "removing the sole owning row must clean up its owned fields"
        );
    });
}

#[gpui_kit::test]
fn popover_modifiers_title_actions_and_report_store_work(cx: &mut gpui_kit::TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
    });
    use crate::shared::plugins::{PluginHost, PluginInfo, PluginReply};
    use gpui_kit::Modifiers;
    use refmd_plugins::manifest::Manifest;
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::rc::Rc;

    struct CaptureHost {
        events: RefCell<Vec<Value>>,
        manifest: Manifest,
    }
    impl PluginHost for CaptureHost {
        fn installed(&self) -> Vec<PluginInfo> {
            vec![PluginInfo {
                id: "org.example.popovers".into(),
                manifest: self.manifest.clone(),
                enabled: true,
                personal_enabled: true,
                workspace_scoped: false,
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
            if method == "view.event" {
                self.events.borrow_mut().push(params["event"].clone());
                return Box::pin(async {
                    Ok(json!({
                        "template": "main",
                        "data": {},
                        "title": "Updated\n\tTitle",
                        "actions": []
                    }))
                });
            }
            Box::pin(async { Ok(json!({})) })
        }
        fn take_wrote(&self) -> bool {
            false
        }
    }

    super::clear_plugin_report("org.example.popovers");
    let mut manifest = Manifest::from_json(
        br#"{"id":"org.example.popovers","name":"Popovers","version":"1.0.0","publisher":"Example","format":1}"#,
    )
    .unwrap();
    let templates: BTreeMap<&str, &str> = [(
        "main",
        r#"<div>
            <button id="open-pop" popovertarget="my-pop">Open</button>
            <div id="hover-me" data-hover="my-pop">Hover</div>
            <div id="my-pop" popover><p>Floating details</p></div>
        </div>"#,
    )]
    .into_iter()
    .collect();
    manifest
        .set_views(
            Some(serde_json::to_vec(&templates).unwrap().as_slice()),
            // Include one unsupported CSS property so stylesheet diagnostics record in report.
            Some(b".x { bogus-prop: 1px }"),
        )
        .unwrap();
    let host_impl = Rc::new(CaptureHost {
        events: RefCell::default(),
        manifest,
    });
    let host: crate::shared::plugins::Host = host_impl.clone();
    let (handle, view) = crate::shared::open_test_window(Default::default(), cx, |window, cx| {
        cx.new(|cx| {
            PluginView::new(
                host,
                "org.example.popovers",
                "main",
                json!({
                    "template": "main",
                    "data": {},
                    "title": "Dynamic Board",
                    "actions": [
                        { "id": "refresh", "title": "Refresh", "icon": "refresh-cw" }
                    ]
                }),
                window,
                cx,
            )
        })
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .unwrap();

    // Verify dynamic title, actions, popover indexing, and stylesheet report recording.
    cx.read(|cx| {
        let v = view.read(cx);
        assert_eq!(v.title(), Some("Dynamic Board"));
        assert_eq!(v.actions().len(), 1);
        assert_eq!(v.actions()[0].0, "refresh");
        assert_eq!(v.actions()[0].1, "Refresh");
        assert!(v.popover_for("my-pop").is_some());
    });
    let report = super::plugin_report("org.example.popovers");
    assert!(
        report.iter().any(|line| line.contains("bogus-prop")),
        "expected stylesheet issue in plugin report: {report:?}"
    );
    // Oversized report lines are byte-truncated (`<= 512` bytes).
    super::record_plugin_report("org.example.popovers", ["X".repeat(2048)]);
    assert!(
        super::plugin_report("org.example.popovers")
            .iter()
            .all(|line| line.len() <= super::MAX_REPORT_LINE_BYTES),
        "report lines must be bounded in byte length"
    );
    super::clear_plugin_report("org.example.popovers");
    assert!(super::plugin_report("org.example.popovers").is_empty());

    // Verify `PluginViewEvent::Answered` fires AFTER `answer()` updates title,
    // and canonical modifier ordering is transmitted in `view.event`.
    let seen_title_on_answered = Rc::new(RefCell::new(None::<String>));
    let seen_clone = seen_title_on_answered.clone();
    let _sub = cx.update(|cx| {
        cx.subscribe(&view, move |view, event, cx| {
            if matches!(event, super::PluginViewEvent::Answered) {
                *seen_clone.borrow_mut() = view.read(cx).title().map(str::to_owned);
            }
        })
    });
    let mods = super::helpers::modifiers_list(&Modifiers {
        control: true,
        alt: true,
        shift: true,
        platform: true,
        function: false,
    });
    assert_eq!(mods, vec!["shift", "ctrl", "alt", "meta"]);
    cx.update(|cx| {
        view.update(cx, |v, cx| {
            v.event_with_modifiers("open-pop", "click", Value::Null, mods.clone(), cx);
        });
    });
    cx.run_until_parked();
    let events = host_impl.events.borrow();
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0]["modifiers"],
        json!(["shift", "ctrl", "alt", "meta"])
    );
    assert_eq!(
        seen_title_on_answered.borrow().as_deref(),
        Some("Updated Title"),
        "Answered must fire after answer() updates & sanitizes title"
    );
}

#[gpui_kit::test]
fn slides_wikilink_attachment_and_attribution_policies(cx: &mut gpui_kit::TestAppContext) {
    use crate::shared::plugins::{PluginHost, PluginInfo, PluginReply};
    use refmd_plugins::capability::{Capability, Grants};
    use refmd_plugins::manifest::Manifest;
    use std::collections::BTreeMap;
    use std::rc::Rc;

    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
    });

    struct PolicyHost {
        plugins: std::cell::RefCell<Vec<PluginInfo>>,
        contexts: std::cell::RefCell<Vec<(String, Vec<String>)>>,
    }
    impl PluginHost for PolicyHost {
        fn installed(&self) -> Vec<PluginInfo> {
            self.plugins.borrow().clone()
        }
        fn request(
            &self,
            plugin: &str,
            _: &str,
            _: Value,
            documents: Vec<String>,
            _: &gpui_kit::App,
        ) -> PluginReply {
            self.contexts
                .borrow_mut()
                .push((plugin.to_owned(), documents));
            Box::pin(async { Ok(json!({ "template": "main", "data": {} })) })
        }
        fn take_wrote(&self) -> bool {
            false
        }
    }

    let make_manifest = |json_str: &str| {
        let mut m = Manifest::from_json(json_str.as_bytes()).unwrap();
        let templates: BTreeMap<&str, &str> = [("main", "<div>ok</div>")].into_iter().collect();
        m.set_views(
            Some(serde_json::to_vec(&templates).unwrap().as_slice()),
            None,
        )
        .unwrap();
        m
    };

    // 1. Official bundled Slides preview plugin (contributes previews, NOT document_types).
    let slides_manifest = make_manifest(
        r#"{"id":"org.refmd.slides","name":"Slides","version":"0.1.0","publisher":"RefMD","format":1,"contributes":{"previews":[{"id":"slides","title":"Slides"}]}}"#,
    );
    // 2. Third-party plugin WITHOUT `documents:read` and with control + bidi chars in name.
    let tp_no_read = make_manifest(
        "{\"id\":\"org.example.untrusted\",\"name\":\"Evil\\n\\t\u{202E}Spoof\u{2066}\",\"version\":\"1.0.0\",\"publisher\":\"Third\",\"format\":1}",
    );
    // 3. Third-party plugin WITH `documents:read`.
    let tp_with_read = make_manifest(
        r#"{"id":"org.example.reader","name":"Reader","version":"1.0.0","publisher":"Third","format":1,"capabilities":["documents:read"]}"#,
    );
    let mut read_grants = Grants::default();
    read_grants.0.insert(Capability::ReadDocuments);

    let policy_host = Rc::new(PolicyHost {
        plugins: std::cell::RefCell::new(vec![
            PluginInfo {
                id: "org.refmd.slides".into(),
                manifest: slides_manifest,
                enabled: true,
                personal_enabled: true,
                workspace_scoped: false,
                grants: Grants::default(),
            },
            PluginInfo {
                id: "org.example.untrusted".into(),
                manifest: tp_no_read,
                enabled: true,
                personal_enabled: true,
                workspace_scoped: false,
                grants: Grants::default(),
            },
            PluginInfo {
                id: "org.example.reader".into(),
                manifest: tp_with_read,
                enabled: true,
                personal_enabled: true,
                workspace_scoped: false,
                grants: read_grants,
            },
        ]),
        contexts: std::cell::RefCell::default(),
    });
    let host: crate::shared::plugins::Host = policy_host.clone();

    struct Holder {
        slides_preview: gpui_kit::Entity<PluginView>,
        slides_fullscreen: gpui_kit::Entity<PluginView>,
        tp_dialog: gpui_kit::Entity<PluginView>,
        tp_doc: gpui_kit::Entity<PluginView>,
        tp_fullscreen_doc: gpui_kit::Entity<PluginView>,
        tp_reader: gpui_kit::Entity<PluginView>,
        tp_header: gpui_kit::Entity<PluginView>,
    }
    impl gpui_kit::Render for Holder {
        fn render(
            &mut self,
            _: &mut gpui_kit::Window,
            _: &mut gpui_kit::Context<Self>,
        ) -> impl gpui_kit::IntoElement {
            gpui_kit::div()
        }
    }

    let (_, views) = crate::shared::open_test_window(Default::default(), cx, |window, cx| {
        let slides_preview = cx.new(|cx| {
            PluginView::open(
                host.clone(),
                "org.refmd.slides",
                "slides",
                "preview",
                Some("ws.doc1".into()),
                "slides-preview",
                cx,
            )
        });
        let slides_fullscreen = cx.new(|cx| {
            PluginView::open(
                host.clone(),
                "org.refmd.slides",
                "slides",
                "fullscreen",
                Some("ws.doc1".into()),
                "slides-fullscreen",
                cx,
            )
        });
        let tp_dialog = cx.new(|cx| {
            PluginView::new(
                host.clone(),
                "org.example.untrusted",
                "dlg",
                json!({ "template": "main", "data": {} }),
                window,
                cx,
            )
        });
        let tp_doc = cx.new(|cx| {
            PluginView::open_document(
                host.clone(),
                "org.example.untrusted",
                "doc",
                "ws.doc2".into(),
                None,
                true,
                "tp-doc",
                cx,
            )
        });
        let tp_fullscreen_doc = cx.new(|cx| {
            PluginView::open(
                host.clone(),
                "org.example.untrusted",
                "doc",
                "fullscreen",
                Some("ws.doc2".into()),
                "tp-fs-doc",
                cx,
            )
        });
        let tp_reader = cx.new(|cx| {
            PluginView::new(
                host.clone(),
                "org.example.reader",
                "dlg",
                json!({ "template": "main", "data": {} }),
                window,
                cx,
            )
        });
        let tp_header = cx.new(|cx| {
            PluginView::open(
                host.clone(),
                "org.example.untrusted",
                "hdr",
                "header",
                Some("ws.secret".into()),
                "tp-header",
                cx,
            )
        });
        cx.new(|_| Holder {
            slides_preview,
            slides_fullscreen,
            tp_dialog,
            tp_doc,
            tp_fullscreen_doc,
            tp_reader,
            tp_header,
        })
    })
    .unwrap();
    cx.run_until_parked();

    cx.read(|cx| {
        let holder = views.read(cx);
        let slides = holder.slides_preview.read(cx);
        assert!(
            slides.can_resolve_wikilinks(),
            "document-bound preview views may resolve user-clicked wikilinks uniformly"
        );
        assert!(slides.can_open_markdown_external_links());
        assert!(slides.can_render_document_attachments());

        let slides_fs = holder.slides_fullscreen.read(cx);
        assert!(slides_fs.can_resolve_wikilinks());
        assert!(slides_fs.can_open_markdown_external_links());
        assert!(slides_fs.can_render_document_attachments());

        let tp_dialog = holder.tp_dialog.read(cx);
        assert!(
            !tp_dialog.can_resolve_wikilinks(),
            "dialog without documents:read must not resolve wikilinks"
        );
        assert!(
            !tp_dialog.can_open_markdown_external_links(),
            "dialog must keep strict origin-grant confinement for external links"
        );
        assert!(
            !tp_dialog.can_render_document_attachments(),
            "dialog without bound document must not access document attachments"
        );
        assert!(!tp_dialog.can_use_document_pickers());
        assert_eq!(
            tp_dialog.plugin_display_name(),
            "Evil Spoof",
            "control and bidi characters in plugin display name must be sanitized for N20 chrome"
        );

        let tp_doc = holder.tp_doc.read(cx);
        assert!(
            tp_doc.can_render_document_attachments(),
            "document-bound view may render its own document's inline attachments"
        );
        assert!(
            tp_doc.can_resolve_wikilinks(),
            "document-bound third-party view matches preinstalled document views for host wikilink navigation"
        );
        assert!(tp_doc.can_open_markdown_external_links());
        assert!(tp_doc.can_use_document_pickers());

        let tp_fs = holder.tp_fullscreen_doc.read(cx);
        assert!(
            tp_fs.can_render_document_attachments(),
            "fullscreen document view may render its bound document's attachments"
        );
        assert!(tp_fs.can_resolve_wikilinks());
        assert!(tp_fs.can_open_markdown_external_links());

        let tp_reader = holder.tp_reader.read(cx);
        assert!(
            tp_reader.can_resolve_wikilinks(),
            "plugin granted documents:read may resolve wikilinks"
        );
        assert!(
            !tp_reader.can_open_markdown_external_links(),
            "dialog even with documents:read must keep origin-grant confinement for external links"
        );

        let tp_header = holder.tp_header.read(cx);
        assert!(!tp_header.can_resolve_wikilinks());
        assert!(!tp_header.can_open_markdown_external_links());
        assert!(!tp_header.can_render_document_attachments());
        assert!(!tp_header.can_use_document_pickers());

        // C10: Passive `header` view must pass `DATA_ONLY` document context,
        // never unprefixed `ws.secret`.
        let header_contexts: Vec<Vec<String>> = policy_host
            .contexts
            .borrow()
            .iter()
            .filter(|(p, docs)| {
                p == "org.example.untrusted" && docs.iter().any(|d| d.contains("ws.secret"))
            })
            .map(|(_, docs)| docs.clone())
            .collect();
        assert!(!header_contexts.is_empty());
        assert!(
            header_contexts
                .iter()
                .all(|docs| docs.iter().all(|d| d == "data:ws.secret")),
            "passive header context must prefix document IDs with DATA_ONLY: {header_contexts:?}"
        );
    });

    // Live grant revocation: revoking `documents:read` must immediately disable
    // `can_resolve_wikilinks()` without reopening the view.
    for info in policy_host.plugins.borrow_mut().iter_mut() {
        if info.id == "org.example.reader" {
            info.grants.0.clear();
        }
    }
    cx.read(|cx| {
        let holder = views.read(cx);
        assert!(
            !holder.tp_reader.read(cx).can_resolve_wikilinks(),
            "revoking documents:read must immediately disable wikilink resolution"
        );
    });

    // Switching a view's document must clear cached decrypted attachment images
    // and bump `attachment_generation` so Doc A's images cannot leak into Doc B.
    let tp_doc = cx.read(|cx| views.read(cx).tp_doc.clone());
    let dummy_image = std::sync::Arc::new(gpui_kit::Image::from_bytes(
        gpui_kit::ImageFormat::Png,
        Vec::new(),
    ));
    tp_doc.update(cx, |view, cx| {
        view.insert_attachment_image("attachments/diagram.png".into(), dummy_image, cx);
        assert!(!view.attachment_images.lock().unwrap().is_empty());
        let gen_before = view.attachment_generation;
        view.set_document(Some("ws.doc3".into()), cx);
        assert!(
            view.attachment_images.lock().unwrap().is_empty(),
            "switching document must clear cached attachment images"
        );
        assert_ne!(
            view.attachment_generation, gen_before,
            "switching document must advance attachment_generation"
        );
    });

    #[cfg(not(target_arch = "wasm32"))]
    assert_eq!(
        crate::shared::plugins::DATA_ONLY,
        refmd_engine::plugin_host::DATA_ONLY,
        "app DATA_ONLY prefix must match engine plugin_host::DATA_ONLY"
    );
}

#[gpui_kit::test]
fn textarea_wikilink_picker_requests_and_inserts_without_documents_read(
    cx: &mut gpui_kit::TestAppContext,
) {
    use gpui_kit::App;
    use gpui_kit::test::TestWindowExt;
    use refmd_plugins::capability::Grants;

    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
    });

    struct PickerHost {
        manifest: Manifest,
        draft: std::cell::RefCell<String>,
    }
    impl PluginHost for PickerHost {
        fn installed(&self) -> Vec<PluginInfo> {
            vec![PluginInfo {
                id: "org.example.journalish".into(),
                manifest: self.manifest.clone(),
                enabled: true,
                personal_enabled: true,
                workspace_scoped: true,
                grants: Grants::default(),
            }]
        }
        fn request(
            &self,
            _: &str,
            method: &str,
            params: Value,
            _: Vec<String>,
            _: &App,
        ) -> crate::shared::plugins::PluginReply {
            if method == "view.event"
                && params["event"]["target"] == "draft"
                && let Some(val) = params["event"]["value"].as_str()
            {
                *self.draft.borrow_mut() = val.to_owned();
            }
            let draft = self.draft.borrow().clone();
            Box::pin(futures::future::ready(Ok(json!({
                "template": "main",
                "data": { "draft": draft }
            }))))
        }
        fn take_wrote(&self) -> bool {
            false
        }
    }

    let mut manifest = Manifest::from_json(
        br#"{"id":"org.example.journalish","name":"Journalish","version":"1.0.0","publisher":"Third","format":1}"#,
    )
    .unwrap();
    manifest.templates.insert(
        "main".into(),
        r#"<div><textarea id="draft" rows="3" data-suggest="wikilinks">{{ draft }}</textarea><button id="pick-link" data-action="wikilink" data-target="draft">Link</button></div>"#.into(),
    );
    let picker_host = Rc::new(PickerHost {
        manifest,
        draft: std::cell::RefCell::default(),
    });
    let host: crate::shared::plugins::Host = picker_host.clone();

    let requests: Rc<std::cell::RefCell<Vec<(String, usize)>>> = Rc::default();
    let (handle, view) = {
        let requests = requests.clone();
        crate::shared::open_test_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    Default::default(),
                    size(px(640.), px(480.)),
                ))),
                ..Default::default()
            },
            cx,
            |_, cx| {
                let view = cx.new(|cx| {
                    PluginView::open_document(
                        host,
                        "org.example.journalish",
                        "main",
                        "ws.doc1".into(),
                        None,
                        true,
                        "picker-doc",
                        cx,
                    )
                });
                cx.subscribe(&view, move |_, event, _| {
                    if let super::PluginViewEvent::WikilinkRequest {
                        target,
                        replace_trigger,
                    } = event
                    {
                        requests
                            .borrow_mut()
                            .push((target.clone(), *replace_trigger));
                    }
                })
                .detach();
                view
            },
        )
        .unwrap()
    };
    cx.run_until_parked();

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("plugin-draft", cx);
        window.input("See [[", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    assert_eq!(
        *requests.borrow(),
        vec![("draft".to_owned(), 2)],
        "typing `[[` in a data-suggest=\"wikilinks\" textarea must emit WikilinkRequest"
    );

    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |view, cx| {
            view.deliver_wikilink("draft", "Roadmap", 2, window, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    let value = cx.read(|cx| view.read(cx).fields.get("draft").unwrap().state.value(cx));
    assert_eq!(value, "See [[Roadmap]]");
}
