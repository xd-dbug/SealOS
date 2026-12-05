#![no_std]
#![no_main]
#![feature(custom_test_frameworks)]
#![test_runner(kernel::test_runner)]
#![reexport_test_harness_main = "test_main"]

//! #78, the W9 deliverable: the shell, run by the same `Supervisor` that
//! `kernel_main` uses, kept busy for five minutes of uptime without a panic, a
//! leak or a crash loop, with timer preemption on throughout.
//!
//! Opt-in (`test = false` in `Cargo.toml`), so a plain `cargo test` stays fast:
//!
//! ```text
//! cd kernel && cargo test --test stability
//! ```
//!
//! The runner gives this binary a longer budget than the rest (`LONG_TESTS` in
//! `src/main.rs`) and prints its wall-clock time at the end, to compare with
//! the uptime in the summary this test prints. For a quick try, shorten the
//! run at build time: `SEAL_STABILITY_MS=20000 cargo test --test stability`.
//!
//! # What runs
//!
//! Cycles, one shell each, until `uptime_ms()` passes `RUN_MS`. Each cycle is
//! one of `KINDS` (every built-in; malformed input and a flood; `ps` then
//! `kill` of the shell itself; a quick `exit`), and its keys are injected or
//! typed through the 8042 and the real IRQ1 handler (`common/ps2.rs`), the two
//! alternating so every kind meets both. A kernel task, `churn`, allocates and
//! frees on the heap all along, preempted at any point, so the shell shares the
//! CPU and the heap with something else, as `ps` shows.
//!
//! With preemption on, the supervisor's `idle` closure (the script) runs
//! whenever the boot task gets the CPU, not only when the shell is blocked, so
//! the script waits for the shell to be *finished* with a line before checking
//! it: the transcript ends with the prompt and no keys are left unread. Only the
//! shell writes through the tap, so its transcript is still exact; `fetch`,
//! `ps` and `uptime` are checked by shape, since their values move.
//!
//! # What is checked after every cycle
//!
//! The run ended the way the script said (exit code, kill); heap bytes, frames
//! in use and the live task count are back to the baseline; `user_faults()`
//! never moves; `user_kills()` and `dropped()` move only in the cycles that
//! should move them; the supervisor never stops (a crash loop would). The first
//! miss fails the run, naming the cycle. The summary at the end is the proof.

extern crate alloc;

#[path = "common/ps2.rs"]
mod ps2;

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use bootloader_api::BootInfo;
use core::fmt::{self, Write};
use core::panic::PanicInfo;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use kernel::abi::{TaskInfo, cpu_brand, name_str};
use kernel::allocator::used_bytes;
use kernel::ansi::{Action, Parser};
use kernel::interrupts::{keyboard_irqs, uptime_ms, user_faults};
use kernel::memory::frames_in_use;
use kernel::programs::{SHELL, SHELL_PROMPT};
use kernel::scheduler::{MAX_TASKS, preemption_enabled, spawn_named, task_count, task_infos, user_kills, yield_now};
use kernel::supervisor::{Ended, Supervisor};
use kernel::syscall::{set_write_tap, user_exits};
use kernel::task::TaskId;
use kernel::user::{SpawnUserError, spawn_user_elf_named};
use kernel::{BOOTLOADER_CONFIG, input, serial_println};
use spin::Mutex;
use x86_64::instructions::interrupts::without_interrupts;

/// How long to keep the shell busy, in uptime. Five minutes, unless
/// `SEAL_STABILITY_MS` was set when this was built (a shorter try-out run).
const RUN_MS: u64 = match option_env!("SEAL_STABILITY_MS") {
    Some(ms) => parse_ms(ms),
    None => 5 * 60 * 1000,
};

const fn parse_ms(text: &str) -> u64 {
    let bytes = text.as_bytes();
    assert!(!bytes.is_empty(), "SEAL_STABILITY_MS is empty");
    let mut value = 0u64;
    let mut i = 0;
    while i < bytes.len() {
        assert!(bytes[i].is_ascii_digit(), "SEAL_STABILITY_MS must be whole milliseconds");
        value = value * 10 + (bytes[i] - b'0') as u64;
        i += 1;
    }
    value
}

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
    // Preemption stays on, as `kernel::init` left it: five minutes of ticks
    // landing anywhere is part of what is being tested.
    set_write_tap(Some(record));
    test_main();
    loop {}
}

