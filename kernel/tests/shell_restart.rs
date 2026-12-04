#![no_std]
#![no_main]
#![feature(custom_test_frameworks)]
#![test_runner(kernel::test_runner)]
#![reexport_test_harness_main = "test_main"]

//! #62: what happens when the shell ends, through the same `Supervisor` that
//! `kernel_main` uses. Each test plans the programs the supervisor will
//! start (the real shell, or small raw programs that fault, panic-exit or
//! exit cleanly), drives it one run at a time with `run_once`, and checks
//! how each run ended, what the shell wrote (the `SYS_WRITE` tap) and that
//! nothing leaked.
//!
//! Preemption is off, as in `shell_session.rs`: the supervisor's wait loop
//! yields to the program, and the program runs until it blocks in `read` or
//! ends, so "inject keys, let it run" is deterministic. The `idle` closure
//! passed to `run_once` is where keys get typed: it runs on the boot task
//! each time the program has handed the CPU back.

use bootloader_api::BootInfo;
use core::panic::PanicInfo;
use core::sync::atomic::{AtomicUsize, Ordering};
use kernel::allocator::used_bytes;
use kernel::color::{WHITE, from_ansi};
use kernel::framebuffer::{clear, cursor, row_has_color};
use kernel::interrupts::{last_user_fault, user_faults};
use kernel::memory::frames_in_use;
use kernel::programs::SHELL;
use kernel::scheduler::{finished_count, set_preemption};
use kernel::supervisor::{Ended, MAX_QUICK_CRASHES, Stopped, Supervisor};
use kernel::syscall::{set_write_tap, user_exits};
use kernel::task::TaskId;
use kernel::user::{SpawnUserError, spawn_user, spawn_user_elf};
use kernel::{BOOTLOADER_CONFIG, input, user_program};
use spin::Mutex;
use x86_64::structures::idt::ExceptionVector;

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

// `#UD` at once.
user_program!(fault_program, "ud2");

// Exits with the user runtime's panic code at once, as a shell that
// panicked during startup would.
user_program!(
    panic_exit_program,
    "
    mov eax, 2
    mov edi, 101
    syscall
    ud2
    "
);

// Exits 0 at once: quick, but not a crash.
user_program!(
    clean_exit_program,
    "
    mov eax, 2
    xor edi, edi
    syscall
    ud2
    "
);

// Yields until 1.1 s have passed (past `STARTUP_GRACE_MS`), then `#UD`: a
// crash, but not one on startup. rbx survives syscalls (only rcx/r11 are
// clobbered).
user_program!(
    slow_fault_program,
    "
    mov eax, 5
    syscall
    lea rbx, [rax + 1100]
2:
    mov eax, 3
    syscall
    mov eax, 5
    syscall
    cmp rax, rbx
    jb 2b
    ud2
    "
);

// Writes a yellow line, then half of another sequence, then `#UD`: a program
// killed in the middle of printing in colour. (`\\033` is ESC.)
user_program!(
    color_fault_program,
    "
    mov eax, 1
    lea rdi, [rip + 3f]
    mov esi, 13
    syscall
    ud2
3:
    .ascii \"\\033[33mseal\\n\\033[3\"
    "
);

// The same output, then a clean exit: no fault handler runs, so only the
// supervisor can put the console right.
user_program!(
    color_exit_program,
    "
    mov eax, 1
    lea rdi, [rip + 3f]
    mov esi, 13
    syscall
    mov eax, 2
    xor edi, edi
    syscall
    ud2
3:
    .ascii \"\\033[33mseal\\n\\033[3\"
    "
);

#[derive(Clone, Copy, Debug)]
enum Program {
    Shell,
    Fault,
    ColorFault,
    ColorExit,
    PanicExit,
    CleanExit,
    SlowFault,
}

/// What the supervisor will start next, in order. `Spawner` is a plain
/// `fn`, so the plan lives in a static rather than a closure.
static PLAN: Mutex<&'static [Program]> = Mutex::new(&[]);
static STARTS: AtomicUsize = AtomicUsize::new(0);

fn plan(programs: &'static [Program]) {
    *PLAN.lock() = programs;
}

fn spawn_planned() -> Result<TaskId, SpawnUserError> {
    let program = {
        let mut plan = PLAN.lock();
        let (&next, rest) = plan.split_first().expect("the supervisor started a run nobody planned");
        *plan = rest;
        next
    };
    STARTS.fetch_add(1, Ordering::Relaxed);
    match program {
        Program::Shell => spawn_user_elf(SHELL),
        Program::Fault => spawn_user(fault_program()),
        Program::ColorFault => spawn_user(color_fault_program()),
        Program::ColorExit => spawn_user(color_exit_program()),
        Program::PanicExit => spawn_user(panic_exit_program()),
        Program::CleanExit => spawn_user(clean_exit_program()),
        Program::SlowFault => spawn_user(slow_fault_program()),
    }
}

