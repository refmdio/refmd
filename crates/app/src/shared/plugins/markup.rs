//! The markup of plugin views (docs/plugins.md, sections 5.3 and 5.9): a
//! filled template read as browsers read HTML, kept as a tree of the
//! elements the client draws, with what it left out reported, and changed by
//! updates that name elements by their identifiers.

use std::cell::RefCell;

use html5ever::tendril::TendrilSink as _;
use html5ever::{QualName, local_name, namespace_url, ns, parse_fragment};
use markup5ever_rcdom::{Handle, NodeData, RcDom, SerializableHandle};

/// A node of a view's markup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Node {
    Element(Element),
    Text(String),
}

/// An element: its name, its attributes, and its content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Element {
    pub tag: String,
    pub attributes: Vec<(String, String)>,
    pub children: Vec<Node>,
}

impl Element {
    pub fn attribute(&self, name: &str) -> Option<&str> {
        self.attributes
            .iter()
            .find(|(own, _)| own == name)
            .map(|(_, value)| value.as_str())
    }

    pub fn id(&self) -> Option<&str> {
        self.attribute("id")
    }

    pub fn has(&self, name: &str) -> bool {
        self.attribute(name).is_some()
    }

    /// The words of a space-separated attribute, such as `class`.
    pub fn words(&self, name: &str) -> impl Iterator<Item = &str> {
        self.attribute(name)
            .unwrap_or_default()
            .split_ascii_whitespace()
    }

    /// The text of the element's content.
    pub fn text(&self) -> String {
        let mut out = String::new();
        collect_text(&self.children, &mut out);
        out
    }

    fn set_attribute(&mut self, name: &str, value: Option<String>) {
        self.attributes.retain(|(own, _)| own != name);
        if let Some(value) = value {
            self.attributes.push((name.to_owned(), value));
        }
    }
}

fn collect_text(nodes: &[Node], out: &mut String) {
    for node in nodes {
        match node {
            Node::Text(text) => out.push_str(text),
            Node::Element(element) => collect_text(&element.children, out),
        }
    }
}

/// The elements the client draws, besides `svg` (section 5.3).
const ELEMENTS: &[&str] = &[
    "div",
    "section",
    "article",
    "aside",
    "header",
    "footer",
    "main",
    "nav",
    "form",
    "figure",
    "figcaption",
    "p",
    "span",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "strong",
    "b",
    "em",
    "i",
    "u",
    "s",
    "code",
    "pre",
    "small",
    "mark",
    "blockquote",
    "label",
    "time",
    "br",
    "hr",
    "ul",
    "ol",
    "li",
    "button",
    "input",
    "textarea",
    "select",
    "option",
    "details",
    "summary",
    "a",
    "img",
    "refmd-menu",
    "refmd-icon",
    "refmd-markdown",
    "refmd-audio",
    "refmd-list",
    "refmd-timer",
    "refmd-clock",
];

/// Elements left out with their content.
const DROPPED: &[&str] = &[
    "script", "style", "iframe", "object", "embed", "video", "audio", "canvas", "template",
    "noscript", "link", "meta", "title", "head", "frame", "frameset",
];

/// The attributes every element takes.
const GLOBAL: &[&str] = &[
    "id",
    "class",
    "style",
    "hidden",
    "title",
    "lang",
    "dir",
    "tabindex",
    "role",
    "draggable",
    "popover",
    "popovertarget",
];

const ARIA: &[&str] = &[
    "label",
    "labelledby",
    "describedby",
    "expanded",
    "pressed",
    "selected",
    "checked",
    "current",
    "live",
    "hidden",
    "level",
    "setsize",
    "posinset",
];

/// The attributes of particular elements.
fn takes(tag: &str, attribute: &str) -> bool {
    let own: &[&str] = match tag {
        "input" => &[
            "value",
            "checked",
            "disabled",
            "placeholder",
            "type",
            "name",
            "min",
            "max",
            "step",
        ],
        "textarea" => &["value", "disabled", "placeholder", "name", "rows"],
        "select" => &["value", "disabled", "name"],
        "option" => &["value", "selected", "disabled"],
        "button" => &["disabled", "type", "value", "name"],
        "label" => &["for"],
        "a" => &["href"],
        "img" => &["src", "alt", "width", "height"],
        "details" => &["open"],
        "time" => &["datetime"],
        "refmd-icon" => &["name", "label"],
        "refmd-markdown" => &["document", "marks", "mark-class"],
        "refmd-audio" => &["attachment", "loop"],
        "refmd-list" => &["items", "template", "key"],
        "refmd-timer" => &["from", "until", "format"],
        "refmd-clock" => &["format"],
        _ => &[],
    };
    own.contains(&attribute)
}

