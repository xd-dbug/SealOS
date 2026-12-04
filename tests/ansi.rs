//! Colour on the console, the parts that need no screen: the sequence parser
//! (`kernel/src/ansi.rs`) and the colour table and mixing
//! (`kernel/src/color.rs`), compiled for the host with `#[path]`. What they
//! look like on the screen is checked by `kernel/tests/console.rs` and, down
//! to the byte order of a pixel, by `boot_image.rs`.

#[path = "../kernel/src/ansi.rs"]
mod ansi;
#[path = "../kernel/src/color.rs"]
mod color;

use ansi::{Action, Action::*, Parser};
use color::{BLACK, Color, WHITE, blend, from_ansi, mix};

/// What `text` makes the console do, without the characters that do nothing.
fn run(text: &str) -> Vec<Action> {
    let mut parser = Parser::new();
    text.chars().map(|c| parser.feed(c)).filter(|action| *action != Nothing).collect()
}

/// Nothing outside a sequence is special, its own characters included.
#[test]
fn ordinary_text_is_drawn() {
    assert_eq!(run("3[m\n\x08"), [Draw('3'), Draw('['), Draw('m'), Draw('\n'), Draw('\x08')]);
}

#[test]
fn a_sequence_sets_the_color_and_draws_nothing() {
    assert_eq!(run("\x1b[33mOS\x1b[0m"), [SetColor(33), Draw('O'), Draw('S'), SetColor(0)]);
    // No number means 0, as on a real terminal.
    assert_eq!(run("\x1b[mA"), [SetColor(0), Draw('A')]);
}

#[test]
fn every_number_is_read_digit_by_digit() {
    for code in 0..=999 {
        assert_eq!(run(&format!("\x1b[{code}m")), [SetColor(code)]);
    }
}

/// The text after a broken sequence must be drawn, or one would blank
/// everything printed after it.
#[test]
fn a_broken_sequence_is_swallowed_and_text_goes_on() {
    assert_eq!(run("\x1bxA"), [Draw('A')]);
    assert_eq!(run("\x1b[3xA"), [Draw('A')]);
    // Two numbers aren't supported: it breaks at the `;`, and the rest shows.
    assert_eq!(run("\x1b[1;3m"), [Draw('3'), Draw('m')]);
}

/// A program killed halfway through a sequence must not break the next one.
#[test]
fn escape_always_starts_a_new_sequence() {
    assert_eq!(run("\x1b\x1b[33mA"), [SetColor(33), Draw('A')]);
    assert_eq!(run("\x1b[3\x1b[0mA"), [SetColor(0), Draw('A')]);
    assert_eq!(run("\x1b[3x\x1b[1m"), [SetColor(1)], "the old number carried over");
}

/// The program picks how many digits to send. Wrapping would turn 65569 into
/// 33, and an unchecked multiply would panic the kernel.
#[test]
fn a_huge_number_stops_at_the_maximum() {
    assert_eq!(run("\x1b[65569mA"), [SetColor(u16::MAX), Draw('A')]);
    assert_eq!(run(&format!("\x1b[{}mA", "9".repeat(500))), [SetColor(u16::MAX), Draw('A')]);
    assert_eq!(from_ansi(u16::MAX), None);
}

#[test]
fn only_reset_and_the_six_colors_are_supported() {
    assert_eq!(from_ansi(0), Some(WHITE));
    let colors: Vec<Color> = (31..=36).map(|code| from_ansi(code).unwrap()).collect();
    for (i, color) in colors.iter().enumerate() {
        assert!(!colors[..i].contains(color) && ![WHITE, BLACK].contains(color), "{color:?} isn't distinct");
    }
    for code in (1..=30).chain(37..=u16::MAX) {
        assert_eq!(from_ansi(code), None, "{code}");
    }
}

/// Every input, against the same formula in a type it can't overflow.
#[test]
fn blend_is_exact_for_every_input() {
    for text in 0..=255u8 {
        for bg in 0..=255u8 {
            for intensity in 0..=255u8 {
                let (t, b, i) = (text as u32, bg as u32, intensity as u32);
                let expected = ((t * i + b * (255 - i)) / 255) as u8;
                assert_eq!(blend(text, bg, intensity), expected, "blend({text}, {bg}, {intensity})");
            }
        }
    }
}

/// `Writer::draw_char` skips `mix` at both ends, which is only right if these
/// are exactly the two colours.
#[test]
fn mix_is_exact_at_both_ends_and_keeps_white_text_grey() {
    let (text, bg) = (Color { r: 255, g: 128, b: 0 }, Color { r: 10, g: 20, b: 30 });
    assert_eq!(mix(text, bg, 255), text);
    assert_eq!(mix(text, bg, 0), bg);
    assert_eq!(mix(text, BLACK, 128), Color { r: 128, g: 64, b: 0 });
    for i in 0..=255 {
        assert_eq!(mix(WHITE, BLACK, i), Color { r: i, g: i, b: i });
    }
}
