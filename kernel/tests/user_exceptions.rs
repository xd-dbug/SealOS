#![no_std]
#![no_main]
#![feature(custom_test_frameworks)]
#![test_runner(kernel::test_runner)]
#![reexport_test_harness_main = "test_main"]

//! #64: every exception a Ring 3 program can raise retires that task instead
//! of panicking the kernel (design-review item 34). Each program raises the
//! real fault, not `int n`: from Ring 3, `int n` into a DPL 0 gate is a `#GP`
//! whatever `n` is, so it would only ever test the `#GP` handler.
//!
//! `last_user_fault()` is checked as well as the kill count, because a kill
//! alone doesn't prove the right handler ran: if a vector's gate were
//! missing, the CPU would raise `#NP` for the missing gate instead, and a
//! containing `#NP` handler would still kill the task.
//!
//! Preemption stays on: a never-yielding kernel worker has to keep advancing
//! across every kill, which shows the kernel and other tasks carry on.

use bootloader_api::BootInfo;
use core::panic::PanicInfo;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use kernel::allocator::used_bytes;
use kernel::interrupts::{
    in_interrupt, last_user_fault, nmi_count, spurious_irqs, ticks, user_faults,
};
use kernel::scheduler::{finished_count, ready_count, spawn, yield_now};
use kernel::user::spawn_user;
use kernel::{BOOTLOADER_CONFIG, user_program};
use x86_64::structures::idt::ExceptionVector;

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

// Each program ends in a tight loop, so a fault that doesn't happen shows up
// as a timeout naming the vector, not as some other fault.

// `#DE`: unsigned divide by zero.
user_program!(
    divide_by_zero_program,
    "
    xor eax, eax
    xor edx, edx
    xor ecx, ecx
    div ecx
2:
    jmp 2b
    "
);

// `#UD`: the architecturally undefined instruction.
user_program!(
    invalid_opcode_program,
    "
    ud2
2:
    jmp 2b
    "
);

// `#DB`: set TF through the stack and `popfq`. The single-step trap fires
// after the instruction *following* the `popfq`, the first one executed with
// TF set. Killing the task is what keeps this from trapping again after
// every instruction.
user_program!(
    single_step_program,
    "
    pushfq
    or qword ptr [rsp], 0x100
    popfq
    nop
2:
    jmp 2b
    "
);

// `#SS`: on hardware, a non-canonical address used through RSP/RBP (the SS
// segment) is a stack-segment fault, `#SS(0)`, where the same address
// through another register is `#GP(0)`. QEMU's TCG emulator (what these
// tests run on, no KVM) raises `#GP(0)` for both, so under QEMU this lands in
// the `#GP` handler; see `killed_by_either`. Either way the fault is
// delivered on TSS.RSP0, so the wrecked user RSP never matters.
user_program!(
    stack_segment_program,
    "
    movabs rsp, 0x8000000000000000
    push rax
2:
    jmp 2b
    "
);

// #79: TF set, and the first instruction run with it is `syscall`. Its
// single-step trap, if the CPU raises one after `syscall`, arrives at CPL 0
// on the first instruction of `syscall_entry`, while RSP is still the
// user's. Either way `sysretq` gives the user its TF back (from R11), so the
// `nop` after it traps at CPL 3 and the task dies by `#DB`; the `ud2` is
// only reached if TF was lost.
user_program!(
    single_step_into_syscall_program,
    "
    mov eax, 3
    pushfq
    or qword ptr [rsp], 0x100
    popfq
    syscall
    nop
    ud2
2:
    jmp 2b
    "
);

// The same with `mov ss` just before `syscall`, the CVE-2018-8897 pattern:
// `mov ss` holds back the debug trap it raises until after the *next*
// instruction, so a CPU that honours that delivers it after `syscall`, at
// CPL 0 on the user's RSP. Loading SS with its own value (the user data
// selector) is legal at CPL 3.
user_program!(
    mov_ss_into_syscall_program,
    "
    mov eax, 3
    mov ecx, ss
    pushfq
    or qword ptr [rsp], 0x100
    popfq
    mov ss, ecx
    syscall
    nop
    ud2
2:
    jmp 2b
    "
);

// `int3` from Ring 3: every gate is DPL 0, so this is a `#GP` (selector
// error code naming the `#BP` gate), never `breakpoint_handler`.
user_program!(
    breakpoint_program,
    "
    int3
2:
    jmp 2b
    "
);

