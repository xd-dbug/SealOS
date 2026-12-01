//! Typing through the real keyboard path (#76): the 8042 controller is asked to
//! pretend a byte came from the keyboard, so it raises IRQ1 and the kernel's own
//! handler reads it from port 0x60, decodes it and acknowledges it, exactly as for
//! a key press. `input::inject` and `input::push_scancode`, which the other tests
//! use, start after that handler; this starts before it.
//!
//! It lives here, beside the tests, rather than in `kernel/src`: it is test
//! equipment, and a `#[cfg(test)]` item in the kernel lib would be invisible to
//! integration tests anyway (`cfg(test)` is only set when the lib's *own* unit
//! tests are built, not when a `tests/*.rs` binary links the lib). A file in a
//! subdirectory of `tests/` is not a test binary of its own, so each binary that
//! wants it says `#[path = "common/ps2.rs"] mod ps2;`.
//!
//! The command is `0xD2`, "write keyboard output buffer", sent to port 0x64, then
//! the byte to port 0x60. QEMU's 8042 queues that byte as keyboard data without
//! scancode translation (translation is applied to what the emulated keyboard
//! sends, which this byte never passes through), so set-1 codes go in and the
//! same set-1 codes come out. `tests/keyboard_irq.rs` checks that.
//!
//! Every wait has a deadline, so a controller that never becomes ready fails the
//! test with an error instead of hanging it. The deadlines are measured with
//! `uptime_ms`, which needs the timer, so interrupts must be on, which they must
//! be anyway for IRQ1 to be taken at all.

#![allow(dead_code)] // each test binary uses part of it

use kernel::interrupts::{keyboard_irqs, uptime_ms};
use x86_64::instructions::port::Port;

const DATA_PORT: u16 = 0x60;
const STATUS_COMMAND_PORT: u16 = 0x64;

/// Status bit 0: a byte is waiting in the output buffer for the CPU to read
/// from port 0x60 (here: the IRQ1 handler hasn't taken it yet).
const STATUS_OUTPUT_FULL: u8 = 1 << 0;
/// Status bit 1: the controller hasn't yet taken the last byte written to it
/// (port 0x60 or 0x64); writing another now would be lost.
const STATUS_INPUT_FULL: u8 = 1 << 1;

/// "Write keyboard output buffer": the next byte written to port 0x60 is
/// placed in the output buffer as if the keyboard had sent it.
const COMMAND_WRITE_KEYBOARD_OUTPUT: u8 = 0xD2;

/// How long one wait may take. The emulated controller answers at once and the
/// handler runs within microseconds of the IRQ, so this is only reached if
/// something is broken. Several ticks, since `uptime_ms` moves in 10 ms steps.
const DEADLINE_MS: u64 = 250;

/// Set-1 make/break codes for the modifier keys used below.
const LEFT_SHIFT: u8 = 0x2A;
const LEFT_CTRL: u8 = 0x1D;
/// A break code is the make code with bit 7 set.
const BREAK: u8 = 0x80;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ps2Error {
    /// Interrupts are off: IRQ1 can't be taken and the deadlines can't pass.
    InterruptsOff,
    /// The controller never took the command or data byte.
    ControllerBusy,
    /// The byte sat in the output buffer past the deadline: no IRQ1 handler
    /// read it, so the interrupt wasn't delivered (or an earlier one was never
    /// acknowledged).
    NotDelivered,
    /// The byte was read, but not as exactly one interrupt.
    WrongInterruptCount { sent: u8, interrupts: u64 },
    /// `type_str` was given a character with no key on a US keyboard.
    NoKey(char),
}

fn status() -> u8 {
    // Safety: reading the 8042 status register has no side effects.
    unsafe { Port::<u8>::new(STATUS_COMMAND_PORT).read() }
}

/// Spins until `status() & mask == 0`, or fails with `error` at the deadline.
fn wait_clear(mask: u8, error: Ps2Error) -> Result<(), Ps2Error> {
    let deadline = uptime_ms() + DEADLINE_MS;
    while status() & mask != 0 {
        if uptime_ms() > deadline {
            return Err(error);
        }
        core::hint::spin_loop();
    }
    Ok(())
}

/// Sends one scancode byte through the controller and waits until the IRQ1
/// handler has taken it, so it returns only once the byte is in the kernel's
/// decoder (and, if it completed a key, in the input buffer).
pub fn send_scancode(code: u8) -> Result<(), Ps2Error> {
    if !x86_64::instructions::interrupts::are_enabled() {
        return Err(Ps2Error::InterruptsOff);
    }
    // The previous byte must be gone, or this one would queue behind it and
    // the interrupt count below would be off by one.
    wait_clear(STATUS_OUTPUT_FULL, Ps2Error::NotDelivered)?;
    let before = keyboard_irqs();

    wait_clear(STATUS_INPUT_FULL, Ps2Error::ControllerBusy)?;
    // Safety: the documented 8042 command sequence; the only effect is one
    // byte appearing in the output buffer, with IRQ1 if the controller's
    // keyboard interrupt is enabled (firmware leaves it on; it is how real
    // keys arrive).
    unsafe { Port::<u8>::new(STATUS_COMMAND_PORT).write(COMMAND_WRITE_KEYBOARD_OUTPUT) };
    wait_clear(STATUS_INPUT_FULL, Ps2Error::ControllerBusy)?;
    // Safety: as above.
    unsafe { Port::<u8>::new(DATA_PORT).write(code) };

    // The handler reading port 0x60 is what empties the output buffer.
    wait_clear(STATUS_OUTPUT_FULL, Ps2Error::NotDelivered)?;
    // Read once the buffer is empty, so the handler (which counts first,
    // then reads the port) has certainly counted.
    match keyboard_irqs() - before {
        1 => Ok(()),
        interrupts => Err(Ps2Error::WrongInterruptCount { sent: code, interrupts }),
    }
}

