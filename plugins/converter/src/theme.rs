//! Theme styling, CSS generation, and syntax highlight theme synthesis for
//! PDF, HTML, and EPUB exports.

use serde_json::{Value, json};

/// How RefMD's active theme is applied to the exported document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThemeMode {
    /// Apply the active RefMD theme colors verbatim (including dark backgrounds).
    App,
    /// Keep the active theme's accent and heading feel on a clean white page for printing.
    Print,
    /// Minimal unstyled output.
    Plain,
}

impl ThemeMode {
    pub fn parse(raw: Option<&str>, has_theme: bool) -> Self {
        match raw.map(str::trim) {
            Some("app") => Self::App,
            Some("print") => Self::Print,
            Some("plain") => Self::Plain,
            _ => {
                if has_theme {
                    Self::App
                } else {
                    Self::Plain
                }
            }
        }
    }
}

/// Paper size for PDF exports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaperSize {
    A4,
    Letter,
    A5,
}

impl PaperSize {
    pub fn parse(raw: Option<&str>) -> Self {
        match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            Some("letter") => Self::Letter,
            Some("a5") => Self::A5,
            _ => Self::A4,
        }
    }

    pub fn css_name(self) -> &'static str {
        match self {
            Self::A4 => "a4",
            Self::Letter => "letter",
            Self::A5 => "a5",
        }
    }
}

/// Structured export options parsed from `params["options"]`.
#[derive(Clone, Debug)]
pub struct ExportOptions {
    pub theme_mode: ThemeMode,
    pub page_size: PaperSize,
    pub toc: bool,
    pub page_numbers: bool,
    pub language: Option<String>,
}

impl ExportOptions {
    pub fn parse(params: &Value, has_theme: bool) -> Self {
        let opts = &params["options"];
        let language = opts["language"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        Self {
            theme_mode: ThemeMode::parse(opts["theme_mode"].as_str(), has_theme),
            page_size: PaperSize::parse(opts["page_size"].as_str()),
            toc: opts["toc"].as_bool().unwrap_or(false),
            page_numbers: opts["page_numbers"].as_bool().unwrap_or(true),
            language,
        }
    }
}

/// RGB color in 0..=255.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb8(pub u8, pub u8, pub u8);

impl Rgb8 {
    pub fn parse_hex(raw: &str) -> Option<Self> {
        let s = raw.trim().strip_prefix('#')?;
        match s.len() {
            3 => {
                let r = u8::from_str_radix(&s[0..1], 16).ok()?;
                let g = u8::from_str_radix(&s[1..2], 16).ok()?;
                let b = u8::from_str_radix(&s[2..3], 16).ok()?;
                Some(Self(r * 17, g * 17, b * 17))
            }
            6 | 8 => {
                let r = u8::from_str_radix(&s[0..2], 16).ok()?;
                let g = u8::from_str_radix(&s[2..4], 16).ok()?;
                let b = u8::from_str_radix(&s[4..6], 16).ok()?;
                Some(Self(r, g, b))
            }
            _ => None,
        }
    }

    pub fn to_hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.0, self.1, self.2)
    }

    pub fn to_f64(self) -> [f64; 3] {
        [
            f64::from(self.0) / 255.0,
            f64::from(self.1) / 255.0,
            f64::from(self.2) / 255.0,
        ]
    }

    pub fn is_white(self) -> bool {
        self.0 >= 253 && self.1 >= 253 && self.2 >= 253
    }

    /// Relative luminance per WCAG 2.x (0.0 = black, 1.0 = white).
    pub fn luminance(self) -> f64 {
        fn lin(v: u8) -> f64 {
            let s = f64::from(v) / 255.0;
            if s <= 0.03928 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        }
        0.2126 * lin(self.0) + 0.7152 * lin(self.1) + 0.0722 * lin(self.2)
    }

    /// Contrast ratio against another color (1.0..=21.0).
    pub fn contrast_ratio(self, other: Self) -> f64 {
        let (l1, l2) = {
            let a = self.luminance();
            let b = other.luminance();
            if a >= b { (a, b) } else { (b, a) }
        };
        (l1 + 0.05) / (l2 + 0.05)
    }

    /// Darkens the color toward black until it reaches `min_contrast` against white.
    pub fn darken_for_white(self, min_contrast: f64) -> Self {
        let white = Self(255, 255, 255);
        if self.contrast_ratio(white) >= min_contrast {
            return self;
        }
        let mut factor = 0.85_f64;
        for _ in 0..16 {
            let cur = Self(
                (f64::from(self.0) * factor).round() as u8,
                (f64::from(self.1) * factor).round() as u8,
                (f64::from(self.2) * factor).round() as u8,
            );
            if cur.contrast_ratio(white) >= min_contrast {
                return cur;
            }
            factor *= 0.82;
        }
        Self(26, 26, 26)
    }

    /// Mixes `self` toward `other` by `t` in `0.0..=1.0`.
    pub fn mix(self, other: Self, t: f64) -> Self {
        let t = t.clamp(0.0, 1.0);
        let lerp =
            |a: u8, b: u8| -> u8 { (f64::from(a) * (1.0 - t) + f64::from(b) * t).round() as u8 };
        Self(
            lerp(self.0, other.0),
            lerp(self.1, other.1),
            lerp(self.2, other.2),
        )
    }
}

