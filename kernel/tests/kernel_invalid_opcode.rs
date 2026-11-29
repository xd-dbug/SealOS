#![no_std]
#![no_main]

use bootloader_api::BootInfo;
use core::panic::PanicInfo;
use kernel::interrupts::in_interrupt;
use kernel::{exit_qemu, serial_print, serial_println, QemuExitCode};

/// #64's other half: the handlers that retire a Ring 3 task for an exception
/// must still treat the same exception at CPL 0 as a kernel bug. Like
/// `general_protection.rs`, this keeps the kernel's real IDT and succeeds
/// only through the handler's own kernel-mode panic. `#UD` stands in for
/// every vector that goes through `user_fault_handler!`, since they share
/// `contain` and the panic arm. Before #64 there was no `#UD` gate and this
/// escalated to a double fault.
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

    serial_print!("kernel_invalid_opcode::kernel_mode_ud_panics...\t");
    // Safety: `ud2` never completes; it faults before doing anything.
    unsafe { core::arch::asm!("ud2", options(nomem, nostack)) };

    serial_println!("[failed: ud2 did not fault]");
    exit_qemu(QemuExitCode::Failed);
    loop {}
}

bootloader_api::entry_point!(test_kernel_main, config = &kernel::BOOTLOADER_CONFIG);

/// Only the handler's kernel-mode panic counts, raised from inside the
/// handler. Any other panic (a failed `init`, the fault misread as user mode)
/// fails, and a missing handler shows up as a double-fault panic.
#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    let expected = info
        .message()
        .as_str()
        .is_some_and(|m| m == "EXCEPTION: INVALID OPCODE in kernel mode");
    if expected && in_interrupt() {
        serial_println!("[ok]");
        exit_qemu(QemuExitCode::Success);
    } else {
        serial_println!("[failed]\n");
        serial_println!("Error: {}\n", info);
        exit_qemu(QemuExitCode::Failed);
    }
    loop {}
}
