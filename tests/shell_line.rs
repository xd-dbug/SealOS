//! #55, #60, #61, #63: the shell's line editor and parser, tested on the
//! host. The user crate builds only for seal_os and has no test harness, so
//! this includes the module's source directly; it compiles here because
//! `line.rs` uses nothing but `core`.

#[path = "../user/src/line.rs"]
#[allow(dead_code)]
mod line;

use line::{Action, CTRL_C, CTRL_D, LINE_CAPACITY, LineEditor, MAX_ARGS, Parsed, parse};

const BS: u8 = 0x08;

/// Feeds `input` and returns the action for each byte.
fn feed(editor: &mut LineEditor, input: &[u8]) -> Vec<Action> {
    input.iter().map(|&byte| editor.feed(byte)).collect()
}

#[test]
fn typing_echoes_and_enter_submits() {
    let mut editor = LineEditor::new();
    let actions = feed(&mut editor, b"hi\n");
    assert_eq!(actions, [Action::Echo(b'h'), Action::Echo(b'i'), Action::Submit]);
    assert_eq!(editor.line(), "hi");
}

#[test]
fn backspace_removes_the_last_byte() {
    let mut editor = LineEditor::new();
    let actions = feed(&mut editor, &[b'a', b'b', BS, b'c', b'\n']);
    assert_eq!(
        actions,
        [Action::Echo(b'a'), Action::Echo(b'b'), Action::Erase, Action::Echo(b'c'), Action::Submit]
    );
    assert_eq!(editor.line(), "ac");
}

#[test]
fn backspace_on_an_empty_line_does_nothing() {
    let mut editor = LineEditor::new();
    assert_eq!(editor.feed(BS), Action::Ignore);
    assert_eq!(editor.line(), "");
    // Also once a line has been typed and fully erased: no underflow.
    assert_eq!(feed(&mut editor, &[b'x', BS, BS, BS]), [
        Action::Echo(b'x'),
        Action::Erase,
        Action::Ignore,
        Action::Ignore
    ]);
    assert_eq!(editor.feed(b'y'), Action::Echo(b'y'));
    assert_eq!(editor.line(), "y");
}

#[test]
fn del_erases_like_backspace() {
    let mut editor = LineEditor::new();
    assert_eq!(feed(&mut editor, &[b'a', 0x7f]), [Action::Echo(b'a'), Action::Erase]);
    assert_eq!(editor.line(), "");
}

#[test]
fn carriage_return_submits_too() {
    let mut editor = LineEditor::new();
    assert_eq!(feed(&mut editor, b"ok\r"), [Action::Echo(b'o'), Action::Echo(b'k'), Action::Submit]);
}

/// Types `n` copies of `byte`, checking only the first `LINE_CAPACITY` echo.
fn type_n(editor: &mut LineEditor, byte: u8, n: usize) {
    for i in 0..n {
        let expected = if i < LINE_CAPACITY { Action::Echo(byte) } else { Action::Ignore };
        assert_eq!(editor.feed(byte), expected, "byte {i}");
    }
}

#[test]
fn exactly_a_full_line_submits_normally() {
    let mut editor = LineEditor::new();
    type_n(&mut editor, b'a', LINE_CAPACITY);
    assert_eq!(editor.feed(b'\n'), Action::Submit);
    assert_eq!(editor.line().len(), LINE_CAPACITY);
}

/// #60: one byte too many and Enter runs nothing, and the next line starts
/// with nothing left over from the rejected one.
#[test]
fn one_byte_over_is_rejected_and_the_next_line_starts_clean() {
    let mut editor = LineEditor::new();
    type_n(&mut editor, b'a', LINE_CAPACITY + 1);
    assert_eq!(editor.line().len(), LINE_CAPACITY, "the overflow byte was stored");
    assert!(editor.line().bytes().all(|b| b == b'a'));
    assert_eq!(editor.feed(b'\n'), Action::TooLong);
    assert_eq!(editor.line(), "", "TooLong must leave a fresh line");
    assert!(editor.is_empty());
    assert_eq!(feed(&mut editor, b"ok\n"), [Action::Echo(b'o'), Action::Echo(b'k'), Action::Submit]);
    assert_eq!(editor.line(), "ok");
}

/// The issue's own example: `exit 12` with room for only `exit 1` must not
/// run `exit 1`.
#[test]
fn an_overflowed_command_never_runs_its_prefix() {
    let mut editor = LineEditor::new();
    type_n(&mut editor, b' ', LINE_CAPACITY - 6);
    feed(&mut editor, b"exit 1");
    assert_eq!(editor.feed(b'2'), Action::Ignore);
    assert_eq!(editor.feed(b'\n'), Action::TooLong);
}

