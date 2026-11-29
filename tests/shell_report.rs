//! #67-#69 on the host: the shared ABI records (`user/src/abi.rs`) and what
//! `fetch` and `ps` print from them (`user/src/report.rs`). Both are
//! included with `#[path]`, as `shell_line.rs` does `line.rs`. `abi` is
//! declared at this crate's root because `report.rs` reaches it as
//! `crate::abi`, the same path it has inside the user crate.

#[path = "../user/src/abi.rs"]
#[allow(dead_code)]
mod abi;

#[path = "../user/src/report.rs"]
#[allow(dead_code)]
mod report;

use abi::{
    NAME_LEN, SYSINFO_SIZE, SysInfo, TASK_INFO_SIZE, TaskInfo, TaskKind, TaskRunState, cpu_brand, name_field,
    name_str,
};
use report::{Bytes, LOGO, LOGO_WIDTH, Uptime, WIDE_COLUMNS, render_fetch, render_tasks};

/// The kernel tests' Ring 3 programs pass these sizes as literals (asm
/// can't name a Rust constant), so a change here must move those too.
#[test]
fn record_sizes_are_what_the_asm_tests_assume() {
    assert_eq!(SYSINFO_SIZE, 120);
    assert_eq!(TASK_INFO_SIZE, 48);
}

#[test]
fn as_bytes_covers_the_whole_record_in_field_order() {
    let mut info = SysInfo::zeroed();
    info.uptime_ms = 0x0102_0304_0506_0708;
    info.kernel_version = name_field("9.9.9");
    let bytes = info.as_bytes();
    assert_eq!(bytes.len(), SYSINFO_SIZE);
    assert_eq!(&bytes[..8], &0x0102_0304_0506_0708u64.to_le_bytes(), "uptime_ms is first");
    assert_eq!(&bytes[SYSINFO_SIZE - NAME_LEN..][..5], b"9.9.9", "kernel_version is last");

    let records = [TaskInfo { id: 7, ..TaskInfo::zeroed() }, TaskInfo { id: 9, ..TaskInfo::zeroed() }];
    let bytes = TaskInfo::slice_as_bytes(&records);
    assert_eq!(bytes.len(), 2 * TASK_INFO_SIZE);
    assert_eq!(&bytes[TASK_INFO_SIZE..][..8], &9u64.to_le_bytes(), "records sit end to end");
}

#[test]
fn names_round_trip_and_are_cut_at_a_character_boundary() {
    assert_eq!(name_str(&name_field("idle")), "idle");
    assert_eq!(name_str(&name_field("")), "");
    let exact = "sixteen-bytes-ok";
    assert_eq!(exact.len(), NAME_LEN);
    assert_eq!(name_str(&name_field(exact)), exact, "a full field has no NUL and still reads back");
    assert_eq!(name_str(&name_field("seventeen-bytes!!")), "seventeen-bytes!");
    // 15 ASCII bytes then a 2-byte 'é': the 'é' would straddle the end.
    assert_eq!(name_str(&name_field("aaaaaaaaaaaaaaaé")), "aaaaaaaaaaaaaaa");
}

#[test]
fn a_name_field_that_is_not_utf8_reads_as_a_question_mark() {
    let mut field = [0u8; NAME_LEN];
    field[0] = 0xff;
    assert_eq!(name_str(&field), "?");
}

#[test]
fn kinds_and_states_round_trip_and_unknown_values_are_none() {
    for kind in [TaskKind::Kernel, TaskKind::User] {
        assert_eq!(TaskKind::from_raw(kind.as_raw()), Some(kind));
    }
    for state in [TaskRunState::Ready, TaskRunState::Running] {
        assert_eq!(TaskRunState::from_raw(state.as_raw()), Some(state));
    }
    assert_eq!(TaskKind::from_raw(2), None);
    assert_eq!(TaskRunState::from_raw(u64::MAX), None);
}

/// Runs on the host's own CPU, which is also x86_64.
#[test]
fn cpu_brand_is_trimmed_and_fits_its_buffer() {
    let mut buf = [0u8; 48];
    let brand = cpu_brand(&mut buf);
    assert!(!brand.is_empty());
    assert!(brand.len() <= 48);
    assert_eq!(brand, brand.trim());
}

#[test]
fn bytes_use_binary_units_with_one_cut_decimal() {
    let cases = [
        (0, "0 B"),
        (1023, "1023 B"),
        (1024, "1.0 KiB"),
        (1536, "1.5 KiB"),
        (100 * 1024, "100.0 KiB"),
        (1024 * 1024 - 1, "1023.9 KiB"),
        (1024 * 1024, "1.0 MiB"),
        (128 * 1024 * 1024, "128.0 MiB"),
        (1 << 30, "1.0 GiB"),
        (u64::MAX, "15.9 EiB"),
    ];
    for (bytes, expected) in cases {
        assert_eq!(Bytes(bytes).to_string(), expected, "{bytes}");
    }
}