static PROGRESS: AtomicU64 = AtomicU64::new(0);
static STOP: AtomicBool = AtomicBool::new(false);

/// Never yields: it only advances because preemption keeps scheduling it.
extern "C" fn worker() {
    while !STOP.load(Ordering::Relaxed) {
        PROGRESS.fetch_add(1, Ordering::Relaxed);
    }
}

extern "C" fn does_nothing() {}

fn wait_until(what: &str, cond: impl Fn() -> bool) {
    let deadline = ticks() + 300;
    while !cond() {
        assert!(ticks() < deadline, "timed out waiting for {}", what);
        x86_64::instructions::hlt();
    }
}

/// Runs `program` at Ring 3 next to the worker and checks it was killed by
/// `vector`, the worker kept going and the dead task was reaped (so the
/// single user image may be remapped by the next case).
fn killed_by(program: &'static [u8], vector: ExceptionVector, name: &str) {
    killed_by_either(program, [vector, vector], name);
}

/// `killed_by` for a program whose vector depends on the CPU model.
fn killed_by_either(program: &'static [u8], vectors: [ExceptionVector; 2], name: &str) {
    let faults = user_faults();
    spawn_user(program).expect("spawn_user failed");
    wait_until(name, || user_faults() == faults + 1);
    let got = last_user_fault();
    assert!(
        vectors.iter().any(|&v| got == Some(v)),
        "{} was handled as {:?}, expected one of {:?}",
        name,
        got,
        vectors
    );
    let seen = PROGRESS.load(Ordering::Relaxed);
    wait_until("worker progress after the kill", || PROGRESS.load(Ordering::Relaxed) > seen);
    assert!(!in_interrupt(), "the kill left ISR_DEPTH raised");
    // The killed task is queued nowhere; this yield reaps it.
    yield_now();
    assert_eq!(finished_count(), 0);
}

#[test_case]
fn every_user_exception_kills_only_the_task() {
    // Warm-up so one-time allocations aren't counted in the baseline.
    spawn(does_nothing).unwrap();
    while ready_count() > 0 {
        yield_now();
    }
    // Reaps the warm-up task if a tick switched away from it (item 20).
    yield_now();
    assert_eq!(finished_count(), 0);
    let baseline = used_bytes();

    spawn(worker).unwrap();
    killed_by(divide_by_zero_program(), ExceptionVector::Division, "#DE");
    killed_by(invalid_opcode_program(), ExceptionVector::InvalidOpcode, "#UD");
    killed_by(single_step_program(), ExceptionVector::Debug, "#DB");
    killed_by(single_step_into_syscall_program(), ExceptionVector::Debug, "TF into syscall");
    killed_by(mov_ss_into_syscall_program(), ExceptionVector::Debug, "TF and mov ss into syscall");
    killed_by(breakpoint_program(), ExceptionVector::GeneralProtection, "a Ring 3 int3");
    // `#SS` on hardware, `#GP` under QEMU TCG (see the program).
    killed_by_either(
        stack_segment_program(),
        [ExceptionVector::Stack, ExceptionVector::GeneralProtection],
        "the non-canonical stack push",
    );

    STOP.store(true, Ordering::Relaxed);
    while ready_count() > 0 {
        yield_now();
    }
    yield_now();
    assert_eq!(finished_count(), 0);
    assert_eq!(used_bytes(), baseline, "a killed task's stack was not reaped");
}

/// NMI has no Ring 3 source, but its handler is the one that must touch no
/// lock, so check it at least runs and returns. `int 2` from CPL 0 enters the
/// NMI gate (and its IST stack) like a real NMI, minus the NMI blocking.
#[test_case]
fn nmi_is_counted_and_returns() {
    let before = nmi_count();
    // Safety: the NMI handler only bumps two atomics and returns.
    unsafe { core::arch::asm!("int 2") };
    assert_eq!(nmi_count(), before + 1);
    assert!(!in_interrupt());
}

/// A spurious IRQ7 must neither panic (no gate used to mean `#NP` -> `#DF`)
/// nor be mistaken for a fault. `int 39` reaches its gate the same way.
#[test_case]
fn spurious_irq7_is_counted_and_returns() {
    let before = spurious_irqs();
    // Safety: the handler only bumps two atomics and returns (no EOI).
    unsafe { core::arch::asm!("int 39") };
    assert_eq!(spurious_irqs(), before + 1);
    assert!(!in_interrupt());
}
