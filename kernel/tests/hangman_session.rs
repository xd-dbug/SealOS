#![no_std]
#![no_main]
#![feature(custom_test_frameworks)]
#![test_runner(kernel::test_runner)]
#![reexport_test_harness_main = "test_main"]

//! #73: `hangman` played in the embedded shell, at Ring 3, through
//! `input::inject`, against an exact transcript (the `SYS_WRITE` tap, as in
//! `shell_session`). The rules and the board are tested on the host
//! (`tests/hangman.rs`); this checks the shell's side: that keys reach the
//! game (a guess typed in the same burst as the command included), what is
//! echoed and printed for each kind of key, that every ending comes back to
//! the prompt, and that keys typed after the last guess are the next line.
//!
//! The rules file is included here too, as the kernel includes `abi.rs`, so
//! a mirror `Game` fed the same keys supplies the expected boards. The
//! script still says what each key should do (`guess`'s `want`).
//!
//! Preemption is off and the shell is the only other task, so one
//! `yield_now` runs it until it blocks in `read` again.

#[path = "../../user/src/hangman.rs"]
#[allow(dead_code)]
mod hangman;

use bootloader_api::BootInfo;
use core::fmt::{self, Write};
use core::panic::PanicInfo;
use hangman::{CTRL_C, Game, Outcome, WORDS, pick_word};
use kernel::allocator::used_bytes;
use kernel::interrupts::user_faults;
use kernel::programs::{SHELL, SHELL_PROMPT};
use kernel::scheduler::{finished_count, ready_count, set_preemption, spawn, yield_now};
use kernel::syscall::{last_exit_code, set_write_tap, user_exits};
use kernel::user::spawn_user_elf;
use kernel::{BOOTLOADER_CONFIG, input};
use spin::Mutex;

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
    test_main();
    loop {}
}

bootloader_api::entry_point!(test_kernel_main, config = &BOOTLOADER_CONFIG);

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    kernel::test_panic_handler(info)
}

/// The seed every scripted game uses. The host test
/// `the_same_seed_gives_the_same_word` pins it to "seal", the word the keys
/// below are chosen for.
const SEED: u64 = 39;

/// Text so far: what the shell wrote, or what it should have. Fixed-size so
/// neither side allocates (the heap check at the end is exact); text that
/// doesn't fit sets `overflowed` instead of being cut short unnoticed.
struct Text {
    bytes: [u8; 8192],
    len: usize,
    overflowed: bool,
}

impl Text {
    const fn new() -> Self {
        Text { bytes: [0; 8192], len: 0, overflowed: false }
    }

    fn push(&mut self, bytes: &[u8]) {
        let start = self.len;
        match self.bytes.get_mut(start..start + bytes.len()) {
            Some(slot) => {
                slot.copy_from_slice(bytes);
                self.len += bytes.len();
            }
            None => self.overflowed = true,
        }
    }

    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.len]).expect("non-UTF-8 text")
    }
}

impl Write for Text {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.push(s.as_bytes());
        Ok(())
    }
}

static TRANSCRIPT: Mutex<Text> = Mutex::new(Text::new());
static EXPECTED: Mutex<Text> = Mutex::new(Text::new());

fn record(bytes: &[u8]) {
    TRANSCRIPT.lock().push(bytes);
}

/// Adds `more` to what the shell should have written by now, then asserts
/// it wrote exactly that.
fn expect(step: &str, more: impl FnOnce(&mut Text) -> fmt::Result) {
    let mut expected = EXPECTED.lock();
    more(&mut expected).unwrap();
    let transcript = TRANSCRIPT.lock();
    assert!(!transcript.overflowed && !expected.overflowed, "text buffer too small");
    let (got, want) = (transcript.as_str(), expected.as_str());
    if got != want {
        // Everything here is ASCII, so any byte offset is a char boundary.
        let same = got.bytes().zip(want.bytes()).take_while(|(a, b)| a == b).count();
        let from = same.saturating_sub(80);
        panic!("after {}: the shell wrote {:?}, expected {:?}", step, &got[from..], &want[from..]);
    }
}