#[test]
fn uptime_drops_leading_zero_units_and_milliseconds() {
    let cases = [
        (0, "0s"),
        (999, "0s"),
        (1000, "1s"),
        (59_999, "59s"),
        (60_000, "1m 0s"),
        (3_600_000, "1h 0m 0s"),
        (3_723_000, "1h 2m 3s"),
        (86_400_000, "1d 0h 0m 0s"),
        (u64::MAX, "213503982334d 14h 25m 51s"),
    ];
    for (ms, expected) in cases {
        assert_eq!(Uptime(ms).to_string(), expected, "{ms}");
    }
}

fn sample_info(columns: u64) -> SysInfo {
    SysInfo {
        uptime_ms: 62_000,
        heap_used: 42 * 1024,
        heap_size: 100 * 1024,
        memory_used: 2 * 1024 * 1024,
        memory_total: 128 * 1024 * 1024,
        screen_width: 1280,
        screen_height: 800,
        text_columns: columns,
        text_rows: 50,
        tasks: 2,
        max_tasks: 8,
        kernel_name: name_field("seal_os"),
        kernel_version: name_field("0.1.0"),
    }
}

fn fetch_text(info: &SysInfo, cpu: &str) -> String {
    let mut out = String::new();
    render_fetch(&mut out, info, cpu).unwrap();
    out
}

#[test]
fn narrow_fetch_is_the_info_lines_alone() {
    let text = fetch_text(&sample_info(40), "Test CPU");
    let expected = "\
seal_os 0.1.0
-------------
OS         seal_os x86_64
Kernel     seal_os 0.1.0
Uptime     1m 2s
CPU        Test CPU
Memory     2.0 MiB / 128.0 MiB
Heap       42.0 KiB / 100.0 KiB
Resolution 1280x800 (40x50 text)
Tasks      2 / 8
";
    assert_eq!(text, expected);
}

#[test]
fn wide_fetch_puts_the_logo_beside_the_info() {
    let text = fetch_text(&sample_info(WIDE_COLUMNS as u64), "Test CPU");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), LOGO.len(), "as tall as the logo, which is taller than the info");
    for (i, art) in LOGO.iter().enumerate() {
        assert!(lines[i].starts_with(art), "line {i} {:?} doesn't start with the logo", lines[i]);
    }
    assert_eq!(&lines[0][LOGO_WIDTH..], "seal_os 0.1.0");
    assert_eq!(&lines[5][LOGO_WIDTH..], "CPU        Test CPU");
    assert_eq!(&lines[9][LOGO_WIDTH..], "Tasks      2 / 8");
    // Below the info lines the logo goes on alone, not padded.
    assert_eq!(lines[10], LOGO[10]);
    assert_eq!(lines[LOGO.len() - 1], LOGO[LOGO.len() - 1]);
    for line in &lines {
        assert_eq!(*line, line.trim_end(), "trailing spaces");
    }
}

/// With the longest possible CPU name, no line is wider than the column
/// count that turns the logo on, so nothing wraps.
#[test]
fn wide_fetch_fits_the_columns_that_enable_it() {
    assert!(LOGO.iter().all(|art| art.len() < LOGO_WIDTH), "the logo needs a gap before the text");
    let cpu = "X".repeat(48);
    let text = fetch_text(&sample_info(WIDE_COLUMNS as u64), &cpu);
    for line in text.lines() {
        assert!(line.len() <= WIDE_COLUMNS, "{} columns: {line:?}", line.len());
    }
    // One column fewer and the logo goes.
    let narrow = fetch_text(&sample_info(WIDE_COLUMNS as u64 - 1), &cpu);
    assert!(narrow.starts_with("seal_os 0.1.0\n"));
}

fn record(id: u64, kind: u64, state: u64, ticks: u64, name: &str) -> TaskInfo {
    TaskInfo { id, kind, state, ticks, name: name_field(name) }
}

#[test]
fn ps_prints_a_header_and_one_aligned_row_per_task() {
    let records = [record(3, 1, 1, 5, "shell"), record(0, 0, 0, 12345, "idle")];
    let mut out = String::new();
    render_tasks(&mut out, &records, 2).unwrap();
    // Not a `\`-continued literal: that would also eat each line's leading
    // spaces, which are the right-alignment being tested.
    let expected = concat!(
        "  ID  KIND    STATE       TICKS  NAME\n",
        "   3  user    running         5  shell\n",
        "   0  kernel  ready       12345  idle\n",
    );
    assert_eq!(out, expected);
}

#[test]
fn ps_shows_unknown_values_as_question_marks_and_counts_what_did_not_fit() {
    let records = [record(1, 7, 9, 0, "odd")];
    let mut out = String::new();
    render_tasks(&mut out, &records, 4).unwrap();
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines[1], "   1  ?       ?               0  odd");
    assert_eq!(lines[2], "(3 more not shown)");
}
