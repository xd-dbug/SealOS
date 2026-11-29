#![no_std]
#![no_main]
#![feature(custom_test_frameworks)]
#![test_runner(kernel::test_runner)]
#![reexport_test_harness_main = "test_main"]

use bootloader_api::BootInfo;
use core::panic::PanicInfo;
use kernel::interrupts::{in_interrupt, ticks, uptime_ms, user_faults};
use kernel::scheduler::{finished_count, yield_now};
use kernel::syscall::{SYS_KILL, SYS_UPTIME, SyscallError};
use kernel::user::{USER_STACK_TOP, spawn_user};
use kernel::{BOOTLOADER_CONFIG, user_program};

// The #39 proof: unknown numbers (the reserved 0, the first unused one, and
// two far out of range) each come back as an error, and the program keeps
// running after every one of them to leave its marker. The first unused
// number moves whenever a syscall is added (4 and 5 are `SYS_READ` and
// `SYS_UPTIME` since W6; 6, 7 and 8 `SYS_SYSINFO`, `SYS_TASKS` and
// `SYS_KILL` since the stretch commands); the assert in the test catches a
// stale one.
//
// The last call is `SYS_UPTIME` (5), the one syscall with no arguments and a
// plain value back: it must dispatch, not fall into the unknown arm.
user_program!(
    unknown_program,
    "
    mov rbx, rsp
    xor eax, eax
    syscall
    mov [rbx - 8], rax
    mov eax, 9
    syscall
    mov [rbx - 16], rax
    mov eax, 0x7fffffff
    syscall
    mov [rbx - 24], rax
    mov rax, -1
    syscall
    mov [rbx - 32], rax
    mov eax, 5
    syscall
    mov [rbx - 48], rax
    mov qword ptr [rbx - 40], 0x600d
    hlt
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
    test_main();
    loop {}
}

bootloader_api::entry_point!(test_kernel_main, config = &BOOTLOADER_CONFIG);

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    kernel::test_panic_handler(info)
}

fn user_result(n: u64) -> u64 {
    // Safety: the user stack page stays mapped after the task dies, and the
    // kernel reads it at CPL 0.
    unsafe { ((USER_STACK_TOP - 8 * n) as *const u64).read_volatile() }
}

#[test_case]
fn unknown_syscall_returns_error_and_task_continues() {
    assert_eq!(user_faults(), 0);
    // The program's `mov eax, 9` must name the first number past the table.
    assert_eq!(SYS_UPTIME, 5);
    assert_eq!(SYS_KILL, 8, "a syscall was added: move the test's unused number");
    let before = uptime_ms();
    spawn_user(unknown_program()).expect("spawn_user failed");

    let deadline = ticks() + 300;
    while user_faults() == 0 {
        assert!(ticks() < deadline, "user program never reached its final hlt");
        x86_64::instructions::hlt();
    }
    // Exactly one kill: the closing `hlt`, not any of the syscalls.
    assert_eq!(user_faults(), 1);

    let no_such = SyscallError::NoSuchSyscall.to_return_value();
    assert_eq!(no_such as i64, -1);
    for n in 1..=4 {
        assert_eq!(user_result(n), no_such, "unknown syscall #{}", n);
    }
    assert_eq!(user_result(5), 0x600d, "program did not keep running");

    // A known number right next to the unknown ones still dispatches: the
    // uptime it returned lies between the kernel's own readings.
    let uptime = user_result(6);
    assert!((before..=uptime_ms()).contains(&uptime), "SYS_UPTIME returned {}", uptime);

    assert!(!in_interrupt());
    yield_now();
    assert_eq!(finished_count(), 0);
}
