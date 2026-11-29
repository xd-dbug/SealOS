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

use seal_user::commands::{BUILTINS, Builtin, ExitArgError, exit_code, find_builtin};
use seal_user::line::{Action, Command, LINE_CAPACITY, LineEditor, Parsed, parse};
use seal_user::{print, println, read, uptime_ms, write};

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