/// Whether `attribute` is allowed on an element of `tag`.
/// Synthetic internal attributes such as `<svg markup="...">` are excluded.
pub fn attribute_allowed(tag: &str, name: &str) -> bool {
    if tag == "svg" {
        return matches!(name, "id" | "class" | "role" | "aria-label" | "aria-hidden");
    }
    GLOBAL.contains(&name)
        || name.starts_with("data-")
        || name
            .strip_prefix("aria-")
            .is_some_and(|aria| ARIA.contains(&aria))
        || takes(tag, name)
}

/// Whether an identifier is one events and updates can name.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
}

/// Reads markup as a browser reads the content of an element, and keeps
/// the elements and attributes the client draws; what it left out is added
/// to `report`.
pub fn parse(html: &str, report: &mut Vec<String>) -> Vec<Node> {
    let dom = parse_fragment(
        RcDom::default(),
        Default::default(),
        QualName::new(None, ns!(html), local_name!("div")),
        Vec::new(),
    )
    .one(html);
    // The fragment's nodes are the children of its `html` element.
    let root = dom.document.children.borrow().first().cloned();
    let children = root
        .map(|root| root.children.borrow().clone())
        .unwrap_or_default();
    convert(&children, report)
}

fn convert(handles: &[Handle], report: &mut Vec<String>) -> Vec<Node> {
    let mut nodes = Vec::new();
    for handle in handles {
        match &handle.data {
            NodeData::Text { contents } => {
                let text = contents.borrow().to_string();
                match nodes.last_mut() {
                    Some(Node::Text(previous)) => previous.push_str(&text),
                    _ => nodes.push(Node::Text(text)),
                }
            }
            NodeData::Element { name, attrs, .. } => {
                let tag = name.local.to_string();
                if name.ns == ns!(svg) && tag == "svg" {
                    nodes.push(Node::Element(svg(handle)));
                } else if DROPPED.contains(&tag.as_str()) || name.ns != ns!(html) {
                    report.push(format!("left out <{tag}> and its content"));
                } else if ELEMENTS.contains(&tag.as_str()) {
                    nodes.push(Node::Element(element(&tag, attrs, handle, report)));
                } else {
                    report.push(format!("drew <{tag}> as its content"));
                    nodes.extend(convert(&handle.children.borrow(), report));
                }
            }
            _ => {}
        }
    }
    nodes
}

fn element(
    tag: &str,
    attrs: &RefCell<Vec<html5ever::Attribute>>,
    handle: &Handle,
    report: &mut Vec<String>,
) -> Element {
    let mut attributes = Vec::new();
    for attribute in attrs.borrow().iter() {
        let name = attribute.name.local.to_string();
        let value = attribute.value.to_string();
        let kept = attribute_allowed(tag, &name);
        if !kept {
            report.push(format!("left out the attribute {name} of <{tag}>"));
        } else if name == "id" && !valid_id(&value) {
            report.push(format!(
                "left out the identifier {value:?}, which events cannot name"
            ));
        } else {
            attributes.push((name, value));
        }
    }
    let mut children = convert(&handle.children.borrow(), report);
    // A field's text is its value.
    if tag == "textarea" && !attributes.iter().any(|(name, _)| name == "value") {
        let mut text = String::new();
        collect_text(&children, &mut text);
        attributes.push(("value".into(), text));
        children.clear();
    }
    Element {
        tag: tag.to_owned(),
        attributes,
        children,
    }
}

