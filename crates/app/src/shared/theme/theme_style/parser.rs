//! CSS subset parser for stylesheet rules, media queries, selectors, and
//! declarations.

use std::collections::BTreeSet;

use cssparser::{
    AtRuleParser, CowRcStr, DeclarationParser, ParseError, Parser, ParserState,
    QualifiedRuleParser, RuleBodyItemParser, RuleBodyParser, StyleSheetParser, Token,
};

use super::MAX_COMPOUNDS;
use super::selector::{
    Combinator, Compound, Media, PLUGIN_VIEW, Scheme, Selector, States, Vocabulary,
};
use super::substitute::find_var;
use crate::shared::theme_values::{Length, Longhand, Property, parse_value};

/// The most rules and selectors of a rule.
const MAX_RULES: usize = 4096;
const MAX_SELECTORS: usize = 64;

/// A declaration of a rule.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Declaration {
    /// A value without variables, parsed when the stylesheet is.
    Parsed(Vec<Longhand>),
    /// A value with `var()`, parsed once its variables are known.
    Deferred { property: Property, text: String },
    /// A custom property, as text.
    Custom { name: String, text: String },
}

#[derive(Clone, Debug)]
pub(super) struct Rule {
    pub(super) selectors: Vec<Selector>,
    pub(super) media: Media,
    pub(super) declarations: Vec<Declaration>,
}

/// Something the stylesheet uses that the client ignores, for the theme's
/// details (themes section 4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Issue {
    /// A selector the subset does not support; the rule is ignored.
    Selector(String),
    /// A property the subset does not support.
    Property(String),
    /// A value that is not understood.
    Value(String),
    /// An at-rule, or a media query, the subset does not support.
    AtRule(String),
}

/// What the client ignored or changed in a stylesheet.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StyleReport {
    /// Names that are not in the vocabulary; their rules are ignored.
    pub unknown_names: BTreeSet<String>,
    /// Other issues, with their line from 1.
    pub issues: Vec<(u32, Issue)>,
}

impl StyleReport {
    pub fn is_empty(&self) -> bool {
        self.unknown_names.is_empty() && self.issues.is_empty()
    }
}

/// Parsed inline `style="..."` declarations evaluated within a view's
/// custom-property scope without inserting into any global stylesheet cache.
#[derive(Clone, Debug, Default)]
pub struct InlineStyle {
    pub(super) declarations: Vec<Declaration>,
    uses_viewport_units: bool,
}

impl InlineStyle {
    /// Parses a CSS declaration list (as in an HTML `style="..."` attribute).
    pub fn parse(text: &str) -> Self {
        let mut parser = Parser::new(text);
        let mut report = StyleReport::default();
        let mut body = Declarations {
            report: &mut report,
            declarations: Vec::new(),
            plugin: true,
        };
        for _ in RuleBodyParser::new(&mut parser, &mut body) {}
        let uses_viewport_units = body.declarations.iter().any(|decl| match decl {
            Declaration::Custom { text, .. } | Declaration::Deferred { text, .. } => {
                contains_viewport_unit(text)
            }
            Declaration::Parsed(longhands) => longhands.iter().any(longhand_uses_viewport),
        });
        Self {
            declarations: body.declarations,
            uses_viewport_units,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.declarations.is_empty()
    }

    pub fn uses_viewport_units(&self) -> bool {
        self.uses_viewport_units
    }
}

pub(super) fn contains_viewport_unit(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("vw") || lower.contains("vh")
}

pub(super) fn longhand_uses_viewport(longhand: &Longhand) -> bool {
    let is_vp = |len: Length| matches!(len, Length::ViewWidth(_) | Length::ViewHeight(_));
    match *longhand {
        Longhand::Padding(_, len)
        | Longhand::Margin(_, len)
        | Longhand::RowGap(len)
        | Longhand::ColumnGap(len)
        | Longhand::Inset(_, len)
        | Longhand::Width(len)
        | Longhand::Height(len)
        | Longhand::MinWidth(len)
        | Longhand::MinHeight(len)
        | Longhand::MaxWidth(len)
        | Longhand::MaxHeight(len)
        | Longhand::FlexBasis(len) => is_vp(len),
        _ => false,
    }
}

pub(super) fn first_line(text: &str) -> String {
    let line = text.trim().lines().next().unwrap_or_default().trim();
    line.chars().take(80).collect()
}

/// The parser of the stylesheet's rules.
pub(super) struct Rules<'a> {
    pub(super) vocabulary: &'a Vocabulary,
    /// The plugin whose stylesheet this is, which may style only its own
    /// views.
    pub(super) plugin: Option<&'a str>,
    /// What the `@media` block being parsed selects by.
    pub(super) media: Media,
    pub(super) report: StyleReport,
    pub(super) rules: Vec<Rule>,
}

