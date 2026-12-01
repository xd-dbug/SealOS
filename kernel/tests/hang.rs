#![no_std]
#![no_main]

//! #75's check that the runner's time budget works: this binary hangs on purpose, with
//! interrupts off in a `hlt` loop, the way a real deadlock looks from outside (no output, no
//! isa-debug-exit). `test = false` in `Cargo.toml`, so the suite never runs it: it can only
//! fail, and only after a full budget. Run it by hand with a short budget:
//!
//! ```text
//! cd kernel && SEAL_TEST_TIMEOUT=5 cargo test --test hang
//! ```
//!
//! and expect, after about five seconds, the runner's "timed out after 5s and was killed"
//! line and `exit status: 124` from cargo, rather than a wait that never ends.

use bootloader_api::BootInfo;
use core::panic::PanicInfo;
use kernel::{QemuExitCode, exit_qemu, serial_println};

fn test_kernel_main(_boot_info: &'static mut BootInfo) -> ! {
    serial_println!("hang: interrupts off, halting forever; the runner should kill this");
    x86_64::instructions::interrupts::disable();
    loop {
        x86_64::instructions::hlt();
    }
}

bootloader_api::entry_point!(test_kernel_main, config = &kernel::BOOTLOADER_CONFIG);

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    // Not the outcome under test, but a panic must still end the run.
    serial_println!("hang: panicked instead of hanging: {}", info);
    exit_qemu(QemuExitCode::Failed);
    loop {}
}
