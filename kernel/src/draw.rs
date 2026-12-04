//! Clipped drawing primitives for the GUI: filled rectangles and borders.
//!
//! They draw into a `Surface`, a borrowed byte slice plus its layout, not into
//! the global framebuffer, so this module decides nothing about who owns the
//! screen or which lock guards it, and the same code can draw on the
//! framebuffer, a back buffer or a test's array.
//!
//! `core` only, with no `crate::` paths: `tests/draw.rs` at the repo root
//! compiles this file for the host with `#[path]`.

/// A rectangle in pixels: `x`/`y` is its top-left corner, `y` grows downwards.
///
/// The position is signed because a window dragged partly off the left or top
/// edge has a negative one. The size is unsigned: a negative size means nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, width: u32, height: u32) -> Self {
        Rect { x, y, width, height }
    }

    /// One past the last column. `i64`, because `x + width` of two valid
    /// fields can overflow both `i32` and `u32`.
    fn right(&self) -> i64 {
        self.x as i64 + self.width as i64
    }

    /// One past the last row; `i64` for the same reason as `right`.
    fn bottom(&self) -> i64 {
        self.y as i64 + self.height as i64
    }

    /// The area in both rectangles, or `None` if they share no pixel.
    ///
    /// The emptiness check has to come before the subtraction: for rectangles
    /// that miss each other, `right - left` is negative, and as a `u32` would
    /// be a width of about four billion.
    pub fn intersect(&self, other: Rect) -> Option<Rect> {
        let left = self.x.max(other.x);
        let top = self.y.max(other.y);
        let right = self.right().min(other.right());
        let bottom = self.bottom().min(other.bottom());
        if right <= left as i64 || bottom <= top as i64 {
            return None;
        }
        // Neither cast can truncate: the overlap is no larger than either input.
        Some(Rect {
            x: left,
            y: top,
            width: (right - left as i64) as u32,
            height: (bottom - top as i64) as u32,
        })
    }
}

/// Largest pixel a `Surface` accepts. UEFI framebuffers use 4 bytes.
pub const MAX_BYTES_PER_PIXEL: usize = 4;

/// Size of the run of pixels `fill_rect` copies from. Divisible by every pixel
/// size up to `MAX_BYTES_PER_PIXEL`, so a run never ends inside a pixel, and
/// small enough for a 10 KiB task stack.
const RUN_BYTES: usize = 768;

/// One pixel as the surface stores it, already in its channel order. Only the
/// first `bytes_per_pixel` bytes are written. An array rather than a slice, so
/// a pixel of the wrong length can't be passed at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pixel(pub [u8; MAX_BYTES_PER_PIXEL]);

/// How a surface's bytes are arranged. The names and units match the
/// bootloader's `FrameBufferInfo`: `stride` is in pixels, not bytes, and can be
/// larger than `width`, leaving padding at the end of every line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    pub width: usize,
    pub height: usize,
    pub stride: usize,
    pub bytes_per_pixel: usize,
}

impl Layout {
    /// Bytes from the first pixel to the end of the last one, or `None` for a
    /// layout no surface can have. The last line's padding isn't counted:
    /// nothing draws there, so a buffer may stop short of it.
    fn byte_len(&self) -> Option<usize> {
        let Layout { width, height, stride, bytes_per_pixel } = *self;
        // `Rect` coordinates are `i32`, so every pixel must have one.
        let addressable = width <= i32::MAX as usize && height <= i32::MAX as usize;
        if !addressable || stride < width || !(1..=MAX_BYTES_PER_PIXEL).contains(&bytes_per_pixel) {
            return None;
        }
        if width == 0 || height == 0 {
            return Some(0);
        }
        (height - 1)
            .checked_mul(stride)?
            .checked_add(width)?
            .checked_mul(bytes_per_pixel)
    }
}

