//! What `SYS_SYSINFO` reports: one snapshot of facts scattered over the
//! kernel (heap, frame allocator, framebuffer, scheduler), gathered into the
//! shared `abi::SysInfo` record.

use crate::abi::{SysInfo, name_field};
use x86_64::structures::paging::{PageSize, Size4KiB};

/// What `fetch` calls the kernel.
pub const KERNEL_NAME: &str = "seal_os";

/// The kernel crate's version (`kernel/Cargo.toml`).
pub const KERNEL_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Reads every value in turn, each under its own subsystem's lock and none
/// held across another, so this adds no lock ordering of its own. The values
/// are therefore not one atomic picture (a tick can land between the heap
/// and the task count), which is fine for a report a person reads.
///
/// Side-effect free, so `SYS_SYSINFO` takes it before validating the user
/// buffer, and a refused buffer has cost nothing but the reading.
pub fn snapshot() -> SysInfo {
    let frame = Size4KiB::SIZE;
    let (screen_width, screen_height) = crate::framebuffer::resolution().unwrap_or((0, 0));
    SysInfo {
        uptime_ms: crate::interrupts::uptime_ms(),
        heap_used: crate::allocator::used_bytes() as u64,
        heap_size: crate::allocator::HEAP_SIZE as u64,
        memory_used: crate::memory::frames_in_use().unwrap_or(0) as u64 * frame,
        memory_total: crate::memory::frames_total().unwrap_or(0) as u64 * frame,
        screen_width: screen_width as u64,
        screen_height: screen_height as u64,
        text_columns: crate::framebuffer::columns().unwrap_or(0) as u64,
        text_rows: crate::framebuffer::rows().unwrap_or(0) as u64,
        tasks: crate::scheduler::task_count() as u64,
        max_tasks: crate::scheduler::MAX_TASKS as u64,
        kernel_name: name_field(KERNEL_NAME),
        kernel_version: name_field(KERNEL_VERSION),
    }
}
