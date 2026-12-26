use gpui_kit::{Hsla, Rgba};

use super::color::rgb8;
use super::*;

fn parse(property: &str, text: &str) -> Result<Parsed, Invalid> {
    parse_value(Property::from_name(property).unwrap(), text)
}

fn rgba(color: Hsla) -> (u8, u8, u8, u8) {
    let rgba = Rgba::from(color);
    let byte = |value: f32| (value * 255.).round() as u8;
    (byte(rgba.r), byte(rgba.g), byte(rgba.b), byte(rgba.a))
}

fn one(property: &str, text: &str) -> Longhand {
    let parsed = parse(property, text).unwrap_or_else(|_| panic!("{property}: {text}"));
    assert_eq!(parsed.longhands.len(), 1, "{text}");
    parsed.longhands.into_iter().next().unwrap()
}

#[test]
fn colors_in_every_notation() {
    let cases = [
        ("#5e81ac", (0x5e, 0x81, 0xac, 255)),
        ("#abc", (0xaa, 0xbb, 0xcc, 255)),
        ("#11223380", (0x11, 0x22, 0x33, 0x80)),
        ("rgb(94, 129, 172)", (94, 129, 172, 255)),
        ("rgb(94 129 172 / 50%)", (94, 129, 172, 128)),
        ("rgba(255,0,0,0.5)", (255, 0, 0, 128)),
        ("hsl(0, 100%, 50%)", (255, 0, 0, 255)),
        ("hsl(120deg 100% 25%)", (0, 128, 0, 255)),
        ("rebeccapurple", (0x66, 0x33, 0x99, 255)),
        ("transparent", (0, 0, 0, 0)),
    ];
    for (text, expected) in cases {
        let Longhand::Color(color) = one("color", text) else {
            panic!()
        };
        assert_eq!(rgba(color), expected, "{text}");
    }
    for text in [
        "#12",
        "#ggg",
        "rgb(1, 2)",
        "notacolor",
        "url(x)",
        "rgb(1,2,3) red",
    ] {
        assert!(parse("color", text).is_err(), "{text}");
    }
}

#[test]
fn values_are_taken_as_written() {
    // Nothing is clamped: themes are free to choose.
    assert_eq!(one("font-size", "64px"), Longhand::FontSize(64.));
    assert_eq!(one("font-size", "1rem"), Longhand::FontSize(16.));
    assert_eq!(
        one("line-height", "5"),
        Longhand::LineHeight(LineHeight::Multiple(5.))
    );
    assert_eq!(
        one("line-height", "24px"),
        Longhand::LineHeight(LineHeight::Px(24.))
    );
    assert_eq!(one("font-weight", "1000"), Longhand::FontWeight(1000.));
    assert_eq!(one("opacity", "0"), Longhand::Opacity(0.));
    assert_eq!(
        one("border-radius", "40px"),
        Longhand::BorderRadius([40.; 4])
    );
    // What CSS rejects is left out: negative sizes and paddings, and
    // units the client does not resolve.
    for (property, text) in [
        ("font-size", "-1px"),
        ("padding", "-4px"),
        ("width", "-10px"),
        ("font-weight", "0"),
        ("font-size", "12pt"),
        ("padding", "1ex"),
    ] {
        assert!(parse(property, text).is_err(), "{property}: {text}");
    }
    // Opacity outside 0 to 1 is the nearest, as in CSS.
    assert_eq!(one("opacity", "1.5"), Longhand::Opacity(1.));
}