bootloader_api::entry_point!(test_kernel_main, config = &BOOTLOADER_CONFIG);

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    kernel::test_panic_handler(info)
}

// ---------------------------------------------------------------------------
// The shell's output, through the `SYS_WRITE` tap.

/// Everything the shell wrote since the last check. Fixed-size so the tap
/// never allocates (the heap check is exact). Both sides lock it with
/// interrupts off, so neither can be preempted holding it.
struct Transcript {
    bytes: [u8; 8192],
    len: usize,
    overflowed: bool,
}

static TRANSCRIPT: Mutex<Transcript> = Mutex::new(Transcript { bytes: [0; 8192], len: 0, overflowed: false });

fn record(bytes: &[u8]) {
    without_interrupts(|| {
        let mut transcript = TRANSCRIPT.lock();
        let start = transcript.len;
        match transcript.bytes.get_mut(start..start + bytes.len()) {
            Some(slot) => {
                slot.copy_from_slice(bytes);
                transcript.len += bytes.len();
            }
            None => transcript.overflowed = true,
        }
    });
}

/// Whether the shell has finished with everything typed so far: it has said
/// something since the last check, its last words were the prompt, and no key
/// is waiting to be read.
fn shell_is_waiting() -> bool {
    input::len() == 0
        && without_interrupts(|| {
            let transcript = TRANSCRIPT.lock();
            transcript.len > 0 && transcript.bytes[..transcript.len].ends_with(SHELL_PROMPT.as_bytes())
        })
}