/// Presses and releases one key (make code, then break code).
pub fn tap(make: u8) -> Result<(), Ps2Error> {
    send_scancode(make)?;
    send_scancode(make | BREAK)
}

/// Presses `make` with `modifier` held down.
fn chord(modifier: u8, make: u8) -> Result<(), Ps2Error> {
    send_scancode(modifier)?;
    let tapped = tap(make);
    // Released even if the tap failed, so the decoder isn't left thinking the
    // modifier is still held for whatever is typed next.
    let released = send_scancode(modifier | BREAK);
    tapped.and(released)
}

/// Ctrl plus a letter key (`ctrl('c')` is Ctrl-C).
pub fn ctrl(letter: char) -> Result<(), Ps2Error> {
    let (_, make) = key_for(letter).ok_or(Ps2Error::NoKey(letter))?;
    chord(LEFT_CTRL, make)
}

/// Types `text` key by key on a US layout: letters, digits, punctuation,
/// space, `\n` (Enter), `\x08` (Backspace), and the control bytes Ctrl-A to
/// Ctrl-Z (`\x03` is Ctrl-C). Shifted characters press Shift around the key.
/// Returns how many scancodes it sent (each one an interrupt).
pub fn type_str(text: &str) -> Result<u64, Ps2Error> {
    let mut sent = 0;
    for c in text.chars() {
        // A chord is four scancodes (modifier down, key down, key up,
        // modifier up), a plain key two.
        if let Some(letter) = control_letter(c) {
            ctrl(letter)?;
            sent += 4;
            continue;
        }
        let (shift, make) = key_for(c).ok_or(Ps2Error::NoKey(c))?;
        if shift {
            chord(LEFT_SHIFT, make)?;
            sent += 4;
        } else {
            tap(make)?;
            sent += 2;
        }
    }
    Ok(sent)
}

/// Whether `type_str` has a key (or chord) for every character of `text`.
pub fn can_type(text: &str) -> bool {
    text.chars().all(|c| control_letter(c).is_some() || key_for(c).is_some())
}

/// `'\x03'` → `Some('c')`: the letter whose Ctrl chord produces control byte
/// `c`. Backspace (`'\x08'`, Ctrl-H) and Enter (`'\n'`, Ctrl-J) have keys of
/// their own, so they are typed as those keys instead.
fn control_letter(c: char) -> Option<char> {
    match c {
        '\x01'..='\x1a' if c != '\x08' && c != '\n' => Some((b'a' + (c as u8 - 1)) as char),
        _ => None,
    }
}

/// The set-1 make code that types `c` on a US keyboard, and whether it needs
/// Shift.
pub fn key_for(c: char) -> Option<(bool, u8)> {
    const ROW_DIGITS: &[u8] = b"1234567890-=";
    const ROW_DIGITS_SHIFTED: &[u8] = b"!@#$%^&*()_+";
    const ROW_Q: &[u8] = b"qwertyuiop[]";
    const ROW_Q_SHIFTED: &[u8] = b"QWERTYUIOP{}";
    const ROW_A: &[u8] = b"asdfghjkl;'`";
    const ROW_A_SHIFTED: &[u8] = b"ASDFGHJKL:\"~";
    const ROW_Z: &[u8] = b"\\zxcvbnm,./";
    const ROW_Z_SHIFTED: &[u8] = b"|ZXCVBNM<>?";
    // Where each row starts in set 1.
    let rows: [(&[u8], &[u8], u8); 4] = [
        (ROW_DIGITS, ROW_DIGITS_SHIFTED, 0x02),
        (ROW_Q, ROW_Q_SHIFTED, 0x10),
        (ROW_A, ROW_A_SHIFTED, 0x1E),
        (ROW_Z, ROW_Z_SHIFTED, 0x2B),
    ];
    match c {
        ' ' => return Some((false, 0x39)),
        '\n' => return Some((false, 0x1C)),
        '\x08' => return Some((false, 0x0E)),
        '\t' => return Some((false, 0x0F)),
        _ => {}
    }
    let byte = u8::try_from(c).ok()?;
    rows.iter().find_map(|&(plain, shifted, start)| {
        if let Some(i) = plain.iter().position(|&b| b == byte) {
            Some((false, start + i as u8))
        } else {
            shifted.iter().position(|&b| b == byte).map(|i| (true, start + i as u8))
        }
    })
}
