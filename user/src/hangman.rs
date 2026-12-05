//! The rules of `hangman`: a word, the letters guessed so far, and what one
//! key does to them. No syscalls and nothing but `core`, like `line.rs`, so
//! the root crate's `tests/hangman.rs` can include this file with `#[path]`
//! and test it on the host; the shell (`bin/shell.rs`) reads the keys and
//! draws the board. Keep it free of `crate::` paths.

use core::fmt::{self, Write};

/// Wrong guesses allowed: head, body, two arms, two legs.
pub const MAX_LIVES: u32 = 6;

/// Ctrl-C as the kernel delivers it. Spelled out again rather than taken
/// from `line.rs`, which this file can't name (see the top of the file).
pub const CTRL_C: u8 = 0x03;

/// The words a game can pick. Lowercase `a..=z` only: `bit` has no bit for
/// anything else, and a word with such a byte could never be won. The host
/// tests check every entry.
pub const WORDS: &[&str] = &[
    "kernel",
    "interrupt",
    "scheduler",
    "syscall",
    "paging",
    "allocator",
    "framebuffer",
    "keyboard",
    "register",
    "pointer",
    "process",
    "thread",
    "stack",
    "heap",
    "segment",
    "privilege",
    "bootloader",
    "exception",
    "preemption",
    "context",
    "seal",
    "shell",
    "memory",
    "mutex",
];

/// The word for `seed`; the same seed always gives the same word, which is
/// what makes `hangman <n>` reproducible.
///
/// The seed is mixed before it picks: the shell's default seed is
/// `uptime_ms()`, which moves in 10 ms steps, so `seed % WORDS.len()` alone
/// would only ever reach the words whose index shares a factor with 10.
pub fn pick_word(seed: u64) -> &'static str {
    WORDS[(mix(seed) % WORDS.len() as u64) as usize]
}

/// SplitMix64's output step: every input bit affects every output bit, so
/// seeds that differ by a little give unrelated words. There is no RNG here,
/// only one number per game, so a mixing function is all that's needed.
fn mix(seed: u64) -> u64 {
    let mut x = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// The bit in `Game::tried` that stands for `letter`, which must be in
/// `b'a'..=b'z'` (anything else would shift past bit 25, or underflow).
fn bit(letter: u8) -> u32 {
    1 << (letter - b'a')
}

/// One game. Only the word and the guesses are stored; the masked word, the
/// wrong guesses, the lives left and whether the game is over all follow from
/// them, so there is no count that could disagree with `tried`. The fields
/// are private so that `tried` only ever changes through the rules.
///
/// A consequence: the order of the guesses isn't kept, so the wrong ones are
/// shown in alphabetical order.
pub struct Game {
    word: &'static str,
    /// One bit per letter guessed: bit 0 is `a`, bit 25 is `z`.
    tried: u32,
}

/// What one key did, for the shell to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Ctrl-C: the player gave up. The game is left as it was.
    Cancel,
    /// A new letter that is in the word, and the word isn't complete yet.
    Correct,
    /// A new letter that isn't in the word, with lives still left.
    Wrong,
    /// A letter already guessed, right or wrong. Costs nothing.
    Repeat,
    /// The guess that completed the word.
    Won,
    /// The guess that used up the last life.
    Lost,
    /// Not a guess (a digit, punctuation, Enter, another control byte, a
    /// non-ASCII byte), or any key after the game has ended. Nothing changed
    /// and nothing should be shown.
    Ignore,
}

impl Game {
    /// `word` must be lowercase `a..=z` (every entry of `WORDS` is).
    pub fn new(word: &'static str) -> Self {
        Self { word, tried: 0 }
    }

