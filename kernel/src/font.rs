//! The one font the kernel draws with, shared by the console (`framebuffer.rs`)
//! and the GUI (`draw.rs`) so a character is the same size in both.
//!
//! No `crate::` paths: `tests/draw.rs` compiles this file for the host.

use noto_sans_mono_bitmap::{get_raster, get_raster_width, FontWeight, RasterHeight};

const WEIGHT: FontWeight = FontWeight::Regular;
const SIZE: RasterHeight = RasterHeight::Size16;

/// Pixels one character takes up, the same for every character.
pub const CHAR_HEIGHT: usize = SIZE.val();
pub const CHAR_WIDTH: usize = get_raster_width(WEIGHT, SIZE);

/// `c`'s picture: `CHAR_HEIGHT` rows of `CHAR_WIDTH` intensities (how much of
/// each pixel the glyph covers, see `color::blend`). A character the font
/// doesn't have, control characters included, comes out as `?`.
pub fn glyph(c: char) -> &'static [&'static [u8]] {
    get_raster(c, WEIGHT, SIZE)
        .unwrap_or_else(|| get_raster('?', WEIGHT, SIZE).unwrap())
        .raster()
}