/// Something to draw on. Every primitive clips to it, so drawing partly or
/// wholly outside is allowed and can't panic.
pub struct Surface<'a> {
    buffer: &'a mut [u8],
    layout: Layout,
}

impl<'a> Surface<'a> {
    /// `None` if the layout is impossible or `buffer` is too short for it.
    /// Checked once here so that the drawing code can index without checking
    /// again: a clipped rectangle is always inside the buffer.
    pub fn new(buffer: &'a mut [u8], layout: Layout) -> Option<Self> {
        if buffer.len() < layout.byte_len()? {
            return None;
        }
        Some(Surface { buffer, layout })
    }

    /// The whole surface as a rectangle, which is what drawing clips to.
    pub fn bounds(&self) -> Rect {
        // `Layout::byte_len` refused anything past `i32::MAX`.
        Rect::new(0, 0, self.layout.width as u32, self.layout.height as u32)
    }

    /// Fills the part of `rect` that is on the surface.
    ///
    /// It clips the rectangle once instead of testing each pixel as
    /// `framebuffer::Writer::write_pixel` does: a 1280x800 background is a
    /// million pixels, and would be a million identical checks.
    ///
    /// It then copies a prepared run of pixels along each row instead of
    /// storing them one at a time. The kernel is built unoptimized, where a
    /// per-pixel loop took 263 ms for that background under TCG and this takes
    /// 8 ms: `copy_from_slice` is one `memcpy`, a `rep movsq`. The run is on
    /// the stack, not the row above, because reading a real GPU's framebuffer
    /// is slow (see `framebuffer::Writer::scroll_up`).
    pub fn fill_rect(&mut self, rect: Rect, pixel: Pixel) {
        let Some(visible) = rect.intersect(self.bounds()) else {
            return;
        };
        let Layout { stride, bytes_per_pixel, .. } = self.layout;
        // Clipped to `bounds`, so neither coordinate is negative any more.
        let (left, top) = (visible.x as usize, visible.y as usize);
        let row_bytes = visible.width as usize * bytes_per_pixel;

        let mut run = [0; RUN_BYTES];
        let run = &mut run[..row_bytes.min(RUN_BYTES)];
        for bytes in run.chunks_exact_mut(bytes_per_pixel) {
            bytes.copy_from_slice(&pixel.0[..bytes_per_pixel]);
        }

        for y in top..top + visible.height as usize {
            let start = (y * stride + left) * bytes_per_pixel;
            for part in self.buffer[start..start + row_bytes].chunks_mut(RUN_BYTES) {
                part.copy_from_slice(&run[..part.len()]);
            }
        }
    }

    /// Draws a border `thickness` pixels wide just inside `rect`'s edges,
    /// leaving the middle alone. Too thick for the rectangle fills it.
    ///
    /// The four sides are placed from the *unclipped* rectangle and clipped one
    /// by one. Clipping first would move a window's missing edge onto the edge
    /// of the screen, as if the window ended there.
    pub fn draw_border(&mut self, rect: Rect, thickness: u32, pixel: Pixel) {
        let Rect { x, y, width, height } = rect;
        if thickness.saturating_mul(2) >= width.min(height) {
            self.fill_rect(rect, pixel);
            return;
        }
        // Saturating can't draw a side in the wrong place: it stops at
        // `i32::MAX`, which is past the last pixel of any surface.
        let right = x.saturating_add_unsigned(width - thickness);
        let bottom = y.saturating_add_unsigned(height - thickness);
        // Top and bottom take the corners, so no pixel is written twice.
        let side_top = y.saturating_add_unsigned(thickness);
        let side_height = height - 2 * thickness;

        self.fill_rect(Rect::new(x, y, width, thickness), pixel);
        self.fill_rect(Rect::new(x, bottom, width, thickness), pixel);
        self.fill_rect(Rect::new(x, side_top, thickness, side_height), pixel);
        self.fill_rect(Rect::new(right, side_top, thickness, side_height), pixel);
    }
}
