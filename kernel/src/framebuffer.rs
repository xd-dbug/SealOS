use crate::ansi::{Action, Parser};
use crate::color::{BLACK, Color, WHITE, from_ansi, mix};
use bootloader_api::info::{FrameBuffer, FrameBufferInfo, PixelFormat};
use conquer_once::spin::OnceCell;
use core::fmt;
use noto_sans_mono_bitmap::{get_raster, get_raster_width, FontWeight, RasterHeight};
use spin::Mutex;

const FONT_WEIGHT: FontWeight = FontWeight::Regular;
const CHAR_RASTER_HEIGHT: RasterHeight = RasterHeight::Size16;
const CHAR_HEIGHT: usize = CHAR_RASTER_HEIGHT.val();
const CHAR_WIDTH: usize = get_raster_width(FONT_WEIGHT, CHAR_RASTER_HEIGHT);

static WRITER: OnceCell<Mutex<Writer>> = OnceCell::uninit();

/// Software text console over the pixel framebuffer. Cursor position is in
/// pixels, not character cells, since glyph size comes from the font constants
/// above rather than a fixed grid.
pub struct Writer {
    buffer: &'static mut [u8],
    info: FrameBufferInfo,
    x: usize,
    y: usize,
    /// Kept between writes, because a program may send one colour sequence in
    /// several `SYS_WRITE`s.
    parser: Parser,
    /// What text is drawn in, until a sequence changes it.
    color: Color,
}

/// `color` in the byte order of `format`. A greyscale screen uses only the
/// first byte.
fn pixel_bytes(format: PixelFormat, color: Color) -> [u8; 3] {
    let Color { r, g, b } = color;
    match format {
        PixelFormat::Rgb => [r, g, b],
        PixelFormat::Bgr => [b, g, r],
        // `U8` is one grey byte per pixel, and a layout we don't know gets
        // the same grey in every byte. The weights are how bright each
        // channel looks (green most, blue least); they add up to 14, so grey
        // stays exactly itself. u16 because the sum reaches 14 * 255.
        _ => [((3 * r as u16 + 10 * g as u16 + b as u16) / 14) as u8; 3],
    }
}

impl Writer {
    /// Writes one pixel, already in the buffer's byte order (`pixel_bytes`).
    /// Out-of-bounds is a no-op.
    ///
    /// Plain stores, not `copy_from_slice`: the kernel is built unoptimized,
    /// where that is several calls and a `memcpy` for three bytes, and made
    /// all text about three times slower to draw (with interrupts off).
    fn write_pixel(&mut self, x: usize, y: usize, bytes: [u8; 3]) {
        if x >= self.info.width || y >= self.info.height {
            return;
        }
        let start = (y * self.info.stride + x) * self.info.bytes_per_pixel;
        let pixel = &mut self.buffer[start..start + self.info.bytes_per_pixel];
        pixel[0] = bytes[0];
        if pixel.len() >= 3 {
            pixel[1] = bytes[1];
            pixel[2] = bytes[2];
        }
    }

    /// Blanks the whole framebuffer and resets the cursor to the top row.
    /// Only `init` and the test hook `clear` use it now: running out of rows
    /// scrolls instead.
    fn clear(&mut self) {
        self.buffer.fill(0);
        self.y = 0;
    }

    /// Whole text rows that fit on the screen. Any pixel rows left below the
    /// last one (`height % CHAR_HEIGHT`) are never drawn on and stay blank.
    fn rows(&self) -> usize {
        self.info.height / CHAR_HEIGHT
    }

    /// Bytes in one text row: `CHAR_HEIGHT` pixel rows of `stride` pixels.
    fn row_bytes(&self) -> usize {
        CHAR_HEIGHT * self.info.stride * self.info.bytes_per_pixel
    }

    /// The framebuffer bytes of text row `row`, if it is on screen.
    fn row(&self, row: usize) -> Option<&[u8]> {
        let start = row.checked_mul(self.row_bytes())?;
        self.buffer.get(start..start + self.row_bytes())
    }

    /// Advances to the next line. On the last row there is no next one, so
    /// the screen scrolls up by a line and the cursor stays on the last row.
    fn newline(&mut self) {
        self.x = 0;
        if self.y / CHAR_HEIGHT + 1 < self.rows() {
            self.y += CHAR_HEIGHT;
        } else {
            self.scroll_up();
        }
    }