/// A selector the subset does not support.
struct Refused;

impl<'i> QualifiedRuleParser<'i> for Rules<'_> {
    type Prelude = Option<Vec<Selector>>;
    type QualifiedRule = ();
    type Error = ();

    fn parse_prelude(&mut self, input: &mut Parser<'i>) -> Result<Self::Prelude, ParseError<()>> {
        let line = input.current_source_location().line + 1;
        let start = input.position();
        let selectors = selector_list(input);
        let text = first_line(input.slice_from(start));
        match selectors {
            Ok(mut selectors) => {
                // Outside plugin views, a theme's selectors name parts.
                let nameless = self.plugin.is_none()
                    && selectors.iter().any(|selector| {
                        selector
                            .compounds
                            .iter()
                            .take_while(|compound| compound.name != PLUGIN_VIEW)
                            .any(|compound| compound.name.is_empty())
                    });
                if nameless {
                    self.report.issues.push((line, Issue::Selector(text)));
                    return Ok(None);
                }
                if let Some(plugin) = self.plugin {
                    // Inside the plugin's own views. `:root` maps directly to
                    // `plugin-view[id="<plugin>"]` so `:root { --x: ... }`
                    // propagates to every element in the view.
                    let root_wrapper = || Compound {
                        name: PLUGIN_VIEW.to_owned(),
                        states: States::NONE,
                        attributes: vec![("id".to_owned(), plugin.to_owned())],
                        present: Vec::new(),
                        classes: Vec::new(),
                        id: None,
                        root: false,
                    };
                    for selector in &mut selectors {
                        if selector.compounds.first().is_some_and(|c| c.root) {
                            let first = &mut selector.compounds[0];
                            if !first.name.is_empty()
                                || !first.classes.is_empty()
                                || first.id.is_some()
                                || !first.attributes.is_empty()
                                || !first.present.is_empty()
                            {
                                self.report.issues.push((line, Issue::Selector(text)));
                                return Ok(None);
                            }
                            let states = first.states;
                            *first = root_wrapper();
                            first.states = states;
                        } else {
                            selector.compounds.insert(0, root_wrapper());
                            selector.combinators.insert(0, Combinator::Descendant);
                        }
                        if selector.compounds.iter().skip(1).any(|c| c.root) {
                            self.report.issues.push((line, Issue::Selector(text)));
                            return Ok(None);
                        }
                    }
                } else if selectors
                    .iter()
                    .any(|selector| selector.compounds.iter().any(|c| c.root))
                {
                    self.report.issues.push((line, Issue::Selector(text)));
                    return Ok(None);
                }
                // Names after `plugin-view` are the plugin's.
                let unknown: Vec<String> = selectors
                    .iter()
                    .flat_map(|selector| {
                        selector
                            .compounds
                            .iter()
                            .take_while(|compound| compound.name != PLUGIN_VIEW)
                    })
                    .map(|compound| compound.name.clone())
                    .filter(|name| !self.vocabulary.knows(name))
                    .collect();
                if unknown.is_empty() {
                    Ok(Some(selectors))
                } else {
                    self.report.unknown_names.extend(unknown);
                    Ok(None)
                }
            }
            Err(Refused) => {
                self.report.issues.push((line, Issue::Selector(text)));
                // Consume the rest of the prelude; the block is skipped.
                while input.next().is_ok() {}
                Ok(None)
            }
        }
    }

    fn parse_block(
        &mut self,
        prelude: Self::Prelude,
        _start: &ParserState,
        input: &mut Parser<'i>,
    ) -> Result<(), ParseError<()>> {
        let Some(selectors) = prelude else {
            // The block of a rule that is left out.
            while input.next().is_ok() {}
            return Ok(());
        };
        let mut body = Declarations {
            report: &mut self.report,
            declarations: Vec::new(),
            plugin: self.plugin.is_some(),
        };
        let results: Vec<_> = RuleBodyParser::new(input, &mut body).collect();
        for result in results {
            if let Err((_, slice, location)) = result {
                let text = first_line(slice);
                if !text.is_empty() {
                    body.report
                        .issues
                        .push((location.line + 1, Issue::Value(text)));
                }
            }
        }
        let declarations = body.declarations;
        if self.rules.len() < MAX_RULES && !declarations.is_empty() {
            self.rules.push(Rule {
                selectors,
                media: self.media,
                declarations,
            });
        }
        Ok(())
    }
}