/// An inline SVG image, kept as its markup, which is sanitized where it is
/// drawn.
fn svg(handle: &Handle) -> Element {
    let mut markup = Vec::new();
    let serializable: SerializableHandle = handle.clone().into();
    let _ = html5ever::serialize(&mut markup, &serializable, Default::default());
    let mut element = Element {
        tag: "svg".into(),
        attributes: vec![(
            "markup".into(),
            String::from_utf8_lossy(&markup).into_owned(),
        )],
        children: Vec::new(),
    };
    if let NodeData::Element { attrs, .. } = &handle.data {
        for attribute in attrs.borrow().iter() {
            let name = attribute.name.local.to_string();
            let value = attribute.value.to_string();
            if matches!(
                name.as_str(),
                "id" | "class" | "role" | "aria-label" | "aria-hidden"
            ) && (name != "id" || valid_id(&value))
            {
                element.attributes.push((name, value));
            }
        }
    }
    element
}

/// An update of a view (section 5.9), with its markup, if it has any,
/// already read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Update {
    Replace(String, Vec<Node>),
    Content(String, Vec<Node>),
    Append(String, Vec<Node>),
    Prepend(String, Vec<Node>),
    Before(String, Vec<Node>),
    After(String, Vec<Node>),
    Remove(String),
    Attributes(String, Vec<(String, Option<String>)>),
}

impl Update {
    pub fn target(&self) -> &str {
        match self {
            Self::Replace(target, _)
            | Self::Content(target, _)
            | Self::Append(target, _)
            | Self::Prepend(target, _)
            | Self::Before(target, _)
            | Self::After(target, _)
            | Self::Remove(target)
            | Self::Attributes(target, _) => target,
        }
    }
}

/// Applies an update to `nodes`; `false` when its target is missing. Scroll
/// and focus change nothing in the markup.
#[cfg(test)]
pub fn apply(nodes: &mut Vec<Node>, update: Update) -> bool {
    apply_bounded(nodes, update, usize::MAX).unwrap_or(false)
}

/// Applies an update to `nodes`, rejecting any structural mutation that would
/// grow the total element count beyond `max_elements`.
pub fn apply_bounded(
    nodes: &mut Vec<Node>,
    update: Update,
    max_elements: usize,
) -> Result<bool, &'static str> {
    let target = update.target().to_owned();
    let Some((path, index)) = find(nodes, &target) else {
        return Ok(false);
    };
    if max_elements < usize::MAX {
        let current = count(nodes);
        let (added, removed) = match &update {
            Update::Replace(_, markup) => {
                let target_node = node_at(nodes, &path, index);
                (count(markup), target_node.map_or(0, node_count))
            }
            Update::Content(_, markup) => {
                let target_node = node_at(nodes, &path, index);
                let old_children = match target_node {
                    Some(Node::Element(el)) => count(&el.children),
                    _ => 0,
                };
                (count(markup), old_children)
            }
            Update::Append(_, markup)
            | Update::Prepend(_, markup)
            | Update::Before(_, markup)
            | Update::After(_, markup) => (count(markup), 0),
            Update::Remove(_) | Update::Attributes(_, _) => (0, 0),
        };
        if current.saturating_sub(removed).saturating_add(added) > max_elements {
            return Err("the view has more than 50,000 elements");
        }
    }
    let siblings = siblings_mut(nodes, &path);
    match update {
        Update::Replace(_, markup) => {
            siblings.splice(index..=index, markup);
        }
        Update::Before(_, markup) => {
            siblings.splice(index..index, markup);
        }
        Update::After(_, markup) => {
            siblings.splice(index + 1..index + 1, markup);
        }
        Update::Remove(_) => {
            siblings.remove(index);
        }
        Update::Content(_, markup) => {
            if let Node::Element(element) = &mut siblings[index] {
                element.children = markup;
            }
        }
        Update::Append(_, markup) => {
            if let Node::Element(element) = &mut siblings[index] {
                element.children.extend(markup);
            }
        }
        Update::Prepend(_, markup) => {
            if let Node::Element(element) = &mut siblings[index] {
                element.children.splice(0..0, markup);
            }
        }
        Update::Attributes(_, attributes) => {
            if let Node::Element(element) = &mut siblings[index] {
                for (name, value) in attributes {
                    if !attribute_allowed(&element.tag, &name) {
                        continue;
                    }
                    if name == "id" && !value.as_deref().is_none_or(valid_id) {
                        continue;
                    }
                    element.set_attribute(&name, value);
                }
            }
        }
    }
    Ok(true)
}

