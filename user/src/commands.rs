//! What a parsed command *means*: which built-in a name selects, and the
//! rules for `exit`'s argument. Like `line.rs`, nothing but `core` and no
//! syscalls, so the root crate's `tests/shell_commands.rs` can include it
//! with `#[path]` and test it on the host; the shell (`bin/shell.rs`) does
//! the printing and the syscalls. Keep it free of `crate::` paths.

/// The built-in commands. The shell `match`es on this to run one, so the
/// compiler insists every entry in `BUILTINS` has code behind it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Builtin {
    Help,
    Echo,
    Uptime,
    Exit,
}

/// One row of the built-in table: what to type, and what `help` says.
pub struct BuiltinInfo {
    pub builtin: Builtin,
    pub name: &'static str,
    pub usage: &'static str,
    pub about: &'static str,
}

/// One table drives both lookup and `help`, so a command can't exist
/// without being listed.
pub const BUILTINS: &[BuiltinInfo] = &[
    BuiltinInfo { builtin: Builtin::Help, name: "help", usage: "help", about: "list the built-in commands" },
    BuiltinInfo { builtin: Builtin::Echo, name: "echo", usage: "echo [args]", about: "print the arguments" },
    BuiltinInfo { builtin: Builtin::Uptime, name: "uptime", usage: "uptime", about: "time since boot" },
    BuiltinInfo {
        builtin: Builtin::Exit,
        name: "exit",
        usage: "exit [code]",
        about: "leave the shell (default code 0)",
    },
];

/// The built-in called exactly `name`. Exact and case-sensitive, like a Unix
/// shell: `HELP`, `hel` and `helpx` are unknown commands, never a guess at
/// the one that was meant (a guess is how a typo runs the wrong thing).
pub fn find_builtin(name: &str) -> Option<Builtin> {
    BUILTINS.iter().find(|info| info.name == name).map(|info| info.builtin)
}

/// Why `exit`'s arguments were refused. The shell reports it and keeps
/// running: exiting with a code the user didn't mean would hide the typo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitArgError {
    /// `exit 1 2`.
    TooManyArgs,
    /// Not made of decimal digits (`abc`, `1.5`, `0x10`, an empty string).
    NotANumber,
    /// A leading `+` or `-` (`+5`, `-1`). Rust's `u64` parser would take
    /// `+5`, but codes are unsigned and written one way, so a sign is
    /// refused rather than half-supported. `-1` gets this error, not
    /// `NotANumber`, because it is a number, just not a possible code.
    Signed,
    /// Digits, but more than `u64::MAX` (`18446744073709551616`). Refused
    /// rather than wrapped or clamped: `SYS_EXIT` takes a full `u64`, and
    /// a code that silently became a different one would be a lie.
    TooLarge,
}

/// `exit`'s arguments to the code to exit with: none means 0, one must be
/// plain decimal digits (leading zeros are fine) in `0..=u64::MAX`.
pub fn exit_code(args: &[&str]) -> Result<u64, ExitArgError> {
    match args {
        [] => Ok(0),
        [code] => parse_code(code),
        _ => Err(ExitArgError::TooManyArgs),
    }
}

fn parse_code(arg: &str) -> Result<u64, ExitArgError> {
    let digits = match arg.strip_prefix(['+', '-']) {
        Some(rest) if is_digits(rest) => return Err(ExitArgError::Signed),
        Some(_) => return Err(ExitArgError::NotANumber),
        None => arg,
    };
    if !is_digits(digits) {
        return Err(ExitArgError::NotANumber);
    }
    // Only overflow can fail now: the string is non-empty digits.
    digits.parse::<u64>().map_err(|_| ExitArgError::TooLarge)
}

fn is_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}
