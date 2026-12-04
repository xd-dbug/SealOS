//! What `fetch` and `ps` print, given the records the kernel copied out.
//! Like `line.rs` and `commands.rs` it makes no syscalls and writes to any
//! `fmt::Write`, so the root crate's `tests/shell_report.rs` can check the
//! output on the host. It needs `crate::abi`, which that test declares at
//! its own root for exactly this reason.

use crate::abi::{SysInfo, TaskInfo, TaskKind, TaskRunState, name_str};
use core::fmt::{self, Write};

/// A byte count in binary units with one decimal, e.g. `1.5 KiB`. Below
/// 1 KiB it is whole bytes (`512 B`). The decimal is cut, not rounded, so a
/// value never reads as more than it is: 1023.99 KiB is `1023.9 KiB`, not
/// `1024.0 KiB`, which would look like it should have been `1.0 MiB`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bytes(pub u64);

impl fmt::Display for Bytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const UNITS: [&str; 6] = ["KiB", "MiB", "GiB", "TiB", "PiB", "EiB"];
        if self.0 < 1024 {
            return write!(f, "{} B", self.0);
        }
        // The largest unit the value has at least one of. u128 so
        // `bytes * 10` can't overflow even at `u64::MAX` (16 EiB).
        let mut unit = 0;
        let mut size: u128 = 1024;
        while unit + 1 < UNITS.len() && u128::from(self.0) >= size * 1024 {
            unit += 1;
            size *= 1024;
        }
        let tenths = u128::from(self.0) * 10 / size;
        write!(f, "{}.{} {}", tenths / 10, tenths % 10, UNITS[unit])
    }
}

/// A duration given in milliseconds, as days, hours, minutes and seconds,
/// leaving out leading units that are zero: `0s`, `42s`, `1m 0s`,
/// `2h 0m 5s`, `3d 4h 0m 0s`. Milliseconds are dropped; `uptime` already
/// shows them for anyone who wants precision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Uptime(pub u64);

impl fmt::Display for Uptime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let total = self.0 / 1000;
        let (days, hours, minutes, seconds) =
            (total / 86_400, total / 3600 % 24, total / 60 % 60, total % 60);
        if days > 0 {
            write!(f, "{}d {}h {}m {}s", days, hours, minutes, seconds)
        } else if hours > 0 {
            write!(f, "{}h {}m {}s", hours, minutes, seconds)
        } else if minutes > 0 {
            write!(f, "{}m {}s", minutes, seconds)
        } else {
            write!(f, "{}s", seconds)
        }
    }
}

/// `fetch`'s picture: a seal balancing a ball. Lines are padded to
/// `LOGO_WIDTH` when printed, so they needn't be the same length here.
/// Taller than the info lines, which sit beside its top rows (the way
/// neofetch lays out a tall logo).
pub const LOGO: &[&str] = &[
    r"                   ___",
    r"                 //   \\",
    r"                ||=====||",
    r"                 \\___//",
    r"                  ./O",
    r"              ___/ //|\\",
    r"             / o    /}",
    r"            (       /",
    r"            \      /",
    r"            |     (",
    r"            |      \",
    r"            )       \",
    r"           /         \",
    r"         /            )",
    r"       /              |",
    r"     //             / /",
    r"   /       ___(    ,| \",
    r" /       /    \     |  \",
    r"(      /  /   /\     \  \",
    r"\\   /___ _-_//'|     |  |",
    r" \\_______-/     \     \  \",
    r"                  \-_-_-_-_-",
];

/// `fetch`'s colours, as the sequences the kernel's console understands
/// (`kernel/src/ansi.rs`): cyan for the logo, yellow for the title and the
/// labels, and `RESET` back to white after each.
///
/// They always go around a padded field, never inside it: `{:<width$}` counts
/// every character, and these take up no room on the screen, so a colour
/// inside the field would pull the rest of the line left.
const LOGO_COLOR: &str = "\x1b[36m";
const LABEL_COLOR: &str = "\x1b[33m";
const RESET: &str = "\x1b[0m";

/// Columns the logo takes, gap included: its widest line (28) plus 3.
pub const LOGO_WIDTH: usize = 31;

/// Width of the label column (`Resolution` plus a space).
pub const LABEL_WIDTH: usize = 11;