/// Syntax highlighting palette extracted from the active RefMD theme.
#[derive(Clone, Debug)]
pub struct SyntaxPalette {
    pub comment: Rgb8,
    pub keyword: Rgb8,
    pub string: Rgb8,
    pub number: Rgb8,
    pub function: Rgb8,
    pub type_name: Rgb8,
    pub operator: Rgb8,
    pub variable: Rgb8,
    pub constant: Rgb8,
    pub attribute: Rgb8,
    pub preproc: Rgb8,
}

impl SyntaxPalette {
    fn light_default() -> Self {
        Self {
            comment: Rgb8(106, 115, 125),
            keyword: Rgb8(215, 58, 73),
            string: Rgb8(3, 47, 98),
            number: Rgb8(0, 92, 197),
            function: Rgb8(111, 66, 193),
            type_name: Rgb8(0, 92, 197),
            operator: Rgb8(215, 58, 73),
            variable: Rgb8(36, 41, 46),
            constant: Rgb8(0, 92, 197),
            attribute: Rgb8(111, 66, 193),
            preproc: Rgb8(215, 58, 73),
        }
    }

    fn dark_default() -> Self {
        Self {
            comment: Rgb8(139, 148, 158),
            keyword: Rgb8(255, 123, 114),
            string: Rgb8(165, 214, 255),
            number: Rgb8(121, 192, 255),
            function: Rgb8(210, 168, 255),
            type_name: Rgb8(255, 166, 87),
            operator: Rgb8(255, 123, 114),
            variable: Rgb8(230, 237, 243),
            constant: Rgb8(121, 192, 255),
            attribute: Rgb8(126, 231, 135),
            preproc: Rgb8(255, 123, 114),
        }
    }

    fn parse(v: &Value, is_dark: bool) -> Self {
        let base = if is_dark {
            Self::dark_default()
        } else {
            Self::light_default()
        };
        let pick = |key: &str, fallback: Rgb8| {
            v[key]
                .as_str()
                .and_then(Rgb8::parse_hex)
                .unwrap_or(fallback)
        };
        Self {
            comment: pick("comment", base.comment),
            keyword: pick("keyword", base.keyword),
            string: pick("string", base.string),
            number: pick("number", base.number),
            function: pick("function", base.function),
            type_name: pick("type", base.type_name),
            operator: pick("operator", base.operator),
            variable: pick("variable", base.variable),
            constant: pick("constant", base.constant),
            attribute: pick("attribute", base.attribute),
            preproc: pick("preproc", base.preproc),
        }
    }

    /// Adapts a palette for readable printing on a light code surface.
    fn for_print(&self) -> Self {
        Self {
            comment: self.comment.darken_for_white(3.5),
            keyword: self.keyword.darken_for_white(4.5),
            string: self.string.darken_for_white(4.5),
            number: self.number.darken_for_white(4.5),
            function: self.function.darken_for_white(4.5),
            type_name: self.type_name.darken_for_white(4.5),
            operator: self.operator.darken_for_white(4.5),
            variable: Rgb8(30, 34, 40),
            constant: self.constant.darken_for_white(4.5),
            attribute: self.attribute.darken_for_white(4.5),
            preproc: self.preproc.darken_for_white(4.5),
        }
    }
}

/// Active RefMD theme snapshot passed by the client for themed exports.
#[derive(Clone, Debug)]
pub struct ExportTheme {
    pub is_dark: bool,
    pub background: Rgb8,
    pub surface: Rgb8,
    pub foreground: Rgb8,
    pub muted_foreground: Rgb8,
    pub accent: Rgb8,
    pub border: Rgb8,
    pub code_background: Rgb8,
    pub code_foreground: Rgb8,
    pub font_family: String,
    pub mono_font_family: String,
    pub syntax: SyntaxPalette,
}

