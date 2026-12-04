//! GUI milestone 1: the clipped drawing primitives (`kernel/src/draw.rs`),
//! tested on the host. The kernel crate builds only for seal_os, so this
//! includes the module's source directly, as `shell_line.rs` does `line.rs`.
//! `color` and `font` are declared at this crate's root because `draw.rs`
//! reaches them as `crate::color` and `crate::font`, the same paths they have
//! inside the kernel.

#[path = "../kernel/src/color.rs"]
mod color;

#[path = "../kernel/src/font.rs"]
mod font;

#[path = "../kernel/src/draw.rs"]
mod draw;

use color::{BLACK, Color, WHITE, blend};
use draw::{ChannelOrder, Layout, Rect, Surface};
use font::{CHAR_HEIGHT, CHAR_WIDTH, glyph};

/// Pixels of padding after every line of a `Canvas`. Not zero, so code that
/// mixes up `stride` and `width` draws a slanted picture instead of passing.
const PADDING: usize = 3;

/// What the buffer holds before anything is drawn. No byte of `INK` or `PAPER`
/// equals it, nor does any blend of the two, so a byte that was written always
/// shows.
const UNTOUCHED: u8 = 0xee;
const INK: Color = Color { r: 1, g: 2, b: 3 };
const PAPER: Color = Color { r: 200, g: 100, b: 50 };

/// A small surface that can be compared as a picture.
struct Canvas {
    buffer: Vec<u8>,
    layout: Layout,
}

impl Canvas {
    fn new(width: usize, height: usize, bytes_per_pixel: usize) -> Self {
        let stride = width + PADDING;
        Canvas {
            buffer: vec![UNTOUCHED; stride * height * bytes_per_pixel],
            layout: Layout { width, height, stride, bytes_per_pixel, order: ChannelOrder::Rgb },
        }
    }

    fn surface(&mut self) -> Surface<'_> {
        Surface::new(&mut self.buffer, self.layout).expect("valid layout")
    }

    /// One string per line, `#` where `INK` was drawn and `.` where nothing
    /// was. Panics on a half-written pixel or a write into the padding.
    fn picture(&self) -> Vec<String> {
        let Layout { width, stride, bytes_per_pixel, order, .. } = self.layout;
        let ink = &order.encode(INK)[..bytes_per_pixel];
        let untouched = &[UNTOUCHED; 4][..bytes_per_pixel];
        self.buffer
            .chunks(stride * bytes_per_pixel)
            .map(|line| {
                let (pixels, padding) = line.split_at(width * bytes_per_pixel);
                assert!(padding.iter().all(|&b| b == UNTOUCHED), "drew into the padding");
                pixels
                    .chunks(bytes_per_pixel)
                    .map(|pixel| match pixel {
                        p if p == ink => '#',
                        p if p == untouched => '.',
                        p => panic!("half-written pixel {p:?}"),
                    })
                    .collect()
            })
            .collect()
    }
}

/// The slow, obviously correct definition the fast code is checked against.
fn contains(rect: Rect, x: i64, y: i64) -> bool {
    let (left, top) = (rect.x as i64, rect.y as i64);
    (left..left + rect.width as i64).contains(&x) && (top..top + rect.height as i64).contains(&y)
}

/// Every rectangle with a position in -3..8 and a size in 0..7: inside, across
/// each edge and corner of the 5x4 canvas the tests use, and wholly outside.
fn small_rects() -> impl Iterator<Item = Rect> {
    (-3..8).flat_map(|x| {
        (-3..8).flat_map(move |y| (0..7).flat_map(move |w| (0..7).map(move |h| Rect::new(x, y, w, h))))
    })
}

/// The picture a 5x4 canvas should show if exactly the pixels `inked` accepts are drawn.
fn expected(inked: impl Fn(i64, i64) -> bool) -> Vec<String> {
    (0..4).map(|y| (0..5).map(|x| if inked(x, y) { '#' } else { '.' }).collect()).collect()
}

