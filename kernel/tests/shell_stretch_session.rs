#![no_std]
#![no_main]
#![feature(custom_test_frameworks)]
#![test_runner(kernel::test_runner)]
#![reexport_test_harness_main = "test_main"]

//! #71, the stretch deliverable: `fetch`, `ps` and `kill` typed into the
//! real shell, run by the same `Supervisor` that `kernel_main` uses, ending
//! with the shell killing itself and the supervisor starting a new one.
//!
//! Preemption is off, as in `shell_session.rs`: each time the shell blocks
//! in `read`, the supervisor's wait loop hands the CPU back and calls its
//! `idle` closure, which here is the script. Each call checks what the shell
//! wrote for the previous line (the `SYS_WRITE` tap) and types the next.
//!
//! Some output changes from run to run (uptime, heap bytes, tick counts,
//! the task ids), so `fetch` and `ps` are checked by shape: every line is
//! there and the values that can be known are compared with the kernel's
//! own. Everything else is matched exactly.

use bootloader_api::BootInfo;
use core::fmt::{self, Write};
use core::panic::PanicInfo;
use kernel::abi::{TaskInfo, cpu_brand, name_str};
use kernel::allocator::used_bytes;
use kernel::ansi::{Action, Parser};
use kernel::interrupts::user_faults;
use kernel::memory::frames_in_use;
use kernel::programs::{SHELL, SHELL_PROMPT};
use kernel::scheduler::{MAX_TASKS, current_id, set_preemption, task_count, task_infos, user_kills};
use kernel::supervisor::{Ended, Supervisor};
use kernel::syscall::{set_write_tap, user_exits};
use kernel::task::TaskId;
use kernel::user::{SpawnUserError, spawn_user_elf_named};
use kernel::{BOOTLOADER_CONFIG, framebuffer, input};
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
    set_write_tap(Some(record));
    test_main();
    loop {}
}

bootloader_api::entry_point!(test_kernel_main, config = &BOOTLOADER_CONFIG);

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    kernel::test_panic_handler(info)
}

/// Everything the shell wrote since the last check. Fixed-size so the tap
/// never allocates (the heap check is exact).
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

/// Runs `check` on the transcript, then empties it.
fn take<R>(check: impl FnOnce(&str) -> R) -> R {
    let mut transcript = TRANSCRIPT.lock();
    assert!(!transcript.overflowed, "transcript buffer too small");
    let text = core::str::from_utf8(&transcript.bytes[..transcript.len]).expect("the shell wrote non-UTF-8");
    let result = check(text);
    transcript.len = 0;
    result
}

/// The transcript is exactly these parts, in order.
fn expect(parts: &[&str], step: &str) {
    take(|text| {
        let mut rest = text;
        for part in parts {
            match rest.strip_prefix(part) {
                Some(tail) => rest = tail,
                None => panic!("{}: expected {:?} next, transcript is {:?}", step, part, text),
            }
        }
        assert!(rest.is_empty(), "{}: unexpected extra output {:?}", step, rest);
    });
}

/// A short string built without the heap.
struct Text<const N: usize> {
    bytes: [u8; N],
    len: usize,
}

impl<const N: usize> Text<N> {
    fn new() -> Self {
        Text { bytes: [0; N], len: 0 }
    }

    fn of(args: fmt::Arguments) -> Self {
        let mut text = Self::new();
        text.write_fmt(args).expect("Text too small");
        text
    }

    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.len]).unwrap()
    }
}

impl<const N: usize> Write for Text<N> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let slot = self.bytes.get_mut(self.len..self.len + s.len()).ok_or(fmt::Error)?;
        slot.copy_from_slice(s.as_bytes());
        self.len += s.len();
        Ok(())
    }
}

fn type_keys(keys: &str) {
    assert_eq!(input::inject(keys.as_bytes()), keys.len(), "input buffer overflowed");
}

fn spawn_shell() -> Result<TaskId, SpawnUserError> {
    spawn_user_elf_named(SHELL, "shell")
}

const HELP: &str = "built-in commands:\n\
\x20 help         list the built-in commands\n\
\x20 echo [args]  print the arguments\n\
\x20 uptime       time since boot\n\
\x20 fetch        show system information\n\
\x20 ps           list running tasks\n\
\x20 kill <id>    end a user task (ids from ps)\n\
\x20 hangman [n]  guess a word one letter at a time (n fixes the word)\n\
\x20 exit [code]  leave the shell (default code 0)\n";

