#![no_std]
#![no_main]

use bootloader_api::BootInfo;
use core::panic::PanicInfo;
use kernel::interrupts::in_interrupt;
use kernel::{QemuExitCode, exit_qemu, serial_print, serial_println};

/// #79: `#DB` runs on its own IST stack (`gdt::DEBUG_IST_INDEX`), so it never
/// pushes its frame onto whatever RSP held when it arrived. That matters for
/// a `#DB` at CPL 0 before `syscall_entry` has switched off the user's stack
/// (the CVE-2018-8897 pattern; see the IST constant's docs): a CPL 0 -> CPL 0
/// delivery without an IST uses the current RSP, which there is the user's
/// choice.
///
/// That `#DB` can't be produced on purpose here (neither QEMU's TCG nor the
/// CPUs tried deliver one), so this makes the same situation from Ring 0:
/// RSP set to a non-canonical address, then `int 1`. Without the IST the CPU
/// can't push the frame, faults delivering the fault, and ends in a double
/// fault (its own IST); with it, the `#DB` handler runs and panics with its
/// kernel-mode message. Only that message, from inside a handler, passes.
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

    serial_print!("kernel_debug_ist::debug_with_a_wrecked_stack_reaches_its_handler...\t");
    // Safety: never returns. The handler panics on its IST stack, and the
    // test ends in the panic handler without touching this stack again.
    unsafe {
        core::arch::asm!(
            "cli",
            "movabs rsp, 0x8000000000000000",
            "int 1",
            options(noreturn)
        )
    };
}

bootloader_api::entry_point!(test_kernel_main, config = &kernel::BOOTLOADER_CONFIG);

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    let expected = info.message().as_str().is_some_and(|m| m == "EXCEPTION: DEBUG in kernel mode");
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