/// The chosen backspace rule: unseen overflow bytes go first, with nothing
/// to draw (`Ignore`), and once they're gone the line is exactly what is on
/// screen and valid again. Then backspace erases visible bytes as usual.
#[test]
fn erasing_back_under_the_cap_makes_the_line_valid_again() {
    let mut editor = LineEditor::new();
    type_n(&mut editor, b'a', LINE_CAPACITY + 2);
    assert_eq!(editor.feed(BS), Action::Ignore, "first unseen byte");
    assert_eq!(editor.feed(0x7f), Action::Ignore, "second unseen byte (DEL)");
    // Still exactly what is on screen, and now it runs.
    assert_eq!(editor.line().len(), LINE_CAPACITY);
    assert_eq!(editor.feed(BS), Action::Erase, "back to visible bytes");
    assert_eq!(editor.feed(b'z'), Action::Echo(b'z'));
    assert_eq!(editor.feed(b'\n'), Action::Submit);
    assert!(editor.line().ends_with("az"));
}

#[test]
fn erasing_only_some_of_the_overflow_still_rejects() {
    let mut editor = LineEditor::new();
    type_n(&mut editor, b'a', LINE_CAPACITY + 3);
    feed(&mut editor, &[BS, BS]);
    assert_eq!(editor.feed(b'\n'), Action::TooLong);
}

#[test]
fn ctrl_c_discards_the_line_without_running_it() {
    let mut editor = LineEditor::new();
    feed(&mut editor, b"exit 3");
    assert_eq!(editor.feed(CTRL_C), Action::Cancel);
    assert_eq!(editor.line(), "", "Cancel must leave a fresh line");
    // An empty line cancels too (a fresh prompt, like a terminal).
    assert_eq!(editor.feed(CTRL_C), Action::Cancel);
    // The next line is typed from scratch.
    assert_eq!(feed(&mut editor, b"hi\n"), [Action::Echo(b'h'), Action::Echo(b'i'), Action::Submit]);
    assert_eq!(editor.line(), "hi");
}

/// Ctrl-C is the way out of an overlong line without the error.
#[test]
fn ctrl_c_also_clears_an_overflowed_line() {
    let mut editor = LineEditor::new();
    type_n(&mut editor, b'a', LINE_CAPACITY + 5);
    assert_eq!(editor.feed(CTRL_C), Action::Cancel);
    assert!(editor.is_empty());
    assert_eq!(feed(&mut editor, b"x\n"), [Action::Echo(b'x'), Action::Submit]);
}

#[test]
fn ctrl_d_on_an_empty_line_ends_input() {
    let mut editor = LineEditor::new();
    assert_eq!(editor.feed(CTRL_D), Action::EndOfInput);
    // Also once a typed line has been erased back to nothing.
    let mut editor = LineEditor::new();
    feed(&mut editor, &[b'a', BS]);
    assert_eq!(editor.feed(CTRL_D), Action::EndOfInput);
}

/// It must never submit a partial line, so on a non-empty one it is a no-op.
#[test]
fn ctrl_d_on_a_non_empty_line_does_nothing() {
    let mut editor = LineEditor::new();
    feed(&mut editor, b"echo hi");
    assert_eq!(editor.feed(CTRL_D), Action::Ignore);
    assert_eq!(editor.line(), "echo hi");
    assert_eq!(editor.feed(b'\n'), Action::Submit);
    // Nor on an overlong one: only Enter (rejected) or Ctrl-C leave that.
    let mut editor = LineEditor::new();
    type_n(&mut editor, b'a', LINE_CAPACITY + 1);
    assert_eq!(editor.feed(CTRL_D), Action::Ignore);
}

/// The kernel maps every Ctrl+letter to its control byte, so these two
/// arrive as the bytes backspace and Enter already use. Deliberate (it is
/// what terminals do); this pins down that they behave as those keys.
#[test]
fn ctrl_h_erases_and_ctrl_j_submits() {
    const CTRL_H: u8 = 0x08;
    const CTRL_J: u8 = 0x0a;
    let mut editor = LineEditor::new();
    assert_eq!(feed(&mut editor, &[b'a', b'b', CTRL_H, CTRL_J]), [
        Action::Echo(b'a'),
        Action::Echo(b'b'),
        Action::Erase,
        Action::Submit
    ]);
    assert_eq!(editor.line(), "a");
}