/// Runs `check` on the transcript, then empties it.
fn take<R>(check: impl FnOnce(&str) -> R) -> R {
    without_interrupts(|| {
        let mut transcript = TRANSCRIPT.lock();
        assert!(!transcript.overflowed, "transcript buffer too small");
        let text = core::str::from_utf8(&transcript.bytes[..transcript.len]).expect("the shell wrote non-UTF-8");
        let result = check(text);
        transcript.len = 0;
        result
    })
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

    fn repeat(byte: u8, count: usize) -> Self {
        let mut text = Self::new();
        text.bytes[..count].fill(byte);
        text.len = count;
        text
    }

    fn push(&mut self, s: &str) -> &mut Self {
        self.write_str(s).expect("Text too small");
        self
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

// ---------------------------------------------------------------------------
// A kernel task sharing the CPU and the heap with the shell.

/// Rounds of allocate-and-free `churn` has done.
static CHURN_ROUNDS: AtomicU64 = AtomicU64::new(0);
/// Set while the boot task wants `churn` holding nothing (see `quiesce`).
static CHURN_PAUSING: AtomicBool = AtomicBool::new(false);
/// Bumped by each `quiesce`; `churn` echoes it into `CHURN_PARKED_AT` when it
/// has seen the pause *after* that request, so a stale "parked" from an
/// earlier pause can't be mistaken for this one.
static CHURN_REQUESTS: AtomicU64 = AtomicU64::new(0);
static CHURN_PARKED_AT: AtomicU64 = AtomicU64::new(0);

/// Allocates and frees in varied sizes forever, yielding now and then and
/// preempted the rest of the time. It owns nothing between rounds, which is
/// where it parks when asked.
extern "C" fn churn() {
    let mut round = 0u64;
    loop {
        let request = CHURN_REQUESTS.load(Ordering::SeqCst);
        if CHURN_PAUSING.load(Ordering::SeqCst) {
            CHURN_PARKED_AT.store(request, Ordering::SeqCst);
            yield_now();
            continue;
        }
        let numbers: Vec<u64> = (0..round % 48 + 1).collect();
        let block = Box::new([round; 12]);
        let mut text = String::new();
        let _ = write!(text, "round {} of {}", round, numbers.len());
        assert_eq!(numbers.len() as u64, round % 48 + 1);
        assert_eq!(block[11], round);
        assert!(text.starts_with("round "));
        drop((numbers, block, text));
        round += 1;
        CHURN_ROUNDS.store(round, Ordering::Relaxed);
        if round % 16 == 0 {
            yield_now();
        }
    }
}

/// Holds `churn` at the top of its loop, owning no heap memory, until the
/// returned guard is dropped, so the heap can be compared byte for byte.
fn quiesce() -> impl Drop {
    let ticket = CHURN_REQUESTS.fetch_add(1, Ordering::SeqCst) + 1;
    CHURN_PAUSING.store(true, Ordering::SeqCst);
    while CHURN_PARKED_AT.load(Ordering::SeqCst) != ticket {
        yield_now();
    }
    struct Resume;
    impl Drop for Resume {
        fn drop(&mut self) {
            CHURN_PAUSING.store(false, Ordering::SeqCst);
        }
    }
    Resume
}

// ---------------------------------------------------------------------------
// The script.

const HELP: &str = "built-in commands:\n\
\x20 help         list the built-in commands\n\
\x20 echo [args]  print the arguments\n\
\x20 uptime       time since boot\n\
\x20 fetch        show system information\n\
\x20 ps           list running tasks\n\
\x20 kill <id>    end a user task (ids from ps)\n\
\x20 hangman [n]  guess a word one letter at a time (n fixes the word)\n\
\x20 exit [code]  leave the shell (default code 0)\n";

/// The keys in excess of the input buffer in a flood cycle, all dropped.
const FLOOD_EXCESS: usize = 44;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Every built-in once, then `exit <n>`.
    Builtins,
    /// An overlong line, control and non-ASCII bytes, Ctrl-C, a flood past
    /// the buffer, refused commands, then Ctrl-D.
    Malformed,
    /// `ps`, then `kill` with the shell's own id from it.
    Kill,
    /// Straight to `exit`: restarts as fast as they come.
    Quick,
}

const KINDS: [Kind; 4] = [Kind::Builtins, Kind::Malformed, Kind::Kill, Kind::Quick];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Method {
    Inject,
    /// Through the 8042 and the IRQ1 handler, for whatever `ps2` can type;
    /// anything with no key (ESC, DEL, non-ASCII) is injected instead.
    Ps2,
}

/// What a step's output must look like, checked once the shell has finished
/// with it (echo and output, up to but not including the next prompt).
#[derive(Clone, Copy)]
enum Expect {
    Exact(&'static str),
    /// Built at run time (it depends on the cycle).
    ExactOwned,
    Uptime,
    Fetch,
    Ps,
    /// Nothing yet: the flood has no prompt of its own; its echo is checked
    /// with the next step's output.
    Nothing,
}

/// Counters for the summary.
#[derive(Default)]
struct Stats {
    cycles: [u64; KINDS.len()],
    commands: u64,
    injected_bytes: u64,
    scancodes: u64,
    exits: u64,
    kills: u64,
    floods: u64,
}

/// One shell's worth of script: types the next line each time the shell is
/// waiting, after checking what it printed for the last one.
struct Cycle<'a> {
    number: u64,
    kind: Kind,
    method: Method,
    step: usize,
    /// Output the step just typed must produce (before the prompt).
    pending: Option<Expect>,
    /// For `ExactOwned`.
    owned: Text<512>,
    /// `uptime_ms()` when `uptime` was typed, for a lower bound.
    uptime_typed: u64,
    /// The shell's id, as `ps` printed it.
    shell_id: u64,
    /// How the run must end, once the last line is typed.
    ending: Option<Ended>,
    /// What the shell echoes of that last line.
    last_echo: Text<32>,
    stats: &'a mut Stats,
}

impl<'a> Cycle<'a> {
    fn new(number: u64, stats: &'a mut Stats) -> Self {
        let kind = KINDS[(number % KINDS.len() as u64) as usize];
        // Changes every full turn of `KINDS`, so each kind meets both.
        let method = if (number / KINDS.len() as u64) % 2 == 0 { Method::Inject } else { Method::Ps2 };
        Cycle {
            number,
            kind,
            method,
            step: 0,
            pending: None,
            owned: Text::new(),
            uptime_typed: 0,
            shell_id: 0,
            ending: None,
            last_echo: Text::new(),
            stats,
        }
    }

    fn fail(&self, what: &str, text: &str) -> ! {
        panic!(
            "cycle {} ({:?}, {:?}), step {}: {}\ntranscript: {:?}",
            self.number, self.kind, self.method, self.step, what, text
        );
    }

    /// Types `keys` the cycle's way.
    fn type_keys(&mut self, keys: &str) {
        if self.method == Method::Ps2 && ps2::can_type(keys) {
            let irqs = keyboard_irqs();
            let sent = ps2::type_str(keys).unwrap_or_else(|e| panic!("cycle {}: typing {:?}: {:?}", self.number, keys, e));
            // Every scancode was its own interrupt, even with the shell and
            // `churn` being preempted around it.
            assert_eq!(keyboard_irqs() - irqs, sent, "cycle {}: IRQ1 count for {:?}", self.number, keys);
            self.stats.scancodes += sent;
        } else {
            assert_eq!(input::inject(keys.as_bytes()), keys.len(), "cycle {}: input buffer overflowed", self.number);
            self.stats.injected_bytes += keys.len() as u64;
        }
    }

    /// Types a command line and records what it must print.
    fn command(&mut self, line: &str, expect: Expect) {
        self.type_keys(line);
        self.pending = Some(expect);
        self.stats.commands += 1;
    }

    /// Types the line that ends the shell.
    fn last(&mut self, line: &str, echo: &str, ending: Ended) {
        self.last_echo = Text::of(format_args!("{}", echo));
        self.ending = Some(ending);
        self.type_keys(line);
        self.stats.commands += 1;
    }

    /// The `idle` closure's body.
    fn advance(&mut self) {
        if self.ending.is_some() {
            // The last line is typed; the shell is on its way out.
            return;
        }
        if self.pending.is_some_and(|expect| matches!(expect, Expect::Nothing)) {
            // The flood: wait until it is all read, then go on without a check.
            if input::len() != 0 {
                return;
            }
        } else if !shell_is_waiting() {
            return;
        }
        if let Some(expect) = self.pending.take() {
            if !matches!(expect, Expect::Nothing) {
                take(|text| self.check(expect, text));
            }
        } else {
            // The first prompt.
            take(|text| {
                if text != SHELL_PROMPT {
                    self.fail("expected just the first prompt", text)
                }
            });
        }
        self.next_step();
        self.step += 1;
    }

    fn check(&mut self, expect: Expect, text: &str) {
        let Some(body) = text.strip_suffix(SHELL_PROMPT) else {
            self.fail("output doesn't end with the prompt", text)
        };
        match expect {
            Expect::Exact(want) => {
                if body != want {
                    self.fail(want, text)
                }
            }
            Expect::ExactOwned => {
                if body != self.owned.as_str() {
                    self.fail(self.owned.as_str(), text)
                }
            }
            Expect::Uptime => self.check_uptime(body),
            Expect::Fetch => self.check_fetch(body),
            Expect::Ps => self.shell_id = self.check_ps(body),
            Expect::Nothing => unreachable!(),
        }
    }

    /// `up 12.34 s`, between the time it was typed and now.
    fn check_uptime(&self, body: &str) {
        let shown = body
            .strip_prefix("uptime\nup ")
            .and_then(|rest| rest.strip_suffix(" s\n"))
            .and_then(|value| value.split_once('.'))
            .and_then(|(s, cs)| Some(s.parse::<u64>().ok()? * 1000 + cs.parse::<u64>().ok()? * 10))
            .unwrap_or_else(|| self.fail("uptime: not `up <s>.<cs> s`", body));
        // The shell shows hundredths, rounded down.
        if shown + 10 <= self.uptime_typed || shown > uptime_ms() {
            self.fail("uptime: value outside the time it was asked for", body);
        }
    }

    /// The 22-line report, with the values that can be known compared.
    fn check_fetch(&self, body: &str) {
        let Some(report) = body.strip_prefix("fetch\n") else { self.fail("fetch: no echo", body) };
        // As the console shows it, without the colour sequences.
        let mut shown = Text::<2048>::new();
        let mut parser = Parser::new();
        for c in report.chars() {
            if let Action::Draw(c) = parser.feed(c) {
                shown.write_char(c).expect("Text too small");
            }
        }
        let report = shown.as_str();
        if report.lines().count() != 22 {
            self.fail("fetch: not 22 lines", body);
        }
        let mut brand = [0u8; 48];
        let wants = [
            "OS         seal_os x86_64",
            "Kernel     seal_os 0.1.0",
            "Heap       ",
            // The shell, idle and `churn`.
            "Tasks      3 / 8",
        ];
        for want in wants {
            if !report.contains(want) {
                self.fail(want, body);
            }
        }
        let cpu = Text::<80>::of(format_args!("CPU        {}", cpu_brand(&mut brand)));
        if !report.contains(cpu.as_str()) {
            self.fail(cpu.as_str(), body);
        }
    }

    /// The header and three rows, the shell first (running: it asked), idle
    /// and `churn` after it in whichever order the run queue had them.
    /// Returns the shell's id, checked against the scheduler's own.
    fn check_ps(&self, body: &str) -> u64 {
        let Some(table) = body.strip_prefix("ps\n") else { self.fail("ps: no echo", body) };
        let mut lines = table.lines();
        if lines.next() != Some("  ID  KIND    STATE       TICKS  NAME") {
            self.fail("ps: header", body);
        }
        let mut rows = [[""; 5]; 3];
        for row in &mut rows {
            let line = lines.next().unwrap_or_else(|| self.fail("ps: fewer than 3 rows", body));
            let mut fields = line.split_whitespace();
            for field in row.iter_mut() {
                *field = fields.next().unwrap_or_else(|| self.fail("ps: short row", body));
            }
        }
        if lines.next().is_some() {
            self.fail("ps: more than 3 rows", body);
        }
        if rows[0][1..3] != ["user", "running"] || rows[0][4] != "shell" {
            self.fail("ps: the shell isn't first and running", body);
        }
        let mut others = [rows[1][4], rows[2][4]];
        others.sort_unstable();
        if others != ["churn", "idle"] || rows[1][1..3] != ["kernel", "ready"] || rows[2][1..3] != ["kernel", "ready"] {
            self.fail("ps: idle and churn not both there, ready", body);
        }
        let id = rows[0][0].parse::<u64>().unwrap_or_else(|_| self.fail("ps: id isn't a number", body));
        let mut records = [TaskInfo::zeroed(); MAX_TASKS];
        let count = task_infos(&mut records);
        let real = records[..count].iter().find(|r| name_str(&r.name) == "shell").map(|r| r.id);
        if real != Some(id) {
            self.fail("ps: the shell's id isn't its real one", body);
        }
        id
    }

    /// Types this kind's line number `self.step`.
    fn next_step(&mut self) {
        match (self.kind, self.step) {
            (Kind::Builtins, 0) => {
                self.owned = Text::of(format_args!("help\n{}", HELP));
                self.command("help\n", Expect::ExactOwned);
            }
            (Kind::Builtins, 1) => self.command("echo  stability   run\n", Expect::Exact("echo  stability   run\nstability run\n")),
            (Kind::Builtins, 2) => {
                self.uptime_typed = uptime_ms();
                self.command("uptime\n", Expect::Uptime);
            }
            (Kind::Builtins, 3) => self.command("fetch\n", Expect::Fetch),
            (Kind::Builtins, 4) => self.command("ps\n", Expect::Ps),
            (Kind::Builtins, 5) => {
                let code = self.number % 256;
                let line = Text::<32>::of(format_args!("exit {}\n", code));
                self.last(line.as_str(), line.as_str(), Ended::Exited(code));
            }

            (Kind::Malformed, 0) => {
                // 150 keys: 100 fit and echo, 50 are counted as overflow.
                let mut line = Text::<160>::repeat(b'z', 150);
                line.push("\n");
                self.owned = Text::repeat(b'z', 100);
                self.owned.push("\nline too long (max 100)\n");
                self.command(line.as_str(), Expect::ExactOwned);
            }
            // Ctrl-A, Ctrl-B and Ctrl-Z are ignored; all typeable through the
            // 8042 as chords.
            (Kind::Malformed, 1) => self.command("\x01\x02echo ctl\x1a\n", Expect::Exact("echo ctl\nctl\n")),
            // ESC ignored, DEL erases the X, the two bytes of `é` are
            // ignored: no keys for these, so always injected.
            (Kind::Malformed, 2) => {
                self.command("\x1becho cafX\x7f\u{e9}\n", Expect::Exact("echo cafX\x08 \x08\ncaf\n"))
            }
            (Kind::Malformed, 3) => self.command("echo never runs\x03", Expect::Exact("echo never runs^C\n")),
            (Kind::Malformed, 4) => {
                // More than the buffer holds, with interrupts off so the
                // shell reads none of it in between: the excess is dropped
                // (and counted), the rest makes an overlong line. One key
                // per `inject`, as a keyboard sends them: a single call
                // would stop at the first drop instead of losing each key.
                let accepted: usize = without_interrupts(|| {
                    (0..input::CAPACITY + FLOOD_EXCESS).map(|_| input::inject(b"y")).sum()
                });
                assert_eq!(accepted, input::CAPACITY, "cycle {}: the flood should fill the buffer", self.number);
                self.stats.injected_bytes += accepted as u64;
                self.stats.floods += 1;
                self.pending = Some(Expect::Nothing);
            }
            (Kind::Malformed, 5) => {
                self.owned = Text::repeat(b'y', 100);
                self.owned.push("\nline too long (max 100)\n");
                self.command("\n", Expect::ExactOwned);
            }
            (Kind::Malformed, 6) => self.command("nosuch\n", Expect::Exact("nosuch\nnosuch: command not found\n")),
            (Kind::Malformed, 7) => self.command("exit -1\n", Expect::Exact("exit -1\nexit: no sign allowed: -1\n")),
            (Kind::Malformed, 8) => self.command(
                "echo 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17\n",
                Expect::Exact("echo 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17\ntoo many arguments\n"),
            ),
            // Ctrl-D on the empty line: the shell prints `exit` and ends with 0.
            (Kind::Malformed, 9) => self.last("\x04", "exit\n", Ended::Exited(0)),

            (Kind::Kill, 0) => self.command("ps\n", Expect::Ps),
            (Kind::Kill, 1) => {
                let line = Text::<32>::of(format_args!("kill {}\n", self.shell_id));
                self.last(line.as_str(), line.as_str(), Ended::Killed);
            }

            (Kind::Quick, 0) => self.last("exit\n", "exit\n", Ended::Exited(0)),

            (kind, step) => panic!("cycle {}: {:?} has no step {}", self.number, kind, step),
        }
    }
}

fn spawn_shell() -> Result<TaskId, SpawnUserError> {
    spawn_user_elf_named(SHELL, "shell")
}

#[test_case]
fn five_minutes_of_shell_under_preemption() {
    assert!(preemption_enabled(), "the run is meant to be preempted");
    let churn_id = spawn_named(churn, "churn").expect("spawning churn");
    let mut supervisor = Supervisor::new("shell", spawn_shell);

    // Warm-up: the first load builds the user page tables, which stay, and
    // one-time allocations happen here, before the baselines.
    let warm = supervisor
        .run_once(|| {
            if shell_is_waiting() {
                take(|_| ());
                input::inject(b"exit\n");
            }
        })
        .expect("warm-up run");
    assert_eq!(warm, Ended::Exited(0));
    take(|_| ());

    let (heap, frames, tasks) = {
        let _held = quiesce();
        (used_bytes(), frames_in_use(), task_count())
    };
    assert_eq!(tasks, 2, "idle and churn");
    let (faults, exits, kills, dropped) = (user_faults(), user_exits(), user_kills(), input::dropped());
    let started = uptime_ms();
    let irqs = keyboard_irqs();
    serial_println!();
    serial_println!(
        "stability: running for {} s of uptime, preemption on, heap {} bytes, frames {:?}",
        RUN_MS / 1000,
        heap,
        frames
    );

    let mut stats = Stats::default();
    let mut number = 0u64;
    let mut next_report = started + 30_000;
    while uptime_ms() < RUN_MS {
        let mut cycle = Cycle::new(number, &mut stats);
        let kind = cycle.kind;
        let ended = match supervisor.run_once(|| cycle.advance()) {
            Ok(ended) => ended,
            Err(stopped) => panic!("cycle {}: the supervisor stopped: {:?}", number, stopped),
        };
        let (expected, echo) = (cycle.ending, cycle.last_echo);
        let Some(expected) = expected else {
            panic!("cycle {} ({:?}): the shell ended ({:?}) before its script did", number, kind, ended)
        };
        assert_eq!(ended, expected, "cycle {} ({:?}) ended the wrong way", number, kind);
        take(|text| assert_eq!(text, echo.as_str(), "cycle {} ({:?}): what the shell echoed last", number, kind));

        // The invariants.
        stats.cycles[KINDS.iter().position(|&k| k == kind).unwrap()] += 1;
        match ended {
            Ended::Killed => stats.kills += 1,
            _ => stats.exits += 1,
        }
        {
            let _held = quiesce();
            assert_eq!(used_bytes(), heap, "cycle {} ({:?}): heap not back to the baseline", number, kind);
            assert_eq!(frames_in_use(), frames, "cycle {} ({:?}): frames leaked", number, kind);
            assert_eq!(task_count(), tasks, "cycle {} ({:?}): live tasks", number, kind);
        }
        assert_eq!(user_faults(), faults, "cycle {} ({:?}): a user fault", number, kind);
        assert_eq!(user_kills() - kills, stats.kills, "cycle {} ({:?}): kills", number, kind);
        assert_eq!(user_exits() - exits, stats.exits, "cycle {} ({:?}): exits", number, kind);
        assert_eq!(
            input::dropped() - dropped,
            stats.floods * FLOOD_EXCESS as u64,
            "cycle {} ({:?}): dropped keys",
            number,
            kind
        );
        assert!(kernel::scheduler::is_alive(churn_id), "churn died");

        number += 1;
        if uptime_ms() >= next_report {
            serial_println!(
                "stability: {:>3} s, {} cycles, {} commands, churn {} rounds",
                uptime_ms() / 1000,
                number,
                stats.commands,
                CHURN_ROUNDS.load(Ordering::Relaxed)
            );
            next_report += 30_000;
        }
    }

    let elapsed = uptime_ms() - started;
    serial_println!("stability: summary");
    serial_println!("  uptime          {}.{:03} s (run {}.{:03} s)", uptime_ms() / 1000, uptime_ms() % 1000, elapsed / 1000, elapsed % 1000);
    serial_println!("  cycles          {} (shell restarts)", number);
    for (kind, count) in KINDS.iter().zip(stats.cycles) {
        serial_println!("    {:<13} {}", Text::<16>::of(format_args!("{:?}", kind)).as_str(), count);
    }
    serial_println!("  commands        {}", stats.commands);
    serial_println!("  endings         {} exits, {} kills, 0 faults, no crash loop", stats.exits, stats.kills);
    serial_println!("  keys            {} bytes injected, {} scancodes through IRQ1 ({} interrupts)", stats.injected_bytes, stats.scancodes, keyboard_irqs() - irqs);
    serial_println!("  floods          {} ({} keys dropped)", stats.floods, input::dropped() - dropped);
    serial_println!("  churn           {} rounds of heap traffic beside the shell", CHURN_ROUNDS.load(Ordering::Relaxed));
    serial_println!("  heap, frames    back to {} bytes, {:?} after every cycle", heap, frames);
    assert!(number >= KINDS.len() as u64 * 2, "too few cycles to have run every kind both ways");
    assert_eq!(keyboard_irqs() - irqs, stats.scancodes, "an IRQ1 nobody typed");
}