impl Default for ExportTheme {
    fn default() -> Self {
        Self {
            is_dark: false,
            background: Rgb8(255, 255, 255),
            surface: Rgb8(246, 248, 250),
            foreground: Rgb8(26, 28, 32),
            muted_foreground: Rgb8(98, 106, 118),
            accent: Rgb8(37, 99, 235),
            border: Rgb8(216, 222, 228),
            code_background: Rgb8(246, 248, 250),
            code_foreground: Rgb8(26, 28, 32),
            font_family: "IBM Plex Sans".to_owned(),
            mono_font_family: "IBM Plex Mono".to_owned(),
            syntax: SyntaxPalette::light_default(),
        }
    }
}

impl ExportTheme {
    pub fn parse(v: &Value) -> Option<Self> {
        if !v.is_object() {
            return None;
        }
        let is_dark = v["is_dark"].as_bool().unwrap_or(false);
        let default = if is_dark {
            Self {
                is_dark: true,
                background: Rgb8(24, 24, 27),
                surface: Rgb8(35, 36, 42),
                foreground: Rgb8(236, 238, 242),
                muted_foreground: Rgb8(152, 160, 174),
                accent: Rgb8(122, 162, 247),
                border: Rgb8(63, 66, 78),
                code_background: Rgb8(30, 32, 38),
                code_foreground: Rgb8(236, 238, 242),
                font_family: "IBM Plex Sans".to_owned(),
                mono_font_family: "IBM Plex Mono".to_owned(),
                syntax: SyntaxPalette::dark_default(),
            }
        } else {
            Self::default()
        };
        let pick = |key: &str, fallback: Rgb8| {
            v[key]
                .as_str()
                .and_then(Rgb8::parse_hex)
                .unwrap_or(fallback)
        };
        let sanitize_font = |key: &str, fallback: &str| {
            v[key]
                .as_str()
                .map(|s| {
                    s.chars()
                        .filter(|c| {
                            !matches!(c, '"' | '\'' | ';' | '{' | '}' | '<' | '>' | '\n' | '\r')
                        })
                        .collect::<String>()
                })
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| fallback.to_owned())
        };
        let background = pick("background", default.background);
        let foreground = pick("foreground", default.foreground);
        let surface = pick("surface", default.surface);
        let code_background = pick("code_background", surface);
        let code_foreground = pick("code_foreground", foreground);
        Some(Self {
            is_dark,
            background,
            surface,
            foreground,
            muted_foreground: pick("muted_foreground", default.muted_foreground),
            accent: pick("accent", default.accent),
            border: pick("border", default.border),
            code_background,
            code_foreground,
            font_family: sanitize_font("font_family", &default.font_family),
            mono_font_family: sanitize_font("mono_font_family", &default.mono_font_family),
            syntax: SyntaxPalette::parse(&v["syntax"], is_dark),
        })
    }

    /// Returns the effective palette for `mode` (resolving print-friendly light colors).
    pub fn effective(&self, mode: ThemeMode) -> Self {
        match mode {
            ThemeMode::App => self.clone(),
            ThemeMode::Print => {
                let accent = self.accent.darken_for_white(4.5);
                let heading = if self.is_dark {
                    accent.mix(Rgb8(20, 22, 26), 0.35)
                } else {
                    self.foreground.darken_for_white(7.0)
                };
                let surface = if self.is_dark {
                    accent.mix(Rgb8(255, 255, 255), 0.94)
                } else {
                    self.surface.mix(Rgb8(255, 255, 255), 0.5)
                };
                Self {
                    is_dark: false,
                    background: Rgb8(255, 255, 255),
                    surface,
                    foreground: heading,
                    muted_foreground: Rgb8(92, 100, 112),
                    accent,
                    border: accent.mix(Rgb8(255, 255, 255), 0.78),
                    code_background: Rgb8(245, 246, 248),
                    code_foreground: Rgb8(28, 32, 38),
                    font_family: self.font_family.clone(),
                    mono_font_family: self.mono_font_family.clone(),
                    syntax: if self.is_dark {
                        self.syntax.for_print()
                    } else {
                        self.syntax.clone()
                    },
                }
            }
            ThemeMode::Plain => Self::default(),
        }
    }
}

