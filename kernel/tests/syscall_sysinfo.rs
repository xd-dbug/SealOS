#![no_std]
#![no_main]
#![feature(custom_test_frameworks)]
#![test_runner(kernel::test_runner)]
#![reexport_test_harness_main = "test_main"]

//! #67: `SYS_SYSINFO`. One Ring 3 program makes every call and stores each
//! result on its stack, as in `syscall_read.rs`.
//!
//! The good call comes first, then the program yields. Preemption is off,
//! so nothing runs between that call and the kernel's own readings here
//! except the yield itself, which allocates and maps nothing: the heap and
//! frame counts the program got must equal the kernel's *exactly*, not
//! roughly. The bad calls follow, and afterwards the buffer must still hold
//! what the good call wrote, which shows the rejected calls wrote nothing.

use bootloader_api::BootInfo;
use core::panic::PanicInfo;
use kernel::abi::{SYSINFO_SIZE, SysInfo, name_str};
use kernel::allocator::{HEAP_SIZE, used_bytes};
use kernel::interrupts::{uptime_ms, user_faults};
use kernel::memory::{frames_in_use, frames_total};
use kernel::scheduler::{MAX_TASKS, finished_count, is_alive, set_preemption, task_count, yield_now};
use kernel::syscall::{SyscallError, last_exit_code, user_exits};
use kernel::sysinfo::{KERNEL_NAME, KERNEL_VERSION};
use kernel::user::{USER_STACK_TOP, spawn_user};
use kernel::{BOOTLOADER_CONFIG, framebuffer, user_program};

// rbx = the initial RSP = `USER_STACK_TOP`. Layout below it:
//   [rbx - 16 .. rbx)   sentinel: the tail call 5 runs into before the top
//   [rbx - 16 - 8n]     result of call n
//   [rbx - 512 ..]      the 120-byte record buffer (`SYSINFO_SIZE`)
//
// Calls, in order:
//   1  the buffer, len 120: the good call, then a yield
//   2  kernel heap address (mapped, supervisor-only)
//   3  non-canonical address
//   4  the program's own code page (user-readable, not writable)
//   5  starts 16 bytes below the stack top, runs past it into unmapped memory
//   6  the buffer, len 119
//   7  the buffer, len 121
//   8  the buffer, len 0
//   9  (marker 0x600d: everything above returned)
// then exit(0).
user_program!(
    sysinfo_program,
    "
    mov rbx, rsp
    movabs rax, 0x5a5a5a5a5a5a5a5a
    mov [rbx - 8], rax
    mov [rbx - 16], rax

    mov eax, 6
    lea rdi, [rbx - 512]
    mov esi, 120
    syscall
    mov [rbx - 24], rax
    mov eax, 3
    syscall

    mov eax, 6
    movabs rdi, 0xffffc00000000000
    mov esi, 120
    syscall
    mov [rbx - 32], rax

    mov eax, 6
    movabs rdi, 0xdead000000000000
    mov esi, 120
    syscall
    mov [rbx - 40], rax

    mov eax, 6
    movabs rdi, 0x0000008000000000
    mov esi, 120
    syscall
    mov [rbx - 48], rax

    mov eax, 6
    lea rdi, [rbx - 16]
    mov esi, 120
    syscall
    mov [rbx - 56], rax

    mov eax, 6
    lea rdi, [rbx - 512]
    mov esi, 119
    syscall
    mov [rbx - 64], rax

    mov eax, 6
    lea rdi, [rbx - 512]
    mov esi, 121
    syscall
    mov [rbx - 72], rax

    mov eax, 6
    lea rdi, [rbx - 512]
    xor esi, esi
    syscall
    mov [rbx - 80], rax

    mov qword ptr [rbx - 88], 0x600d
    mov eax, 2
    xor edi, edi
    syscall
2:
    pause
    jmp 2b
    "
);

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

const BUFFER: u64 = USER_STACK_TOP - 512;

/// Result `n` as the program stored it.
fn result(n: u64) -> u64 {
    // Safety: the user stack stays mapped after the task dies (until the
    // next load), and the kernel reads it at CPL 0 with SMAP off.
    unsafe { ((USER_STACK_TOP - 16 - 8 * n) as *const u64).read_volatile() }
}