#[test]
fn intersect_cuts_a_rectangle_hanging_off_two_edges() {
    let surface = Rect::new(0, 0, 10, 8);
    assert_eq!(Rect::new(-3, 2, 6, 20).intersect(surface), Some(Rect::new(0, 2, 3, 6)));
}

#[test]
fn intersect_of_rectangles_that_miss_is_none() {
    let surface = Rect::new(0, 0, 10, 8);
    // Wholly past each edge in turn. The first is the one whose width would
    // come out as 10 - 12.
    for off in [
        Rect::new(12, 1, 4, 4),
        Rect::new(-6, 1, 4, 4),
        Rect::new(1, 12, 4, 4),
        Rect::new(1, -6, 4, 4),
    ] {
        assert_eq!(off.intersect(surface), None, "{off:?}");
    }
}

#[test]
fn rectangles_that_only_touch_share_no_pixel() {
    let a = Rect::new(0, 0, 4, 4);
    assert_eq!(a.intersect(Rect::new(4, 0, 4, 4)), None);
    assert_eq!(a.intersect(Rect::new(0, 4, 4, 4)), None);
    assert_eq!(a.intersect(Rect::new(3, 3, 4, 4)), Some(Rect::new(3, 3, 1, 1)));
}

#[test]
fn intersect_agrees_with_testing_every_pixel() {
    let bounds = Rect::new(0, 0, 5, 4);
    for rect in small_rects() {
        let overlap = rect.intersect(bounds);
        assert_eq!(overlap, bounds.intersect(rect), "order matters for {rect:?}");
        for y in -4..15 {
            for x in -4..15 {
                let both = contains(rect, x, y) && contains(bounds, x, y);
                assert_eq!(overlap.is_some_and(|o| contains(o, x, y)), both, "{rect:?} at {x},{y}");
            }
        }
    }
}

#[test]
fn intersect_survives_the_largest_values() {
    let surface = Rect::new(0, 0, 10, 8);
    let everything = Rect::new(i32::MIN, i32::MIN, u32::MAX, u32::MAX);
    assert_eq!(everything.intersect(surface), Some(surface));
    assert_eq!(everything.intersect(everything), Some(everything));
    assert_eq!(Rect::new(i32::MAX, i32::MAX, u32::MAX, u32::MAX).intersect(surface), None);
}

#[test]
fn fill_draws_only_the_visible_part() {
    let mut canvas = Canvas::new(5, 4, 4);
    canvas.surface().fill_rect(Rect::new(-2, 1, 4, 2), INK);
    assert_eq!(canvas.picture(), [".....", "##...", "##...", "....."]);
}

#[test]
fn fill_agrees_with_testing_every_pixel_at_every_pixel_size() {
    for bytes_per_pixel in 1..=4 {
        for rect in small_rects() {
            let mut canvas = Canvas::new(5, 4, bytes_per_pixel);
            canvas.surface().fill_rect(rect, INK);
            let want = expected(|x, y| contains(rect, x, y));
            assert_eq!(canvas.picture(), want, "{rect:?} at {bytes_per_pixel} bytes a pixel");
        }
    }
}

/// `fill_rect` copies a fixed-size run of pixels along each row. These rows are
/// longer than one run at every pixel size and never a whole number of them, so
/// this covers the joins and the shorter last copy.
#[test]
fn fill_of_rows_longer_than_one_run_is_seamless() {
    for bytes_per_pixel in 1..=4 {
        let mut canvas = Canvas::new(1000, 2, bytes_per_pixel);
        canvas.surface().fill_rect(Rect::new(1, 0, 998, 1), INK);
        let want = [format!(".{}.", "#".repeat(998)), ".".repeat(1000)];
        assert_eq!(canvas.picture(), want, "{bytes_per_pixel} bytes a pixel");
    }
}

