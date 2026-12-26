//! The colors of highlighted code (themes section 3.1): one set of colors,
//! by kind of code, for the code blocks of the view and of rendered editing
//! and for the Markdown of plain Markdown. They come from the theme's
//! `highlight` tokens, or the client's own for a theme without them; rules
//! on `syntax[kind]` set them over the tokens; and they are measured against
//! the backgrounds code is drawn on (themes section 8).
//!
//! GPUI Kit draws code with the theme's highlight theme, so the colors in
//! effect are kept there, whenever the theme or the rules change.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use gpui_kit::base::TextViewDefaults;
use gpui_kit::base::input::{
    EditorState, FoldRange, HighlightStyleResolver, InputEdit, InputHighlighter,
    InputHighlighterFactory,
};
use gpui_kit::component::highlighter::{
    FontStyle, FontWeightContent, HighlightThemeStyle, SyntaxColors, ThemeStyle,
};
use gpui_kit::component::input::Rope;
use gpui_kit::component::{ActiveTheme as _, Theme};
use gpui_kit::{App, Context, HighlightStyle, Hsla, SharedString, Task, Window, transparent_black};
use serde_json::{Value, json};
use syntect::parsing::{ParseState, Scope, ScopeStack, SyntaxReference, SyntaxSet};
use syntect::util::LinesWithEndings;

use crate::shared::appearance::Appearance;
use crate::shared::contrast::{self, ContrastReport};
use crate::shared::theme_parts::{self, PartName};

/// The kinds of code the client colors, by their names in the `syntax`
/// section of a theme's `highlight` tokens, which rules name in
/// `syntax[kind]`. Other names of the token format are accepted and unused.
pub const KINDS: [&str; 28] = [
    "comment",
    "comment.doc",
    "keyword",
    "operator",
    "preproc",
    "string",
    "string.escape",
    "string.regex",
    "number",
    "boolean",
    "constant",
    "variable",
    "variable.special",
    "property",
    "function",
    "type",
    "label",
    "tag",
    "attribute",
    "punctuation",
    "punctuation.bracket",
    "punctuation.delimiter",
    "punctuation.list_marker",
    "title",
    "emphasis",
    "emphasis.strong",
    "link_uri",
    "text.literal",
];

/// The kinds as tokens of the theme format, in the order of [`KINDS`].
const TOKENS: [&str; 28] = [
    "syntax.comment",
    "syntax.comment.doc",
    "syntax.keyword",
    "syntax.operator",
    "syntax.preproc",
    "syntax.string",
    "syntax.string.escape",
    "syntax.string.regex",
    "syntax.number",
    "syntax.boolean",
    "syntax.constant",
    "syntax.variable",
    "syntax.variable.special",
    "syntax.property",
    "syntax.function",
    "syntax.type",
    "syntax.label",
    "syntax.tag",
    "syntax.attribute",
    "syntax.punctuation",
    "syntax.punctuation.bracket",
    "syntax.punctuation.delimiter",
    "syntax.punctuation.list_marker",
    "syntax.title",
    "syntax.emphasis",
    "syntax.emphasis.strong",
    "syntax.link_uri",
    "syntax.text.literal",
];

/// The style of a kind of code.
fn style_mut<'a>(syntax: &'a mut SyntaxColors, kind: &str) -> Option<&'a mut Option<ThemeStyle>> {
    Some(match kind {
        "comment" => &mut syntax.comment,
        "comment.doc" => &mut syntax.comment_doc,
        "keyword" => &mut syntax.keyword,
        "operator" => &mut syntax.operator,
        "preproc" => &mut syntax.preproc,
        "string" => &mut syntax.string,
        "string.escape" => &mut syntax.string_escape,
        "string.regex" => &mut syntax.string_regex,
        "number" => &mut syntax.number,
        "boolean" => &mut syntax.boolean,
        "constant" => &mut syntax.constant,
        "variable" => &mut syntax.variable,
        "variable.special" => &mut syntax.variable_special,
        "property" => &mut syntax.property,
        "function" => &mut syntax.function,
        "type" => &mut syntax.type_,
        "label" => &mut syntax.label,
        "tag" => &mut syntax.tag,
        "attribute" => &mut syntax.attribute,
        "punctuation" => &mut syntax.punctuation,
        "punctuation.bracket" => &mut syntax.punctuation_bracket,
        "punctuation.delimiter" => &mut syntax.punctuation_delimiter,
        "punctuation.list_marker" => &mut syntax.punctuation_list_marker,
        "title" => &mut syntax.title,
        "emphasis" => &mut syntax.emphasis,
        "emphasis.strong" => &mut syntax.emphasis_strong,
        "link_uri" => &mut syntax.link_uri,
        "text.literal" => &mut syntax.text_literal,
        _ => return None,
    })
}

