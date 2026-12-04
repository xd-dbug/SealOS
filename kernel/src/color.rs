/// One channel of a glyph pixel: `text` over `bg`, by how much the glyph covers it.
pub fn blend(text: u8, bg: u8, intensity: u8) -> u8 {
    let text = text as u16;
    let intensity = intensity as u16;
    let bg = bg as u16;

    let out = (text * intensity + bg * (255 - intensity)) / 255;
    out as u8
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

pub const BLACK: Color = Color { r: 0, g: 0, b: 0 };
pub const WHITE: Color = Color { r: 255, g: 255, b: 255 };