/// Builds the CSS stylesheet consumed by `weavon-pdf`'s CSS Paged Media engine.
pub fn build_pdf_css(theme: &ExportTheme, options: &ExportOptions) -> String {
    let eff = theme.effective(options.theme_mode);
    let page_size = options.page_size.css_name();
    let margin = match options.page_size {
        PaperSize::A5 => "14mm",
        PaperSize::A4 | PaperSize::Letter => "20mm",
    };

    let footer_box = if options.page_numbers {
        format!(
            "@bottom-center {{ content: counter(page) \" / \" counter(pages); font-size: 8.5pt; color: {}; }}",
            eff.muted_foreground.to_hex()
        )
    } else {
        String::new()
    };

    let (body_color, h1_color, h2_color, h3_color) = match options.theme_mode {
        ThemeMode::Plain => (
            "#1a1c20".to_owned(),
            "#111317".to_owned(),
            "#1a1c20".to_owned(),
            "#24292f".to_owned(),
        ),
        ThemeMode::Print => (
            "#1c1f24".to_owned(),
            eff.accent.to_hex(),
            eff.foreground.to_hex(),
            eff.foreground.to_hex(),
        ),
        ThemeMode::App => (
            eff.foreground.to_hex(),
            eff.accent.to_hex(),
            eff.foreground.to_hex(),
            eff.foreground.to_hex(),
        ),
    };

    format!(
        "@page {{\n  size: {page_size};\n  margin: {margin};\n  {footer_box}\n}}\n\
         body {{\n  color: {body_color};\n  font-size: 10.5pt;\n  line-height: 1.6;\n  text-align: left;\n}}\n\
         p {{\n  text-align: left;\n}}\n\
         h1 {{ color: {h1_color}; font-size: 20pt; line-height: 1.3; margin-top: 18pt; margin-bottom: 8pt; text-align: left; }}\n\
         h2 {{ color: {h2_color}; font-size: 15.5pt; line-height: 1.35; margin-top: 16pt; margin-bottom: 6pt; text-align: left; }}\n\
         h3 {{ color: {h3_color}; font-size: 12.5pt; line-height: 1.4; margin-top: 12pt; margin-bottom: 4pt; text-align: left; }}\n\
         h4, h5, h6 {{ color: {h3_color}; font-size: 11pt; line-height: 1.4; margin-top: 10pt; margin-bottom: 4pt; text-align: left; }}\n"
    )
}

/// Builds a KDE `.theme` JSON document consumed by `weavon-highlight` for both
/// PDF code blocks and HTML/EPUB syntax highlighting.
pub fn build_kde_highlight_theme(theme: &ExportTheme, mode: ThemeMode) -> Vec<u8> {
    let eff = theme.effective(mode);
    let syn = &eff.syntax;
    let doc = json!({
        "text-color": eff.code_foreground.to_hex(),
        "background-color": eff.code_background.to_hex(),
        "line-number-color": eff.muted_foreground.to_hex(),
        "line-number-background-color": eff.code_background.to_hex(),
        "text-styles": {
            "Normal": { "text-color": eff.code_foreground.to_hex() },
            "Keyword": { "text-color": syn.keyword.to_hex(), "bold": true },
            "ControlFlow": { "text-color": syn.keyword.to_hex(), "bold": true },
            "DataType": { "text-color": syn.type_name.to_hex() },
            "DecVal": { "text-color": syn.number.to_hex() },
            "BaseN": { "text-color": syn.number.to_hex() },
            "Float": { "text-color": syn.number.to_hex() },
            "Constant": { "text-color": syn.constant.to_hex() },
            "Char": { "text-color": syn.string.to_hex() },
            "SpecialChar": { "text-color": syn.constant.to_hex() },
            "String": { "text-color": syn.string.to_hex() },
            "VerbatimString": { "text-color": syn.string.to_hex() },
            "SpecialString": { "text-color": syn.string.to_hex() },
            "Import": { "text-color": syn.preproc.to_hex() },
            "Comment": { "text-color": syn.comment.to_hex(), "italic": true },
            "Documentation": { "text-color": syn.comment.to_hex(), "italic": true },
            "Annotation": { "text-color": syn.attribute.to_hex() },
            "CommentVar": { "text-color": syn.comment.to_hex(), "italic": true },
            "Other": { "text-color": eff.code_foreground.to_hex() },
            "Function": { "text-color": syn.function.to_hex() },
            "Variable": { "text-color": syn.variable.to_hex() },
            "Operator": { "text-color": syn.operator.to_hex() },
            "BuiltIn": { "text-color": syn.type_name.to_hex() },
            "Extension": { "text-color": syn.function.to_hex() },
            "Preprocessor": { "text-color": syn.preproc.to_hex() },
            "Attribute": { "text-color": syn.attribute.to_hex() },
            "Information": { "text-color": eff.accent.to_hex() },
            "Warning": { "text-color": syn.constant.to_hex(), "bold": true },
            "Alert": { "text-color": syn.keyword.to_hex(), "bold": true },
            "Error": { "text-color": syn.keyword.to_hex(), "bold": true }
        }
    });
    serde_json::to_vec(&doc).unwrap_or_default()
}