/// The color a kind of code has in `style`, if any.
pub fn color_of(style: &HighlightThemeStyle, kind: &str) -> Option<Hsla> {
    let mut syntax = style.syntax.clone();
    style_mut(&mut syntax, kind)?.as_ref()?.color
}

/// The roles of the client's own palettes: each colors several kinds.
const ROLES: [(&str, &[&str]); 8] = [
    ("comment", &["comment", "comment.doc"]),
    ("keyword", &["keyword", "operator", "preproc"]),
    ("string", &["string", "text.literal"]),
    ("escape", &["string.escape", "string.regex", "tag"]),
    (
        "constant",
        &[
            "number",
            "boolean",
            "constant",
            "variable.special",
            "property",
            "link_uri",
            "title",
        ],
    ),
    ("function", &["function"]),
    ("type", &["type", "label"]),
    ("attribute", &["attribute"]),
];

/// The client's code colors for a mode, in the order of [`ROLES`]: for the
/// default theme, at 4.5:1 or more on its code blocks and pages, and for the
/// high-contrast theme at 7:1 or more. Variables, punctuation, and the
/// items of Markdown's lists keep the text's color; emphasis is italic and
/// strong emphasis bold, as in text.
fn palette(dark: bool, high_contrast: bool) -> [&'static str; 8] {
    match (dark, high_contrast) {
        (false, false) => [
            "#616a75", "#cf222e", "#0a3069", "#116329", "#0550ae", "#8250df", "#953800", "#6639ba",
        ],
        (true, false) => [
            "#8b949e", "#ff7b72", "#a5d6ff", "#7ee787", "#79c0ff", "#d2a8ff", "#ffa657", "#d2a8ff",
        ],
        (false, true) => [
            "#424a53", "#a0111f", "#032563", "#024c1a", "#023b95", "#622cbc", "#702c00", "#622cbc",
        ],
        (true, true) => [
            "#bdc4cc", "#ff9492", "#addcff", "#72f088", "#91cbff", "#dbb7ff", "#ffb757", "#dbb7ff",
        ],
    }
}

/// The client's own code colors for a mode, as `highlight` tokens.
pub fn own(dark: bool, high_contrast: bool) -> HighlightThemeStyle {
    let colors = palette(dark, high_contrast);
    let mut syntax = serde_json::Map::new();
    for ((_, kinds), color) in ROLES.iter().zip(colors) {
        for kind in *kinds {
            syntax.insert((*kind).to_owned(), json!({ "color": color }));
        }
    }
    if let Some(Value::Object(title)) = syntax.get_mut("title") {
        title.insert("font_weight".into(), json!(700));
    }
    syntax.insert("emphasis".into(), json!({ "font_style": "italic" }));
    syntax.insert("emphasis.strong".into(), json!({ "font_weight": 700 }));
    serde_json::from_value(json!({ "syntax": syntax })).expect("the code colors are valid")
}

/// The theme's code colors as it gives them: those of its configuration
/// for the mode in use, or the client's own for a configuration without
/// `highlight`, rather than the colors of the theme used before.
pub fn base(theme: &Theme) -> HighlightThemeStyle {
    let dark = theme.mode.is_dark();
    let config = if dark {
        &theme.dark_theme
    } else {
        &theme.light_theme
    };
    config.highlight.clone().unwrap_or_else(|| own(dark, false))
}

/// The variables of the code colors for rules (themes section 4.1):
/// `--syntax-` and the kind, its dots and underscores made hyphens.
pub fn variables(theme: &Theme) -> Vec<(String, Hsla)> {
    let style = base(theme);
    KINDS
        .iter()
        .filter_map(|kind| {
            let color = color_of(&style, kind)?;
            Some((format!("--syntax-{}", kind.replace(['.', '_'], "-")), color))
        })
        .collect()
}