    /// Moves every text row up one and blanks the bottom one, so the oldest
    /// line falls off the top (design-review item 40: it used to clear the
    /// whole screen, taking the shell session with it).
    ///
    /// Cost: this copies the framebuffer within itself, and `_print` holds
    /// interrupts off while it runs, so every scroll is one IF=0 section of
    /// `(rows - 1) * row_bytes` bytes read and written. At QEMU's 1280x800,
    /// 4 bytes a pixel, that is 49 rows of 80 KiB, about 3.8 MiB per line,
    /// measured at about 0.8 ms under TCG (200 scrolls in 16 ticks; `rep
    /// movsq` from `compiler_builtins`' `memmove`). That is under a tenth of
    /// a 10 ms tick, so one scroll delays the timer and keys without losing
    /// them (the PIC keeps one pending request per line), but a single write
    /// that scrolls a dozen lines spans more than a tick and loses one. The alternatives were worse
    /// trades here: a pixel back buffer doesn't fit the 100 KiB heap, a
    /// text-cell grid redrawn on every scroll writes as many bytes *and*
    /// re-rasterizes every glyph, and scrolling several lines at once only
    /// spreads the same cost while moving text the user is still reading.
    ///
    /// On real hardware, reading the framebuffer can be far slower than
    /// writing it: it is usually mapped write-combining, so every read is an
    /// uncached bus round trip, while writes are batched. There a cell grid
    /// (writes only) would likely win, and should replace this if the kernel
    /// ever runs on a real GPU's framebuffer.
    fn scroll_up(&mut self) {
        let row_bytes = self.row_bytes();
        // Clamped so a framebuffer shorter than one glyph can't index past
        // the buffer (it then has one, clipped, row that is simply blanked).
        let used = (self.rows().max(1) * row_bytes).min(self.buffer.len());
        let last_row = used.saturating_sub(row_bytes);
        self.buffer.copy_within(row_bytes.min(used)..used, 0);
        self.buffer[last_row..used].fill(0);
    }

    /// Moves the cursor back one glyph without drawing, like a terminal's
    /// BS: erasing is the writer's job (`"\x08 \x08"`: back, blank, back).
    ///
    /// At column 0 it stays put, as a VT100 does. Wrapping to the end of the
    /// previous line would need to know where that line's text ended, which
    /// isn't recorded, and would let a program back up into output above its
    /// own line. The cost: a typed line long enough to wrap can't be erased
    /// back across the wrap.
    fn backspace(&mut self) {
        self.x = self.x.saturating_sub(CHAR_WIDTH);
    }

    /// Cursor position in character cells, `(column, row)`.
    fn cursor(&self) -> (usize, usize) {
        (self.x / CHAR_WIDTH, self.y / CHAR_HEIGHT)
    }

    /// Takes one character of output: text is drawn, and a colour sequence
    /// changes `color` without drawing anything. An unsupported colour code
    /// is ignored.
    pub fn write_char(&mut self, c: char) {
        match self.parser.feed(c) {
            Action::Draw(c) => self.draw_char(c),
            Action::Nothing => {}
            Action::SetColor(code) => {
                if let Some(color) = from_ansi(code) {
                    self.color = color;
                }
            }
        }
    }

    /// Renders one character's glyph at the cursor, wrapping/advancing as needed.
    fn draw_char(&mut self, c: char) {
        match c {
            '\n' => self.newline(),
            '\r' => {}
            '\x08' => self.backspace(),
            c => {
                if self.x + CHAR_WIDTH > self.info.width {
                    self.newline();
                }
                let glyph = get_raster(c, FONT_WEIGHT, CHAR_RASTER_HEIGHT)
                    .unwrap_or_else(|| get_raster('?', FONT_WEIGHT, CHAR_RASTER_HEIGHT).unwrap());
                // Most of a glyph's pixels are all background or all text, so
                // those two are worked out once, and only its edges are mixed.
                let format = self.info.pixel_format;
                let background = pixel_bytes(format, BLACK);
                let solid = pixel_bytes(format, self.color);
                for (row_i, row) in glyph.raster().iter().enumerate() {
                    for (col_i, intensity) in row.iter().enumerate() {
                        let bytes = match *intensity {
                            0 => background,
                            u8::MAX => solid,
                            edge => pixel_bytes(format, mix(self.color, BLACK, edge)),
                        };
                        self.write_pixel(self.x + col_i, self.y + row_i, bytes);
                    }
                }
                self.x += CHAR_WIDTH;
            }
        }
    }
}

impl fmt::Write for Writer {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for c in s.chars() {
            self.write_char(c);
        }
        Ok(())
    }
}

/// Sets up the global `WRITER` from the bootloader-provided framebuffer.
/// Must be called exactly once, before any `print!`/`println!`.
pub fn init(framebuffer: &'static mut FrameBuffer) {
    let info = framebuffer.info();
    let buffer = framebuffer.buffer_mut();
    let mut writer = Writer {
        buffer,
        info,
        x: 0,
        y: 0,
        parser: Parser::new(),
        color: WHITE,
    };
    writer.clear();
    WRITER.init_once(|| Mutex::new(writer));
}

/// Backing function for the `print!`/`println!` macros. Silently drops
/// output if `init` hasn't run yet, since there's nowhere to write it.
///
/// Runs with interrupts disabled: exception handlers (`#BP`, `#PF`, `#GP`)
/// call `print!` too, and since `WRITER`'s spinlock isn't reentrant, one
/// arriving while this function already holds the lock would deadlock the
/// handler against the code it interrupted. The keyboard ISR used to echo
/// through here as well; it no longer prints, but the rule stays for the
/// handlers that do. `SYS_WRITE` (syscall context, IF=1) comes through this
/// same function, so it inherits the guard.
#[doc(hidden)]
pub fn _print(args: fmt::Arguments) {
    use fmt::Write;
    use x86_64::instructions::interrupts::without_interrupts;

    if let Some(writer) = WRITER.get() {
        without_interrupts(|| {
            writer.lock().write_fmt(args).ok();
        });
    }
}

