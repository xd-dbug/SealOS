//! #73 on the host: `hangman`'s rules, board and word choice
//! (`user/src/hangman.rs`), included with `#[path]` as `shell_line.rs` does
//! `line.rs`. The shell's side (reading keys, the transcript) is the kernel
//! test `hangman_session`.

#[path = "../user/src/hangman.rs"]
mod hangman;

use hangman::{CTRL_C, Game, MAX_LIVES, Outcome, WORDS, pick_word};

/// Feeds `keys` one at a time and returns what each did.
fn play(game: &mut Game, keys: &[u8]) -> Vec<Outcome> {
    keys.iter().map(|&key| game.feed(key)).collect()
}

fn board(game: &Game) -> String {
    let mut out = String::new();
    game.render(&mut out).unwrap();
    out
}

#[test]
fn a_new_game_has_nothing_guessed() {
    let game = Game::new("seal");
    assert_eq!(game.word(), "seal");
    assert_eq!(game.wrong_guesses(), 0);
    assert_eq!(game.lives_left(), MAX_LIVES);
    assert!(!game.is_won() && !game.is_lost());
    assert!((b'a'..=b'z').all(|letter| !game.has_tried(letter)));
}

#[test]
fn a_right_guess_costs_nothing_and_a_wrong_one_a_life() {
    let mut game = Game::new("seal");
    assert_eq!(game.feed(b'e'), Outcome::Correct);
    assert_eq!(game.lives_left(), MAX_LIVES);
    assert_eq!(game.feed(b'x'), Outcome::Wrong);
    assert_eq!(game.lives_left(), MAX_LIVES - 1);
    assert_eq!(game.wrong_guesses(), 1);
    assert!(game.has_tried(b'e') && game.has_tried(b'x'));
}

/// One guess shows the letter everywhere it appears: "kernel" has two `e`s.
#[test]
fn a_letter_that_appears_twice_is_one_guess() {
    let mut game = Game::new("kernel");
    assert_eq!(play(&mut game, b"e"), [Outcome::Correct]);
    assert!(board(&game).contains("word  _ e _ _ e _\n"));
    assert_eq!(play(&mut game, b"krnl"), [Outcome::Correct, Outcome::Correct, Outcome::Correct, Outcome::Won]);
}

/// A repeat costs nothing, whether the first try was right or wrong: the
/// check comes before the letter is recorded.
#[test]
fn a_repeated_guess_is_a_repeat_and_costs_nothing() {
    let mut game = Game::new("seal");
    assert_eq!(play(&mut game, b"sx"), [Outcome::Correct, Outcome::Wrong]);
    assert_eq!(play(&mut game, b"sxsx"), [Outcome::Repeat; 4]);
    assert_eq!(game.lives_left(), MAX_LIVES - 1);
}

#[test]
fn uppercase_counts_as_lowercase() {
    let mut game = Game::new("seal");
    assert_eq!(game.feed(b'S'), Outcome::Correct);
    assert!(game.has_tried(b's'));
    assert_eq!(game.feed(b's'), Outcome::Repeat);
    assert_eq!(game.feed(b'Q'), Outcome::Wrong);
    assert_eq!(game.feed(b'q'), Outcome::Repeat);
    assert_eq!(play(&mut game, b"EAL"), [Outcome::Correct, Outcome::Correct, Outcome::Won]);
}

/// Every byte that isn't a letter or Ctrl-C, from the keyboard path or not:
/// nothing changes, nothing is shown.
#[test]
fn anything_but_a_letter_or_ctrl_c_is_ignored() {
    let mut game = Game::new("seal");
    let before = board(&game);
    for byte in (0..=255u8).filter(|b| !b.is_ascii_alphabetic() && *b != CTRL_C) {
        assert_eq!(game.feed(byte), Outcome::Ignore, "byte {:#04x}", byte);
    }
    assert_eq!(board(&game), before);
    assert!(!game.has_tried(b'`') && !game.has_tried(b'{') && !game.has_tried(b'A'));
}

#[test]
fn ctrl_c_gives_up_and_changes_nothing() {
    let mut game = Game::new("seal");
    assert_eq!(game.feed(CTRL_C), Outcome::Cancel);
    play(&mut game, b"sx");
    let before = board(&game);
    assert_eq!(game.feed(CTRL_C), Outcome::Cancel);
    assert_eq!(board(&game), before);
}

#[test]
fn completing_the_word_wins() {
    let mut game = Game::new("seal");
    assert_eq!(
        play(&mut game, b"sxea"),
        [Outcome::Correct, Outcome::Wrong, Outcome::Correct, Outcome::Correct]
    );
    assert!(!game.is_won());
    assert_eq!(game.feed(b'l'), Outcome::Won);
    assert!(game.is_won() && !game.is_lost());
}

#[test]
fn the_last_life_loses() {
    let mut game = Game::new("seal");
    assert_eq!(play(&mut game, b"bcdfg"), [Outcome::Wrong; 5]);
    assert_eq!(game.lives_left(), 1);
    assert_eq!(game.feed(b'h'), Outcome::Lost);
    assert_eq!(game.lives_left(), 0);
    assert!(game.is_lost() && !game.is_won());
}

