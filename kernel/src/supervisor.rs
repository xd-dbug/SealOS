//! Keeps one user program running: the shell, which is what `kernel_main`
//! ends at (#62). A machine with no shell has no way to do anything else, so
//! however the shell ends, a new one starts, unless it keeps crashing the
//! moment it starts.
//!
//! In W6 this policy was a loop in `main.rs::run_shell`, `cfg(not(test))`
//! and untested (design-review items 41, 43), and it stopped for good after
//! a fault, leaving the machine with no prompt. Here it is library code that
//! takes the program to start as a function, so a test can hand it a
//! program that faults, which the real shell can't do on command.
//!
//! # Policy
//!
//! - **Any ending restarts.** A clean exit (any code, the user runtime's
//!   panic code 101 included) and a kill for a fault are both reported, and
//!   the next run starts. After a fault the next shell may well work: a
//!   fault is usually something the user made the program do, not a broken
//!   image.
//! - **Crash-loop guard.** A program that crashes *on startup* would restart
//!   forever, burying the fault report under its own restarts. A run counts
//!   as a quick crash when it is killed by a fault, or exits with
//!   `USER_PANIC_EXIT_CODE`, within `STARTUP_GRACE_MS` of being started.
//!   After `MAX_QUICK_CRASHES` in a row the supervisor gives up and says so;
//!   any other ending resets the count. A limit rather than a back-off: a
//!   program that can't get through its own startup three times running
//!   won't on the fourth, and a back-off would just keep the screen
//!   scrolling more slowly. Quick *clean* exits don't count, so a user (or
//!   a test) typing `exit` fast is never mistaken for a crash. Neither does
//!   a `kill`: someone ended the program on purpose, which says nothing
//!   about whether it can start.
//! - **No type-ahead across runs.** Whatever is still in the input buffer
//!   when a run starts is discarded first (`input::clear`). A Unix tty keeps
//!   type-ahead because the terminal session owns it and carries it from the
//!   old shell to the new one on purpose; here nobody owns the buffer
//!   (design-review item 39), so keys typed for the shell that just ended,
//!   e.g. the rest of a line after `exit`, would be run as commands by a
//!   shell the user hasn't even seen a prompt from yet. Dropping them means
//!   only keys typed after the previous run has ended reach the next one
//!   (in practice, after its prompt appears: the window between the clear
//!   and the prompt is one ELF load).
//! - **Nothing leaks.** Each run's stack is reaped before `run_once` returns,
//!   and its image is freed by the next load (`user::map_image`), before the
//!   next run starts.
//!
//! How a run ended is read from the global `user_exits`/`user_kills`/
//! `user_faults` counters: there is no process table to keep a per-task status in
//! (design-review item 33). That is only sound because one user task exists
//! at a time (the single shared image, items 24/25), so whatever moved the
//! counters while it ran was that task.

use crate::interrupts::{last_user_fault, uptime_ms, user_faults};
use crate::programs::USER_PANIC_EXIT_CODE;
use crate::scheduler::{is_alive, user_kills, yield_now};
use crate::syscall::{last_exit_code, user_exits};
use crate::task::TaskId;
use crate::user::SpawnUserError;
use crate::{println, serial_println};

/// How long after being started a crash still counts as a crash on startup.
/// A shell that can't start fails within milliseconds; one that has been
/// shown a prompt and used for a while has been working.
pub const STARTUP_GRACE_MS: u64 = 1000;

/// Quick crashes in a row after which the supervisor stops restarting.
pub const MAX_QUICK_CRASHES: u32 = 3;

/// Starts the supervised program and returns its task. A plain `fn` so the
/// kernel can pass "load the shell ELF" and a test "load a program that
/// faults".
pub type Spawner = fn() -> Result<TaskId, SpawnUserError>;

/// How one run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    /// It called `SYS_EXIT` with this code.
    Exited(u64),
    /// The kernel killed it for a fault (`interrupts::last_user_fault` says
    /// which exception, if it was one).
    Faulted,
    /// `SYS_KILL` (`scheduler::kill`) ended it, typically the shell's own
    /// `kill` aimed at itself.
    Killed,
}