impl<'i> AtRuleParser<'i> for Rules<'_> {
    type Prelude = Option<Media>;
    type AtRule = ();
    type Error = ();

    fn parse_prelude(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i>,
    ) -> Result<Self::Prelude, ParseError<()>> {
        let line = input.current_source_location().line + 1;
        let start = input.position();
        let plugin = self.plugin.is_some();
        let nested = self.media != Media::default();
        let media = if name.eq_ignore_ascii_case("media") && !nested {
            input
                .try_parse(|input| media_query(input, plugin))
                .ok()
                .filter(|_| input.is_exhausted())
        } else {
            None
        };
        if media.is_none() {
            while input.next().is_ok() {}
            let text = format!("@{name} {}", first_line(input.slice_from(start)));
            self.report
                .issues
                .push((line, Issue::AtRule(text.trim().to_owned())));
        }
        Ok(media)
    }

    fn rule_without_block(
        &mut self,
        _prelude: Self::Prelude,
        _start: &ParserState,
    ) -> Result<(), ()> {
        Ok(())
    }

    fn parse_block(
        &mut self,
        prelude: Self::Prelude,
        _start: &ParserState,
        input: &mut Parser<'i>,
    ) -> Result<(), ParseError<()>> {
        let Some(media) = prelude else {
            while input.next().is_ok() {}
            return Ok(());
        };
        self.media = media;
        let results: Vec<_> = StyleSheetParser::new(input, self).collect();
        self.media = Media::default();
        for result in results {
            if let Err((_, slice, location)) = result {
                let text = first_line(slice);
                if !text.is_empty() {
                    self.report
                        .issues
                        .push((location.line + 1, Issue::Selector(text)));
                }
            }
        }
        Ok(())
    }
}

/// A media query: features in parentheses joined by `and`, of
/// `prefers-color-scheme`, and, in a plugin's stylesheet, `min-width` and
/// `max-width` in pixels or `rem`.
fn media_query(input: &mut Parser, plugin: bool) -> Result<Media, ParseError<()>> {
    let mut media = Media::default();
    loop {
        input.expect_parenthesis_block()?;
        input.parse_nested_block(|input| {
            let feature = input.expect_ident_cloned()?.to_ascii_lowercase();
            input.expect_colon()?;
            match &*feature {
                "prefers-color-scheme" => {
                    let value = input.expect_ident_cloned()?;
                    media.scheme = Some(match &*value.to_ascii_lowercase() {
                        "dark" => Scheme::Dark,
                        "light" => Scheme::Light,
                        _ => return Err(ParseError::<()>::custom(())),
                    });
                }
                "min-width" | "max-width" if plugin => {
                    let pixels = match input.next()?.clone() {
                        Token::Dimension { value, unit, .. } => match &*unit.to_ascii_lowercase() {
                            "px" => value,
                            "rem" => value * 16.,
                            _ => return Err(ParseError::<()>::custom(())),
                        },
                        Token::Number { value: 0., .. } => 0.,
                        _ => return Err(ParseError::<()>::custom(())),
                    };
                    if feature == "min-width" {
                        media.min_width = Some(pixels);
                    } else {
                        media.max_width = Some(pixels);
                    }
                }
                _ => return Err(ParseError::<()>::custom(())),
            }
            input.expect_exhausted()?;
            Ok(())
        })?;
        if input.is_exhausted() {
            return Ok(media);
        }
        input.expect_ident_matching("and")?;
    }
}

