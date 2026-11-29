//! The records syscalls copy out to user memory (`SYS_SYSINFO`, `SYS_TASKS`),
//! defined once for both sides of the ABI. The user crate has it as
//! `seal_user::abi`; the kernel compiles this same file as `kernel::abi`
//! (`#[path]` in `kernel/src/lib.rs`), and the root crate's host tests
//! include it a third time. So keep it to `core` only, with no `crate::`
//! paths.
//!
//! Why one file and not two hand-kept copies (as the syscall numbers still
//! are, design-review item 37): a number that drifts fails loudly, as
//! `NoSuchSyscall`, but a struct that drifts fails quietly. Reorder two
//! fields on one side and every value still arrives, just under the wrong
//! name. With one definition there is nothing to drift. The kernel still
//! checks the length it is handed, which catches a caller passing the wrong
//! buffer, not just the wrong layout.
//!
//! Every record is `#[repr(C)]` and made only of `u64`s and byte arrays
//! whose sizes are multiples of 8, so it has no padding: every byte of it is
//! a field's byte. That is what makes `as_bytes` sound (copying padding out
//! would leak whatever stale kernel stack bytes sat in it), and it is
//! checked at compile time below. Any bit pattern is a valid value of every
//! field, so a user program may read a record the kernel filled in without
//! trusting it to be well-formed; the enums are decoded with `from_raw`
//! rather than stored as Rust enums for the same reason.

/// Bytes in a `name`/`kernel_name`/`kernel_version` field. Shorter strings
/// are padded with NULs; longer ones are cut at a character boundary.
pub const NAME_LEN: usize = 16;

/// What the kernel reports about itself (`SYS_SYSINFO`). Everything
/// `fetch` shows except the CPU name, which Ring 3 can read for itself
/// (`cpu_brand`): `cpuid` is unprivileged, and the kernel has no business
/// relaying what a program can ask the CPU directly.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SysInfo {
    /// Milliseconds since boot, as `SYS_UPTIME` returns.
    pub uptime_ms: u64,
    /// Kernel heap bytes allocated right now (task stacks included).
    pub heap_used: u64,
    /// The whole kernel heap (`allocator::HEAP_SIZE`).
    pub heap_size: u64,
    /// Physical memory the frame allocator has handed out, in bytes.
    pub memory_used: u64,
    /// All usable physical memory the bootloader reported, in bytes.
    pub memory_total: u64,
    /// The framebuffer, in pixels.
    pub screen_width: u64,
    pub screen_height: u64,
    /// The console, in character cells.
    pub text_columns: u64,
    pub text_rows: u64,
    /// Live tasks (running or queued; not ones waiting to be freed).
    pub tasks: u64,
    /// The most tasks that can exist at once (`scheduler::MAX_TASKS`).
    pub max_tasks: u64,
    /// `seal_os`, NUL-padded.
    pub kernel_name: [u8; NAME_LEN],
    /// The kernel crate's version, NUL-padded.
    pub kernel_version: [u8; NAME_LEN],
}

/// The only length `SYS_SYSINFO` accepts.
pub const SYSINFO_SIZE: usize = core::mem::size_of::<SysInfo>();
const _: () = assert!(SYSINFO_SIZE == 11 * 8 + 2 * NAME_LEN, "SysInfo has padding");

impl SysInfo {
    pub const fn zeroed() -> SysInfo {
        SysInfo {
            uptime_ms: 0,
            heap_used: 0,
            heap_size: 0,
            memory_used: 0,
            memory_total: 0,
            screen_width: 0,
            screen_height: 0,
            text_columns: 0,
            text_rows: 0,
            tasks: 0,
            max_tasks: 0,
            kernel_name: [0; NAME_LEN],
            kernel_version: [0; NAME_LEN],
        }
    }

    /// The record as the bytes `SYS_SYSINFO` copies out.
    pub fn as_bytes(&self) -> &[u8] {
        // Safety: `repr(C)` with no padding (asserted above), so all
        // `SYSINFO_SIZE` bytes are initialized field bytes.
        unsafe { core::slice::from_raw_parts((self as *const SysInfo).cast::<u8>(), SYSINFO_SIZE) }
    }
}

/// Whether a task runs kernel code only or drops to Ring 3.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskKind {
    Kernel,
    User,
}

impl TaskKind {
    pub const fn as_raw(self) -> u64 {
        match self {
            TaskKind::Kernel => 0,
            TaskKind::User => 1,
        }
    }

    /// `None` for a value no kernel writes.
    pub const fn from_raw(raw: u64) -> Option<TaskKind> {
        match raw {
            0 => Some(TaskKind::Kernel),
            1 => Some(TaskKind::User),
            _ => None,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            TaskKind::Kernel => "kernel",
            TaskKind::User => "user",
        }
    }
}