/// The code colors in effect: the theme's, with the rules on
/// `syntax[kind]` over them, measured against the backgrounds code is drawn
/// on and, for the client's own themes or when the user asks, raised to
/// 4.5:1; with what fell short. The line numbers' gutter is transparent:
/// plain Markdown wraps its lines, so no text passes under it, and it shows
/// the background the text has, whatever the theme draws there.
fn effective(cx: &App) -> (HighlightThemeStyle, Vec<contrast::Adjustment>) {
    let theme = Theme::global(cx);
    let mut style = base(theme);
    for kind in KINDS {
        let rules =
            theme_parts::unchecked_style_of(&[PartName::new("syntax").attribute("kind", kind)], cx);
        if rules.color.is_none() && rules.font_weight.is_none() && rules.italic.is_none() {
            continue;
        }
        let Some(slot) = style_mut(&mut style.syntax, kind) else {
            continue;
        };
        let mut set: ThemeStyle = match slot {
            Some(current) => *current,
            None => serde_json::from_value(json!({})).expect("an empty style is valid"),
        };
        if let Some(color) = rules.color {
            set.color = Some(color);
        }
        if let Some(weight) = rules.font_weight {
            // The token format has the weights of hundreds.
            let hundreds = ((weight / 100.).round() * 100.).clamp(100., 900.) as u16;
            set.font_weight = serde_json::from_value::<FontWeightContent>(json!(hundreds)).ok();
        }
        if let Some(italic) = rules.italic {
            set.font_style = Some(if italic {
                FontStyle::Italic
            } else {
                FontStyle::Normal
            });
        }
        *slot = Some(set);
    }
    style.editor_gutter_background = Some(transparent_black());
    let all = Appearance::own_theme_in_use(cx) || Appearance::enforce_contrast(cx);
    let backgrounds = theme_parts::code_backgrounds(cx);
    let mut adjustments = Vec::new();
    for (kind, token) in KINDS.into_iter().zip(TOKENS) {
        let Some(Some(slot)) = style_mut(&mut style.syntax, kind) else {
            continue;
        };
        let Some(before) = slot.color else {
            continue;
        };
        if let Some(adjustment) = contrast::code_adjustment(token, before, &backgrounds, all) {
            if adjustment.applied() {
                slot.color = Some(adjustment.after());
            }
            adjustments.push(adjustment);
        }
    }
    (style, adjustments)
}

/// Puts the code colors in effect into the theme, and reports what falls
/// short, after the theme or its rules changed.
fn apply(cx: &mut App) {
    if !cx.has_global::<Theme>() {
        return;
    }
    let (style, adjustments) = effective(cx);
    ContrastReport::set_code(adjustments, cx);
    if Theme::global(cx).highlight_theme.style != style {
        // Through `update`, so that code blocks take the colors too.
        Theme::update(cx, |theme| {
            let mut highlight = (*theme.highlight_theme).clone();
            highlight.style = style;
            theme.highlight_theme = Arc::new(highlight);
        });
    }
    let highlight_theme = Theme::global(cx).highlight_theme.clone();
    TextViewDefaults::global(cx)
        .with_code_block_highlighter(move |block| match block.lang() {
            Some(lang) => highlight_code_with_resolver(
                lang.as_ref(),
                block.code().as_ref(),
                highlight_theme.as_ref(),
            ),
            None => Vec::new(),
        })
        .install(cx);
}

/// Keeps the code colors in effect whenever the theme, its settings, or its
/// rules change.
pub fn keep(cx: &mut App) {
    apply(cx);
    cx.observe_global::<Theme>(apply).detach();
    theme_parts::observe_rules(apply, cx);
}

