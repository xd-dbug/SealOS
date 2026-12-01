#![no_std]
#![no_main]
#![feature(custom_test_frameworks)]
#![test_runner(kernel::test_runner)]
#![reexport_test_harness_main = "test_main"]

//! #76: keys typed through the 8042 controller reach the input buffer through
//! the kernel's real IRQ1 handler, the last untested link between a key press
//! and `SYS_READ` (design-review item 43). `input_buffer.rs` starts at
//! `push_scancode`; here the handler's own read of port 0x60 and its EOI are
//! in the path too (see `common/ps2.rs` for how the controller is made to
//! raise IRQ1).
//!
//! Every scancode is its own interrupt (`keyboard_irqs`), and the helper only
//! sends the next byte once the handler has taken the last, so typing more
//! than one key also proves the EOI: without it the PIC never delivers a
//! second IRQ1 and the second byte times out as `NotDelivered`.
//!
//! Nothing else runs (preemption off, no other tasks), so the only reader of
//! the input buffer is the test.

#[path = "common/ps2.rs"]
mod ps2;

use bootloader_api::BootInfo;
use core::panic::PanicInfo;
use kernel::interrupts::keyboard_irqs;
use kernel::scheduler::set_preemption;
use kernel::{BOOTLOADER_CONFIG, input};
use ps2::{Ps2Error, send_scancode, tap, type_str};

fn test_kernel_main(boot_info: &'static mut BootInfo) -> ! {
    let physical_memory_offset = boot_info
        .physical_memory_offset
        .into_option()
        .expect("BOOTLOADER_CONFIG enables physical memory mapping");
    let memory_regions = &boot_info.memory_regions;
    if let Some(framebuffer) = boot_info.framebuffer.as_mut() {
        kernel::framebuffer::init(framebuffer);
    }
    kernel::init(physical_memory_offset, memory_regions);
    set_preemption(false);
    test_main();
    loop {}
}

bootloader_api::entry_point!(test_kernel_main, config = &BOOTLOADER_CONFIG);

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    kernel::test_panic_handler(info)
}

/// Everything in the input buffer (at most `CAPACITY` bytes) into `out`;
/// returns that part of it.
fn drain(out: &mut [u8; input::CAPACITY]) -> &[u8] {
    let count = input::read(out);
    &out[..count]
}

/// Types `text` through the controller and checks the buffer then holds
/// exactly `expected`, with one interrupt per scancode.
fn round_trip(text: &str, expected: &[u8]) {
    input::clear();
    let irqs = keyboard_irqs();
    let sent = type_str(text).unwrap_or_else(|e| panic!("typing {:?}: {:?}", text, e));
    assert_eq!(keyboard_irqs() - irqs, sent, "one IRQ1 per scancode for {:?}", text);
    let mut out = [0; input::CAPACITY];
    assert_eq!(drain(&mut out), expected, "typed {:?}", text);
}

#[test_case]
fn a_line_arrives_byte_for_byte() {
    round_trip("echo hi\n", b"echo hi\n");
}

/// A set-1 make code comes out as the key set 1 gives it. Were QEMU
/// translating it as if it were set 2, `0x1E` would become set-1 `0x03`
/// (the `2` key), and this would read `2`.
#[test_case]
fn scancodes_are_not_translated() {
    input::clear();
    tap(0x1E).expect("tapping A");
    let mut out = [0; input::CAPACITY];
    assert_eq!(drain(&mut out), b"a");
}

/// Every printable ASCII character, Shift included, through the real
/// decoder. In chunks: the whole set in scancodes is more than one buffer of
/// keys would hold if typed at once.
#[test_case]
fn every_printable_character_round_trips() {
    let mut chunk = [0u8; 32];
    let mut c = b' ';
    while c <= b'~' {
        let mut len = 0;
        while len < chunk.len() && c <= b'~' {
            chunk[len] = c;
            len += 1;
            c += 1;
        }
        let text = core::str::from_utf8(&chunk[..len]).unwrap();
        round_trip(text, text.as_bytes());
    }
}

/// Backspace and Enter are keys of their own; Ctrl-C and Ctrl-D are chords
/// that the decoder turns into control bytes (#61), here from the handler.
#[test_case]
fn backspace_enter_and_ctrl_chords() {
    round_trip("ab\x08\n\x03\x04", &[b'a', b'b', input::BACKSPACE, b'\n', input::CTRL_C, input::CTRL_D]);
}

/// A key held down for more than one press: the make code repeats, the break
/// code comes once. Shift held across several letters.
#[test_case]
fn held_keys_repeat_and_shift_holds() {
    input::clear();
    for _ in 0..3 {
        send_scancode(0x1E).unwrap();
    }
    send_scancode(0x1E | 0x80).unwrap();
    send_scancode(0x2A).unwrap(); // left Shift down
    tap(0x30).unwrap(); // B
    tap(0x2E).unwrap(); // C
    send_scancode(0x2A | 0x80).unwrap(); // left Shift up
    tap(0x20).unwrap(); // d
    let mut out = [0; input::CAPACITY];
    assert_eq!(drain(&mut out), b"aaaBCd");
}

/// When the buffer is full, the handler drops the key and still returns,
/// acknowledges, and takes the next interrupt: typing goes on (every byte
/// still arrives as an interrupt) and the excess is counted, not waited for.
#[test_case]
fn a_full_buffer_drops_keys_in_the_handler() {
    input::clear();
    let dropped = input::dropped();
    let mut typed = 0;
    while typed < input::CAPACITY + 20 {
        type_str("x").expect("the handler stopped taking interrupts once the buffer filled");
        typed += 1;
    }
    assert_eq!(input::len(), input::CAPACITY);
    assert_eq!(input::dropped() - dropped, 20);
    input::clear();
    // And it still works.
    round_trip("ok\n", b"ok\n");
}

/// The helper refuses to wait for an interrupt that can't come.
#[test_case]
fn typing_with_interrupts_off_is_an_error_not_a_hang() {
    let result = x86_64::instructions::interrupts::without_interrupts(|| send_scancode(0x1E));
    assert_eq!(result, Err(Ps2Error::InterruptsOff));
}