/// Types `keys` and lets the shell run until it has consumed them all and is
/// blocked in `read` again (or has exited).
fn type_keys(keys: &[u8]) {
    assert_eq!(input::inject(keys), keys.len(), "input buffer overflowed");
    yield_now();
    assert_eq!(input::len(), 0, "the shell stopped reading with input left");
}

/// What the shell prints when a game starts.
fn start(out: &mut Text, game: &Game) -> fmt::Result {
    writeln!(out, "guess the word one letter at a time; Ctrl-C gives up")?;
    game.render(out)?;
    write!(out, "guess: ")
}

/// What the shell prints for one key: feeds it to the mirror `game`, checks
/// the mirror agrees with the script's `want`, then writes the echo and the
/// board or message. After a guess the game goes on, so the line ends with
/// the next `guess: `; after an ending the shell's own prompt follows, which
/// the caller adds.
fn guess(out: &mut Text, game: &mut Game, key: u8, want: Outcome) -> fmt::Result {
    assert_eq!(game.feed(key), want, "the script is wrong about key {:#04x}", key);
    let letter = key.to_ascii_lowercase() as char;
    match want {
        Outcome::Ignore => return Ok(()),
        Outcome::Cancel => return write!(out, "^C\nthe word was {}\n", game.word()),
        Outcome::Repeat => write!(out, "{}\nalready tried {}\n", letter, letter)?,
        Outcome::Correct | Outcome::Wrong => {
            writeln!(out, "{}", letter)?;
            game.render(out)?;
        }
        Outcome::Won => {
            writeln!(out, "{}", letter)?;
            game.render(out)?;
            return writeln!(out, "you win: {}", game.word());
        }
        Outcome::Lost => {
            writeln!(out, "{}", letter)?;
            game.render(out)?;
            return writeln!(out, "you lose: the word was {}", game.word());
        }
    }
    write!(out, "guess: ")
}

/// The word the shell gave away on the last Ctrl-C (`the word was <w>`), as
/// the `'static` entry of `WORDS` it must be.
fn given_away_word() -> &'static str {
    let transcript = TRANSCRIPT.lock();
    let (_, rest) = transcript.as_str().rsplit_once("the word was ").expect("no word given away");
    let word = rest.split('\n').next().unwrap();
    WORDS.iter().find(|w| **w == word).copied().expect("the word isn't one of WORDS")
}

extern "C" fn does_nothing() {}