/// The parser of a rule's declarations.
struct Declarations<'a> {
    report: &'a mut StyleReport,
    declarations: Vec<Declaration>,
    /// Whether the stylesheet is a plugin's, which takes lengths relative
    /// to the font size and the view.
    plugin: bool,
}

impl<'i> DeclarationParser<'i> for Declarations<'_> {
    type Declaration = ();
    type Error = ();

    fn parse_value(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i>,
        _start: &ParserState,
    ) -> Result<(), ParseError<()>> {
        let line = input.current_source_location().line + 1;
        let start = input.position();
        while input.next().is_ok() {}
        let text = input.slice_from(start).trim();
        if name.starts_with("--") {
            if text.is_empty() || text.len() > 4096 {
                self.report
                    .issues
                    .push((line, Issue::Value(name.to_string())));
            } else {
                self.declarations.push(Declaration::Custom {
                    name: name.to_string(),
                    text: text.to_owned(),
                });
            }
            return Ok(());
        }
        let lowered = name.to_ascii_lowercase();
        let Some(property) = Property::from_name(&lowered) else {
            self.report.issues.push((line, Issue::Property(lowered)));
            return Ok(());
        };
        if find_var(text).is_some() {
            self.declarations.push(Declaration::Deferred {
                property,
                text: text.to_owned(),
            });
            return Ok(());
        }
        match parse_value(property, text) {
            Ok(parsed) if !self.plugin && parsed.longhands.iter().any(Longhand::is_relative) => {
                self.report.issues.push((
                    line,
                    Issue::Value(format!("{lowered}: {}", first_line(text))),
                ))
            }
            Ok(parsed) => self
                .declarations
                .push(Declaration::Parsed(parsed.longhands)),
            Err(_) => self.report.issues.push((
                line,
                Issue::Value(format!("{lowered}: {}", first_line(text))),
            )),
        }
        Ok(())
    }
}

impl<'i> AtRuleParser<'i> for Declarations<'_> {
    type Prelude = ();
    type AtRule = ();
    type Error = ();
}

impl<'i> QualifiedRuleParser<'i> for Declarations<'_> {
    type Prelude = ();
    type QualifiedRule = ();
    type Error = ();
}

impl<'i> RuleBodyItemParser<'i, (), ()> for Declarations<'_> {
    fn parse_declarations(&self) -> bool {
        true
    }

    // Nested rules are not supported.
    fn parse_qualified(&self) -> bool {
        false
    }
}

/// A list of selectors; any unsupported selector leaves the whole list
/// out, as in CSS.
fn selector_list(input: &mut Parser) -> Result<Vec<Selector>, Refused> {
    let mut selectors = Vec::new();
    loop {
        let selector = selector(input)?;
        selectors.push(selector);
        if selectors.len() > MAX_SELECTORS {
            return Err(Refused);
        }
        if input.is_exhausted() {
            return Ok(selectors);
        }
        input.expect_comma().map_err(|_| Refused)?;
    }
}