fn node_at<'a>(nodes: &'a [Node], path: &[usize], index: usize) -> Option<&'a Node> {
    let mut siblings = nodes;
    for &step in path {
        siblings = match siblings.get(step)? {
            Node::Element(element) => &element.children,
            Node::Text(_) => return None,
        };
    }
    siblings.get(index)
}

fn node_count(node: &Node) -> usize {
    match node {
        Node::Element(element) => 1 + count(&element.children),
        Node::Text(_) => 0,
    }
}

/// Where the element with `id` is: the indices of its ancestors, and its
/// index among its siblings.
fn find(nodes: &[Node], id: &str) -> Option<(Vec<usize>, usize)> {
    for (index, node) in nodes.iter().enumerate() {
        let Node::Element(element) = node else {
            continue;
        };
        if element.id() == Some(id) {
            return Some((Vec::new(), index));
        }
        if let Some((mut path, found)) = find(&element.children, id) {
            path.insert(0, index);
            return Some((path, found));
        }
    }
    None
}

fn siblings_mut<'a>(nodes: &'a mut Vec<Node>, path: &[usize]) -> &'a mut Vec<Node> {
    let mut siblings = nodes;
    for index in path {
        siblings = match &mut siblings[*index] {
            Node::Element(element) => &mut element.children,
            Node::Text(_) => unreachable!("a path goes through elements"),
        };
    }
    siblings
}

/// The element with `id`, if the markup has one.
pub fn element_by_id<'a>(nodes: &'a [Node], id: &str) -> Option<&'a Element> {
    let (path, index) = find(nodes, id)?;
    let mut siblings = nodes;
    for step in path {
        siblings = match &siblings[step] {
            Node::Element(element) => &element.children,
            Node::Text(_) => return None,
        };
    }
    match &siblings[index] {
        Node::Element(element) => Some(element),
        Node::Text(_) => None,
    }
}