#[test]
fn border_leaves_the_middle_alone() {
    let mut canvas = Canvas::new(7, 6, 4);
    canvas.surface().draw_border(Rect::new(1, 1, 5, 4), 1, INK);
    assert_eq!(
        canvas.picture(),
        [".......", ".#####.", ".#...#.", ".#...#.", ".#####.", "......."]
    );
}

/// The border belongs to the window, not to the part of it that shows: one
/// hanging off the left and top has no left or top side on screen.
#[test]
fn border_of_a_rectangle_partly_off_screen_has_no_side_at_the_screen_edge() {
    let mut canvas = Canvas::new(5, 4, 4);
    canvas.surface().draw_border(Rect::new(-2, -2, 5, 5), 1, INK);
    assert_eq!(canvas.picture(), ["..#..", "..#..", "###..", "....."]);
}

#[test]
fn border_agrees_with_testing_every_pixel() {
    for thickness in 0..5 {
        for rect in small_rects() {
            let mut canvas = Canvas::new(5, 4, 4);
            canvas.surface().draw_border(rect, thickness, INK);
            // In the rectangle, and within `thickness` of one of its sides.
            let t = thickness as i64;
            let want = expected(|x, y| {
                let (from_left, from_top) = (x - rect.x as i64, y - rect.y as i64);
                let from_right = rect.width as i64 - 1 - from_left;
                let from_bottom = rect.height as i64 - 1 - from_top;
                contains(rect, x, y) && from_left.min(from_top).min(from_right).min(from_bottom) < t
            });
            assert_eq!(canvas.picture(), want, "{rect:?}, {thickness} thick");
        }
    }
}

#[test]
fn drawing_at_the_largest_values_does_not_panic() {
    let blank = expected(|_, _| false);
    for (x, y) in [(i32::MAX, 0), (0, i32::MAX), (i32::MAX, i32::MAX), (i32::MIN, i32::MIN)] {
        for size in [0, 1, u32::MAX] {
            for thickness in [0, 1, u32::MAX / 2, u32::MAX] {
                let mut canvas = Canvas::new(5, 4, 4);
                canvas.surface().draw_border(Rect::new(x, y, size, size), thickness, INK);
                // Only the one that starts at MIN and is MAX wide reaches the
                // canvas, and then only its inside unless the border is huge.
                if thickness <= 1 {
                    assert_eq!(canvas.picture(), blank, "{x},{y} size {size} thickness {thickness}");
                }
            }
        }
    }
}

/// Sized so that the far side's position, if it wrapped around instead of
/// stopping at `i32::MAX`, would come out as exactly 0: a stray line on screen.
#[test]
fn a_border_far_off_screen_does_not_wrap_back_onto_it() {
    let wraps_to_zero = (1 << 31) + 2;
    let mut canvas = Canvas::new(5, 4, 4);
    canvas.surface().draw_border(Rect::new(i32::MAX, 0, wraps_to_zero, 4), 1, INK);
    canvas.surface().draw_border(Rect::new(0, i32::MAX, 5, wraps_to_zero), 1, INK);
    assert_eq!(canvas.picture(), expected(|_, _| false));
}

#[test]
fn surface_refuses_a_layout_that_does_not_fit_its_buffer() {
    let layout = Layout { width: 5, height: 4, stride: 8, bytes_per_pixel: 4, order: ChannelOrder::Rgb };
    // Three whole lines, then a last one without its padding.
    let needed = (3 * 8 + 5) * 4;
    let mut buffer = vec![0; needed];
    assert!(Surface::new(&mut buffer, layout).is_some());
    assert!(Surface::new(&mut buffer[..needed - 1], layout).is_none());
}

