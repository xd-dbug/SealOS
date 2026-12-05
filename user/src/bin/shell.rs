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
use seal_user::commands::{
    BUILTINS, Builtin, ExitArgError, KillArgError, SeedArgError, exit_code, find_builtin, hangman_seed,
    kill_target,
};
use seal_user::hangman::{Game, Outcome, pick_word};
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

/// `hangman [n]`: one game, one key per guess, until it is won, lost or
/// given up with Ctrl-C. The rules are `hangman::Game`'s; this is the part
/// that reads keys and prints.
///
/// Keys come from the shell's own `Keys`, not a `read` of its own, so a
/// guess typed in the same burst as `hangman<Enter>` reaches the game, and
/// keys typed after the last guess are left for the next prompt.
fn hangman(command: &Command, keys: &mut Keys) {
    let seed = match hangman_seed(command.args()) {
        Ok(Some(seed)) => seed,
        // Mixed by `pick_word`, so the clock's 10 ms steps don't matter.
        Ok(None) => uptime_ms(),
        Err(SeedArgError::TooManyArgs) => return println!("hangman: one seed at most"),
        Err(SeedArgError::NotANumber) => return println!("hangman: not a number: {}", command.args()[0]),
        Err(SeedArgError::Signed) => return println!("hangman: no sign allowed: {}", command.args()[0]),
        Err(SeedArgError::TooLarge) => return println!("hangman: too large: {}", command.args()[0]),
    };
    let mut game = Game::new(pick_word(seed));
    println!("guess the word one letter at a time; Ctrl-C gives up");
    let _ = game.render(&mut Console);
    print!("guess: ");
    loop {
        // A broken console ends the game; `main`'s next read meets the same
        // error and exits.
        let Ok(byte) = keys.next() else {
            println!();
            return;
        };
        // The echo is the letter as the game took it (`E` counts as `e`).
        let letter = byte.to_ascii_lowercase() as char;
        match game.feed(byte) {
            // Not a guess: nothing to echo, and the prompt is still there.
            Outcome::Ignore => continue,
            Outcome::Cancel => {
                println!("^C");
                return println!("the word was {}", game.word());
            }
            Outcome::Repeat => println!("{}\nalready tried {}", letter, letter),
            Outcome::Correct | Outcome::Wrong => {
                println!("{}", letter);
                let _ = game.render(&mut Console);
            }
            Outcome::Won => {
                println!("{}", letter);
                let _ = game.render(&mut Console);
                return println!("you win: {}", game.word());
            }
            Outcome::Lost => {
                println!("{}", letter);
                let _ = game.render(&mut Console);
                return println!("you lose: the word was {}", game.word());
            }
        }
        print!("guess: ");
    }
}

/// `keys` is passed down for the built-ins that read keys of their own
/// (`hangman`); the rest only need the line.
fn run(line: &str, keys: &mut Keys) {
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
            Some(Builtin::Hangman) => hangman(&command, keys),
            Some(Builtin::Exit) => exit(&command),
            None => println!("{}: command not found", command.name),
        },
    }
}

/// The keys typed but not yet used, handed out one at a time. One `read` can
/// return bytes typed after an Enter, and the command that Enter starts may
/// want them. Left in a local variable of `main` they would be out of its
/// reach, and would turn up at the next prompt instead.
struct Keys {
    buf: [u8; 16],
    len: usize,
    pos: usize,
}

impl Keys {
    fn new() -> Self {
        Keys {
            buf: [0; 16],
            len: 0,
            pos: 0,
        }
    }

    /// The next key. Asks the kernel only once every byte of the last `read`
    /// is used up (reading sooner would overwrite the rest), and then blocks
    /// until at least one key is waiting.
    fn next(&mut self) -> Result<u8, SyscallError> {
        if self.pos == self.len {
            self.len = read(&mut self.buf)? as usize;
            self.pos = 0;
        }
        let byte = self.buf[self.pos];
        self.pos += 1;
        Ok(byte)
    }
}

fn main() -> u64 {
    let mut editor = LineEditor::new();
    let mut keys = Keys::new();
    print!("{}", PROMPT);
    loop {
        // Blocks until a key is waiting. Keys typed ahead while a command ran
        // come out here next, so they belong to the next line.
        let Ok(byte) = keys.next() else {
            return EXIT_NO_INPUT;
        };
        match editor.feed(byte) {
            Action::Echo(byte) => {
                let _ = write(&[byte]);
            }
            Action::Erase => {
                let _ = write(RUB_OUT);
            }
            Action::Submit => {
                println!();
                run(editor.line(), &mut keys);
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