/// #63: no byte value panics the editor, and only printable ASCII is ever
/// stored. Checked in every state that matters: empty, part-typed, full and
/// overflowed, with each byte fed to its own fresh copy of the state.
#[test]
fn every_byte_value_is_safe_in_every_state() {
    let fills = [0, 1, LINE_CAPACITY - 1, LINE_CAPACITY, LINE_CAPACITY + 1];
    for fill in fills {
        for byte in 0..=255u8 {
            let mut editor = LineEditor::new();
            type_n(&mut editor, b'q', fill);
            let action = editor.feed(byte);
            assert!(
                editor.line().bytes().all(|b| (b' '..=b'~').contains(&b)),
                "byte {byte:#04x} after {fill} let a non-printable in"
            );
            assert!(editor.line().len() <= LINE_CAPACITY);
            let printable = (b' '..=b'~').contains(&byte);
            if let Action::Echo(echoed) = action {
                assert!(printable && echoed == byte, "byte {byte:#04x} echoed as {echoed:#04x}");
            }
        }
    }
    // And all 256 in a row, three times over, through one editor.
    let mut editor = LineEditor::new();
    for _ in 0..3 {
        for byte in 0..=255u8 {
            editor.feed(byte);
            assert!(editor.line().bytes().all(|b| (b' '..=b'~').contains(&b)));
        }
    }
}

#[test]
fn non_ascii_and_control_bytes_never_enter_the_line() {
    let mut editor = LineEditor::new();
    // "é" as UTF-8, a NUL, an escape, a tab.
    for byte in [0xc3, 0xa9, 0x00, 0x1b, b'\t'] {
        assert_eq!(editor.feed(byte), Action::Ignore, "byte {byte:#x}");
    }
    assert_eq!(editor.line(), "");
    // So a backspace can never cut a character in half: there is nothing
    // multi-byte to cut.
    assert_eq!(feed(&mut editor, &[b'a', 0xc3, 0xa9, BS]), [
        Action::Echo(b'a'),
        Action::Ignore,
        Action::Ignore,
        Action::Erase
    ]);
    assert_eq!(editor.line(), "");
}

#[test]
fn clear_starts_a_new_line() {
    let mut editor = LineEditor::new();
    feed(&mut editor, b"first\n");
    editor.clear();
    assert_eq!(editor.line(), "");
    feed(&mut editor, b"second");
    assert_eq!(editor.line(), "second");
}

fn command(line: &str) -> (&str, Vec<&str>) {
    match parse(line) {
        Parsed::Command(command) => (command.name, command.args().to_vec()),
        other => panic!("{line:?} parsed as {other:?}"),
    }
}

#[test]
fn splits_into_name_and_arguments() {
    assert_eq!(command("echo hi there"), ("echo", vec!["hi", "there"]));
    assert_eq!(command("help"), ("help", vec![]));
}

#[test]
fn extra_whitespace_never_makes_an_empty_argument() {
    assert_eq!(command("  echo  hi  there "), ("echo", vec!["hi", "there"]));
    assert_eq!(command("\techo\t\thi "), ("echo", vec!["hi"]));
}

#[test]
fn empty_and_blank_lines_are_no_command() {
    assert_eq!(parse(""), Parsed::Empty);
    assert_eq!(parse("     "), Parsed::Empty);
    assert_eq!(parse(" \t "), Parsed::Empty);
}

#[test]
fn tabs_separate_words_like_spaces() {
    assert_eq!(command("echo\ta\tb"), ("echo", vec!["a", "b"]));
    assert_eq!(command("echo \t a\t \tb"), ("echo", vec!["a", "b"]));
}

#[test]
fn too_many_arguments_is_an_error_not_a_truncation() {
    let exactly = format!("cmd{}", " a".repeat(MAX_ARGS));
    assert_eq!(command(&exactly).1.len(), MAX_ARGS);
    let over = format!("cmd{}", " a".repeat(MAX_ARGS + 1));
    assert_eq!(parse(&over), Parsed::TooManyArgs);
}

/// The editor's output is the parser's input: the issue's own example, end
/// to end.
#[test]
fn an_edited_line_parses_as_typed() {
    let mut editor = LineEditor::new();
    feed(&mut editor, &[b'e', b'c', b'h', b'x', BS, b'o', b' ', b' ', b'h', b'i', b'\n']);
    assert_eq!(command(editor.line()), ("echo", vec!["hi"]));
}