/// A listed task's scheduling state. Finished tasks aren't listed at all:
/// their code will never run again, they only wait for their stack to be
/// freed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskRunState {
    /// Queued to run.
    Ready,
    /// On the CPU: in a listing, always the task that asked.
    Running,
}

impl TaskRunState {
    pub const fn as_raw(self) -> u64 {
        match self {
            TaskRunState::Ready => 0,
            TaskRunState::Running => 1,
        }
    }

    pub const fn from_raw(raw: u64) -> Option<TaskRunState> {
        match raw {
            0 => Some(TaskRunState::Ready),
            1 => Some(TaskRunState::Running),
            _ => None,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            TaskRunState::Ready => "ready",
            TaskRunState::Running => "running",
        }
    }
}

/// One row of `SYS_TASKS`'s listing.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TaskInfo {
    /// The id `kill` takes.
    pub id: u64,
    /// `TaskKind::as_raw`.
    pub kind: u64,
    /// `TaskRunState::as_raw`.
    pub state: u64,
    /// Timer ticks (10 ms each) during which this task was the one running.
    pub ticks: u64,
    /// Set by whoever spawned it (`idle`, `shell`, ...), NUL-padded.
    pub name: [u8; NAME_LEN],
}

/// Bytes per record; a `SYS_TASKS` buffer is a whole number of these.
pub const TASK_INFO_SIZE: usize = core::mem::size_of::<TaskInfo>();
const _: () = assert!(TASK_INFO_SIZE == 4 * 8 + NAME_LEN, "TaskInfo has padding");

impl TaskInfo {
    pub const fn zeroed() -> TaskInfo {
        TaskInfo { id: 0, kind: 0, state: 0, ticks: 0, name: [0; NAME_LEN] }
    }

    /// Records laid end to end, as `SYS_TASKS` copies them out.
    pub fn slice_as_bytes(records: &[TaskInfo]) -> &[u8] {
        // Safety: `repr(C)` with no padding (asserted above) and an array
        // has no gaps between elements, so every byte is an initialized
        // field byte.
        unsafe { core::slice::from_raw_parts(records.as_ptr().cast::<u8>(), core::mem::size_of_val(records)) }
    }
}

/// `text` in a fixed name field: NUL-padded, cut at the last character
/// boundary that fits.
pub const fn name_field(text: &str) -> [u8; NAME_LEN] {
    let bytes = text.as_bytes();
    let mut len = if bytes.len() < NAME_LEN { bytes.len() } else { NAME_LEN };
    // Back off continuation bytes (0b10xx_xxxx) so a multi-byte character
    // is never split.
    while len < bytes.len() && len > 0 && (bytes[len] & 0xc0) == 0x80 {
        len -= 1;
    }
    let mut field = [0; NAME_LEN];
    let mut i = 0;
    while i < len {
        field[i] = bytes[i];
        i += 1;
    }
    field
}

/// The text in a name field, up to its first NUL. `"?"` if that isn't
/// UTF-8, which no kernel writes but a reader shouldn't trust.
pub fn name_str(field: &[u8; NAME_LEN]) -> &str {
    let len = field.iter().position(|&b| b == 0).unwrap_or(NAME_LEN);
    core::str::from_utf8(&field[..len]).unwrap_or("?")
}

/// The CPU's brand string (`cpuid` leaves `0x8000_0002..=0x8000_0004`),
/// trimmed, written into `buf`. `"unknown CPU"` if the CPU doesn't have
/// those leaves. Unprivileged, so a user program calls this itself; the
/// kernel's tests call it too, to check what `fetch` printed.
pub fn cpu_brand(buf: &mut [u8; 48]) -> &str {
    use core::arch::x86_64::__cpuid;

    // `__cpuid` is `unsafe` on some toolchains and safe on others.
    #[allow(unused_unsafe)]
    // Safety: every x86_64 CPU has `cpuid`, and leaf 0x8000_0000 (the
    // highest extended leaf) is always defined.
    let max_extended = unsafe { __cpuid(0x8000_0000) }.eax;
    if max_extended < 0x8000_0004 {
        return "unknown CPU";
    }
    for (i, leaf) in (0x8000_0002u32..=0x8000_0004).enumerate() {
        #[allow(unused_unsafe)]
        // Safety: the leaf is at most `max_extended`, checked above.
        let regs = unsafe { __cpuid(leaf) };
        for (j, reg) in [regs.eax, regs.ebx, regs.ecx, regs.edx].iter().enumerate() {
            let at = i * 16 + j * 4;
            buf[at..at + 4].copy_from_slice(&reg.to_le_bytes());
        }
    }
    let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    match core::str::from_utf8(&buf[..len]) {
        Ok(text) if !text.trim().is_empty() => text.trim(),
        _ => "unknown CPU",
    }
}