#[test]
fn surface_refuses_impossible_layouts() {
    let good = Layout { width: 5, height: 4, stride: 8, bytes_per_pixel: 4, order: ChannelOrder::Rgb };
    let mut buffer = vec![0; 1024];
    for bad in [
        Layout { stride: 4, ..good },
        Layout { bytes_per_pixel: 0, ..good },
        Layout { bytes_per_pixel: 5, ..good },
        Layout { width: usize::MAX, stride: usize::MAX, ..good },
        Layout { height: i32::MAX as usize + 1, ..good },
        // Passes every check but the multiplication's.
        Layout { stride: usize::MAX, ..good },
    ] {
        assert!(Surface::new(&mut buffer, bad).is_none(), "{bad:?}");
    }
}

#[test]
fn an_empty_surface_can_be_drawn_on() {
    let layout = Layout { width: 0, height: 0, stride: 0, bytes_per_pixel: 4, order: ChannelOrder::Rgb };
    let mut surface = Surface::new(&mut [], layout).expect("an empty surface needs no bytes");
    surface.fill_rect(Rect::new(-5, -5, 10, 10), INK);
    surface.draw_border(Rect::new(-5, -5, 10, 10), 1, INK);
    surface.draw_text(Rect::new(-5, -5, 100, 100), "seal", INK, PAPER);
}

#[test]
fn encode_puts_each_channel_where_the_screen_expects_it() {
    let color = Color { r: 10, g: 20, b: 30 };
    assert_eq!(ChannelOrder::Rgb.encode(color), [10, 20, 30, 0]);
    assert_eq!(ChannelOrder::Bgr.encode(color), [30, 20, 10, 0]);
    // (3 * 10 + 10 * 20 + 30) / 14
    assert_eq!(ChannelOrder::Grey.encode(color), [18, 0, 0, 0]);
    for level in 0..=255 {
        let grey = Color { r: level, g: level, b: level };
        assert_eq!(ChannelOrder::Grey.encode(grey)[0], level);
    }
}

#[test]
fn blend_runs_from_the_background_to_the_text() {
    assert_eq!(blend(255, 40, 0), 40);
    assert_eq!(blend(255, 40, 255), 255);
    // White on a blue title bar (0, 0, 128): an edge pixel half covered is
    // between the two, not the grey 128 it would be on black.
    assert_eq!([0, 0, 128].map(|bg| blend(255, bg, 128)), [128, 128, 191]);
    // The channel can also get darker, where `text - bg` would be negative.
    assert_eq!(blend(0, 200, 128), 99);
}

/// `draw_glyph` slices rasters by `CHAR_WIDTH` and `CHAR_HEIGHT`, so one of
/// another size would be a kernel panic.
#[test]
fn every_glyph_fills_its_character_cell() {
    for c in '\0'..=char::MAX {
        let raster = glyph(c);
        assert_eq!(raster.len(), CHAR_HEIGHT, "{c:?}");
        assert!(raster.iter().all(|row| row.len() == CHAR_WIDTH), "{c:?}");
    }
}

/// Every byte of a canvas after `draw_text(area, text, INK, PAPER)`, worked out
/// one pixel at a time: which character is it in, and where in that character?
fn expected_text(layout: Layout, area: Rect, text: &str) -> Vec<u8> {
    let Layout { width, height, stride, bytes_per_pixel, order } = layout;
    let mut bytes = vec![UNTOUCHED; stride * height * bytes_per_pixel];
    for y in 0..height {
        for x in 0..width {
            let (from_left, from_top) = (x as i64 - area.x as i64, y as i64 - area.y as i64);
            if !contains(area, x as i64, y as i64) || from_top >= CHAR_HEIGHT as i64 {
                continue;
            }
            let (from_left, from_top) = (from_left as usize, from_top as usize);
            let Some(c) = text.chars().nth(from_left / CHAR_WIDTH) else {
                continue;
            };
            let intensity = glyph(c)[from_top][from_left % CHAR_WIDTH];
            let color = Color {
                r: blend(INK.r, PAPER.r, intensity),
                g: blend(INK.g, PAPER.g, intensity),
                b: blend(INK.b, PAPER.b, intensity),
            };
            let start = (y * stride + x) * bytes_per_pixel;
            bytes[start..start + bytes_per_pixel].copy_from_slice(&order.encode(color)[..bytes_per_pixel]);
        }
    }
    bytes
}

