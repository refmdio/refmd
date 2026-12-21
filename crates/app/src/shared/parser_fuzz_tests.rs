use proptest::prelude::*;

use crate::shared::nvim::msgpack::{decode_nvim_rpc_one, decode_one, skip_one};
use crate::shared::plugins::markup::{self, Update};
use crate::shared::rendered_markdown::{parse_gfm_table, split_live_units};
use crate::shared::theme_package;
use crate::shared::theme_style::{Stylesheet, Vocabulary};
use crate::shared::theme_values::{Property, parse_color, parse_value};
use crate::shared::zip;

const ALL_PROPERTIES: &[Property] = &[
    Property::Background,
    Property::Color,
    Property::FontFamily,
    Property::FontSize,
    Property::FontWeight,
    Property::FontStyle,
    Property::LineHeight,
    Property::TextDecoration,
    Property::TextAlign,
    Property::WhiteSpace,
    Property::TextOverflow,
    Property::LineClamp,
    Property::Border,
    Property::BorderWidth,
    Property::BorderColor,
    Property::BorderStyle,
    Property::BorderRadius,
    Property::BoxShadow,
    Property::Padding,
    Property::Margin,
    Property::Gap,
    Property::RowGap,
    Property::ColumnGap,
    Property::Opacity,
    Property::Display,
    Property::Visibility,
    Property::Overflow,
    Property::OverflowX,
    Property::OverflowY,
    Property::Position,
    Property::Inset,
    Property::Width,
    Property::Height,
    Property::MinWidth,
    Property::MinHeight,
    Property::MaxWidth,
    Property::MaxHeight,
    Property::AspectRatio,
    Property::FlexDirection,
    Property::FlexWrap,
    Property::FlexGrow,
    Property::FlexShrink,
    Property::FlexBasis,
    Property::Flex,
    Property::AlignItems,
    Property::AlignSelf,
    Property::AlignContent,
    Property::JustifyContent,
    Property::Cursor,
    Property::ListStyleType,
];

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn theme_package_and_zip_parsers_never_panic(
        bytes in proptest::collection::vec(any::<u8>(), 0..512),
    ) {
        let _ = theme_package::parse(&bytes);
        if let Ok(entries) = zip::entries_up_to(&bytes, 64) {
            for entry in entries.iter().take(4) {
                let _ = zip::read(&bytes, entry);
            }
        }
    }

    #[test]
    fn theme_stylesheet_and_values_never_panic(
        css in ".{0,512}",
        plugin in "[a-z0-9_-]{1,24}",
        val in ".{0,64}",
        prop_idx in 0usize..ALL_PROPERTIES.len(),
    ) {
        let vocab = Vocabulary::version(1);
        let _ = Stylesheet::parse(&css, &vocab);
        let _ = Stylesheet::parse_for_plugin(&css, &vocab, &plugin);
        let _ = parse_color(&val);
        let _ = parse_value(ALL_PROPERTIES[prop_idx], &val);
    }

    #[test]
    fn plugin_markup_parse_and_apply_bounded_never_panic(
        html in ".{0,512}",
        patch_html in ".{0,256}",
        target in "[a-z0-9_-]{1,16}",
        op_kind in 0u8..8,
    ) {
        let mut report = Vec::new();
        let mut nodes = markup::parse(&html, &mut report);
        let mut patch_report = Vec::new();
        let patch_nodes = markup::parse(&patch_html, &mut patch_report);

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
        let _ = markup::apply_bounded(&mut nodes, update, 1024);
    }

    #[test]
    fn nvim_msgpack_decoders_never_panic(
        bytes in proptest::collection::vec(any::<u8>(), 0..512),
    ) {
        if let Ok(Some((_, consumed))) = decode_one(&bytes) {
            prop_assert!(consumed > 0 && consumed <= bytes.len());
        }
        if let Ok(Some(consumed)) = skip_one(&bytes) {
            prop_assert!(consumed > 0 && consumed <= bytes.len());
        }
        if let Ok(Some((_, consumed))) = decode_nvim_rpc_one(&bytes) {
            prop_assert!(consumed > 0 && consumed <= bytes.len());
        }
    }

    #[test]
    fn rendered_markdown_units_and_table_never_panic(
        md in ".{0,512}",
    ) {
        let units = split_live_units(&md);
        for u in &units {
            prop_assert!(u.range.start <= u.range.end && u.range.end <= md.len());
            prop_assert!(md.is_char_boundary(u.range.start));
            prop_assert!(md.is_char_boundary(u.range.end));
        }
        if let Some(table) = parse_gfm_table(&md) {
            let rendered = table.to_markdown();
            let _ = parse_gfm_table(&rendered);
        }
    }
}