/// Everything user programs wrote since the last `take_transcript`.
/// Fixed-size so the tap never allocates (the heap checks are exact).
struct Transcript {
    bytes: [u8; 256],
    len: usize,
    overflowed: bool,
}

static TRANSCRIPT: Mutex<Transcript> = Mutex::new(Transcript { bytes: [0; 256], len: 0, overflowed: false });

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

/// Asserts the transcript is exactly `expected`, then empties it.
fn assert_transcript(expected: &str, step: &str) {
    let mut transcript = TRANSCRIPT.lock();
    assert!(!transcript.overflowed, "transcript buffer too small");
    let got = core::str::from_utf8(&transcript.bytes[..transcript.len]).expect("non-UTF-8 output");
    assert_eq!(got, expected, "{}", step);
    transcript.len = 0;
}

/// An `idle` that types `keys` once, then sleeps a tick per call; a run that
/// never ends fails after ten seconds instead of hanging the suite.
fn typing(keys: &'static [u8]) -> impl FnMut() {
    let mut calls = 0;
    move || {
        if calls == 0 && !keys.is_empty() {
            assert_eq!(input::inject(keys), keys.len(), "input buffer overflowed");
        }
        calls += 1;
        assert!(calls < 1000, "the program never ended");
        x86_64::instructions::hlt();
    }
}

fn waiting() -> impl FnMut() {
    typing(b"")
}