/// One selector: compounds joined by descendant (whitespace) or child
/// (`>`) combinators.
fn selector(input: &mut Parser) -> Result<Selector, Refused> {
    let mut compounds = Vec::new();
    let mut combinators = Vec::new();
    // Leading whitespace.
    while input
        .try_parse(|input| match input.next_including_whitespace() {
            Ok(Token::WhiteSpace(_)) => Ok(()),
            _ => Err(()),
        })
        .is_ok()
    {}
    loop {
        compounds.push(compound(input)?);
        if compounds.len() > MAX_COMPOUNDS {
            return Err(Refused);
        }
        // What follows: whitespace, `>`, a comma, or the end.
        let mut combinator = None;
        loop {
            let state = input.state();
            match input.next_including_whitespace() {
                Ok(Token::WhiteSpace(_)) => {
                    combinator.get_or_insert(Combinator::Descendant);
                }
                Ok(Token::Delim('>')) => {
                    if combinator == Some(Combinator::Child) {
                        return Err(Refused);
                    }
                    combinator = Some(Combinator::Child);
                }
                Ok(Token::Delim('+' | '~')) => return Err(Refused),
                Ok(_) => {
                    input.reset(&state);
                    break;
                }
                Err(_) => {
                    input.reset(&state);
                    break;
                }
            }
        }
        let state = input.state();
        let ends = input.is_exhausted() || matches!(input.next(), Ok(Token::Comma));
        input.reset(&state);
        if ends {
            if combinator == Some(Combinator::Child) {
                return Err(Refused);
            }
            break;
        }
        combinators.push(combinator.ok_or(Refused)?);
    }
    // Identifiers outweigh classes, attributes, and states, which outweigh
    // names, as in CSS.
    let specificity = compounds.iter().fold((0, 0), |(classes, names), compound| {
        (
            classes
                + 100 * u16::from(compound.id.is_some())
                + compound.states.count()
                + compound.attributes.len() as u16
                + compound.present.len() as u16
                + compound.classes.len() as u16,
            names + u16::from(!compound.name.is_empty()),
        )
    });
    Ok(Selector {
        compounds,
        combinators,
        specificity,
    })
}

/// A name followed by attributes, classes, an identifier, and states, with
/// no whitespace between; the name may be left out before the others.
fn compound(input: &mut Parser) -> Result<Compound, Refused> {
    let start = input.state();
    let name = match input.next_including_whitespace() {
        Ok(Token::Ident(name)) => name.to_ascii_lowercase(),
        Ok(Token::Delim('.') | Token::Colon)
        | Ok(Token::IDHash(_))
        | Ok(Token::SquareBracketBlock) => {
            input.reset(&start);
            String::new()
        }
        _ => return Err(Refused),
    };
    let mut compound = Compound {
        name,
        states: States::NONE,
        attributes: Vec::new(),
        present: Vec::new(),
        classes: Vec::new(),
        id: None,
        root: false,
    };
    loop {
        let state = input.state();
        match input.next_including_whitespace() {
            Ok(Token::SquareBracketBlock) => {
                let attribute = input
                    .parse_nested_block(|input| {
                        let name = input.expect_ident_cloned()?.to_ascii_lowercase();
                        if input.is_exhausted() {
                            return Ok((name, None));
                        }
                        input.expect_delim('=')?;
                        let value = match input.next()?.clone() {
                            Token::Ident(value) | Token::QuotedString(value) => value.to_string(),
                            Token::Number {
                                int_value: Some(value),
                                ..
                            } => value.to_string(),
                            _ => return Err(ParseError::<()>::custom(())),
                        };
                        input.expect_exhausted()?;
                        Ok((name, Some(value)))
                    })
                    .map_err(|_| Refused)?;
                match attribute {
                    (name, Some(value)) => compound.attributes.push((name, value)),
                    (name, None) => compound.present.push(name),
                }
            }
            Ok(Token::Delim('.')) => match input.next_including_whitespace() {
                Ok(Token::Ident(class)) => compound.classes.push(class.to_string()),
                _ => return Err(Refused),
            },
            Ok(Token::IDHash(id)) => {
                if compound.id.replace(id.to_string()).is_some() {
                    return Err(Refused);
                }
            }
            Ok(Token::Colon) => match input.next_including_whitespace() {
                Ok(Token::Ident(state_name)) => {
                    let lower = state_name.to_ascii_lowercase();
                    if lower == "root" {
                        compound.root = true;
                    } else {
                        let state = States::from_name(&lower).ok_or(Refused)?;
                        compound.states = compound.states.with(state);
                    }
                }
                _ => return Err(Refused),
            },
            Ok(Token::Delim('*' | '|')) | Ok(Token::Hash(_)) => {
                return Err(Refused);
            }
            _ => {
                input.reset(&state);
                return Ok(compound);
            }
        }
    }
}