/// The longest value line: a CPU brand string is at most 48 characters.
pub const VALUE_WIDTH: usize = 48;

/// Below this many console columns the logo is left out. The console wraps
/// a long line onto the next row rather than cutting it, so a line that
/// doesn't fit would push the rest of the logo out of step with the text
/// beside it. Better no picture than a broken one.
pub const WIDE_COLUMNS: usize = LOGO_WIDTH + LABEL_WIDTH + VALUE_WIDTH;

/// The info lines, in order: a title, its underline, then one labelled line
/// per fact.
const INFO_LINES: usize = 10;

fn info_line(out: &mut impl Write, line: usize, info: &SysInfo, cpu: &str) -> fmt::Result {
    let name = name_str(&info.kernel_name);
    let version = name_str(&info.kernel_version);
    let label = |out: &mut dyn Write, text: &str| {
        write!(out, "{LABEL_COLOR}{:<width$}{RESET}", text, width = LABEL_WIDTH)
    };
    match line {
        0 => write!(out, "{LABEL_COLOR}{} {}{RESET}", name, version),
        // As long as the title, like neofetch's underline.
        1 => {
            for _ in 0..name.len() + 1 + version.len() {
                out.write_char('-')?;
            }
            Ok(())
        }
        2 => {
            label(out, "OS")?;
            write!(out, "{} x86_64", name)
        }
        3 => {
            label(out, "Kernel")?;
            write!(out, "{} {}", name, version)
        }
        4 => {
            label(out, "Uptime")?;
            write!(out, "{}", Uptime(info.uptime_ms))
        }
        5 => {
            label(out, "CPU")?;
            write!(out, "{}", cpu)
        }
        6 => {
            label(out, "Memory")?;
            write!(out, "{} / {}", Bytes(info.memory_used), Bytes(info.memory_total))
        }
        7 => {
            label(out, "Heap")?;
            write!(out, "{} / {}", Bytes(info.heap_used), Bytes(info.heap_size))
        }
        8 => {
            label(out, "Resolution")?;
            write!(
                out,
                "{}x{} ({}x{} text)",
                info.screen_width, info.screen_height, info.text_columns, info.text_rows
            )
        }
        9 => {
            label(out, "Tasks")?;
            write!(out, "{} / {}", info.tasks, info.max_tasks)
        }
        _ => Ok(()),
    }
}

/// The whole `fetch` report: the logo beside the info lines when the
/// console is wide enough (`WIDE_COLUMNS`), the info lines alone when it
/// isn't. No trailing spaces: the logo is padded only when text follows it.
pub fn render_fetch(out: &mut impl Write, info: &SysInfo, cpu: &str) -> fmt::Result {
    let with_logo = info.text_columns >= WIDE_COLUMNS as u64;
    let rows = if with_logo { LOGO.len().max(INFO_LINES) } else { INFO_LINES };
    for row in 0..rows {
        if with_logo {
            let art = LOGO.get(row).copied().unwrap_or("");
            if row < INFO_LINES {
                write!(out, "{LOGO_COLOR}{:<width$}{RESET}", art, width = LOGO_WIDTH)?;
            } else {
                write!(out, "{LOGO_COLOR}{}{RESET}", art)?;
            }
        }
        info_line(out, row, info, cpu)?;
        out.write_char('\n')?;
    }
    Ok(())
}

/// The `ps` table: a header, one row per record in the order given (the
/// kernel lists the caller first), and a note when `total` says the buffer
/// held fewer tasks than exist. A kind or state no kernel writes shows as
/// `?` rather than being trusted.
pub fn render_tasks(out: &mut impl Write, records: &[TaskInfo], total: usize) -> fmt::Result {
    writeln!(out, "{:>4}  {:<6}  {:<7}  {:>8}  {}", "ID", "KIND", "STATE", "TICKS", "NAME")?;
    for record in records {
        let kind = TaskKind::from_raw(record.kind).map_or("?", TaskKind::label);
        let state = TaskRunState::from_raw(record.state).map_or("?", TaskRunState::label);
        writeln!(
            out,
            "{:>4}  {:<6}  {:<7}  {:>8}  {}",
            record.id,
            kind,
            state,
            record.ticks,
            name_str(&record.name)
        )?;
    }
    if total > records.len() {
        writeln!(out, "({} more not shown)", total - records.len())?;
    }
    Ok(())
}
