//! The values of the theme stylesheet's properties (themes section 4.2):
//! each property is parsed into the longhands it sets, as CSS does. Values
//! are taken as written; a value that CSS would reject, or that is not
//! understood, leaves the declaration out.

mod color;
mod parse;
mod shorthands;
#[cfg(test)]
mod tests;
mod types;

pub use color::{css_hex, parse_color};
pub use parse::parse_value;
pub use types::{
    Align, Background, BorderStyle, Cursor, Display, FlexDirection, FlexWrap, FontFamily, ImageFit,
    Length, LineHeight, ListStyle, Longhand, Overflow, Position, Property, Shadow, TextAlign,
    TextDecoration,
};
#[cfg(test)]
use types::{Invalid, Parsed, Side};

type Fail = ();