    pub fn word(&self) -> &'static str {
        self.word
    }

    /// Whether `letter` has been guessed in this game. Only `a..=z` can have
    /// been, so anything else is `false`.
    pub fn has_tried(&self, letter: u8) -> bool {
        letter.is_ascii_lowercase() && self.tried & bit(letter) != 0
    }

    /// Applies one key, in this order:
    /// 1. once the game has ended, every key is ignored, so a key typed
    ///    after the last guess can't turn a win into something else;
    /// 2. Ctrl-C gives up;
    /// 3. uppercase counts as lowercase (Caps Lock shouldn't cost a turn), so
    ///    `E` after `e` is a repeat;
    /// 4. anything that isn't then `a..=z` is ignored;
    /// 5. a letter already guessed is a repeat, checked *before* it is
    ///    recorded, or every guess would find its own bit;
    /// 6. the letter is recorded, and only then is the game checked for a
    ///    win or a loss, so the check counts this guess.
    pub fn feed(&mut self, byte: u8) -> Outcome {
        if self.is_won() || self.is_lost() {
            return Outcome::Ignore;
        }
        if byte == CTRL_C {
            return Outcome::Cancel;
        }
        let letter = byte.to_ascii_lowercase();
        if !letter.is_ascii_lowercase() {
            return Outcome::Ignore;
        }
        if self.has_tried(letter) {
            return Outcome::Repeat;
        }
        self.tried |= bit(letter);
        match (self.letters() & bit(letter) != 0, self.is_won(), self.is_lost()) {
            (true, true, _) => Outcome::Won,
            (true, false, _) => Outcome::Correct,
            (false, _, true) => Outcome::Lost,
            (false, _, false) => Outcome::Wrong,
        }
    }

    /// Guessed letters that aren't in the word.
    pub fn wrong_guesses(&self) -> u32 {
        (self.tried & !self.letters()).count_ones()
    }

    pub fn lives_left(&self) -> u32 {
        MAX_LIVES.saturating_sub(self.wrong_guesses())
    }

    /// Every letter of the word has been guessed.
    pub fn is_won(&self) -> bool {
        self.letters() & !self.tried == 0
    }

    pub fn is_lost(&self) -> bool {
        self.wrong_guesses() >= MAX_LIVES
    }

    /// The letters of the word, as bits like `tried`'s. Worked out on demand
    /// rather than stored: the word is at most a dozen bytes, and a stored
    /// copy would be one more field to keep in step.
    fn letters(&self) -> u32 {
        self.word.bytes().fold(0, |bits, letter| bits | bit(letter))
    }

    /// The board: the gallows, one part per wrong guess, with the masked
    /// word, the wrong guesses and the lives left beside it. Every line ends
    /// in a visible character (no trailing spaces), so a transcript test can
    /// compare it exactly.
    ///
    /// ```text
    ///   +---+
    ///   |   |    word  s e _ _
    ///   O   |    wrong b c d
    ///  /|   |    lives 3
    ///       |
    ///       |
    /// =========
    /// ```
    pub fn render(&self, out: &mut impl Write) -> fmt::Result {
        let wrong = self.wrong_guesses();
        // The body part drawn once `n` guesses have been wrong.
        let part = |n: u32, drawn: char| if wrong >= n { drawn } else { ' ' };
        let letters = self.letters();

        writeln!(out, "  +---+")?;
        write!(out, "  |   |    word ")?;
        for letter in self.word.bytes() {
            let shown = if self.has_tried(letter) { letter as char } else { '_' };
            write!(out, " {}", shown)?;
        }
        writeln!(out)?;
        write!(out, "  {}   |    wrong", part(1, 'O'))?;
        for letter in b'a'..=b'z' {
            if self.has_tried(letter) && letters & bit(letter) == 0 {
                write!(out, " {}", letter as char)?;
            }
        }
        writeln!(out)?;
        let lives = self.lives_left();
        writeln!(out, " {}{}{}  |    lives {}", part(3, '/'), part(2, '|'), part(4, '\\'), lives)?;
        writeln!(out, " {} {}  |", part(5, '/'), part(6, '\\'))?;
        writeln!(out, "      |")?;
        writeln!(out, "=========")
    }
}