/// How many elements the markup has.
pub fn count(nodes: &[Node]) -> usize {
    nodes
        .iter()
        .map(|node| match node {
            Node::Element(element) => 1 + count(&element.children),
            Node::Text(_) => 0,
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn element(nodes: &[Node], index: usize) -> &Element {
        match &nodes[index] {
            Node::Element(element) => element,
            Node::Text(text) => panic!("text {text:?}"),
        }
    }

    #[test]
    fn keeps_what_the_client_draws_and_reports_the_rest() {
        let mut report = Vec::new();
        let nodes = parse(
            r#"<div id="entries" class="list" onclick="x()" data-drop="card"><p>One <b>two</b><script>alert(1)</script></p><marquee>three</marquee><iframe src="x"></iframe><textarea id="draft">Hi</textarea><svg viewBox="0 0 1 1"><rect width="1" height="1"/></svg><li id="bad id">x</li></div>"#,
            &mut report,
        );
        let list = element(&nodes, 0);
        assert_eq!(list.tag, "div");
        assert_eq!(list.id(), Some("entries"));
        assert_eq!(list.words("class").collect::<Vec<_>>(), ["list"]);
        assert_eq!(list.attribute("data-drop"), Some("card"));
        assert!(!list.has("onclick"));
        let paragraph = element(&list.children, 0);
        assert_eq!(paragraph.text(), "One two");
        // An unknown element is its content.
        assert_eq!(list.children[1], Node::Text("three".into()));
        let draft = element(&list.children, 2);
        assert_eq!(draft.attribute("value"), Some("Hi"));
        let image = element(&list.children, 3);
        assert_eq!(image.tag, "svg");
        assert!(image.attribute("markup").unwrap().contains("<rect"));
        assert!(!element(&list.children, 4).has("id"));
        for left in ["onclick", "<script>", "<marquee>", "<iframe>", "bad id"] {
            assert!(
                report.iter().any(|line| line.contains(left)),
                "{left}: {report:?}"
            );
        }
    }

    #[test]
    fn reads_markup_as_a_browser_does() {
        let mut report = Vec::new();
        // Unclosed items and paragraphs close as a browser closes them.
        let nodes = parse("<ul><li>a<li>b</ul><p>one<p>two", &mut report);
        let list = element(&nodes, 0);
        assert_eq!(list.children.len(), 2);
        assert_eq!(nodes.len(), 3);
    }

    #[test]
    fn updates_name_elements_by_identifier() {
        let mut report = Vec::new();
        let mut nodes = parse(
            r#"<ul id="entries"><li id="e1">one</li><li id="e2">two</li></ul>"#,
            &mut report,
        );
        let markup = |html: &str| parse(html, &mut Vec::new());
        assert!(apply(
            &mut nodes,
            Update::Prepend("entries".into(), markup(r#"<li id="e0">zero</li>"#))
        ));
        assert!(apply(
            &mut nodes,
            Update::Replace("e2".into(), markup(r#"<li id="e2">TWO</li>"#))
        ));
        assert!(apply(&mut nodes, Update::Remove("e1".into())));
        assert!(apply(
            &mut nodes,
            Update::After("e2".into(), markup(r#"<li id="e3">three</li>"#))
        ));
        assert!(apply(
            &mut nodes,
            Update::Attributes("e3".into(), vec![("class".into(), Some("done".into()))])
        ));
        assert!(!apply(&mut nodes, Update::Remove("missing".into())));
        let list = element(&nodes, 0);
        let texts: Vec<String> = list
            .children
            .iter()
            .map(|node| match node {
                Node::Element(element) => element.text(),
                Node::Text(text) => text.clone(),
            })
            .collect();
        assert_eq!(texts, ["zero", "TWO", "three"]);
        assert_eq!(
            element_by_id(&nodes, "e3").unwrap().attribute("class"),
            Some("done")
        );
        assert_eq!(count(&nodes), 4);
    }

    #[test]
    fn update_attributes_sanitizes_svg_markup_and_invalid_ids() {
        let mut nodes = parse(
            r#"<svg id="s1"><rect width="4" height="4"/></svg><div id="d1">ok</div>"#,
            &mut Vec::new(),
        );
        assert!(apply(
            &mut nodes,
            Update::Attributes(
                "s1".into(),
                vec![
                    (
                        "markup".into(),
                        Some("<svg><script>x</script></svg>".into())
                    ),
                    ("class".into(), Some("icon".into())),
                ]
            )
        ));
        let svg = element_by_id(&nodes, "s1").unwrap();
        assert!(!svg.attribute("markup").unwrap().contains("script"));
        assert_eq!(svg.attribute("class"), Some("icon"));

        assert!(apply(
            &mut nodes,
            Update::Attributes(
                "d1".into(),
                vec![
                    ("onclick".into(), Some("alert(1)".into())),
                    ("id".into(), Some("bad id with spaces".into())),
                    ("data-state".into(), Some("ready".into())),
                ]
            )
        ));
        let div = element_by_id(&nodes, "d1").unwrap();
        assert!(div.attribute("onclick").is_none());
        assert_eq!(div.id(), Some("d1"));
        assert_eq!(div.attribute("data-state"), Some("ready"));
    }

    #[test]
    fn apply_bounded_rejects_growth_past_max_elements() {
        let mut nodes = parse(r#"<div id="root"><p>a</p></div>"#, &mut Vec::new());
        let added = parse(
            "<span>1</span><span>2</span><span>3</span>",
            &mut Vec::new(),
        );
        let err = apply_bounded(&mut nodes, Update::Append("root".into(), added), 4);
        assert!(err.is_err());
        // Unchanged after rejection.
        assert_eq!(count(&nodes), 2);
    }

    #[test]
    fn deep_html_nesting_parses_without_stack_overflow() {
        let depth = 128;
        let html = format!("{}leaf{}", "<div>".repeat(depth), "</div>".repeat(depth));
        let mut report = Vec::new();
        let nodes = parse(&html, &mut report);
        assert!(!nodes.is_empty());
    }

    #[rstest::rstest]
    #[case::script("<script>alert(1)</script><div>ok</div>", "script")]
    #[case::iframe(
        "<iframe src=\"https://evil.example\"></iframe><div>ok</div>",
        "iframe"
    )]
    #[case::style("<style>body { display: none }</style><div>ok</div>", "style")]
    #[case::object("<object data=\"x\"></object><div>ok</div>", "object")]
    #[case::raw_audio(
        "<audio src=\"https://evil.example/a.mp3\" autoplay></audio><div>ok</div>",
        "audio"
    )]
    fn disallowed_elements_are_stripped(#[case] html: &str, #[case] forbidden_tag: &str) {
        let mut report = Vec::new();
        let nodes = parse(html, &mut report);
        fn has_tag(nodes: &[Node], tag: &str) -> bool {
            nodes.iter().any(|n| match n {
                Node::Element(el) => el.tag == tag || has_tag(&el.children, tag),
                Node::Text(_) => false,
            })
        }
        assert!(
            !has_tag(&nodes, forbidden_tag),
            "forbidden <{forbidden_tag}> survived"
        );
    }

    #[rstest::rstest]
    #[case::onclick("<button id=\"b\" onclick=\"alert(1)\">x</button>", "onclick")]
    #[case::onerror("<img src=\"x\" onerror=\"alert(1)\">", "onerror")]
    #[case::onload("<div id=\"d\" onload=\"alert(1)\">x</div>", "onload")]
    #[case::srcdoc("<div id=\"d\" srcdoc=\"<script>1</script>\">x</div>", "srcdoc")]
    #[case::audio_src(
        "<refmd-audio id=\"a1\" attachment=\"./attachments/a.mp3\" src=\"https://evil.example/a.mp3\"></refmd-audio>",
        "src"
    )]
    #[case::audio_autoplay(
        "<refmd-audio id=\"a1\" attachment=\"./attachments/a.mp3\" autoplay></refmd-audio>",
        "autoplay"
    )]
    #[case::invalid_id("<div id=\"bad id with spaces\">x</div>", "id")]
    fn disallowed_attributes_and_invalid_ids_are_stripped(
        #[case] html: &str,
        #[case] stripped_attr: &str,
    ) {
        let mut report = Vec::new();
        let nodes = parse(html, &mut report);
        fn has_attr(nodes: &[Node], attr: &str) -> bool {
            nodes.iter().any(|n| match n {
                Node::Element(el) => el.attribute(attr).is_some() || has_attr(&el.children, attr),
                Node::Text(_) => false,
            })
        }
        assert!(
            !has_attr(&nodes, stripped_attr),
            "disallowed attr {stripped_attr} survived"
        );
    }

    #[rstest::rstest]
    #[case::svg_script(
        "<svg><script>alert(1)</script><rect width=\"4\" height=\"4\"/></svg>",
        "script"
    )]
    #[case::svg_js_href(
        "<svg><a href=\"javascript:alert(1)\"><rect/></a></svg>",
        "javascript:"
    )]
    #[case::svg_onload("<svg onload=\"alert(1)\"><rect/></svg>", "onload")]
    fn inline_svg_attribute_update_strips_scripts_and_dangerous_uris(
        #[case] svg_html: &str,
        #[case] forbidden: &str,
    ) {
        let mut nodes = parse(
            r#"<svg id="s1"><rect width="4" height="4"/></svg>"#,
            &mut Vec::new(),
        );
        assert!(apply(
            &mut nodes,
            Update::Attributes("s1".into(), vec![("markup".into(), Some(svg_html.into()))])
        ));
        let sanitized = element_by_id(&nodes, "s1")
            .and_then(|el| el.attribute("markup"))
            .unwrap_or_default();
        assert!(
            !sanitized.to_lowercase().contains(forbidden),
            "forbidden `{forbidden}` survived in svg markup: {sanitized}"
        );
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(64))]

        #[test]
        fn plugin_markup_parse_and_apply_bounded_never_panic_multiline(
            html in "(?s).{0,512}",
            patch_html in "(?s).{0,256}",
            target in "[a-z0-9_-]{1,16}",
            op_kind in 0u8..8,
        ) {
            let mut report = Vec::new();
            let mut nodes = parse(&html, &mut report);
            let mut patch_report = Vec::new();
            let patch_nodes = parse(&patch_html, &mut patch_report);

            let update = match op_kind {
                0 => Update::Replace(target, patch_nodes),
                1 => Update::Content(target, patch_nodes),
                2 => Update::Append(target, patch_nodes),
                3 => Update::Prepend(target, patch_nodes),
                4 => Update::Before(target, patch_nodes),
                5 => Update::After(target, patch_nodes),
                6 => Update::Remove(target),
                _ => Update::Attributes(target, vec![("class".into(), Some("x".into()))]),
            };
            let _ = apply_bounded(&mut nodes, update, 1024);
        }
    }
}