/// Builds a self-contained CSS stylesheet for HTML and EPUB exports.
pub fn build_web_css(theme: &ExportTheme, mode: ThemeMode) -> String {
    let eff = theme.effective(mode);
    let bg = eff.background.to_hex();
    let surface = eff.surface.to_hex();
    let fg = eff.foreground.to_hex();
    let muted = eff.muted_foreground.to_hex();
    let accent = eff.accent.to_hex();
    let border = eff.border.to_hex();
    let code_bg = eff.code_background.to_hex();
    let code_fg = eff.code_foreground.to_hex();
    let sans = &eff.font_family;
    let mono = &eff.mono_font_family;
    let color_scheme = if eff.is_dark { "dark" } else { "light" };
    let quote_bg = if eff.is_dark {
        eff.surface.to_hex()
    } else {
        eff.surface.mix(Rgb8(255, 255, 255), 0.35).to_hex()
    };

    format!(
        ":root {{\n\
         \x20 color-scheme: {color_scheme};\n\
         \x20 --refmd-bg: {bg};\n\
         \x20 --refmd-surface: {surface};\n\
         \x20 --refmd-fg: {fg};\n\
         \x20 --refmd-muted: {muted};\n\
         \x20 --refmd-accent: {accent};\n\
         \x20 --refmd-border: {border};\n\
         \x20 --refmd-code-bg: {code_bg};\n\
         \x20 --refmd-code-fg: {code_fg};\n\
         }}\n\
         html {{ background: var(--refmd-bg); color: var(--refmd-fg); }}\n\
         body {{\n\
         \x20 max-width: 780px;\n\
         \x20 margin: 0 auto;\n\
         \x20 padding: 2.5rem 1.75rem 4rem;\n\
         \x20 background: var(--refmd-bg);\n\
         \x20 color: var(--refmd-fg);\n\
         \x20 font-family: \"{sans}\", \"Hiragino Sans\", \"Hiragino Kaku Gothic ProN\", \"Yu Gothic UI\", \"Noto Sans JP\", system-ui, -apple-system, sans-serif;\n\
         \x20 font-size: 16px;\n\
         \x20 line-height: 1.75;\n\
         \x20 overflow-wrap: break-word;\n\
         }}\n\
         header#title-block-header {{\n\
         \x20 text-align: left;\n\
         \x20 margin-bottom: 2rem;\n\
         \x20 padding-bottom: 1rem;\n\
         \x20 border-bottom: 1px solid var(--refmd-border);\n\
         }}\n\
         h1, h2, h3, h4, h5, h6 {{\n\
         \x20 color: var(--refmd-fg);\n\
         \x20 line-height: 1.35;\n\
         \x20 font-weight: 650;\n\
         \x20 margin-top: 1.8em;\n\
         \x20 margin-bottom: 0.6em;\n\
         }}\n\
         h1, header#title-block-header h1.title {{ color: var(--refmd-accent); font-size: 2rem; margin-top: 0; }}\n\
         h2 {{ font-size: 1.45rem; padding-bottom: 0.25em; border-bottom: 1px solid var(--refmd-border); }}\n\
         h3 {{ font-size: 1.2rem; }}\n\
         p {{ margin: 0.9em 0; }}\n\
         a {{ color: var(--refmd-accent); text-decoration: underline; text-underline-offset: 2px; }}\n\
         blockquote {{\n\
         \x20 margin: 1.2em 0;\n\
         \x20 padding: 0.7em 1.1em;\n\
         \x20 border-left: 3.5px solid var(--refmd-accent);\n\
         \x20 background: {quote_bg};\n\
         \x20 color: var(--refmd-muted);\n\
         \x20 border-radius: 0 6px 6px 0;\n\
         }}\n\
         blockquote > :first-child {{ margin-top: 0; }}\n\
         blockquote > :last-child {{ margin-bottom: 0; }}\n\
         code, pre {{\n\
         \x20 font-family: \"{mono}\", \"JetBrains Mono\", ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;\n\
         }}\n\
         :not(pre) > code {{\n\
         \x20 background: var(--refmd-code-bg);\n\
         \x20 color: var(--refmd-code-fg);\n\
         \x20 padding: 0.15em 0.4em;\n\
         \x20 border-radius: 4px;\n\
         \x20 font-size: 0.9em;\n\
         }}\n\
         pre, div.sourceCode {{\n\
         \x20 background: var(--refmd-code-bg);\n\
         \x20 color: var(--refmd-code-fg);\n\
         \x20 border: 1px solid var(--refmd-border);\n\
         \x20 border-radius: 8px;\n\
         \x20 overflow-x: auto;\n\
         }}\n\
         pre {{ padding: 0.95rem 1.1rem; line-height: 1.55; font-size: 0.9rem; }}\n\
         div.sourceCode pre {{ border: none; margin: 0; }}\n\
         table {{\n\
         \x20 width: 100%;\n\
         \x20 border-collapse: collapse;\n\
         \x20 margin: 1.25em 0;\n\
         \x20 font-size: 0.95em;\n\
         }}\n\
         th, td {{\n\
         \x20 border: 1px solid var(--refmd-border);\n\
         \x20 padding: 0.55em 0.8em;\n\
         \x20 text-align: left;\n\
         }}\n\
         thead th {{ background: var(--refmd-surface); font-weight: 600; }}\n\
         hr {{ border: none; border-top: 1px solid var(--refmd-border); margin: 2em 0; }}\n\
         img {{ max-width: 100%; height: auto; border-radius: 6px; }}\n\
         span.math svg, div.math svg {{ max-width: 100%; height: auto; fill: currentColor; color: var(--refmd-fg); }}\n\
         div.math {{ overflow-x: auto; padding: 0.4rem 0; text-align: center; }}\n\
         nav#TOC {{\n\
         \x20 background: var(--refmd-surface);\n\
         \x20 border: 1px solid var(--refmd-border);\n\
         \x20 border-radius: 8px;\n\
         \x20 padding: 0.9rem 1.25rem;\n\
         \x20 margin: 1.25rem 0 2rem;\n\
         }}\n\
         nav#TOC ul {{ padding-left: 1.2rem; margin: 0.3rem 0; }}\n\
         @media print {{\n\
         \x20 body {{ max-width: none; padding: 0; }}\n\
         \x20 pre, blockquote, table {{ break-inside: avoid; }}\n\
         }}\n"
    )
}

