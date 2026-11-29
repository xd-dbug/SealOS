//! The seal_os shell (W6, hardened in W7): prompt, read a line, run a
//! built-in, repeat.
//!
//! Everything it knows about the world comes through syscalls: keys arrive
//! from `read`, and all output (including the echo of what is typed, which
//! the kernel no longer does) goes out through `write`. The editing and
//! parsing rules live in `seal_user::line`, the meaning of a command in
//! `seal_user::commands`, both tested on the host; this file is the part
//! that needs a kernel underneath.
//!
//! No `run <program>` yet: there is one shared user image, so loading another
//! program would unmap this one while it runs (design-review items 24, 25,
//! 36).

#![no_std]
#![no_main]

use seal_user::abi::{TaskInfo, cpu_brand};
use seal_user::commands::{BUILTINS, Builtin, ExitArgError, KillArgError, exit_code, find_builtin, kill_target};
use seal_user::line::{Action, Command, LINE_CAPACITY, LineEditor, Parsed, parse};
use seal_user::report::{render_fetch, render_tasks};
use seal_user::{Console, SyscallError, print, println, read, uptime_ms, write};

seal_user::entry!(main);

pub const PROMPT: &str = "seal> ";

/// Back one cell, blank it, back again: the console's backspace only moves
/// the cursor, so erasing is spelled out here.
const RUB_OUT: &[u8] = b"\x08 \x08";

/// Exit code if the console itself stops working (a `read` error).
const EXIT_NO_INPUT: u64 = 2;

fn help() {
    println!("built-in commands:");
    for info in BUILTINS {
        println!("  {:<12} {}", info.usage, info.about);
    }
}

/// Arguments separated by single spaces, however they were spaced when typed
/// (the parser already dropped the original whitespace).
fn echo(command: &Command) {
    for (i, arg) in command.args().iter().enumerate() {
        if i > 0 {
            print!(" ");
        }
        print!("{}", arg);
    }
    println!();
}

/// The one built-in that asks the kernel something (`SYS_UPTIME`).
fn uptime() {
    let ms = uptime_ms();
    println!("up {}.{:02} s", ms / 1000, ms % 1000 / 10);
}

/// `fetch`: the kernel's report (`SYS_SYSINFO`) plus the CPU's own name
/// (`cpuid`, which needs no kernel), laid out by `report::render_fetch`.
fn fetch() {
    let info = match seal_user::sysinfo() {
        Ok(info) => info,
        Err(e) => {
            println!("fetch: the kernel refused sysinfo: {:?}", e);
            return;
        }
    };
    let mut brand = [0u8; 48];
    let cpu = cpu_brand(&mut brand);
    let _ = render_fetch(&mut Console, &info, cpu);
}

/// Room for every task the kernel allows (`scheduler::MAX_TASKS`, which
/// `fetch` reports as `max_tasks`). If it ever allows more, `ps` says how
/// many it couldn't show rather than failing.
const TASK_SLOTS: usize = 8;

/// `ps`: one row per live task (`SYS_TASKS`), this shell first.
fn ps() {
    let mut records = [TaskInfo::zeroed(); TASK_SLOTS];
    match seal_user::tasks(&mut records) {
        Ok(total) => {
            let _ = render_tasks(&mut Console, &records[..total.min(TASK_SLOTS)], total);
        }
        Err(e) => println!("ps: the kernel refused the task list: {:?}", e),
    }
}

/// `kill <id>`. Prints nothing on success, like a Unix `kill`; the task
/// ends at its next safe point. `kill` with this shell's own id ends the
/// shell (the call never returns), and the supervisor starts a new one.
fn kill(command: &Command) {
    let id = match kill_target(command.args()) {
        Ok(id) => id,
        Err(KillArgError::Missing) => return println!("kill: usage: kill <id> (ids from ps)"),
        Err(KillArgError::TooManyArgs) => return println!("kill: one task at a time"),
        Err(KillArgError::NotANumber) => return println!("kill: not a task id: {}", command.args()[0]),
        Err(KillArgError::Signed) => return println!("kill: no sign allowed: {}", command.args()[0]),
        Err(KillArgError::TooLarge) => return println!("kill: too large: {}", command.args()[0]),
    };
    match seal_user::kill(id) {
        Ok(()) => {}
        Err(SyscallError::NoSuchTask) => println!("kill: no such task: {}", id),
        Err(SyscallError::PermissionDenied) => println!("kill: task {} is a kernel task", id),
        Err(e) => println!("kill: {:?}", e),
    }
}

/// `exit [code]`. A refused argument is reported and the shell stays
/// (`commands::exit_code` has the rules).
fn exit(command: &Command) {
    match exit_code(command.args()) {
        Ok(code) => seal_user::exit(code),
        Err(ExitArgError::TooManyArgs) => println!("exit: too many arguments"),
        Err(ExitArgError::NotANumber) => println!("exit: not a number: {}", command.args()[0]),
        Err(ExitArgError::Signed) => println!("exit: no sign allowed: {}", command.args()[0]),
        Err(ExitArgError::TooLarge) => {
            println!("exit: too large: {} (max {})", command.args()[0], u64::MAX)
        }
    }
}

fn run(line: &str) {
    match parse(line) {
        Parsed::Empty => {}
        Parsed::TooManyArgs => println!("too many arguments"),
        Parsed::Command(command) => match find_builtin(command.name) {
            Some(Builtin::Help) => help(),
            Some(Builtin::Echo) => echo(&command),
            Some(Builtin::Uptime) => uptime(),
            Some(Builtin::Fetch) => fetch(),
            Some(Builtin::Ps) => ps(),
            Some(Builtin::Kill) => kill(&command),
            Some(Builtin::Exit) => exit(&command),
            None => println!("{}: command not found", command.name),
        },
    }
}

fn main() -> u64 {
    let mut editor = LineEditor::new();
    let mut input = [0u8; 16];
    print!("{}", PROMPT);
    loop {
        // Blocks until at least one key is waiting; may return several.
        let Ok(count) = read(&mut input) else {
            return EXIT_NO_INPUT;
        };
        // Every byte goes through the editor, including any that follow an
        // Enter in the same read: type-ahead belongs to the next line.
        for &byte in &input[..count as usize] {
            match editor.feed(byte) {
                Action::Echo(byte) => {
                    let _ = write(&[byte]);
                }
                Action::Erase => {
                    let _ = write(RUB_OUT);
                }
                Action::Submit => {
                    println!();
                    run(editor.line());
                    editor.clear();
                    print!("{}", PROMPT);
                }
                // The visible part of the line stays on screen above the
                // error, so the user can see what didn't fit.
                Action::TooLong => {
                    println!();
                    println!("line too long (max {})", LINE_CAPACITY);
                    print!("{}", PROMPT);
                }
                // Shown the way a Unix terminal echoes it, after whatever
                // was typed; nothing runs.
                Action::Cancel => {
                    println!("^C");
                    print!("{}", PROMPT);
                }
                // Ctrl-D at an empty prompt reads as typing `exit`, the way
                // bash shows it; ends with code 0.
                Action::EndOfInput => {
                    println!("exit");
                    return 0;
                }
                Action::Ignore => {}
            }
        }
    }
}