/// Why the supervisor stopped starting the program.
#[derive(Debug)]
pub enum Stopped {
    /// `MAX_QUICK_CRASHES` quick crashes in a row.
    CrashLoop,
    /// The program couldn't be started at all.
    Spawn(SpawnUserError),
}

pub struct Supervisor {
    /// What to call the program in reports ("shell").
    name: &'static str,
    spawn: Spawner,
    /// Quick crashes in a row so far (see the module docs).
    quick_crashes: u32,
}

impl Supervisor {
    pub const fn new(name: &'static str, spawn: Spawner) -> Self {
        Supervisor { name, spawn, quick_crashes: 0 }
    }

    /// Restarts the program for as long as the policy allows, and returns
    /// why it stopped. `idle` is called each time the supervisor has nothing
    /// to do while the program runs (see `run_once`).
    pub fn run(&mut self, mut idle: impl FnMut()) -> Stopped {
        loop {
            if let Err(stopped) = self.run_once(&mut idle) {
                return stopped;
            }
        }
    }

    /// Starts the program once, waits for it to end, reports how, and
    /// returns that. Refuses, starting nothing, once the crash-loop guard
    /// has tripped.
    ///
    /// The calling task (the boot task, in the kernel) waits by yielding,
    /// and calls `idle` between yields: the kernel passes `hlt`, so the CPU
    /// sleeps until the next key or tick instead of spinning while the shell
    /// is blocked in `read`; a test passes a closure that types keys.
    pub fn run_once(&mut self, mut idle: impl FnMut()) -> Result<Ended, Stopped> {
        if self.quick_crashes >= MAX_QUICK_CRASHES {
            return Err(Stopped::CrashLoop);
        }
        let discarded = crate::input::clear();
        if discarded > 0 {
            println!("({} keys typed before the {} started were dropped)", discarded, self.name);
        }
        // Read before the spawn, so even a run that ends before the first
        // yield returns is seen to move them.
        let exits = user_exits();
        let kills = user_kills();
        let faults = user_faults();
        let started = uptime_ms();
        let task = (self.spawn)().map_err(Stopped::Spawn)?;
        while is_alive(task) {
            yield_now();
            idle();
        }
        // Its stack, not yet freed if it died while we were in `idle`
        // rather than in a `yield_now` (which reaps on the way out).
        crate::scheduler::reap();
        // Before the report, not just before the next start: what follows is
        // the kernel's text, whatever colour the program was printing in.
        crate::framebuffer::reset_color();

        // A user task only ends through `SYS_EXIT`, `kill`, or a fault.
        let ended = if user_exits() != exits {
            Ended::Exited(last_exit_code())
        } else if user_kills() != kills {
            Ended::Killed
        } else {
            debug_assert_ne!(user_faults(), faults, "a user task ended without exiting, a kill or a fault");
            Ended::Faulted
        };
        let crashed = matches!(ended, Ended::Faulted | Ended::Exited(USER_PANIC_EXIT_CODE));
        if crashed && uptime_ms() - started < STARTUP_GRACE_MS {
            self.quick_crashes += 1;
        } else {
            self.quick_crashes = 0;
        }
        self.report(ended);
        Ok(ended)
    }

    /// One line per run, on the console and on serial (where the tests'
    /// logs are). Says what happens next, so it is printed after the
    /// crash-loop count is updated.
    fn report(&self, ended: Ended) {
        let next = if self.quick_crashes >= MAX_QUICK_CRASHES {
            "crashed on startup too many times in a row; not restarting it"
        } else {
            "restarting it"
        };
        match ended {
            Ended::Exited(code) => {
                println!("{} exited with {}; {}", self.name, code, next);
                serial_println!("{} exited with {}; {}", self.name, code, next);
            }
            Ended::Killed => {
                println!("{} was ended by kill; {}", self.name, next);
                serial_println!("{} was ended by kill; {}", self.name, next);
            }
            // `None`: killed outside an exception handler (the syscall
            // path's bad-return-address kill).
            Ended::Faulted => match last_user_fault() {
                Some(vector) => {
                    println!("{} was killed by {:?}; {}", self.name, vector, next);
                    serial_println!("{} was killed by {:?}; {}", self.name, vector, next);
                }
                None => {
                    println!("{} was killed; {}", self.name, next);
                    serial_println!("{} was killed; {}", self.name, next);
                }
            },
        }
    }
}
