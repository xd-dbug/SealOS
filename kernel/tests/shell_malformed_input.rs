#![no_std]
#![no_main]
#![feature(custom_test_frameworks)]
#![test_runner(kernel::test_runner)]
#![reexport_test_harness_main = "test_main"]

//! #63, the W7 deliverable: no input can crash the shell or the kernel. The
//! embedded shell runs at Ring 3 and gets a script of malformed input through
//! `input::inject` (the keyboard ISR's own push path): control bytes,
//! multi-byte and invalid UTF-8, a 200-character line, 17 arguments,
//! near-miss command names, blank lines, Ctrl-C (also on an overlong line),
//! `exit` with bad codes, and a flood bigger than the input buffer. After it
//! all, `echo ok` must print `ok`, the `SYS_WRITE` transcript must match the
//! expected output byte for byte, no fault may have been counted, and Ctrl-D
//! must end the shell with code 0 and its stack reaped. Reaching the panic
//! handler at any point fails the test.
//!
//! Preemption is off and the shell is the only other task, so one
//! `yield_now` runs it until it next blocks in `read` with the buffer empty,
//! as in `shell_session.rs`.

use bootloader_api::BootInfo;
use core::panic::PanicInfo;
use kernel::allocator::used_bytes;
use kernel::interrupts::user_faults;
use kernel::programs::{SHELL, SHELL_PROMPT};
use kernel::scheduler::{finished_count, ready_count, set_preemption, spawn, yield_now};
use kernel::syscall::{last_exit_code, set_write_tap, user_exits};
use kernel::user::spawn_user_elf;
use kernel::{BOOTLOADER_CONFIG, input};
use pc_keyboard::DecodedKey;
use spin::Mutex;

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

/// Everything the shell wrote, concatenated. Fixed-size so the tap never
/// allocates (the heap check below is exact).
struct Transcript {
    bytes: [u8; 4096],
    len: usize,
    overflowed: bool,
}

static TRANSCRIPT: Mutex<Transcript> = Mutex::new(Transcript { bytes: [0; 4096], len: 0, overflowed: false });

fn record(bytes: &[u8]) {
    let mut transcript = TRANSCRIPT.lock();
    let start = transcript.len;
    match transcript.bytes.get_mut(start..start + bytes.len()) {
        Some(slot) => {
            slot.copy_from_slice(bytes);
            transcript.len += bytes.len();
        }
        None => transcript.overflowed = true,
    }
}

