//! Computed [`PartStyle`] representation and cascade overlay logic.

use gpui_kit::Hsla;

use crate::shared::theme_values::{
    Align, Background, BorderStyle, Cursor, Display, FlexDirection, FlexWrap, FontFamily, Length,
    LineHeight, ListStyle, Longhand, Overflow, Position, Shadow, TextAlign, TextDecoration,
};

/// The computed style of a part: what the theme sets, and nothing else.
/// Box values of four sides are in top, right, bottom, left order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PartStyle {
    pub background: Option<Background>,
    pub color: Option<Hsla>,
    pub font_family: Option<Vec<FontFamily>>,
    pub font_size: Option<f32>,
    pub font_weight: Option<f32>,
    pub italic: Option<bool>,
    pub line_height: Option<LineHeight>,
    pub text_decoration: Option<TextDecoration>,
    pub text_align: Option<TextAlign>,
    pub wrap: Option<bool>,
    pub ellipsis: Option<bool>,
    pub line_clamp: Option<Option<usize>>,
    pub border_width: [Option<f32>; 4],
    pub border_color: Option<Hsla>,
    pub border_style: Option<BorderStyle>,
    pub border_radius: Option<[f32; 4]>,
    pub box_shadow: Option<Vec<Shadow>>,
    pub padding: [Option<Length>; 4],
    pub margin: [Option<Length>; 4],
    pub row_gap: Option<Length>,
    pub column_gap: Option<Length>,
    pub opacity: Option<f32>,
    pub display: Option<Display>,
    pub visible: Option<bool>,
    pub overflow_x: Option<Overflow>,
    pub overflow_y: Option<Overflow>,
    pub position: Option<Position>,
    pub inset: [Option<Length>; 4],
    pub width: Option<Length>,
    pub height: Option<Length>,
    pub min_width: Option<Length>,
    pub min_height: Option<Length>,
    pub max_width: Option<Length>,
    pub max_height: Option<Length>,
    pub aspect_ratio: Option<Option<f32>>,
    pub flex_direction: Option<FlexDirection>,
    pub flex_wrap: Option<FlexWrap>,
    pub flex_grow: Option<f32>,
    pub flex_shrink: Option<f32>,
    pub flex_basis: Option<Length>,
    pub align_items: Option<Align>,
    pub align_self: Option<Align>,
    pub align_content: Option<Align>,
    pub justify_content: Option<Align>,
    pub cursor: Option<Cursor>,
    /// A font size relative to the parent's, in plugin views.
    pub font_size_em: Option<f32>,
    pub list_style: Option<ListStyle>,
}

impl PartStyle {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// `self` with what `over` sets, as when a later origin of the cascade
    /// wins: a plugin's stylesheet under the theme's rules, the theme's
    /// rules under its settings (themes section 10).
    pub fn overlay(&mut self, over: &PartStyle) {
        macro_rules! take {
            ($($field:ident),*) => {
                $(if over.$field.is_some() {
                    self.$field = over.$field.clone();
                })*
            };
        }
        macro_rules! take_sides {
            ($($field:ident),*) => {
                $(for side in 0..4 {
                    if over.$field[side].is_some() {
                        self.$field[side] = over.$field[side];
                    }
                })*
            };
        }
        take!(
            background,
            color,
            font_family,
            font_size,
            font_weight,
            italic,
            line_height,
            text_decoration,
            text_align,
            wrap,
            ellipsis,
            line_clamp,
            border_color,
            border_style,
            border_radius,
            box_shadow,
            row_gap,
            column_gap,
            opacity,
            display,
            visible,
            overflow_x,
            overflow_y,
            position,
            width,
            height,
            min_width,
            min_height,
            max_width,
            max_height,
            aspect_ratio,
            flex_direction,
            flex_wrap,
            flex_grow,
            flex_shrink,
            flex_basis,
            align_items,
            align_self,
            align_content,
            justify_content,
            cursor,
            list_style
        );
        if over.font_size.is_some() {
            self.font_size = over.font_size;
            self.font_size_em = None;
        } else if over.font_size_em.is_some() {
            self.font_size_em = over.font_size_em;
            self.font_size = None;
        }
        take_sides!(border_width, padding, margin, inset);
    }

    pub(super) fn set(&mut self, longhand: &Longhand) {
        match longhand.clone() {
            Longhand::Background(value) => self.background = Some(value),
            Longhand::Color(value) => self.color = Some(value),
            Longhand::FontFamily(value) => self.font_family = Some(value),
            Longhand::FontSize(value) => {
                self.font_size = Some(value);
                self.font_size_em = None;
            }
            Longhand::FontWeight(value) => self.font_weight = Some(value),
            Longhand::Italic(value) => self.italic = Some(value),
            Longhand::LineHeight(value) => self.line_height = Some(value),
            Longhand::TextDecoration(value) => self.text_decoration = Some(value),
            Longhand::TextAlign(value) => self.text_align = Some(value),
            Longhand::Wrap(value) => self.wrap = Some(value),
            Longhand::Ellipsis(value) => self.ellipsis = Some(value),
            Longhand::LineClamp(value) => self.line_clamp = Some(value),
            Longhand::BorderWidth(side, value) => self.border_width[side.index()] = Some(value),
            Longhand::BorderColor(value) => self.border_color = Some(value),
            Longhand::BorderStyle(value) => self.border_style = Some(value),
            Longhand::BorderRadius(value) => self.border_radius = Some(value),
            Longhand::BoxShadow(value) => self.box_shadow = Some(value),
            Longhand::Padding(side, value) => self.padding[side.index()] = Some(value),
            Longhand::Margin(side, value) => self.margin[side.index()] = Some(value),
            Longhand::RowGap(value) => self.row_gap = Some(value),
            Longhand::ColumnGap(value) => self.column_gap = Some(value),
            Longhand::Opacity(value) => self.opacity = Some(value),
            Longhand::Display(value) => self.display = Some(value),
            Longhand::Visible(value) => self.visible = Some(value),
            Longhand::OverflowX(value) => self.overflow_x = Some(value),
            Longhand::OverflowY(value) => self.overflow_y = Some(value),
            Longhand::Position(value) => self.position = Some(value),
            Longhand::Inset(side, value) => self.inset[side.index()] = Some(value),
            Longhand::Width(value) => self.width = Some(value),
            Longhand::Height(value) => self.height = Some(value),
            Longhand::MinWidth(value) => self.min_width = Some(value),
            Longhand::MinHeight(value) => self.min_height = Some(value),
            Longhand::MaxWidth(value) => self.max_width = Some(value),
            Longhand::MaxHeight(value) => self.max_height = Some(value),
            Longhand::AspectRatio(value) => self.aspect_ratio = Some(value),
            Longhand::FlexDirection(value) => self.flex_direction = Some(value),
            Longhand::FlexWrap(value) => self.flex_wrap = Some(value),
            Longhand::FlexGrow(value) => self.flex_grow = Some(value),
            Longhand::FlexShrink(value) => self.flex_shrink = Some(value),
            Longhand::FlexBasis(value) => self.flex_basis = Some(value),
            Longhand::AlignItems(value) => self.align_items = Some(value),
            Longhand::AlignSelf(value) => self.align_self = Some(value),
            Longhand::AlignContent(value) => self.align_content = Some(value),
            Longhand::JustifyContent(value) => self.justify_content = Some(value),
            Longhand::Cursor(value) => self.cursor = Some(value),
            Longhand::FontSizeEm(value) => {
                self.font_size_em = Some(value);
                self.font_size = None;
            }
            Longhand::ListStyle(value) => self.list_style = Some(value),
        }
    }
}
