#![no_std] // don't link the Rust standard library
#![no_main] // disable all Rust-level entry points
#![feature(custom_test_frameworks)]
#![test_runner(kernel::test_runner)]
#![reexport_test_harness_main = "test_main"]

use bootloader_api::BootInfo;
use core::panic::PanicInfo;
use kernel::{println, BOOTLOADER_CONFIG};

/// Kernel entry point invoked by the bootloader once long mode is set up.
fn kernel_main(boot_info: &'static mut BootInfo) -> ! {
    let physical_memory_offset = boot_info
        .physical_memory_offset
        .into_option()
        .expect("BOOTLOADER_CONFIG enables physical memory mapping");
    let memory_regions = &boot_info.memory_regions;

    if let Some(framebuffer) = boot_info.framebuffer.as_mut() {
        kernel::framebuffer::init(framebuffer);
        // println!("Hello World{}", "!");

        kernel::init(physical_memory_offset, memory_regions);

        // fn stack_overflow() {
        //     stack_overflow(); // for each recursion, the return address is pushed
        // }
        //
        // // trigger a stack overflow
        // stack_overflow();

        #[cfg(test)]
        test_main();

        #[cfg(not(test))]
        run_shell();

        println!("It did not crash!");
    }

    // Nothing left to run (or the shell gave up): sleep between interrupts
    // rather than spinning the CPU.
    loop {
        x86_64::instructions::hlt();
    }
}

bootloader_api::entry_point!(kernel_main, config = &BOOTLOADER_CONFIG);

/// What `cargo run` ends at: the embedded shell at Ring 3, reading the
/// keyboard through `SYS_READ` and drawing on this same console through
/// `SYS_WRITE`, kept running by `supervisor` (restart after any ending, give
/// up only on a crash loop; the policy and its reasons are documented
/// there). The boot task becomes the idle task: between offering the CPU
/// around it `hlt`s until the next interrupt (a key or the tick), so a shell
/// blocked in `read` (which polls by yielding) doesn't spin the CPU at 100%.
#[cfg(not(test))]
fn run_shell() {
    use kernel::supervisor::{Stopped, Supervisor};

    let mut shell =
        Supervisor::new("shell", || kernel::user::spawn_user_elf_named(kernel::programs::SHELL, "shell"));
    match shell.run(x86_64::instructions::hlt) {
        Stopped::CrashLoop => println!("no shell is running; the kernel is idle"),
        Stopped::Spawn(e) => println!("shell failed to load: {:?}", e),
    }
}

#[test_case]
fn trivial_assertion() {
    assert_eq!(1, 1);
}

/// This function is called on panic.
#[cfg(not(test))]
#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    // Serial first: it is what a headless boot (the boot-image test, a VM with
    // `-serial`) can see, and it is the lock less likely to be the one held by
    // whatever panicked mid-print.
    kernel::serial_println!("KERNEL PANIC: {}", info);
    println!("KERNEL PANIC: {}", info);
    loop {}
}

// In test builds, route panics through the shared test harness instead so a
// failing test reports over serial and exits QEMU rather than hanging.
#[cfg(test)]
#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    kernel::test_panic_handler(info)
}