#[test]
fn layout_properties() {
    assert_eq!(one("display", "none"), Longhand::Display(Display::None));
    assert_eq!(one("visibility", "hidden"), Longhand::Visible(false));
    assert_eq!(
        one("position", "absolute"),
        Longhand::Position(Position::Absolute)
    );
    assert_eq!(one("width", "50%"), Longhand::Width(Length::Fraction(0.5)));
    assert_eq!(one("max-width", "none"), Longhand::MaxWidth(Length::Auto));
    assert_eq!(
        one("left", "-8px"),
        Longhand::Inset(Side::Left, Length::Px(-8.))
    );
    assert_eq!(
        one("margin-top", "auto"),
        Longhand::Margin(Side::Top, Length::Auto)
    );
    assert_eq!(
        one("aspect-ratio", "16 / 9"),
        Longhand::AspectRatio(Some(16. / 9.))
    );
    assert_eq!(
        parse("padding", "4px 8px").unwrap().longhands,
        vec![
            Longhand::Padding(Side::Top, Length::Px(4.)),
            Longhand::Padding(Side::Right, Length::Px(8.)),
            Longhand::Padding(Side::Bottom, Length::Px(4.)),
            Longhand::Padding(Side::Left, Length::Px(8.)),
        ]
    );
    assert_eq!(
        parse("overflow", "hidden scroll").unwrap().longhands,
        vec![
            Longhand::OverflowX(Overflow::Hidden),
            Longhand::OverflowY(Overflow::Scroll)
        ]
    );
    assert_eq!(
        parse("flex", "1").unwrap().longhands,
        vec![
            Longhand::FlexGrow(1.),
            Longhand::FlexShrink(1.),
            Longhand::FlexBasis(Length::Fraction(0.))
        ]
    );
    assert_eq!(
        parse("flex", "none").unwrap().longhands,
        vec![
            Longhand::FlexGrow(0.),
            Longhand::FlexShrink(0.),
            Longhand::FlexBasis(Length::Auto)
        ]
    );
    assert_eq!(
        one("justify-content", "space-between"),
        Longhand::JustifyContent(Align::SpaceBetween)
    );
    assert_eq!(one("cursor", "pointer"), Longhand::Cursor(Cursor::Pointer));
    assert_eq!(
        one("text-align", "center"),
        Longhand::TextAlign(TextAlign::Center)
    );
    assert_eq!(one("white-space", "nowrap"), Longhand::Wrap(false));
    assert_eq!(one("text-overflow", "ellipsis"), Longhand::Ellipsis(true));
    assert_eq!(one("-webkit-line-clamp", "2"), Longhand::LineClamp(Some(2)));
    assert_eq!(
        parse("gap", "4px 12px").unwrap().longhands,
        vec![
            Longhand::RowGap(Length::Px(4.)),
            Longhand::ColumnGap(Length::Px(12.))
        ]
    );
}

#[test]
fn shorthands_set_their_longhands() {
    let parsed = parse("border", "2px dashed #000").unwrap();
    assert!(
        parsed
            .longhands
            .contains(&Longhand::BorderWidth(Side::Left, 2.))
    );
    assert!(
        parsed
            .longhands
            .contains(&Longhand::BorderStyle(BorderStyle::Dashed))
    );
    assert_eq!(parse("border", "none").unwrap().longhands.len(), 4);
    let bottom = parse("border-bottom", "1px solid red").unwrap();
    assert!(
        bottom
            .longhands
            .contains(&Longhand::BorderWidth(Side::Bottom, 1.))
    );
    assert!(
        !bottom
            .longhands
            .contains(&Longhand::BorderWidth(Side::Top, 1.))
    );
    assert!(parse("border", "2px dotted red").is_err());
    let Longhand::BoxShadow(shadows) = one(
        "box-shadow",
        "0 1px 2px rgba(0,0,0,.2), inset 0 0 0 1px red, 1px 1px, 2px 2px",
    ) else {
        panic!()
    };
    assert_eq!(shadows.len(), 4);
    assert!(shadows[1].inset);
    assert_eq!(shadows[2].color, None);
    assert_eq!(one("box-shadow", "none"), Longhand::BoxShadow(Vec::new()));
}

#[test]
fn backgrounds_fonts_and_important() {
    let Longhand::Background(Background::Gradient { angle, from, to }) =
        one("background", "linear-gradient(to right, #000, #fff 80%)")
    else {
        panic!()
    };
    assert_eq!(angle, 90.);
    assert_eq!(from.1, 0.);
    assert!((to.1 - 0.8).abs() < 1e-6);
    assert_eq!(
        one("background", r#"url("images/back.webp") contain"#),
        Longhand::Background(Background::Image {
            path: "images/back.webp".into(),
            fit: ImageFit::Contain
        })
    );
    // Only the package's images: never another file or the network.
    for text in [
        r#"url("../x.png")"#,
        r#"url("https://x/y.png")"#,
        r#"url("fonts/a.otf")"#,
    ] {
        assert!(parse("background", text).is_err(), "{text}");
    }
    assert_eq!(
        one("font-family", r#""Inter", IBM Plex Sans, sans-serif"#),
        Longhand::FontFamily(vec![
            FontFamily::Named("Inter".into()),
            FontFamily::Named("IBM Plex Sans".into()),
            FontFamily::SansSerif
        ])
    );
    assert_eq!(
        one("color", "red !important"),
        Longhand::Color(rgb8(255, 0, 0, 1.))
    );
    assert!(Property::from_name("float").is_none());
    assert!(Property::from_name("transform").is_none());
}