fn buffer_bytes() -> [u8; SYSINFO_SIZE] {
    // Safety: as for `result`; the 120 bytes lie inside the mapped stack.
    unsafe { (BUFFER as *const [u8; SYSINFO_SIZE]).read_volatile() }
}

#[test_case]
fn sysinfo_reports_the_kernels_own_values_and_rejects_bad_buffers() {
    // The program's literal 120 is the record size.
    assert_eq!(SYSINFO_SIZE, 120, "SysInfo changed size: update the program's lengths");
    let faults = user_faults();
    let exits = user_exits();
    let before = uptime_ms();
    let task = spawn_user(sysinfo_program()).expect("spawn_user failed");

    // Runs the good call, then the program yields back to us.
    yield_now();
    assert!(is_alive(task), "the program ended before its yield");
    assert_eq!(result(1), SYSINFO_SIZE as u64, "the good call failed");
    // Safety: as for `buffer_bytes`; `SysInfo` is plain integers, any bytes
    // are a valid value, and the buffer may be unaligned for it.
    let got = unsafe { (BUFFER as *const SysInfo).read_unaligned() };

    // Exact: nothing has allocated, freed or mapped since the call.
    assert_eq!(got.heap_used, used_bytes() as u64, "heap_used");
    assert_eq!(got.heap_size, HEAP_SIZE as u64, "heap_size");
    assert_eq!(got.memory_used, frames_in_use().unwrap() as u64 * 4096, "memory_used");
    assert_eq!(got.memory_total, frames_total().unwrap() as u64 * 4096, "memory_total");
    assert!(got.memory_used < got.memory_total);
    let (width, height) = framebuffer::resolution().unwrap();
    assert_eq!((got.screen_width, got.screen_height), (width as u64, height as u64), "resolution");
    assert_eq!(got.text_columns, framebuffer::columns().unwrap() as u64, "text_columns");
    assert_eq!(got.text_rows, framebuffer::rows().unwrap() as u64, "text_rows");
    // This boot task and the program.
    assert_eq!(got.tasks, 2, "tasks");
    assert_eq!(got.tasks, task_count() as u64);
    assert_eq!(got.max_tasks, MAX_TASKS as u64, "max_tasks");
    assert!((before..=uptime_ms()).contains(&got.uptime_ms), "uptime {}", got.uptime_ms);
    assert_eq!(name_str(&got.kernel_name), KERNEL_NAME);
    assert_eq!(name_str(&got.kernel_version), KERNEL_VERSION);
    let written = buffer_bytes();

    // The bad calls, then exit.
    while is_alive(task) {
        yield_now();
    }
    let bad_address = SyscallError::BadAddress.to_return_value();
    let invalid = SyscallError::InvalidArgument.to_return_value();
    assert_eq!(result(2), bad_address, "kernel heap address");
    assert_eq!(result(3), bad_address, "non-canonical address");
    assert_eq!(result(4), bad_address, "read-only code page");
    assert_eq!(result(5), bad_address, "runs past the stack top");
    assert_eq!(result(6), invalid, "one byte short");
    assert_eq!(result(7), invalid, "one byte long");
    assert_eq!(result(8), invalid, "len 0");
    assert_eq!(result(9), 0x600d, "the program did not reach its marker");

    // Nothing was written by a rejected call: not the tail below the stack
    // top (call 5), not the buffer (calls 6-8).
    // Safety: as for `result`.
    let sentinel = unsafe { ((USER_STACK_TOP - 16) as *const [u64; 2]).read_volatile() };
    assert_eq!(sentinel, [0x5a5a_5a5a_5a5a_5a5a; 2], "a rejected call wrote below the stack top");
    assert_eq!(buffer_bytes(), written, "a rejected call wrote into the buffer");

    assert_eq!(user_exits(), exits + 1);
    assert_eq!(last_exit_code(), 0);
    assert_eq!(user_faults(), faults, "no call may fault");
    assert_eq!(finished_count(), 0);
}