/// One piece of expected output: literal text, or `n` copies of a byte (the
/// echo of a long line, without spelling out 100 characters).
#[derive(Clone, Copy)]
enum Part {
    Text(&'static str),
    Run(u8, usize),
}
use Part::{Run, Text};

const PROMPT: Part = Text(SHELL_PROMPT);

/// The console's rub-out: back, blank, back.
const RUB_OUT: Part = Text("\x08 \x08");

/// The shell only ever writes ASCII; anything else is shown as a marker.
fn show(bytes: &[u8]) -> &str {
    core::str::from_utf8(bytes).unwrap_or("<non-UTF-8>")
}

/// Asserts that everything the shell wrote since the previous check is
/// exactly `parts`, in order, with nothing left over.
fn expect(checked: &mut usize, parts: &[Part], step: &str) {
    let transcript = TRANSCRIPT.lock();
    assert!(!transcript.overflowed, "transcript buffer too small");
    let new = &transcript.bytes[*checked..transcript.len];
    let mut rest = new;
    for part in parts {
        rest = match *part {
            Text(text) => rest.strip_prefix(text.as_bytes()).unwrap_or_else(|| {
                panic!("{}: expected {:?} next, the shell wrote {:?}", step, text, show(new))
            }),
            Run(byte, n) => {
                let ok = rest.len() >= n && rest[..n].iter().all(|&b| b == byte);
                assert!(ok, "{}: expected {} x {:?} next, the shell wrote {:?}", step, n, byte as char, show(new));
                &rest[n..]
            }
        };
    }
    assert!(rest.is_empty(), "{}: unexpected extra output {:?}", step, show(rest));
    *checked = transcript.len;
}

/// Types `keys` and lets the shell run until it has consumed them all and is
/// blocked in `read` again (or has exited).
fn type_keys(keys: &[u8]) {
    assert!(keys.len() <= input::CAPACITY);
    assert_eq!(input::inject(keys), keys.len(), "input buffer overflowed");
    yield_now();
    assert_eq!(input::len(), 0, "the shell stopped reading with input left");
}

/// `type_keys` for several pieces at once (one yield after all of them).
fn type_pieces(pieces: &[&[u8]]) {
    for piece in pieces {
        assert_eq!(input::inject(piece), piece.len(), "input buffer overflowed");
    }
    yield_now();
    assert_eq!(input::len(), 0, "the shell stopped reading with input left");
}

extern "C" fn does_nothing() {}

#[test_case]
fn malformed_input_never_breaks_the_shell() {
    // Warm-up so one-time allocations aren't counted in the baseline.
    spawn(does_nothing).unwrap();
    while ready_count() > 0 {
        yield_now();
    }
    let baseline = used_bytes();
    let faults = user_faults();
    let exits = user_exits();
    input::clear();
    set_write_tap(Some(record));
    let mut checked = 0;

    spawn_user_elf(SHELL).expect("shell failed to load");
    yield_now();
    expect(&mut checked, &[PROMPT], "start");

    // Every control byte that isn't an editing key, mid-line: none is
    // echoed or stored (Ctrl-D does nothing on a non-empty line; tab is
    // ignored too).
    input::inject(b"echo ctl");
    for byte in 0x00..0x20u8 {
        if ![0x03, 0x08, b'\n', b'\r'].contains(&byte) {
            assert_eq!(input::inject(&[byte]), 1);
        }
    }
    type_keys(b"\n");
    expect(&mut checked, &[Text("echo ctl"), Text("\n"), Text("ctl\n"), PROMPT], "control bytes");

    // Multi-byte UTF-8 (two, three and four bytes) and bytes that are no
    // valid UTF-8 at all: the ASCII-only editor drops every one.
    type_pieces(&["echo é€😀".as_bytes(), &[0x80, 0xbf, 0xc0, 0xfe, 0xff], b"utf8\n"]);
    expect(&mut checked, &[Text("echo utf8"), Text("\n"), Text("utf8\n"), PROMPT], "non-ASCII");

    // A 200-character line: echo stops at 100, and Enter runs nothing.
    type_pieces(&[b"echo ", &[b'b'; 195], b"\n"]);
    expect(
        &mut checked,
        &[Text("echo "), Run(b'b', 95), Text("\n"), Text("line too long (max 100)\n"), PROMPT],
        "a 200-character line",
    );

    // 16 arguments is the most there can be; 17 is refused, not truncated.
    type_keys(b"echo 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16\n");
    expect(
        &mut checked,
        &[
            Text("echo 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16"),
            Text("\n"),
            Text("1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16\n"),
            PROMPT,
        ],
        "16 arguments",
    );
    type_keys(b"echo 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17\n");
    expect(
        &mut checked,
        &[
            Text("echo 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17"),
            Text("\n"),
            Text("too many arguments\n"),
            PROMPT,
        ],
        "17 arguments",
    );

    // Near misses are unknown commands, never a guess.
    for (keys, echo, error) in [
        (&b"hel\n"[..], "hel", "hel: command not found\n"),
        (b"HELP\n", "HELP", "HELP: command not found\n"),
        (b"helpx\n", "helpx", "helpx: command not found\n"),
    ] {
        type_keys(keys);
        expect(&mut checked, &[Text(echo), Text("\n"), Text(error), PROMPT], "a near-miss name");
    }

    // Blank lines just prompt again (the tabs are dropped, the spaces echo).
    type_keys(b"\n");
    expect(&mut checked, &[Text("\n"), PROMPT], "an empty line");
    type_keys(b" \t \t \n");
    expect(&mut checked, &[Text("   "), Text("\n"), PROMPT], "a blank line");

    // Ctrl-C throws the line away unrun, overlong or not.
    type_keys(b"echo never\x03");
    expect(&mut checked, &[Text("echo never"), Text("^C\n"), PROMPT], "Ctrl-C");
    type_pieces(&[&[b'c'; 120], b"\x03"]);
    expect(&mut checked, &[Run(b'c', 100), Text("^C\n"), PROMPT], "Ctrl-C on an overlong line");

    // Backspace takes the unseen overflow off first, with nothing to draw,
    // and then the line is exactly what is on screen, and runs.
    type_pieces(&[&[b'd'; 102], b"\x08\x08\n"]);
    expect(
        &mut checked,
        &[Run(b'd', 100), Text("\n"), Run(b'd', 100), Text(": command not found\n"), PROMPT],
        "erasing back under the cap",
    );

    // `exit` with codes it refuses: the shell stays.
    for (keys, echo, error) in [
        (&b"exit -1\n"[..], "exit -1", "exit: no sign allowed: -1\n"),
        (b"exit +5\n", "exit +5", "exit: no sign allowed: +5\n"),
        (
            b"exit 18446744073709551616\n",
            "exit 18446744073709551616",
            "exit: too large: 18446744073709551616 (max 18446744073709551615)\n",
        ),
        (b"exit 1 2\n", "exit 1 2", "exit: too many arguments\n"),
        (b"exit abc\n", "exit abc", "exit: not a number: abc\n"),
    ] {
        type_keys(keys);
        expect(&mut checked, &[Text(echo), Text("\n"), Text(error), PROMPT], "a refused exit");
        assert_eq!(ready_count(), 1, "the shell exited on a refused code");
    }

    // The flood: 256 keys fill the buffer while the shell isn't running,
    // and everything after that is dropped, a multi-byte key whole. The
    // shell then gets exactly the 256, and recovers.
    let dropped = input::dropped();
    assert_eq!(input::inject(&[b'f'; input::CAPACITY]), input::CAPACITY);
    for _ in 0..10 {
        assert_eq!(input::inject(b"g"), 0, "a key got into a full buffer");
    }
    assert!(!input::push_key(DecodedKey::Unicode('€')), "a key got into a full buffer");
    assert_eq!(input::dropped(), dropped + 10 + '€'.len_utf8() as u64);
    assert_eq!(input::len(), input::CAPACITY);
    yield_now();
    assert_eq!(input::len(), 0);
    expect(&mut checked, &[Run(b'f', 100)], "the flood");
    type_keys(b"\n");
    expect(&mut checked, &[Text("\n"), Text("line too long (max 100)\n"), PROMPT], "after the flood");

    // The proof line: after all of that, the shell still works.
    type_keys(b"echo ok\n");
    expect(&mut checked, &[Text("echo ok"), Text("\n"), Text("ok\n"), PROMPT], "echo ok");

    // Ctrl-D ends input only on an empty line.
    type_keys(b"x\x04");
    expect(&mut checked, &[Text("x")], "Ctrl-D on a non-empty line");
    assert_eq!(ready_count(), 1, "Ctrl-D ended the shell with a line pending");
    type_keys(b"\x08\x04");
    while ready_count() > 0 {
        yield_now();
    }
    set_write_tap(None);
    expect(&mut checked, &[RUB_OUT, Text("exit\n")], "Ctrl-D on an empty line");

    assert_eq!(last_exit_code(), 0, "101 means the shell panicked");
    assert_eq!(user_exits(), exits + 1);
    assert_eq!(user_faults(), faults, "malformed input must never fault the shell");
    assert_eq!(finished_count(), 0);
    assert_eq!(used_bytes(), baseline, "the shell's stack was not reaped");
}
