//! The shell's line editor and command parser: bytes in, actions and tokens
//! out. No syscalls and nothing but `core`, on purpose: the user crate has no
//! test harness (its only target is seal_os itself), so the root crate's
//! `tests/shell_line.rs` includes this file with `#[path]` and tests it on
//! the host. Keep it free of `crate::` paths or that stops compiling.
//!
//! No allocator either, so the line and the argument list are fixed arrays.

/// Longest line the editor holds. Short enough that prompt + line fits on
/// one console row at any plausible resolution (the framebuffer console can't
/// back up across a wrapped line, design-review item 40), long enough for any
/// built-in. A longer line is an error (`Action::TooLong`), not a reason to
/// raise this.
pub const LINE_CAPACITY: usize = 100;

/// Most arguments one command can take (the name not counted).
pub const MAX_ARGS: usize = 16;

/// Ctrl-C as the kernel delivers it (ASCII ETX, `input::CTRL_C` there).
pub const CTRL_C: u8 = 0x03;

/// Ctrl-D as the kernel delivers it (ASCII EOT, `input::CTRL_D` there).
pub const CTRL_D: u8 = 0x04;

/// What the caller should do on screen after feeding the editor one byte.
/// The editor decides, the caller draws: that split is what keeps this
/// testable without a console.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// The byte joined the line; show it.
    Echo(u8),
    /// The last byte left the line; rub it out.
    Erase,
    /// Enter: the line is complete. Read it with `line`, then `clear`.
    Submit,
    /// Enter on a line longer than `LINE_CAPACITY`: run nothing and say so.
    /// The editor has already started a new line.
    TooLong,
    /// Ctrl-C: the line is thrown away unrun, whatever state it was in. The
    /// editor has already started a new line.
    Cancel,
    /// Ctrl-D on an empty line: the user has nothing more to type.
    EndOfInput,
    /// Nothing changed on screen and nothing should be shown.
    Ignore,
}

/// One line being typed. ASCII only: the keyboard path can deliver
/// multi-byte UTF-8, and a byte-wise backspace would cut such a character in
/// half and leave an invalid sequence, so non-ASCII bytes never enter the
/// line at all. One byte is then always one character and one screen cell.
///
/// Overlong lines (#60): bytes typed past `LINE_CAPACITY` aren't stored or
/// echoed, but they are *counted* (`overflow`), because they are part of the
/// line the user typed. Enter on such a line runs nothing
/// (`Action::TooLong`); running the part that fit would execute a command the
/// user never finished typing (`exit 1` out of `exit 12`). Backspace takes
/// the unseen bytes off first, one per press, with nothing to rub out on
/// screen, so erasing back under the cap makes the line valid again. What is
/// on screen is therefore always the start of the line as typed, and the
/// line runs only when all of it is on screen. (The other choice, an
/// overflow that sticks until Enter, would let backspace shorten the visible
/// line to something that looks fine and is still refused.)
pub struct LineEditor {
    bytes: [u8; LINE_CAPACITY],
    len: usize,
    /// Printable bytes typed past the cap and not yet erased.
    overflow: usize,
}

impl LineEditor {
    pub const fn new() -> Self {
        LineEditor { bytes: [0; LINE_CAPACITY], len: 0, overflow: 0 }
    }

    /// Applies one input byte.
    /// - Enter (`\n`, or `\r` from a terminal that sends it) submits, or is
    ///   `TooLong` if bytes were typed past the cap and not erased.
    /// - Backspace (`0x08`, which Ctrl-H also sends) or DEL (`0x7f`) removes
    ///   the last byte typed: an unseen overflow byte (`Ignore`, nothing to
    ///   draw) or the last stored one (`Erase`). On an empty line it is
    ///   ignored, so the caller never erases its prompt.
    /// - Ctrl-C cancels the line; Ctrl-D ends input on an empty line and is
    ///   ignored on any other (it must never submit a partial line).
    /// - Printable ASCII is appended, or counted as overflow when the line is
    ///   full (`Ignore`: the user sees typing stop).
    /// - Everything else (other control bytes, tab, non-ASCII) is ignored.
    pub fn feed(&mut self, byte: u8) -> Action {
        match byte {
            b'\n' | b'\r' if self.overflow > 0 => {
                self.clear();
                Action::TooLong
            }
            b'\n' | b'\r' => Action::Submit,
            0x08 | 0x7f if self.overflow > 0 => {
                self.overflow -= 1;
                Action::Ignore
            }
            0x08 | 0x7f if self.len == 0 => Action::Ignore,
            0x08 | 0x7f => {
                self.len -= 1;
                Action::Erase
            }
            CTRL_C => {
                self.clear();
                Action::Cancel
            }
            CTRL_D if self.is_empty() => Action::EndOfInput,
            b' '..=b'~' if self.len == LINE_CAPACITY => {
                // Saturating: a stuck key can't wrap the count back to zero
                // and make an overlong line look valid.
                self.overflow = self.overflow.saturating_add(1);
                Action::Ignore
            }
            b' '..=b'~' => {
                self.bytes[self.len] = byte;
                self.len += 1;
                Action::Echo(byte)
            }
            _ => Action::Ignore,
        }
    }

    /// The line so far, as stored (without any overflow). Always valid
    /// UTF-8, since only ASCII gets in; the fallback keeps this free of
    /// `unsafe` rather than covering a real case.
    pub fn line(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.len]).unwrap_or("")
    }

    /// True when nothing has been typed (or all of it was erased).
    pub fn is_empty(&self) -> bool {
        self.len == 0 && self.overflow == 0
    }

    /// Starts a new line. The caller's step after `Submit`; `TooLong` and
    /// `Cancel` have already done it.
    pub fn clear(&mut self) {
        self.len = 0;
        self.overflow = 0;
    }
}

impl Default for LineEditor {
    fn default() -> Self {
        Self::new()
    }
}

/// A command name and its arguments, borrowed from the line they were typed
/// on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Command<'a> {
    pub name: &'a str,
    args: [&'a str; MAX_ARGS],
    argc: usize,
}

impl<'a> Command<'a> {
    pub fn args(&self) -> &[&'a str] {
        &self.args[..self.argc]
    }
}

/// The outcome of splitting one line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Parsed<'a> {
    /// Empty or all whitespace: nothing to run.
    Empty,
    Command(Command<'a>),
    /// More than `MAX_ARGS` arguments. An error rather than a silent cut:
    /// running `echo` with some of its words missing would be a wrong answer.
    TooManyArgs,
}

/// Splits `line` on ASCII whitespace into a name and arguments. Leading,
/// trailing and repeated whitespace never produce an empty token. No quoting
/// or escapes yet.
pub fn parse(line: &str) -> Parsed<'_> {
    let mut tokens = line.split_ascii_whitespace();
    let Some(name) = tokens.next() else {
        return Parsed::Empty;
    };
    let mut args = [""; MAX_ARGS];
    let mut argc = 0;
    for token in tokens {
        if argc == MAX_ARGS {
            return Parsed::TooManyArgs;
        }
        args[argc] = token;
        argc += 1;
    }
    Parsed::Command(Command { name, args, argc })
}
