//! #63: what the shell's commands mean, tested on the host: built-in lookup
//! (`find_builtin`) and the `exit` argument rules (`exit_code`); since the
//! stretch commands (#68-#70), also `kill`'s (`kill_target`), and since #73
//! `hangman`'s seed (`hangman_seed`). Included
//! from the user crate with `#[path]`, as `shell_line.rs` does `line.rs`.

#[path = "../user/src/commands.rs"]
#[allow(dead_code)]
mod commands;

use commands::{
    BUILTINS, Builtin, ExitArgError, KillArgError, SeedArgError, exit_code, find_builtin, hangman_seed, kill_target,
};

#[test]
fn every_listed_builtin_is_found_under_its_own_name() {
    for info in BUILTINS {
        assert_eq!(find_builtin(info.name), Some(info.builtin), "{}", info.name);
    }
    assert_eq!(find_builtin("help"), Some(Builtin::Help));
    assert_eq!(find_builtin("exit"), Some(Builtin::Exit));
    assert_eq!(find_builtin("fetch"), Some(Builtin::Fetch));
    assert_eq!(find_builtin("ps"), Some(Builtin::Ps));
    assert_eq!(find_builtin("kill"), Some(Builtin::Kill));
    assert_eq!(find_builtin("hangman"), Some(Builtin::Hangman));
}

/// `help` prints `usage` in a 12-column field; a longer one would push its
/// description out of line with the others.
#[test]
fn every_usage_fits_the_help_column() {
    for info in BUILTINS {
        assert!(info.usage.len() < 12, "{:?} is too wide for help", info.usage);
        assert!(info.usage.starts_with(info.name), "{:?} doesn't start with its name", info.usage);
    }
}

#[test]
fn builtin_names_are_unique() {
    for (i, a) in BUILTINS.iter().enumerate() {
        for b in &BUILTINS[i + 1..] {
            assert_ne!(a.name, b.name);
            assert_ne!(a.builtin, b.builtin);
        }
    }
}

/// Exact and case-sensitive: near misses are unknown commands.
#[test]
fn near_miss_names_are_unknown() {
    for name in [
        "hel", "helpx", "HELP", "Help", "ech", "echo2", "exit0", "EXIT", "", "uptime!", "Fetch", "neofetch", "PS",
        "pss", "kil", "killall", "hangma", "Hangman", "hangman7",
    ] {
        assert_eq!(find_builtin(name), None, "{name:?} matched a builtin");
    }
}

#[test]
fn exit_with_no_argument_is_code_zero() {
    assert_eq!(exit_code(&[]), Ok(0));
}

#[test]
fn exit_takes_plain_decimal_digits() {
    assert_eq!(exit_code(&["0"]), Ok(0));
    assert_eq!(exit_code(&["7"]), Ok(7));
    assert_eq!(exit_code(&["007"]), Ok(7), "leading zeros are still decimal");
    assert_eq!(exit_code(&["101"]), Ok(101));
}

#[test]
fn exit_takes_the_whole_u64_range() {
    assert_eq!(exit_code(&["18446744073709551615"]), Ok(u64::MAX));
}

#[test]
fn one_past_u64_max_is_too_large() {
    assert_eq!(exit_code(&["18446744073709551616"]), Err(ExitArgError::TooLarge));
    assert_eq!(exit_code(&["99999999999999999999999999"]), Err(ExitArgError::TooLarge));
}

/// Signs are refused, `+5` included, although Rust's own parser accepts it.
#[test]
fn signed_codes_are_refused() {
    assert_eq!(exit_code(&["-1"]), Err(ExitArgError::Signed));
    assert_eq!(exit_code(&["+5"]), Err(ExitArgError::Signed));
    assert_eq!(exit_code(&["-0"]), Err(ExitArgError::Signed));
    assert_eq!("+5".parse::<u64>(), Ok(5), "the case this rule exists for");
}

#[test]
fn anything_else_is_not_a_number() {
    for arg in ["abc", "1.5", "0x10", "1a", "--1", "+-1", "-", "+", "", " 1", "1 ", "١"] {
        assert_eq!(exit_code(&[arg]), Err(ExitArgError::NotANumber), "{arg:?}");
    }
}

#[test]
fn more_than_one_argument_is_refused() {
    assert_eq!(exit_code(&["1", "2"]), Err(ExitArgError::TooManyArgs));
    assert_eq!(exit_code(&["abc", "def"]), Err(ExitArgError::TooManyArgs));
}

#[test]
fn kill_needs_exactly_one_id() {
    assert_eq!(kill_target(&[]), Err(KillArgError::Missing));
    assert_eq!(kill_target(&["1", "2"]), Err(KillArgError::TooManyArgs));
    assert_eq!(kill_target(&["abc", "def"]), Err(KillArgError::TooManyArgs));
}

/// The same number rules as `exit`: digits only, the whole `u64` range,
/// no signs, nothing past `u64::MAX`.
#[test]
fn kill_ids_follow_the_exit_number_rules() {
    assert_eq!(kill_target(&["0"]), Ok(0));
    assert_eq!(kill_target(&["03"]), Ok(3));
    assert_eq!(kill_target(&["18446744073709551615"]), Ok(u64::MAX));
    assert_eq!(kill_target(&["18446744073709551616"]), Err(KillArgError::TooLarge));
    assert_eq!(kill_target(&["-1"]), Err(KillArgError::Signed));
    assert_eq!(kill_target(&["+3"]), Err(KillArgError::Signed));
    for arg in ["abc", "1.5", "0x3", "", "-", "+-3", "shell"] {
        assert_eq!(kill_target(&[arg]), Err(KillArgError::NotANumber), "{arg:?}");
    }
}

/// No argument: the shell picks the seed.
#[test]
fn hangman_without_a_seed_leaves_it_to_the_shell() {
    assert_eq!(hangman_seed(&[]), Ok(None));
}

/// The same number rules as `exit` and `kill`, and at most one seed.
#[test]
fn hangman_seeds_follow_the_exit_number_rules() {
    assert_eq!(hangman_seed(&["0"]), Ok(Some(0)));
    assert_eq!(hangman_seed(&["039"]), Ok(Some(39)));
    assert_eq!(hangman_seed(&["18446744073709551615"]), Ok(Some(u64::MAX)));
    assert_eq!(hangman_seed(&["18446744073709551616"]), Err(SeedArgError::TooLarge));
    assert_eq!(hangman_seed(&["-1"]), Err(SeedArgError::Signed));
    assert_eq!(hangman_seed(&["+3"]), Err(SeedArgError::Signed));
    for arg in ["abc", "1.5", "0x3", "", "-", "+-3", "seal"] {
        assert_eq!(hangman_seed(&[arg]), Err(SeedArgError::NotANumber), "{arg:?}");
    }
    assert_eq!(hangman_seed(&["1", "2"]), Err(SeedArgError::TooManyArgs));
    assert_eq!(hangman_seed(&["abc", "def"]), Err(SeedArgError::TooManyArgs));
}