/// Blanks the screen and puts the cursor back at the top left. Nothing in
/// the kernel clears the console any more (it scrolls); this is for tests
/// that need a known starting point, like `input::clear`.
pub fn clear() {
    use x86_64::instructions::interrupts::without_interrupts;

    if let Some(writer) = WRITER.get() {
        without_interrupts(|| {
            let mut writer = writer.lock();
            writer.clear();
            writer.x = 0;
        });
    }
}

/// Back to white text, and out of any half-sent colour sequence. For when a
/// program ends: it may have been killed in the middle of either, and the
/// next text on the screen isn't its own. Without the parser's reset, `ESC[3`
/// followed by the kernel's `shell was ended` would lose the `s`.
pub fn reset_color() {
    use x86_64::instructions::interrupts::without_interrupts;

    if let Some(writer) = WRITER.get() {
        without_interrupts(|| {
            let mut writer = writer.lock();
            writer.color = WHITE;
            writer.parser = Parser::new();
        });
    }
}

/// Where the next glyph will be drawn, as `(column, row)` in character cells;
/// `None` before `init`. Exists so tests can check cursor movement (text,
/// newline, backspace) without comparing pixels.
pub fn cursor() -> Option<(usize, usize)> {
    use x86_64::instructions::interrupts::without_interrupts;

    WRITER.get().map(|writer| without_interrupts(|| writer.lock().cursor()))
}

/// Character cells per line, for the same tests; `None` before `init`.
pub fn columns() -> Option<usize> {
    use x86_64::instructions::interrupts::without_interrupts;

    WRITER.get().map(|writer| without_interrupts(|| writer.lock().info.width / CHAR_WIDTH))
}

/// The framebuffer's size in pixels, `(width, height)`, for `SYS_SYSINFO`;
/// `None` before `init`.
pub fn resolution() -> Option<(usize, usize)> {
    use x86_64::instructions::interrupts::without_interrupts;

    WRITER.get().map(|writer| {
        without_interrupts(|| {
            let writer = writer.lock();
            (writer.info.width, writer.info.height)
        })
    })
}

/// Text rows on the screen, for the same tests; `None` before `init`.
pub fn rows() -> Option<usize> {
    use x86_64::instructions::interrupts::without_interrupts;

    WRITER.get().map(|writer| without_interrupts(|| writer.lock().rows()))
}

/// A hash of text row `row`'s pixels (FNV-1a over its bytes), or `None`
/// before `init` or past the last row. Lets the scrolling test check that a
/// row's content moved up intact by comparing fingerprints, without copying
/// 80 KiB rows anywhere.
pub fn row_fingerprint(row: usize) -> Option<u64> {
    use x86_64::instructions::interrupts::without_interrupts;

    WRITER.get().and_then(|writer| {
        without_interrupts(|| {
            writer.lock().row(row).map(|bytes| {
                bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash: u64, &byte| {
                    (hash ^ byte as u64).wrapping_mul(0x0100_0000_01b3)
                })
            })
        })
    })
}

/// Whether text row `row` is entirely background, or `None` as for
/// `row_fingerprint`.
pub fn row_is_blank(row: usize) -> Option<bool> {
    use x86_64::instructions::interrupts::without_interrupts;

    WRITER.get().and_then(|writer| {
        without_interrupts(|| writer.lock().row(row).map(|bytes| bytes.iter().all(|&b| b == 0)))
    })
}

/// Whether any pixel of text row `row` is exactly `color`, or `None` as for
/// `row_fingerprint`. A letter's strokes have pixels it covers completely,
/// and those are exactly the colour it was drawn in.
pub fn row_has_color(row: usize, color: Color) -> Option<bool> {
    use x86_64::instructions::interrupts::without_interrupts;

    WRITER.get().and_then(|writer| {
        without_interrupts(|| {
            let writer = writer.lock();
            let bytes = pixel_bytes(writer.info.pixel_format, color);
            let used = writer.info.bytes_per_pixel.min(bytes.len());
            writer.row(row).map(|pixels| {
                pixels.chunks_exact(writer.info.bytes_per_pixel).any(|pixel| pixel[..used] == bytes[..used])
            })
        })
    })
}

/// Prints to the framebuffer console; a no-op until `framebuffer::init` runs.
#[macro_export]
macro_rules! print {
    ($($arg:tt)*) => ($crate::framebuffer::_print(format_args!($($arg)*)));
}

/// Like `print!`, appending a newline.
#[macro_export]
macro_rules! println {
    () => ($crate::print!("\n"));
    ($($arg:tt)*) => ($crate::print!("{}\n", format_args!($($arg)*)));
}

#[test_case]
fn test_println_simple() {
    println!("test_println_simple output");
}

#[test_case]
fn test_println_many() {
    for _ in 0..200 {
        println!("test_println_many output");
    }
}