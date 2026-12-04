//! Colours for the console: mixing text with its background, and the colour
//! codes programs send. `core` only, with no `crate::` paths, so the host
//! tests can include it with `#[path]`.

/// One channel of a glyph pixel: `text` over `bg`, by how much the glyph covers it.
pub fn blend(text: u8, bg: u8, intensity: u8) -> u8 {
    let text = text as u16;
    let intensity = intensity as u16;
    let bg = bg as u16;

    let out = (text * intensity + bg * (255 - intensity)) / 255;
    out as u8
}

/// `blend` for all three channels.
pub fn mix(text: Color, bg: Color, intensity: u8) -> Color {
    Color {
        r: blend(text.r, bg.r, intensity),
        g: blend(text.g, bg.g, intensity),
        b: blend(text.b, bg.b, intensity),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

pub const BLACK: Color = Color { r: 0, g: 0, b: 0 };
pub const WHITE: Color = Color { r: 255, g: 255, b: 255 };

/// The text colour for an ANSI colour code, or `None` for a code we don't
/// support. The shades are lighter than pure red, blue and so on, which are
/// hard to read on black.
pub fn from_ansi(code: u16) -> Option<Color> {
    match code {
        0 => Some(WHITE),                              // reset
        31 => Some(Color { r: 255, g: 85, b: 85 }),    // red
        32 => Some(Color { r: 85, g: 255, b: 85 }),    // green
        33 => Some(Color { r: 255, g: 225, b: 85 }),   // yellow
        34 => Some(Color { r: 85, g: 85, b: 255 }),    // blue
        35 => Some(Color { r: 255, g: 85, b: 255 }),   // magenta
        36 => Some(Color { r: 85, g: 255, b: 255 }),   // cyan
        _ => None,
    }
}