/// `text` as the console shows it, without its colour sequences.
fn visible(text: &str) -> Text<2048> {
    let mut parser = Parser::new();
    let mut shown = Text::new();
    for c in text.chars() {
        if let Action::Draw(c) = parser.feed(c) {
            shown.write_char(c).expect("Text too small");
        }
    }
    shown
}

/// The value beside `label` in `fetch`'s output: whatever follows the label
/// padded to its 11-column field, wherever the logo put it.
fn fetch_value<'a>(lines: &[&'a str], label: &str) -> &'a str {
    let field = Text::<16>::of(format_args!("{:<11}", label));
    lines
        .iter()
        .find_map(|line| line.find(field.as_str()).map(|at| &line[at + field.len..]))
        .unwrap_or_else(|| panic!("fetch printed no {:?} line", label))
}

/// `fetch`: the ten info lines, each with the value the kernel (or the CPU)
/// has, beside the 22-row logo, so 22 lines with the info in the first ten.
/// QEMU's 142-column console is wide enough for the logo (`report.rs`
/// drops it below 90). The info lines are still found by label, since the
/// logo decides where on its line each one starts.
fn check_fetch(text: &str) {
    let body = text
        .strip_prefix("fetch\n")
        .and_then(|rest| rest.strip_suffix(SHELL_PROMPT))
        .unwrap_or_else(|| panic!("fetch: not echo, report, prompt: {:?}", text));
    assert!(body.contains("\x1b[33mOS "), "fetch is not in colour: {:?}", body);
    let body = visible(body);
    let body = body.as_str();
    let mut lines = [""; 32];
    let mut count = 0;
    for line in body.lines() {
        assert!(count < lines.len(), "fetch printed too many lines: {:?}", body);
        lines[count] = line;
        count += 1;
    }
    let lines = &lines[..count];
    assert_eq!(count, 22, "fetch: {:?}", body);
    assert!(framebuffer::columns().unwrap() >= 90, "console too narrow for the logo this test expects");
    assert_eq!(lines[21], r"                  \-_-_-_-_-", "the logo's last row");
    assert!(lines[0].ends_with("seal_os 0.1.0"), "title line {:?}", lines[0]);
    assert!(lines[1].ends_with("-------------"), "underline {:?}", lines[1]);

    assert_eq!(fetch_value(lines, "OS"), "seal_os x86_64");
    assert_eq!(fetch_value(lines, "Kernel"), "seal_os 0.1.0");
    let mut brand = [0u8; 48];
    assert_eq!(fetch_value(lines, "CPU"), cpu_brand(&mut brand), "the CPU's own brand string");
    let uptime = fetch_value(lines, "Uptime");
    assert!(uptime.ends_with('s') && uptime.starts_with(|c: char| c.is_ascii_digit()), "uptime {:?}", uptime);
    let memory = fetch_value(lines, "Memory");
    assert!(memory.contains(" / ") && memory.ends_with("iB"), "memory {:?}", memory);
    let heap = fetch_value(lines, "Heap");
    assert!(heap.ends_with(" / 100.0 KiB"), "heap {:?}", heap);
    let (width, height) = framebuffer::resolution().unwrap();
    let resolution = Text::<48>::of(format_args!(
        "{}x{} ({}x{} text)",
        width,
        height,
        framebuffer::columns().unwrap(),
        framebuffer::rows().unwrap()
    ));
    assert_eq!(fetch_value(lines, "Resolution"), resolution.as_str());
    assert_eq!(fetch_value(lines, "Tasks"), "2 / 8", "the idle task and the shell");
}

/// The five columns of a `ps` row.
fn ps_row(line: &str) -> [&str; 5] {
    let mut fields = line.split_whitespace();
    let row = core::array::from_fn(|_| fields.next().unwrap_or_else(|| panic!("short ps row {:?}", line)));
    assert_eq!(fields.next(), None, "long ps row {:?}", line);
    row
}