#[test_case]
fn hangman_games_in_the_shell_match_the_expected_transcript() {
    assert_eq!(pick_word(SEED), "seal", "the keys below are chosen for this word");
    // Warm-up so one-time allocations aren't counted in the baseline.
    spawn(does_nothing).unwrap();
    while ready_count() > 0 {
        yield_now();
    }
    let baseline = used_bytes();
    let faults = user_faults();
    let exits = user_exits();
    input::clear();
    set_write_tap(Some(record));

    // The command and the first guess are both waiting before the shell
    // exists, so its first `read` returns them together. The `s` belongs to
    // the game: it must not be left behind for the next prompt.
    assert_eq!(input::inject(b"hangman 39\ns"), 12);
    spawn_user_elf(SHELL).expect("shell failed to load");
    yield_now();
    assert_eq!(input::len(), 0);
    assert_eq!(ready_count(), 1, "the shell ended instead of waiting for input");
    let mut game = Game::new(pick_word(SEED));
    expect("the command with a guess typed ahead", |t| {
        write!(t, "{}hangman 39\n", SHELL_PROMPT)?;
        start(t, &game)?;
        guess(t, &mut game, b's', Outcome::Correct)
    });

    type_keys(b"x");
    expect("a wrong guess", |t| guess(t, &mut game, b'x', Outcome::Wrong));

    // `S` is `s`, already guessed: a repeat, which costs nothing.
    type_keys(b"S");
    expect("an uppercase repeat", |t| guess(t, &mut game, b'S', Outcome::Repeat));

    // Not guesses: a digit, space, Enter, backspace, Ctrl-D and a two-byte
    // UTF-8 key. No echo, no life lost, the `guess: ` prompt stays.
    const NOT_GUESSES: &[u8] = b"7 \n\x08\x04\xc3\xa9";
    type_keys(NOT_GUESSES);
    expect("keys that aren't guesses", |t| {
        for &key in NOT_GUESSES {
            guess(t, &mut game, key, Outcome::Ignore)?;
        }
        Ok(())
    });

    type_keys(b"E");
    expect("an uppercase guess", |t| guess(t, &mut game, b'E', Outcome::Correct));

    // The last two letters and, in the same burst, a command. The game ends
    // at `l`; what follows is the next line at the shell's prompt.
    type_keys(b"alecho after\n");
    expect("the winning guess, then a command typed ahead", |t| {
        guess(t, &mut game, b'a', Outcome::Correct)?;
        guess(t, &mut game, b'l', Outcome::Won)?;
        write!(t, "{}echo after\nafter\n{}", SHELL_PROMPT, SHELL_PROMPT)
    });

    // Six wrong guesses lose, and the word is given away.
    let mut game = Game::new(pick_word(SEED));
    type_keys(b"hangman 39\n");
    expect("a second game", |t| {
        write!(t, "hangman 39\n")?;
        start(t, &game)
    });
    type_keys(b"bcdfg");
    expect("five wrong guesses", |t| {
        for &key in b"bcdfg" {
            guess(t, &mut game, key, Outcome::Wrong)?;
        }
        Ok(())
    });
    type_keys(b"h");
    expect("the last life", |t| {
        guess(t, &mut game, b'h', Outcome::Lost)?;
        write!(t, "{}", SHELL_PROMPT)
    });

    // Ctrl-C mid-game gives up and comes back to the prompt.
    let mut game = Game::new(pick_word(SEED));
    type_keys(b"hangman 39\ns\x03");
    expect("giving up", |t| {
        write!(t, "hangman 39\n")?;
        start(t, &game)?;
        guess(t, &mut game, b's', Outcome::Correct)?;
        guess(t, &mut game, CTRL_C, Outcome::Cancel)?;
        write!(t, "{}", SHELL_PROMPT)
    });

    // Refused seeds start no game.
    type_keys(b"hangman -1\n");
    expect("a signed seed", |t| write!(t, "hangman -1\nhangman: no sign allowed: -1\n{}", SHELL_PROMPT));
    type_keys(b"hangman 1 2\n");
    expect("two seeds", |t| write!(t, "hangman 1 2\nhangman: one seed at most\n{}", SHELL_PROMPT));
    type_keys(b"hangman seal\n");
    expect("a word for a seed", |t| {
        write!(t, "hangman seal\nhangman: not a number: seal\n{}", SHELL_PROMPT)
    });

    // No seed: the clock picks, so which word isn't known in advance. Ctrl-C
    // gives it away; it must be one of `WORDS`, and the board before it must
    // have been that word's.
    type_keys(b"hangman\n\x03");
    let game = Game::new(given_away_word());
    expect("an unseeded game, given up", |t| {
        write!(t, "hangman\n")?;
        start(t, &game)?;
        write!(t, "^C\nthe word was {}\n{}", game.word(), SHELL_PROMPT)
    });

    type_keys(b"exit\n");
    while ready_count() > 0 {
        yield_now();
    }
    set_write_tap(None);
    expect("exit", |t| write!(t, "exit\n"));

    assert_eq!(last_exit_code(), 0, "101 means the shell panicked");
    assert_eq!(user_exits(), exits + 1);
    assert_eq!(user_faults(), faults, "a game is no reason to fault");
    assert_eq!(finished_count(), 0);
    assert_eq!(used_bytes(), baseline, "the shell's stack was not reaped");
}
