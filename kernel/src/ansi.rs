//! Finds colour sequences (`ESC [ 33 m`) in the console's output, one
//! character at a time, since a program may send one in several writes. Only
//! `m` sequences with a single number are understood. Any other is swallowed
//! up to and including the first character that doesn't fit, and drawing goes
//! on from there. `core` only, with no `crate::` paths: the host tests include
//! this file with `#[path]`.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Normal,
    SawEscape,
    /// After `ESC [`: the number so far.
    Number(u16),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Draw(char),
    /// Part of a sequence, or of a broken one.
    Nothing,
    /// A finished sequence's number. `color::from_ansi` knows which are colours.
    SetColor(u16),
}

pub struct Parser {
    state: State,
}

impl Parser {
    pub const fn new() -> Self {
        Parser { state: State::Normal }
    }

    pub fn feed(&mut self, c: char) -> Action {
        match (self.state, c) {
            // ESC always starts a new sequence, even inside an unfinished one:
            // a program killed halfway through `ESC[33m` must not break the
            // next program's first sequence.
            (_, '\x1b') => {
                self.state = State::SawEscape;
                Action::Nothing
            }
            (State::Normal, c) => Action::Draw(c),
            (State::SawEscape, '[') => {
                self.state = State::Number(0);
                Action::Nothing
            }
            (State::SawEscape, _) => {
                self.state = State::Normal;
                Action::Nothing
            }
            (State::Number(n), '0'..='9') => {
                let digit = c as u16 - '0' as u16;
                // Saturating, because the program picks how many digits to
                // send: wrapping would turn 65569 into 33, yellow.
                self.state = State::Number(n.saturating_mul(10).saturating_add(digit));
                Action::Nothing
            }
            (State::Number(n), 'm') => {
                self.state = State::Normal;
                Action::SetColor(n)
            }
            (State::Number(_), _) => {
                self.state = State::Normal;
                Action::Nothing
            }
        }
    }
}