/// A canvas a little over two characters wide and one tall, with the text
/// starting before, on and after it and the area ending in every column and
/// many rows: each edge cuts through a letter somewhere in here. The letters
/// are lopsided, so a cut that shifts them shows.
#[test]
fn text_agrees_with_working_out_every_pixel() {
    let (width, height) = (2 * CHAR_WIDTH + 3, CHAR_HEIGHT + 4);
    for x in -(2 * CHAR_WIDTH as i32 + 1)..=width as i32 {
        for y in -(CHAR_HEIGHT as i32)..=height as i32 {
            for area_width in 0..=3 * CHAR_WIDTH as u32 + 1 {
                for area_height in [0, 1, 7, CHAR_HEIGHT as u32, CHAR_HEIGHT as u32 + 5] {
                    let area = Rect::new(x, y, area_width, area_height);
                    let mut canvas = Canvas::new(width, height, 4);
                    canvas.surface().draw_text(area, "RgF", INK, PAPER);
                    assert!(canvas.buffer == expected_text(canvas.layout, area, "RgF"), "{area:?}");
                }
            }
        }
    }
}

#[test]
fn text_uses_the_surfaces_channel_order_and_pixel_size() {
    let area = Rect::new(2, 1, 100, 100);
    for order in [ChannelOrder::Rgb, ChannelOrder::Bgr] {
        for bytes_per_pixel in [3, 4] {
            let mut canvas = Canvas::new(30, 20, bytes_per_pixel);
            canvas.layout.order = order;
            canvas.surface().draw_text(area, "Seal", INK, PAPER);
            let want = expected_text(canvas.layout, area, "Seal");
            assert!(canvas.buffer == want, "{order:?} at {bytes_per_pixel} bytes a pixel");
        }
    }
    // One grey byte. In black and white, blending encoded bytes is exact.
    let canvas_bounds = Rect::new(0, 0, CHAR_WIDTH as u32, CHAR_HEIGHT as u32);
    let mut canvas = Canvas::new(CHAR_WIDTH, CHAR_HEIGHT, 1);
    canvas.layout.order = ChannelOrder::Grey;
    canvas.surface().draw_text(canvas_bounds, "S", WHITE, BLACK);
    for (line, row) in canvas.buffer.chunks(CHAR_WIDTH + PADDING).zip(glyph('S')) {
        assert_eq!(&line[..CHAR_WIDTH], *row);
    }
}

#[test]
fn a_character_the_font_lacks_is_a_question_mark() {
    let draw = |text| {
        let mut canvas = Canvas::new(40, 20, 4);
        canvas.surface().draw_text(Rect::new(0, 0, 40, 20), text, INK, PAPER);
        canvas.buffer
    };
    assert_ne!(draw("a?b"), draw("a b"));
    // One character each, whatever their length in UTF-8, and no line break.
    for text in ["a\nb", "a\u{8}b", "a\u{2800}b"] {
        assert!(draw(text) == draw("a?b"), "{text:?}");
    }
}

#[test]
fn text_at_the_largest_values_does_not_panic_or_wrap_back() {
    let blank = expected(|_, _| false);
    for (x, y) in [(i32::MAX, 0), (i32::MAX - 1, 0), (0, i32::MAX), (i32::MIN, 0), (0, i32::MIN)] {
        let mut canvas = Canvas::new(5, 4, 4);
        canvas.surface().draw_text(Rect::new(x, y, u32::MAX, u32::MAX), "seal", INK, PAPER);
        assert_eq!(canvas.picture(), blank, "{x},{y}");
    }
}