/// Builds LaTeX `header-includes` applying RefMD's theme colors via `xcolor`.
pub fn build_latex_theme_header(theme: &ExportTheme, mode: ThemeMode) -> String {
    if mode == ThemeMode::Plain {
        return String::new();
    }
    let eff = theme.effective(mode);
    let accent = eff
        .accent
        .to_hex()
        .trim_start_matches('#')
        .to_ascii_uppercase();
    let fg = eff
        .foreground
        .to_hex()
        .trim_start_matches('#')
        .to_ascii_uppercase();
    let mut out = format!(
        "\\usepackage{{xcolor}}\n\
         \\definecolor{{refmdaccent}}{{HTML}}{{{accent}}}\n\
         \\definecolor{{refmdtext}}{{HTML}}{{{fg}}}\n\
         \\AtBeginDocument{{\\color{{refmdtext}}}}\n"
    );
    if mode == ThemeMode::App && !eff.background.is_white() {
        let bg = eff
            .background
            .to_hex()
            .trim_start_matches('#')
            .to_ascii_uppercase();
        out.push_str(&format!(
            "\\definecolor{{refmdbg}}{{HTML}}{{{bg}}}\n\
             \\pagecolor{{refmdbg}}\n"
        ));
    }
    out
}

/// Returns `true` if `text` contains Japanese kana or CJK ideographs.
pub fn contains_cjk(text: &str) -> bool {
    text.chars().any(|c| {
        matches!(
            c as u32,
            0x3000..=0x30FF // CJK symbols, Hiragana, Katakana
            | 0x3400..=0x4DBF // CJK Ext A
            | 0x4E00..=0x9FFF // CJK Unified Ideographs
            | 0xF900..=0xFAFF // CJK Compatibility Ideographs
            | 0xFF00..=0xFFEF // Fullwidth forms
        )
    })
}