/// After the end, keys can't change the result: a right letter after a loss
/// isn't a win, a wrong one after a win isn't a loss, and Ctrl-C has nothing
/// to give up.
#[test]
fn every_key_is_ignored_once_the_game_is_over() {
    let mut lost = Game::new("seal");
    play(&mut lost, b"bcdfgh");
    let mut won = Game::new("seal");
    play(&mut won, b"seal");
    for game in [&mut lost, &mut won] {
        let before = board(game);
        assert_eq!(play(game, b"sealxyzE\x03\n"), [Outcome::Ignore; 10]);
        assert_eq!(board(game), before);
    }
    assert!(lost.is_lost() && !lost.is_won());
    assert!(won.is_won() && !won.is_lost());
}

#[test]
fn the_board_at_the_start() {
    assert_eq!(
        board(&Game::new("seal")),
        "  +---+\n\
         \x20 |   |    word  _ _ _ _\n\
         \x20     |    wrong\n\
         \x20     |    lives 6\n\
         \x20     |\n\
         \x20     |\n\
         =========\n"
    );
}

/// Wrong guesses are listed in alphabetical order, not the order typed: the
/// game keeps which letters were tried, not when.
#[test]
fn the_board_part_way() {
    let mut game = Game::new("seal");
    play(&mut game, b"dsbec");
    assert_eq!(
        board(&game),
        "  +---+\n\
         \x20 |   |    word  s e _ _\n\
         \x20 O   |    wrong b c d\n\
         \x20/|   |    lives 3\n\
         \x20     |\n\
         \x20     |\n\
         =========\n"
    );
}

#[test]
fn the_board_when_lost() {
    let mut game = Game::new("seal");
    play(&mut game, b"bcdfgh");
    assert_eq!(
        board(&game),
        "  +---+\n\
         \x20 |   |    word  _ _ _ _\n\
         \x20 O   |    wrong b c d f g h\n\
         \x20/|\\  |    lives 0\n\
         \x20/ \\  |\n\
         \x20     |\n\
         =========\n"
    );
}

/// Each wrong guess adds exactly one part, and no line ever ends in a space
/// (the transcript tests compare boards exactly).
#[test]
fn the_gallows_grows_one_part_per_wrong_guess() {
    let mut game = Game::new("seal");
    let mut drawn = 0;
    for (wrong, key) in b"bcdfgh".iter().enumerate() {
        game.feed(*key);
        let text = board(&game);
        assert!(text.lines().all(|line| !line.ends_with(' ')), "{:?}", text);
        // The body hangs in rows 2-4, left of the post in column 6.
        let parts: usize =
            text.lines().skip(2).take(3).map(|line| line[..6].chars().filter(|c| *c != ' ').count()).sum();
        assert_eq!(parts, wrong + 1, "after {} wrong: {:?}", wrong + 1, text);
        assert!(parts > drawn);
        drawn = parts;
    }
}

#[test]
fn every_word_is_lowercase_letters_and_listed_once() {
    assert!(!WORDS.is_empty());
    for (i, word) in WORDS.iter().enumerate() {
        assert!(!word.is_empty() && word.bytes().all(|b| b.is_ascii_lowercase()), "{:?}", word);
        assert!(!WORDS[i + 1..].contains(word), "{:?} is listed twice", word);
        // A word must be winnable within the board's width; a dozen letters
        // keeps `word  ...` well inside any console.
        assert!(word.len() <= 12, "{:?} is too long", word);
    }
}

#[test]
fn every_word_can_be_won() {
    for word in WORDS {
        let mut game = Game::new(word);
        let mut last = Outcome::Ignore;
        for letter in word.bytes() {
            // A letter seen before is a repeat, and one after the win (the
            // last `t` of "interrupt") is ignored: neither changes the result.
            match game.feed(letter) {
                Outcome::Repeat | Outcome::Ignore => {}
                outcome => last = outcome,
            }
        }
        assert_eq!(last, Outcome::Won, "{:?}", word);
        assert_eq!(game.lives_left(), MAX_LIVES);
    }
}

/// The kernel test `hangman_session` plays `hangman 39` and scripts its keys
/// for this word.
#[test]
fn the_same_seed_gives_the_same_word() {
    assert_eq!(pick_word(39), "seal");
    for seed in [0, 1, 39, 12_345, u64::MAX] {
        assert_eq!(pick_word(seed), pick_word(seed));
        assert!(WORDS.contains(&pick_word(seed)));
    }
}

/// The shell's default seed is `uptime_ms()`, a multiple of 10. Mixed, such
/// seeds still reach every word, and none of them twice as often as another.
#[test]
fn clock_seeds_reach_every_word_evenly() {
    let mut counts = vec![0u32; WORDS.len()];
    for ms in (0..240_000).step_by(10) {
        let word = pick_word(ms);
        counts[WORDS.iter().position(|w| *w == word).unwrap()] += 1;
    }
    let (min, max) = (*counts.iter().min().unwrap(), *counts.iter().max().unwrap());
    assert!(min > 0, "some word is never picked: {:?}", counts);
    assert!(max < 2 * min, "picks are lopsided: {:?}", counts);
}