/// Highlight names, ordered and non-overlapping.
type Highlights = Vec<(Range<usize>, &'static str)>;

const SYNC_PARSE_MAX_BYTES: usize = 64 * 1024;
const PARSE_DEBOUNCE: Duration = Duration::from_millis(150);

/// Returns a syntect-backed [`InputHighlighterFactory`] for plain Markdown and
/// code editors without pulling in `two-face`'s extended syntax bundle.
pub fn input_highlighter_factory() -> InputHighlighterFactory {
    Rc::new(|language| {
        find_syntax(language)
            .map(|syntax| Box::new(SyntectInputHighlighter::new(language, syntax)) as _)
    })
}

/// Highlights `code` in `language` using the active theme's highlight tokens.
/// Returns ordered, non-overlapping `(byte_range, HighlightStyle)` runs.
static WARMED_SYNTAXES: LazyLock<std::sync::Mutex<std::collections::HashSet<String>>> =
    LazyLock::new(|| std::sync::Mutex::new(std::collections::HashSet::new()));

/// Eagerly initializes the bundled `syntect` syntax set and compiles the
/// grammar's lazy regexes for `language` once per process using `sample` (from
/// the document's first fenced block of that language, capped to 1 KiB) so
/// scrolling onto the first fenced code block never stalls a 60fps frame.
pub fn warm_syntax_for_language(language: &str, sample: &str) {
    if language.trim().is_empty() {
        return;
    }
    let Some(syntax) = find_syntax(language) else {
        return;
    };
    if let Ok(mut warmed) = WARMED_SYNTAXES.lock()
        && !warmed.insert(syntax.name.clone())
    {
        return;
    }
    let input = if sample.is_empty() {
        "fn _w() { let a = 1; \"s\"; }\n"
    } else if sample.len() > 1024 {
        let mut end = 1024;
        while end > 0 && !sample.is_char_boundary(end) {
            end -= 1;
        }
        &sample[..end]
    } else {
        sample
    };
    let _ = parse(syntax, input);
}

pub fn highlight_code_block(
    language: &str,
    code: &str,
    cx: &App,
) -> Vec<(Range<usize>, HighlightStyle)> {
    if language.is_empty() || code.is_empty() {
        return Vec::new();
    }
    let Some(syntax) = find_syntax(language) else {
        return Vec::new();
    };
    let highlight_theme = &cx.theme().highlight_theme;
    parse(syntax, code)
        .into_iter()
        .filter_map(|(range, name)| {
            let style = highlight_theme.style(name)?;
            if style == HighlightStyle::default() {
                None
            } else {
                Some((range, style))
            }
        })
        .collect()
}

fn highlight_code_with_resolver(
    language: &str,
    code: &str,
    resolver: &dyn HighlightStyleResolver,
) -> Vec<(Range<usize>, HighlightStyle)> {
    let Some(syntax) = find_syntax(language) else {
        return Vec::new();
    };
    resolve_styles(&parse(syntax, code), &(0..code.len()), resolver)
}

thread_local! {
    static SCOPE_NAMES: RefCell<HashMap<Scope, Option<&'static str>>> =
        RefCell::new(HashMap::new());
}

fn parse(syntax: &SyntaxReference, code: &str) -> Highlights {
    let syntaxes = &*SYNTAXES;
    let mut parser = ParseState::new(syntax);
    let mut scopes = ScopeStack::new();
    let mut spans: Highlights = Vec::new();
    let mut offset = 0;

    SCOPE_NAMES.with(|cache| {
        let mut names = cache.borrow_mut();
        let mut push = |range: Range<usize>, scopes: &ScopeStack, spans: &mut Highlights| {
            if range.is_empty() {
                return;
            }
            let name =
                scopes.scopes.iter().rev().find_map(|scope| {
                    *names.entry(*scope).or_insert_with(|| semantic_name(*scope))
                });
            if let Some(name) = name {
                match spans.last_mut() {
                    Some((last, last_name)) if last.end == range.start && *last_name == name => {
                        last.end = range.end;
                    }
                    _ => spans.push((range, name)),
                }
            }
        };

        for line in LinesWithEndings::from(code) {
            if let Ok(operations) = parser.parse_line(line, syntaxes) {
                let mut cursor = 0;
                for (index, operation) in operations {
                    push(offset + cursor..offset + index, &scopes, &mut spans);
                    let _ = scopes.apply(&operation);
                    cursor = index;
                }
                push(offset + cursor..offset + line.len(), &scopes, &mut spans);
            }
            offset += line.len();
        }
    });

    spans
}

fn resolve_styles(
    highlights: &[(Range<usize>, &'static str)],
    range: &Range<usize>,
    resolver: &dyn HighlightStyleResolver,
) -> Vec<(Range<usize>, HighlightStyle)> {
    let first = highlights.partition_point(|(highlight, _)| highlight.end <= range.start);
    let mut runs = Vec::new();
    let mut cursor = range.start;

    for (highlight, name) in &highlights[first..] {
        if highlight.start >= range.end {
            break;
        }
        let start = highlight.start.max(range.start);
        let end = highlight.end.min(range.end);
        if start >= end || end <= cursor {
            continue;
        }
        if cursor < start {
            runs.push((cursor..start, HighlightStyle::default()));
        }
        runs.push((start..end, resolver.style(name).unwrap_or_default()));
        cursor = end;
    }

    if cursor < range.end {
        runs.push((cursor..range.end, HighlightStyle::default()));
    }
    runs
}

fn shift(highlights: &mut Highlights, edit: &InputEdit) {
    let delta = edit.new_end_byte as isize - edit.old_end_byte as isize;
    highlights.retain_mut(|(range, _)| {
        if range.end <= edit.start_byte {
            true
        } else if range.start >= edit.old_end_byte {
            range.start = range.start.saturating_add_signed(delta);
            range.end = range.end.saturating_add_signed(delta);
            true
        } else {
            false
        }
    });
}

struct SyntectInputHighlighter {
    language: SharedString,
    syntax: &'static SyntaxReference,
    highlights: Rc<RefCell<Highlights>>,
    parse_task: Option<Task<()>>,
}

impl SyntectInputHighlighter {
    fn new(language: &str, syntax: &'static SyntaxReference) -> Self {
        Self {
            language: language.to_owned().into(),
            syntax,
            highlights: Rc::default(),
            parse_task: None,
        }
    }
}

impl InputHighlighter for SyntectInputHighlighter {
    fn language(&self) -> SharedString {
        self.language.clone()
    }

    fn update(
        &mut self,
        edit: Option<InputEdit>,
        text: &Rope,
        _folding: bool,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        if let Some(edit) = edit {
            shift(&mut self.highlights.borrow_mut(), &edit);
        }

        if text.len() <= SYNC_PARSE_MAX_BYTES {
            self.parse_task = None;
            let text = text.to_string();
            *self.highlights.borrow_mut() = parse(self.syntax, &text);
            return;
        }

        let syntax = self.syntax;
        let highlights = self.highlights.clone();
        let text = text.clone();
        self.parse_task = Some(cx.spawn_in(window, async move |entity, cx| {
            cx.background_executor().timer(PARSE_DEBOUNCE).await;
            let parsed = cx
                .background_executor()
                .spawn(async move {
                    let text = text.to_string();
                    parse(syntax, &text)
                })
                .await;
            *highlights.borrow_mut() = parsed;
            let _ = entity.update(cx, |state, cx| {
                state.apply_highlighter_fold_candidates(Vec::new(), cx);
            });
        }));
    }

    fn styles(
        &self,
        range: &Range<usize>,
        resolver: &dyn HighlightStyleResolver,
    ) -> Vec<(Range<usize>, HighlightStyle)> {
        resolve_styles(&self.highlights.borrow(), range, resolver)
    }

    fn fold_ranges(&self, _: &Rope) -> Vec<FoldRange> {
        Vec::new()
    }
}

#[cfg(not(target_arch = "wasm32"))]
static SYNTAXES: LazyLock<SyntaxSet> = LazyLock::new(SyntaxSet::load_defaults_newlines);

#[cfg(target_arch = "wasm32")]
static SYNTAXES: LazyLock<SyntaxSet> = LazyLock::new(|| {
    syntect::dumps::from_uncompressed_data(include_bytes!(concat!(
        env!("OUT_DIR"),
        "/web_syntaxes.packdump"
    )))
    .expect("bundled web syntax set is valid")
});

fn find_syntax(language: &str) -> Option<&'static SyntaxReference> {
    let syntaxes = &*SYNTAXES;
    let lower = language.trim().to_ascii_lowercase();
    let alias = match lower.as_str() {
        "" | "text" | "plain" | "plaintext" | "txt" => return None,
        "sh" | "bash" | "zsh" | "shell" | "console" | "shellsession" => "bash",
        "rs" => "rust",
        "ts" | "tsx" | "typescript" | "jsx" => "js",
        "py" => "python",
        "yml" | "toml" => "yaml",
        "cs" | "csharp" => "cs",
        "make" | "makefile" => "Makefile",
        "ex" | "exs" | "elixir" => "rb",
        other => other,
    };
    [language, lower.as_str(), alias]
        .into_iter()
        .find_map(|token| syntaxes.find_syntax_by_token(token))
        .filter(|syntax| syntax.name != "Plain Text")
}

fn semantic_name(scope: Scope) -> Option<&'static str> {
    let scope = scope.build_string();
    let is = |prefix: &str| {
        scope == prefix
            || scope
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with('.'))
    };

    if is("punctuation.definition.string")
        || is("punctuation.definition.comment")
        || is("invalid")
        || is("meta")
        || is("source")
        || is("text")
    {
        return None;
    }
    if is("comment.block.documentation") || is("comment.line.documentation") {
        Some("comment.doc")
    } else if is("comment") {
        Some("comment")
    } else if is("constant.character.escape") {
        Some("string.escape")
    } else if is("string.regexp") {
        Some("string.regex")
    } else if is("string") {
        Some("string")
    } else if is("constant.numeric") {
        Some("number")
    } else if is("constant.language.boolean") {
        Some("boolean")
    } else if is("constant") || is("support.constant") || is("entity.name.constant") {
        Some("constant")
    } else if is("keyword.operator") {
        Some("operator")
    } else if is("keyword.control.import") || is("meta.preprocessor") {
        Some("preproc")
    } else if is("keyword") || is("storage.modifier") {
        Some("keyword")
    } else if is("storage.type") {
        if [
            "class",
            "enum",
            "function",
            "impl",
            "interface",
            "module",
            "namespace",
            "struct",
            "trait",
            "type",
            "let",
            "var",
            "const",
        ]
        .iter()
        .any(|word| scope.contains(word))
        {
            Some("keyword")
        } else {
            Some("type")
        }
    } else if is("entity.name.function") || is("support.function") || is("variable.function") {
        Some("function")
    } else if is("entity.name.type")
        || is("entity.name.class")
        || is("entity.name.struct")
        || is("entity.name.enum")
        || is("entity.name.trait")
        || is("entity.name.interface")
        || is("entity.other.inherited-class")
        || is("support.type")
        || is("support.class")
    {
        Some("type")
    } else if is("entity.name.tag") {
        Some("tag")
    } else if is("entity.other.attribute-name") {
        Some("attribute")
    } else if is("entity.name.label") {
        Some("label")
    } else if is("entity.name.section") || is("markup.heading") {
        Some("title")
    } else if is("variable.language") {
        Some("variable.special")
    } else if is("variable.other.member")
        || is("variable.other.property")
        || is("support.variable.property")
        || is("meta.mapping.key")
    {
        Some("property")
    } else if is("variable") {
        Some("variable")
    } else if is("markup.bold") {
        Some("emphasis.strong")
    } else if is("markup.italic") {
        Some("emphasis")
    } else if is("markup.underline.link") {
        Some("link_uri")
    } else if is("markup.raw") {
        Some("text.literal")
    } else if is("punctuation.section") || is("punctuation.definition.block") {
        Some("punctuation.bracket")
    } else if is("punctuation.separator") || is("punctuation.terminator") {
        Some("punctuation.delimiter")
    } else if is("punctuation.definition.list") {
        Some("punctuation.list_marker")
    } else if is("punctuation") {
        Some("punctuation")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use gpui_kit::component::{Theme, ThemeMode};

    use super::{KINDS, TOKENS, base, color_of, own};
    use crate::shared::contrast::contrast_ratio;
    use crate::shared::theme_builtin;

    #[test]
    fn the_tokens_name_the_kinds() {
        for (kind, token) in KINDS.iter().zip(TOKENS) {
            assert_eq!(token, format!("syntax.{kind}"));
        }
    }

    /// The client's own code colors reach 4.5:1 in the default theme and
    /// 7:1 in the high-contrast theme, on its code blocks and its pages, as
    /// they are and not raised; titles are bold and emphasis italic.
    #[gpui_kit::test]
    fn the_clients_code_colors_meet_their_ratios(cx: &mut gpui_kit::TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            let registry = gpui_kit::component::ThemeRegistry::global(cx);
            let mut configs = vec![
                (
                    theme_builtin::default_light(registry.default_light_theme()),
                    4.5,
                ),
                (
                    theme_builtin::default_dark(registry.default_dark_theme()),
                    4.5,
                ),
            ];
            configs.extend(
                theme_builtin::high_contrast()
                    .themes
                    .into_iter()
                    .map(|theme| (theme, 7.)),
            );
            for (config, needed) in configs {
                let mut theme = Theme::default();
                theme.apply_config(&Rc::new(config.clone()));
                let style = config.highlight.clone().expect("code colors");
                let mut colored = 0;
                for kind in KINDS {
                    let Some(color) = color_of(&style, kind) else {
                        continue;
                    };
                    colored += 1;
                    for background in [theme.muted, theme.background] {
                        let ratio = contrast_ratio(color, background);
                        assert!(ratio >= needed, "{} {kind}: {ratio:.2}", config.name);
                    }
                }
                assert!(colored >= 20, "{}", config.name);
                let title = theme.highlight_theme.style("title").unwrap();
                assert_eq!(title.font_weight, Some(gpui_kit::FontWeight::BOLD));
                let emphasis = theme.highlight_theme.style("emphasis").unwrap();
                assert_eq!(emphasis.font_style, Some(gpui_kit::FontStyle::Italic));
            }
        });
    }

    /// A theme without code colors takes the client's for its mode, not
    /// those of the theme used before it.
    #[gpui_kit::test]
    fn a_theme_without_code_colors_takes_the_clients(cx: &mut gpui_kit::TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            let registry = gpui_kit::component::ThemeRegistry::global(cx);
            let dark = theme_builtin::default_dark(registry.default_dark_theme());
            let mut light = registry.default_light_theme().as_ref().clone();
            light.highlight = None;
            let mut theme = Theme::default();
            theme.apply_config(&Rc::new(dark));
            theme.apply_config(&Rc::new(light));
            theme.mode = ThemeMode::Light;
            assert_eq!(
                color_of(&base(&theme), "keyword"),
                color_of(&own(false, false), "keyword")
            );
            assert_ne!(
                color_of(&own(false, false), "keyword"),
                color_of(&own(true, false), "keyword")
            );
        });
    }

    #[gpui_kit::test]
    fn highlights_bash_code_blocks_with_standard_scopes(cx: &mut gpui_kit::TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            super::keep(cx);
            let code = "apt install \"pkg\" # note";
            let spans = super::highlight_code_block("bash", code, cx);
            let has_span_covering = |needle: &str| {
                let start = code.find(needle).unwrap();
                let end = start + needle.len();
                spans
                    .iter()
                    .any(|(r, style)| r.start <= start && r.end >= end && style.color.is_some())
            };
            assert!(has_span_covering("apt"), "apt not highlighted: {spans:?}");
            assert!(
                has_span_covering("\"pkg\""),
                "quoted string not highlighted: {spans:?}"
            );
            assert!(
                has_span_covering("# note"),
                "comment not highlighted: {spans:?}"
            );
        });
    }

    #[gpui_kit::test]
    fn highlights_toml_and_lua_code_blocks(cx: &mut gpui_kit::TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            super::keep(cx);

            let toml = "[package]\nname = \"demo\" # comment\nversion = 1\n";
            let toml_spans = super::highlight_code_block("toml", toml, cx);
            assert!(
                toml_spans.iter().any(|(_, style)| style.color.is_some()),
                "toml not highlighted: {toml_spans:?}"
            );
            let comment_start = toml.find("# comment").unwrap();
            assert!(
                toml_spans.iter().any(|(r, style)| {
                    r.start <= comment_start
                        && r.end >= comment_start + "# comment".len()
                        && style.color.is_some()
                }),
                "toml comment not highlighted: {toml_spans:?}"
            );

            let lua = "local function greet(name)\n  return \"hi \" .. name -- note\nend\n";
            let lua_spans = super::highlight_code_block("lua", lua, cx);
            let fn_start = lua.find("function").unwrap();
            assert!(
                lua_spans.iter().any(|(r, style)| {
                    r.start <= fn_start
                        && r.end >= fn_start + "function".len()
                        && style.color.is_some()
                }),
                "lua keyword not highlighted: {lua_spans:?}"
            );
            let note_start = lua.find("-- note").unwrap();
            assert!(
                lua_spans.iter().any(|(r, style)| {
                    r.start <= note_start
                        && r.end >= note_start + "-- note".len()
                        && style.color.is_some()
                }),
                "lua comment not highlighted: {lua_spans:?}"
            );
        });
    }
}