/// Several exits and restarts, each code reported, with the heap and the
/// frame count back where they started after every run: each run's stack is
/// reaped and its image freed by the next load.
#[test_case]
fn exit_and_restart_cycles_do_not_leak() {
    let mut shell = Supervisor::new("shell", spawn_planned);
    plan(&[Program::Shell; 5]);
    // Warm-up run: the first load creates the PML4[1] page tables, which
    // stay; one-time allocations happen here too.
    assert_eq!(shell.run_once(typing(b"exit\n")).unwrap(), Ended::Exited(0));
    assert_transcript("seal> exit\n", "warm-up");
    let heap = used_bytes();
    let frames = frames_in_use().unwrap();

    let cycles: [(&'static [u8], &str, u64); 4] = [
        (b"exit 3\n", "seal> exit 3\n", 3),
        // Ctrl-D at an empty prompt: shown as `exit`, code 0.
        (b"\x04", "seal> exit\n", 0),
        (b"exit 18446744073709551615\n", "seal> exit 18446744073709551615\n", u64::MAX),
        (b"exit 101\n", "seal> exit 101\n", 101),
    ];
    for (keys, transcript, code) in cycles {
        let exits = user_exits();
        assert_eq!(shell.run_once(typing(keys)).unwrap(), Ended::Exited(code));
        assert_transcript(transcript, "an exit cycle");
        assert_eq!(user_exits(), exits + 1);
        assert_eq!(finished_count(), 0, "the shell's stack was not reaped");
        assert_eq!(used_bytes(), heap, "heap leaked across a restart");
        assert_eq!(frames_in_use().unwrap(), frames, "frames leaked across a restart");
    }
}

/// Keys typed after `exit` on the same line, still buffered when the shell
/// ends, are dropped instead of running in the next shell.
#[test_case]
fn type_ahead_does_not_reach_the_next_shell() {
    let mut shell = Supervisor::new("shell", spawn_planned);
    plan(&[Program::Shell, Program::Shell]);
    // The shell reads 16 bytes at a time and stops at `exit 1`'s newline,
    // so most of the second line is still in the kernel's buffer.
    assert_eq!(
        shell.run_once(typing(b"exit 1\necho typed for the old shell\n")).unwrap(),
        Ended::Exited(1)
    );
    assert_transcript("seal> exit 1\n", "the first shell");
    assert!(input::len() > 0, "nothing was left over, so this tests nothing");

    assert_eq!(shell.run_once(typing(b"exit 2\n")).unwrap(), Ended::Exited(2));
    // Only what was typed for this shell: no echo, no "command not found".
    assert_transcript("seal> exit 2\n", "the second shell");
    assert_eq!(input::len(), 0);
}

/// A run killed by a fault is reported and followed by a working shell: the
/// prompt comes back.
#[test_case]
fn a_faulting_program_comes_back_to_a_prompt() {
    let mut shell = Supervisor::new("shell", spawn_planned);
    plan(&[Program::Fault, Program::Shell]);
    let faults = user_faults();
    assert_eq!(shell.run_once(waiting()).unwrap(), Ended::Faulted);
    assert_eq!(user_faults(), faults + 1);
    assert_eq!(last_user_fault(), Some(ExceptionVector::InvalidOpcode));
    assert_eq!(finished_count(), 0);

    assert_eq!(shell.run_once(typing(b"exit 5\n")).unwrap(), Ended::Exited(5));
    assert_transcript("seal> exit 5\n", "the shell after the fault");
}

/// A program that ends while printing in yellow, halfway through another
/// sequence, leaves neither behind: the kernel's messages about it and the
/// next shell are white, whether it was killed by a fault or just exited.
#[test_case]
fn a_program_that_ends_in_color_leaves_the_console_white() {
    let yellow = from_ansi(33).unwrap();
    let mut shell = Supervisor::new("shell", spawn_planned);
    plan(&[Program::ColorFault, Program::Shell, Program::ColorExit, Program::Shell]);
    for ended in [Ended::Faulted, Ended::Exited(0)] {
        // Rows are counted from the top, so nothing may scroll.
        clear();
        assert_eq!(shell.run_once(waiting()).unwrap(), ended);
        assert_transcript("\x1b[33mseal\n\x1b[3", "the program in colour");
        assert_eq!(shell.run_once(typing(b"exit 4\n")).unwrap(), Ended::Exited(4));
        assert_transcript("seal> exit 4\n", "the shell after it");

        let end = cursor().unwrap().1;
        assert!(row_has_color(0, yellow).unwrap(), "{:?}: the program's own line is not yellow", ended);
        // At least the report on the program, the shell's line and its report.
        assert!(end >= 4, "{:?}: fewer lines than expected: {}", ended, end);
        for row in 1..end {
            assert!(!row_has_color(row, yellow).unwrap(), "{:?}: row {} is yellow", ended, row);
        }
        // White only for the shell's line and the report on it: a fault's report has lines like
        // `),`, too thin to have a pixel of exactly any colour.
        for row in [end - 2, end - 1] {
            assert!(row_has_color(row, WHITE).unwrap(), "{:?}: row {} is not white", ended, row);
        }
    }
}

/// `MAX_QUICK_CRASHES` crashes in a row on startup stop the restarts, and a
/// stopped supervisor starts nothing more. Faults and panic exits both
/// count.
#[test_case]
fn the_crash_loop_guard_trips() {
    let mut supervisor = Supervisor::new("crasher", spawn_planned);
    plan(&[Program::Fault, Program::PanicExit, Program::Fault]);
    assert_eq!(MAX_QUICK_CRASHES, 3, "the plan above assumes three");
    let starts = STARTS.load(Ordering::Relaxed);
    assert_eq!(supervisor.run_once(waiting()).unwrap(), Ended::Faulted);
    assert_eq!(supervisor.run_once(waiting()).unwrap(), Ended::Exited(101));
    assert_eq!(supervisor.run_once(waiting()).unwrap(), Ended::Faulted);
    assert!(matches!(supervisor.run_once(waiting()), Err(Stopped::CrashLoop)));
    assert!(matches!(supervisor.run_once(waiting()), Err(Stopped::CrashLoop)));
    assert_eq!(STARTS.load(Ordering::Relaxed), starts + 3, "it started a run after giving up");
    // `run` (what the kernel calls) returns at once with the same answer.
    assert!(matches!(supervisor.run(waiting()), Stopped::CrashLoop));
}

/// Only quick crashes *in a row* count: a clean exit, or a crash after the
/// startup grace period, resets the count.
#[test_case]
fn the_crash_loop_guard_resets() {
    let mut supervisor = Supervisor::new("crasher", spawn_planned);
    plan(&[
        Program::Fault,
        Program::Fault,
        Program::CleanExit, // quick, but clean: resets
        Program::Fault,
        Program::Fault,
        Program::SlowFault, // a crash, but not on startup: resets
        Program::Fault,
        Program::Fault,
        Program::Fault, // three in a row at last
    ]);
    let expected = [
        Ended::Faulted,
        Ended::Faulted,
        Ended::Exited(0),
        Ended::Faulted,
        Ended::Faulted,
        Ended::Faulted,
        Ended::Faulted,
        Ended::Faulted,
        Ended::Faulted,
    ];
    for (run, ended) in expected.into_iter().enumerate() {
        assert_eq!(supervisor.run_once(waiting()).unwrap(), ended, "run {}", run);
    }
    assert!(matches!(supervisor.run_once(waiting()), Err(Stopped::CrashLoop)));
}
