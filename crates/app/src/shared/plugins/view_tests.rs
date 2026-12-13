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

/// Phase 1 end-to-end regressions: `<button value>`, 100 ms `input` debounce
/// + commit cancellation, failed-event rollback, IME composition guard,
/// boolean attribute updates, and cross-ID `StyleMemo` sharing.
#[gpui_kit::test]
fn phase1_controls_debounce_rollback_ime_and_style_memo(cx: &mut TestAppContext) {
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
        br#"{"id":"org.example.phase1","name":"Phase1","version":"1.0.0","publisher":"Example","format":1}"#,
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
                "org.example.phase1",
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
                official: false,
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
                official: false,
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
        let stores = v.list_stores.borrow();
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
    // delete `edit-text` when row `a` re-renders without it (P0-1 regression).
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
            v.list_stores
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
        let stores = v.list_stores.borrow();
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
            v.list_stores.borrow().get("feed").unwrap().keys,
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
                id: "org.example.phase2".into(),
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

    super::clear_plugin_report("org.example.phase2");
    let mut manifest = Manifest::from_json(
        br#"{"id":"org.example.phase2","name":"Phase2","version":"1.0.0","publisher":"Example","format":1}"#,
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
                "org.example.phase2",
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
    let report = super::plugin_report("org.example.phase2");
    assert!(
        report.iter().any(|line| line.contains("bogus-prop")),
        "expected stylesheet issue in plugin report: {report:?}"
    );
    // Oversized report lines are byte-truncated (`<= 512` bytes).
    super::record_plugin_report("org.example.phase2", ["X".repeat(2048)]);
    assert!(
        super::plugin_report("org.example.phase2")
            .iter()
            .all(|line| line.len() <= super::MAX_REPORT_LINE_BYTES),
        "report lines must be bounded in byte length"
    );
    super::clear_plugin_report("org.example.phase2");
    assert!(super::plugin_report("org.example.phase2").is_empty());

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