/// `ps`: the header, then the shell (running: it asked) and the idle task.
/// Returns the shell's id, for the `kill` it is about to type.
fn check_ps(text: &str, idle: u64) -> u64 {
    let body = text
        .strip_prefix("ps\n")
        .and_then(|rest| rest.strip_suffix(SHELL_PROMPT))
        .unwrap_or_else(|| panic!("ps: not echo, table, prompt: {:?}", text));
    let mut lines = body.lines();
    assert_eq!(lines.next(), Some("  ID  KIND    STATE       TICKS  NAME"));
    let shell = ps_row(lines.next().expect("no shell row"));
    let idle_row = ps_row(lines.next().expect("no idle row"));
    assert_eq!(lines.next(), None, "ps listed a task that doesn't exist: {:?}", body);

    assert_eq!(&shell[1..3], ["user", "running"], "shell row {:?}", shell);
    assert_eq!(shell[4], "shell");
    assert_eq!(&idle_row[1..3], ["kernel", "ready"], "idle row {:?}", idle_row);
    assert_eq!(idle_row[4], "idle");
    assert_eq!(idle_row[0].parse::<u64>(), Ok(idle));
    assert!(shell[3].parse::<u64>().is_ok() && idle_row[3].parse::<u64>().is_ok(), "ticks aren't numbers");

    // The id `ps` showed is the shell's real one.
    let id = shell[0].parse::<u64>().expect("shell id isn't a number");
    let mut records = [TaskInfo::zeroed(); MAX_TASKS];
    let count = task_infos(&mut records);
    let real = records[..count].iter().find(|r| name_str(&r.name) == "shell").expect("no shell task");
    assert_eq!(id, real.id);
    id
}

#[test_case]
fn fetch_ps_and_kill_in_a_supervised_shell() {
    let mut supervisor = Supervisor::new("shell", spawn_shell);
    // Warm-up run: the first load creates the user page tables, which stay,
    // and one-time allocations happen here, before the baselines.
    assert_eq!(
        supervisor.run_once(|| {
            if input::len() == 0 {
                type_keys("exit\n");
            }
        })
        .unwrap(),
        Ended::Exited(0)
    );
    expect(&[SHELL_PROMPT, "exit\n"], "warm-up");
    let heap = used_bytes();
    let frames = frames_in_use();
    let (kills, exits, faults) = (user_kills(), user_exits(), user_faults());
    let idle = current_id().as_u64();
    let idle_text = Text::<24>::of(format_args!("{}", idle));

    let mut step = 0;
    let mut shell_id = Text::<24>::new();
    let script = || {
        match step {
            0 => {
                expect(&[SHELL_PROMPT], "the first prompt");
                type_keys("help\n");
            }
            1 => {
                expect(&["help\n", HELP, SHELL_PROMPT], "help lists the new commands");
                type_keys("fetch\n");
            }
            2 => {
                take(check_fetch);
                type_keys("ps\n");
            }
            3 => {
                let id = take(|text| check_ps(text, idle));
                shell_id = Text::of(format_args!("{}", id));
                type_keys("kill\n");
            }
            4 => {
                expect(&["kill\n", "kill: usage: kill <id> (ids from ps)\n", SHELL_PROMPT], "kill alone");
                type_keys("kill abc\n");
            }
            5 => {
                expect(&["kill abc\n", "kill: not a task id: abc\n", SHELL_PROMPT], "kill abc");
                type_keys("kill 99999\n");
            }
            6 => {
                expect(&["kill 99999\n", "kill: no such task: 99999\n", SHELL_PROMPT], "a made-up id");
                type_keys("kill ");
                type_keys(idle_text.as_str());
                type_keys("\n");
            }
            7 => {
                expect(
                    &["kill ", idle_text.as_str(), "\n", "kill: task ", idle_text.as_str(), " is a kernel task\n", SHELL_PROMPT],
                    "killing the idle task",
                );
                // The refused kills changed nothing.
                assert_eq!(task_count(), 2);
                assert_eq!(user_kills(), kills);
                type_keys("kill ");
                type_keys(shell_id.as_str());
                type_keys("\n");
            }
            // The shell has ended: its line was echoed, and nothing after.
            8 => expect(&["kill ", shell_id.as_str(), "\n"], "the self-kill"),
            _ => panic!("the shell outlived its own kill"),
        }
        step += 1;
    };
    assert_eq!(supervisor.run_once(script).unwrap(), Ended::Killed, "the supervisor must see a kill");

    assert_eq!(user_kills(), kills + 1);
    assert_eq!(user_exits(), exits, "a kill is not an exit");
    assert_eq!(user_faults(), faults, "nor a fault");
    assert_eq!(used_bytes(), heap, "the killed shell's stack was not freed");
    assert_eq!(frames_in_use(), frames, "frames leaked");

    // And a new shell comes back to a prompt.
    assert_eq!(
        supervisor.run_once(|| {
            if input::len() == 0 {
                type_keys("exit\n");
            }
        })
        .unwrap(),
        Ended::Exited(0)
    );
    expect(&[SHELL_PROMPT, "exit\n"], "the shell after the kill");
}
