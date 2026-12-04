use x86_64::structures::idt::{
    ExceptionVector, InterruptDescriptorTable, InterruptStackFrame, PageFaultErrorCode,
    SelectorErrorCode,
};
use x86_64::registers::control::Cr2;
use x86_64::PrivilegeLevel;
use crate::println;
use crate::gdt;
use pic8259::ChainedPics;
use spin::Mutex;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use lazy_static::lazy_static;

// Built once, lazily, on first access; `static` requires a `const` initializer
// but table construction (method calls) isn't const, hence lazy_static.
//
// Every CPU exception vector the `x86_64` crate lets us set has a handler
// (design-review item 34). Without one, an exception through the missing gate
// becomes `#NP`, then `#DF`, so a Ring 3 `ud2` used to panic the kernel. The
// policy for each vector is in the table above `user_fault_handler!`.
lazy_static! {
    static ref IDT: InterruptDescriptorTable = {
        let mut idt = InterruptDescriptorTable::new();
        idt.divide_error.set_handler_fn(divide_error_handler);
        idt.breakpoint.set_handler_fn(breakpoint_handler);
        idt.overflow.set_handler_fn(overflow_handler);
        idt.bound_range_exceeded.set_handler_fn(bound_range_handler);
        idt.invalid_opcode.set_handler_fn(invalid_opcode_handler);
        idt.device_not_available.set_handler_fn(device_not_available_handler);
        idt.invalid_tss.set_handler_fn(invalid_tss_handler);
        idt.segment_not_present.set_handler_fn(segment_not_present_handler);
        idt.stack_segment_fault.set_handler_fn(stack_segment_fault_handler);
        idt.general_protection_fault.set_handler_fn(general_protection_fault_handler);
        idt.page_fault.set_handler_fn(page_fault_handler);
        idt.x87_floating_point.set_handler_fn(x87_floating_point_handler);
        idt.alignment_check.set_handler_fn(alignment_check_handler);
        idt.simd_floating_point.set_handler_fn(simd_floating_point_handler);
        idt.virtualization.set_handler_fn(virtualization_handler);
        idt.cp_protection_exception.set_handler_fn(control_protection_handler);
        idt.hv_injection_exception.set_handler_fn(hv_injection_handler);
        idt.vmm_communication_exception.set_handler_fn(vmm_communication_handler);
        idt.security_exception.set_handler_fn(security_exception_handler);
        // Safety (all four): each index names a TSS slot `gdt.rs` fills with
        // its own stack, used by no other vector.
        unsafe {
            // Double faults run on their own dedicated stack so a kernel
            // stack overflow, which is itself a double fault, doesn't triple
            // fault.
            idt.double_fault.set_handler_fn(double_fault_handler)
                .set_stack_index(gdt::DOUBLE_FAULT_IST_INDEX);
            // NMI and `#MC` ignore IF, so they can land while RSP is the
            // user's (see `gdt::NMI_IST_INDEX`).
            idt.non_maskable_interrupt.set_handler_fn(nmi_handler)
                .set_stack_index(gdt::NMI_IST_INDEX);
            idt.machine_check.set_handler_fn(machine_check_handler)
                .set_stack_index(gdt::MACHINE_CHECK_IST_INDEX);
            // A `#DB` can be held back until the CPU is at CPL 0 on the
            // user's RSP (see `gdt::DEBUG_IST_INDEX`).
            idt.debug.set_handler_fn(debug_handler)
                .set_stack_index(gdt::DEBUG_IST_INDEX);
        }
        idt[InterruptIndex::Timer.as_u8()]
            .set_handler_fn(timer_interrupt_handler);
        idt[InterruptIndex::Keyboard.as_u8()]
            .set_handler_fn(keyboard_interrupt_handler);
        idt[InterruptIndex::SpuriousMaster.as_u8()]
            .set_handler_fn(spurious_interrupt_handler);

        idt
    };
}

/// Remapped off the default 0x08/0x70 (which overlaps CPU exception vectors)
/// to one past the last CPU exception vector (31), so hardware IRQs and CPU
/// exceptions can never land on the same IDT entry.
pub const PIC_1_OFFSET: u8 = 32;
/// The slave PIC's 8 IRQ lines follow the master's contiguously.
pub const PIC_2_OFFSET: u8 = PIC_1_OFFSET + 8;

/// Locked from both timer and keyboard ISRs (to send EOI) and from
/// `kernel::init` (to remap/unmask), so it's one shared `Mutex` rather than
/// per-handler state.
pub static PICS: Mutex<ChainedPics> =
    Mutex::new(unsafe { ChainedPics::new(PIC_1_OFFSET, PIC_2_OFFSET) });

// Single core, so this only has to order against code on the same core.
// Acquire on enter / Release on exit (free on x86) keeps the compiler from
// moving work guarded by "we are in an ISR" outside the guard's lifetime.
//
// The depth describes the *currently running* context, not the CPU: any
// code that switches tasks from inside an ISR must save it before `switch`
// and restore it after, so each task resumes with its own depth (and a fresh
// task starts at 0). `switch_from_isr` is that one place.
static ISR_DEPTH: AtomicUsize = AtomicUsize::new(0);

/// True while any `IsrGuard` is alive, i.e. we are inside an interrupt or
/// exception handler. `allocator::GuardedHeap` panics on heap use when set.
pub fn in_interrupt() -> bool {
    ISR_DEPTH.load(Ordering::Acquire) != 0
}

/// RAII marker for "this code runs in interrupt context". Every handler
/// (including any scheduler code the timer ISR calls) must create one first
/// thing; it is a counter, not a flag, so nested handlers (e.g. a breakpoint
/// inside the timer ISR) unwind correctly. Drop it only after the handler's
/// last heap-free work, i.e. just let it fall out of scope at the end.
///
/// The guard lives on the interrupted task's stack, so dropping it early
/// before a task switch is wrong: it would decrement again when that task
/// resumes and its handler returns. Save/restore `ISR_DEPTH` around the
/// switch instead (see the comment on `ISR_DEPTH`).
#[must_use = "the guard marks interrupt context only while it is alive"]
pub struct IsrGuard(());

impl IsrGuard {
    pub fn enter() -> Self {
        ISR_DEPTH.fetch_add(1, Ordering::Acquire);
        IsrGuard(())
    }
}

impl Drop for IsrGuard {
    fn drop(&mut self) {
        ISR_DEPTH.fetch_sub(1, Ordering::Release);
    }
}

/// Switches tasks from inside an interrupt handler, keeping `ISR_DEPTH`
/// per-task. The preempted task's `IsrGuard` stays alive on its own stack
/// across the switch (dropping it early would decrement a second time when the
/// task resumes and its handler returns), so instead the depth is parked in a
/// local on that same stack: the incoming context starts at 0 (a fresh task
/// is plain mainline code; a cooperatively yielded one never was in an ISR),
/// or, if it was itself preempted, restores its own saved depth right after
/// its `switch` returns, below.
///
/// Both `swap` and `store` run with interrupts masked (the handler's gate
/// cleared IF, and the resumed side is still inside its handler), so no
/// maskable interrupt can observe the transient 0. An NMI (or `#MC`) ignores
/// IF and can land in between, but neither depends on the depth: the NMI
/// handler's own guard takes it from 0 to 1 and back, a net no-op, and it
/// neither allocates nor reads `in_interrupt`; `#MC` panics whatever the
/// depth says.
///
/// # Safety
/// Everything `context::switch` requires, and the caller must be an interrupt
/// handler that has already sent its EOI and holds no locks, running on the
/// interrupted task's own stack, or on an IST stack if the interrupted task
/// will never be resumed (`scheduler::exit_from_isr` from the `#DB` handler):
/// a task that resumes must find its parked depth where it left it.
pub(crate) unsafe fn switch_from_isr(
    old_rsp: *mut x86_64::VirtAddr,
    new_rsp: x86_64::VirtAddr,
) {
    let saved_depth = ISR_DEPTH.swap(0, Ordering::AcqRel);
    // Safety: forwarded under this function's contract.
    unsafe { crate::context::switch(old_rsp, new_rsp) };
    // Only reached when this task is resumed, on its own stack.
    ISR_DEPTH.store(saved_depth, Ordering::Release);
}

/// Installs the IDT so the CPU starts routing exceptions/interrupts through it.
pub fn init_idt() {
    IDT.load();
}

// Exception policy, by vector. "Contain" means: from CPL 3 the task is
// retired (`kill_user_task`, counted in `user_faults()`) and the kernel
// carries on; from CPL 0 the kernel panics, because the kernel's own code
// faulting is a bug and returning would re-run the faulting instruction.
//
// | vec | name | error code | policy |
// |-----|------|------------|--------|
// | 0  | `#DE` divide error         | -        | contain |
// | 1  | `#DB` debug                | -        | contain, on its own IST stack: a user `popf` with TF set single-steps into this; the task is killed, so it can't trap again on every instruction (nothing in the kernel sets TF or DR7, so a CPL 0 `#DB` is a bug too, or a delayed trap landing on `syscall_entry`; see `gdt::DEBUG_IST_INDEX`) |
// | 2  | NMI                        | -        | counted and ignored, on its own IST stack; no locks (it ignores IF, so it can interrupt any lock holder) |
// | 3  | `#BP` breakpoint           | -        | CPL 0: report and resume (`int3` is a kernel debugging aid). CPL 3 can't reach it (the gate is DPL 0, so a user `int3` is a `#GP`); a DPL 3 gate would need a containing handler first |
// | 4  | `#OF` overflow             | -        | contain (`into` is `#UD` in 64-bit mode, so only `int 4` from CPL 0 gets here) |
// | 5  | `#BR` bound range          | -        | contain (`bound` is `#UD` in 64-bit mode, same as `#OF`) |
// | 6  | `#UD` invalid opcode       | -        | contain |
// | 7  | `#NM` device not available | -        | contain (an x87/SSE instruction with CR0.TS or CR0.EM set) |
// | 8  | `#DF` double fault         | 0        | panic, on its own IST stack: the CPU failed to deliver an earlier exception, which is the kernel's problem whatever CS says |
// | 9  | coprocessor overrun        | -        | not settable in `x86_64` (no CPU since the 386 raises it); stays missing |
// | 10 | `#TS` invalid TSS          | selector | contain |
// | 11 | `#NP` segment not present  | selector | contain |
// | 12 | `#SS` stack-segment fault  | selector | contain |
// | 13 | `#GP` general protection   | selector | contain (`general_protection_fault_handler`) |
// | 14 | `#PF` page fault           | own format | contain, except that CPL 0 halts rather than panics (design-review item 26) |
// | 15 | reserved                   | -        | stays missing |
// | 16 | `#MF` x87 FP error         | -        | contain |
// | 17 | `#AC` alignment check      | 0        | contain (needs CR0.AM and RFLAGS.AC, CPL 3 only) |
// | 18 | `#MC` machine check        | -        | panic, on its own IST stack (an abort: the hardware itself failed) |
// | 19 | `#XM` SIMD FP              | -        | contain |
// | 20 | `#VE` virtualization       | -        | contain |
// | 21 | `#CP` control protection   | own format | contain (CET is off, so unreachable today) |
// | 22-27 | reserved                | -        | stay missing |
// | 28 | `#HV` hypervisor injection | -        | contain (SEV-SNP only) |
// | 29 | `#VC` VMM communication    | own format | contain (SEV-ES only) |
// | 30 | `#SX` security             | own format | contain |
// | 31 | reserved                   | -        | stays missing |
//
// A missing vector can only be raised by hardware that doesn't exist or by
// `int n`, and `int n` from CPL 3 into any gate here (all DPL 0) is a `#GP`.
//
// Selector-format error codes (`#TS`, `#NP`, `#SS`, `#GP`) carry an EXT bit:
// set, the fault happened while the CPU was delivering an external event (a
// hardware interrupt, or an earlier exception), not executing the
// interrupted instruction. Such a fault is never the user program's, even
// when CS says CPL 3 (e.g. a bad IDT gate hit by the timer while Ring 3
// ran), so it panics instead of killing an innocent task.

/// Defines the handler for an exception that the running code raised itself
/// ("contain" in the table above): from CPL 3 it retires the task, from
/// CPL 0 it panics. The forms differ only in the frame: vectors whose frame
/// has an error code need the two-argument signature (`error_code`, or
/// `selector_error_code` for the format with an EXT bit). A handler with the
/// wrong signature reads the error code as RIP and every later field one slot
/// off, and its `iretq` pops the wrong frame.
///
/// The panic messages are `concat!`ed literals so tests can tell the cases
/// apart through `PanicInfo::message().as_str()`, as for `#GP`.
macro_rules! user_fault_handler {
    (@panic $name:literal, $why:expr) => {
        match $why {
            Uncontained::KernelMode => panic!(concat!("EXCEPTION: ", $name, " in kernel mode")),
            Uncontained::ExternalEvent => {
                panic!(concat!("EXCEPTION: ", $name, " while delivering an external event"))
            }
            Uncontained::NoUserTask => {
                panic!(concat!("EXCEPTION: ", $name, " in user mode with no user task to kill"))
            }
        }
    };
    ($(#[$attr:meta])* $handler:ident, $vector:ident, $name:literal) => {
        $(#[$attr])*
        extern "x86-interrupt" fn $handler(stack_frame: InterruptStackFrame) {
            let _isr = IsrGuard::enter();
            let why = contain(ExceptionVector::$vector, $name, &stack_frame, ErrorCode::None);
            user_fault_handler!(@panic $name, why);
        }
    };
    ($(#[$attr:meta])* $handler:ident, $vector:ident, $name:literal, error_code) => {
        $(#[$attr])*
        extern "x86-interrupt" fn $handler(stack_frame: InterruptStackFrame, error_code: u64) {
            let _isr = IsrGuard::enter();
            let why = contain(ExceptionVector::$vector, $name, &stack_frame, ErrorCode::Raw(error_code));
            user_fault_handler!(@panic $name, why);
        }
    };
    ($(#[$attr:meta])* $handler:ident, $vector:ident, $name:literal, selector_error_code) => {
        $(#[$attr])*
        extern "x86-interrupt" fn $handler(stack_frame: InterruptStackFrame, error_code: u64) {
            let _isr = IsrGuard::enter();
            let why = contain(ExceptionVector::$vector, $name, &stack_frame, ErrorCode::Selector(error_code));
            user_fault_handler!(@panic $name, why);
        }
    };
}

user_fault_handler!(divide_error_handler, Division, "DIVIDE ERROR");
user_fault_handler!(debug_handler, Debug, "DEBUG");
user_fault_handler!(overflow_handler, Overflow, "OVERFLOW");
user_fault_handler!(bound_range_handler, BoundRange, "BOUND RANGE EXCEEDED");
user_fault_handler!(invalid_opcode_handler, InvalidOpcode, "INVALID OPCODE");
user_fault_handler!(device_not_available_handler, DeviceNotAvailable, "DEVICE NOT AVAILABLE");
user_fault_handler!(invalid_tss_handler, InvalidTss, "INVALID TSS", selector_error_code);
user_fault_handler!(segment_not_present_handler, SegmentNotPresent, "SEGMENT NOT PRESENT", selector_error_code);
user_fault_handler!(stack_segment_fault_handler, Stack, "STACK SEGMENT FAULT", selector_error_code);
user_fault_handler!(x87_floating_point_handler, X87FloatingPoint, "X87 FLOATING POINT");
user_fault_handler!(alignment_check_handler, AlignmentCheck, "ALIGNMENT CHECK", error_code);
user_fault_handler!(simd_floating_point_handler, SimdFloatingPoint, "SIMD FLOATING POINT");
user_fault_handler!(virtualization_handler, Virtualization, "VIRTUALIZATION");
user_fault_handler!(control_protection_handler, ControlProtection, "CONTROL PROTECTION", error_code);
user_fault_handler!(hv_injection_handler, HypervisorInjection, "HYPERVISOR INJECTION");
user_fault_handler!(vmm_communication_handler, VmmCommunication, "VMM COMMUNICATION", error_code);
user_fault_handler!(security_exception_handler, Security, "SECURITY", error_code);

/// What the CPU pushed besides the frame, for the report and the EXT check.
#[derive(Clone, Copy)]
enum ErrorCode {
    None,
    /// `#TS`/`#NP`/`#SS`/`#GP`: a selector index, table bits and EXT.
    Selector(u64),
    /// Any other format, printed as is.
    Raw(u64),
}

/// Why `contain` couldn't retire a task, so its caller must panic.
enum Uncontained {
    KernelMode,
    /// EXT was set: the CPU faulted while delivering something else.
    ExternalEvent,
    /// CS says CPL 3 but the current task is the boot task, which never
    /// enters Ring 3, so the scheduler's idea of the current task is wrong.
    NoUserTask,
}

/// The shared body of every containing handler: reports the exception, then
/// retires the task if the fault is a user program's own. Returns, with the
/// reason, only when it isn't, and the caller panics.
///
/// The CPL of the faulting code is the RPL of the saved CS: the CPU pushes
/// the interrupted CS, and CS's RPL always equals the CPL it ran at.
fn contain(
    vector: ExceptionVector,
    name: &str,
    stack_frame: &InterruptStackFrame,
    error_code: ErrorCode,
) -> Uncontained {
    // The program may have been printing in colour; this report isn't its.
    crate::framebuffer::reset_color();
    println!("EXCEPTION: {}", name);
    let mut external = false;
    match error_code {
        ErrorCode::None => {}
        // Zero for most causes (a non-canonical address, a privileged
        // instruction). Non-zero means a segment selector was at fault, and
        // the code *is* that selector's index/table, the clue design-review
        // item 9's stale-SS bug needed.
        ErrorCode::Selector(0) => println!("Error Code: 0 (not selector-related)"),
        ErrorCode::Selector(code) => {
            let selector = SelectorErrorCode::new_truncate(code);
            external = selector.external();
            println!("Error Code: {:#x} {:?}", code, selector);
        }
        ErrorCode::Raw(code) => println!("Error Code: {:#x}", code),
    }
    println!("{:#?}", stack_frame);
    if stack_frame.code_segment.rpl() != PrivilegeLevel::Ring3 {
        return Uncontained::KernelMode;
    }
    if external {
        return Uncontained::ExternalEvent;
    }
    kill_user_task(vector, name, stack_frame);
    // Only reached if there was no user task to kill.
    Uncontained::NoUserTask
}

/// Handles `int3`/breakpoint exceptions by logging and returning (execution
/// resumes): a kernel debugging aid. Only kernel code gets here. The gate is
/// DPL 0, like every gate in this IDT, so a Ring 3 `int3` is a `#GP` instead
/// (`tests/user_exceptions.rs` checks that), and the CPL 3 branch this used
/// to have could never run. Should a DPL 3 gate ever be wanted (for a user
/// debugger), the handler must contain CPL 3 again rather than resume.
extern "x86-interrupt" fn breakpoint_handler(
    stack_frame: InterruptStackFrame)
{
    let _isr = IsrGuard::enter();
    debug_assert_eq!(stack_frame.code_segment.rpl(), PrivilegeLevel::Ring0, "a DPL 0 gate taken from Ring 3");
    println!("EXCEPTION: BREAKPOINT\n{:#?}", stack_frame);
}

/// Double faults are unrecoverable here, so this just reports and panics
/// instead of returning (the `!` return type is required for this vector).
extern "x86-interrupt" fn double_fault_handler(
    stack_frame: InterruptStackFrame, _error_code: u64) -> !
{
    let _isr = IsrGuard::enter();
    panic!("EXCEPTION: DOUBLE FAULT\n{:#?}", stack_frame);
}

// Relaxed: a statistic, like `TICKS`.
static NMIS: AtomicU64 = AtomicU64::new(0);

/// NMIs taken since boot. Nothing here asks for one (no watchdog, no
/// performance counters), so on QEMU a non-zero count means someone used the
/// monitor's `nmi` command; on real hardware it could be a memory or bus
/// error report this kernel can't decode.
pub fn nmi_count() -> u64 {
    NMIS.load(Ordering::Relaxed)
}

/// Counts the NMI and returns. It must not print or panic: IF=0 doesn't mask
/// an NMI, so it can arrive while mainline holds `WRITER` or `SERIAL1` with
/// interrupts off, and taking either lock here would deadlock against the
/// code it interrupted. Atomics are all it may touch (`IsrGuard` included).
/// Runs on its own IST stack (`gdt::NMI_IST_INDEX`).
extern "x86-interrupt" fn nmi_handler(_stack_frame: InterruptStackFrame) {
    let _isr = IsrGuard::enter();
    NMIS.fetch_add(1, Ordering::Relaxed);
}

/// A machine check is the hardware reporting that it failed (an
/// uncorrectable memory or cache error), which nothing here can recover from.
/// It runs on its own IST stack for the same reason as NMI. Unlike NMI it
/// panics anyway: the panic path takes `WRITER`, so one landing while that
/// lock is held hangs instead of printing, which for an abort costs nothing.
/// (CR4.MCE is the firmware's choice; with it clear, a machine check shuts
/// the CPU down instead of arriving here.)
extern "x86-interrupt" fn machine_check_handler(stack_frame: InterruptStackFrame) -> ! {
    let _isr = IsrGuard::enter();
    panic!("EXCEPTION: MACHINE CHECK\n{:#?}", stack_frame);
}

/// A page fault from Ring 3 ends the offending task (`kill_user_task`) and the
/// kernel carries on. One from Ring 0 is a kernel bug and unrecoverable (no
/// demand paging/heap growth yet), so it reports the faulting address/cause
/// and halts. That path must loop rather than `hlt()` once: with the timer IRQ
/// unmasked, a single `hlt()` just sleeps until the next tick wakes it, and
/// returning re-executes (and re-faults on) the same instruction forever.
extern "x86-interrupt" fn page_fault_handler(
    stack_frame: InterruptStackFrame,
    error_code: PageFaultErrorCode,
) {
    let _isr = IsrGuard::enter();
    // As in `contain`.
    crate::framebuffer::reset_color();
    println!("EXCEPTION: PAGE FAULT");
    println!("Accessed Address: {:?}", Cr2::read());
    println!("Error Code: {:?}", error_code);
    println!("{:#?}", stack_frame);
    if stack_frame.code_segment.rpl() == PrivilegeLevel::Ring3 {
        kill_user_task(ExceptionVector::Page, "PAGE FAULT", &stack_frame);
    }
    loop {
        x86_64::instructions::hlt();
    }
}

static USER_FAULTS: AtomicU64 = AtomicU64::new(0);

/// `LAST_USER_FAULT` before any exception has killed a task, or after a kill
/// that wasn't an exception. Not a vector number (those stop at 31).
const NO_VECTOR: u64 = u64::MAX;

/// Vector of the exception behind the most recent kill. Relaxed, like
/// `USER_FAULTS`, which it is always written next to.
static LAST_USER_FAULT: AtomicU64 = AtomicU64::new(NO_VECTOR);

/// Number of user tasks killed by a Ring 3 fault since boot. Lets tests
/// observe a kill without relying on a panic. Relaxed, like `TICKS`.
pub fn user_faults() -> u64 {
    USER_FAULTS.load(Ordering::Relaxed)
}

/// The exception that caused the most recent kill: `None` before the first
/// kill, or if that kill wasn't an exception (`syscall_handler`'s bad-return
/// kill). Lets a test tell *which* handler ran: without it, a `#DE` handler
/// that was missing would surface as `#NP` and still count as a kill.
pub fn last_user_fault() -> Option<ExceptionVector> {
    match LAST_USER_FAULT.load(Ordering::Relaxed) {
        NO_VECTOR => None,
        vector => ExceptionVector::try_from(vector as u8).ok(),
    }
}

/// Counts a user task the kernel is about to end for misbehaving outside an
/// exception handler (`syscall::syscall_handler`'s unsafe-return kill), so
/// `user_faults` covers every kill, not just exceptions.
pub(crate) fn count_user_fault() {
    record_user_fault(NO_VECTOR);
}

/// The one place both fault counters are written, always together and in
/// this order, so `last_user_fault` always describes the kill `user_faults`
/// last counted. `NO_VECTOR` for a kill that wasn't an exception.
fn record_user_fault(vector: u64) {
    LAST_USER_FAULT.store(vector, Ordering::Relaxed);
    USER_FAULTS.fetch_add(1, Ordering::Relaxed);
}

/// Ends the current task after a Ring 3 fault and switches away; returns only
/// if the task can't be killed (the boot task, which never enters Ring 3), so
/// the caller falls through to its kernel-fault path.
///
/// The fault is a protection check working as designed, not a kernel bug, so
/// the kernel must survive it. The handler's `IsrGuard` and the fault frame
/// stay on the dead stack, which is simply abandoned and later freed by
/// `reap`; see `scheduler::exit_from_isr` for the `ISR_DEPTH` hand-off.
fn kill_user_task(vector: ExceptionVector, kind: &str, stack_frame: &InterruptStackFrame) {
    if crate::scheduler::current_stack_top().is_none() {
        return;
    }
    record_user_fault(vector as u64);
    println!(
        "Killing user task {:?}: {} at rip {:?}",
        crate::scheduler::current_id(),
        kind,
        stack_frame.instruction_pointer
    );
    // Safety: called from an exception handler on the task's own stack with
    // no lock held (user code holds none); the task never runs again.
    unsafe { crate::scheduler::exit_from_isr() }
}

user_fault_handler!(
    /// Without this, a `#GP` has nowhere to go and escalates straight to a
    /// double fault, hiding the real cause (design-review item 9: the
    /// stale-SS bug in `gdt::init` needed QEMU `-d int` tracing to find for
    /// exactly that reason).
    ///
    /// A `#GP` from Ring 3 ends the offending task. One from Ring 0 reports,
    /// then panics rather than returning: `#GP` is a fault, so `iretq` would
    /// re-run the faulting instruction and fault again forever. Panicking
    /// (like `double_fault_handler`) also lets `tests/general_protection.rs`
    /// observe the real handler through its panic handler. Distinguishing the
    /// two is the point of Ring 3: a user-mode `#GP` is the kernel trapping a
    /// privilege violation, a kernel-mode one is a bug.
    general_protection_fault_handler,
    GeneralProtection,
    "GENERAL PROTECTION FAULT",
    selector_error_code
);

#[test_case]
fn test_breakpoint_exception() {
    // invoke a breakpoint exception
    x86_64::instructions::interrupts::int3();
}

/// IDT vectors for the hardware IRQs this kernel handles, derived from
/// `PIC_1_OFFSET` so they stay correct if the PIC remap offset ever moves.
#[derive(Debug, Clone, Copy)]
#[repr(u8)]
pub enum InterruptIndex {
    Timer = PIC_1_OFFSET,
    Keyboard = InterruptIndex::Timer as u8 + 1,
    /// IRQ7, the master PIC's lowest-priority line, which is also where it
    /// reports a *spurious* interrupt (a request that went away before the
    /// CPU acknowledged it). See `spurious_interrupt_handler`.
    SpuriousMaster = PIC_1_OFFSET + 7,
}

impl InterruptIndex {
    fn as_u8(self) -> u8 {
        self as u8
    }
}

// Relaxed everywhere: this is just a liveness counter, not synchronizing
// access to anything else, so no ordering guarantees beyond atomicity are
// needed.
static TICKS: AtomicU64 = AtomicU64::new(0);

/// Number of timer interrupts handled since boot.
pub fn ticks() -> u64 {
    TICKS.load(Ordering::Relaxed)
}

/// Milliseconds since interrupts were enabled, to the tick (10 ms). Derived
/// from the tick count, the only clock there is; `SYS_UPTIME` returns it.
pub fn uptime_ms() -> u64 {
    ticks() * 1000 / TIMER_HZ as u64
}

/// Input clock of the 8253/8254 PIT, in Hz (fixed by the hardware).
const PIT_BASE_HZ: u32 = 1_193_182;

/// Timer interrupt rate, and so the preemption time slice (10 ms). The PIT's
/// power-on rate of ~18.2 Hz would give 55 ms slices, which makes tasks feel
/// sluggish and slows tick-based tests; 100 Hz is slow enough that the ISR
/// overhead is negligible and fast enough for sub-second fairness checks.
/// The divisor is rounded, so the real rate is 1193182 / 11932 = 99.998 Hz.
pub const TIMER_HZ: u32 = 100;

/// Programs PIT channel 0 to fire IRQ0 at `TIMER_HZ`. Like the PIC setup, it
/// must run before interrupts are enabled so the first tick already arrives at
/// the new rate.
pub fn init_pit() {
    use x86_64::instructions::port::Port;

    let divisor = (PIT_BASE_HZ + TIMER_HZ / 2) / TIMER_HZ;
    assert!(divisor <= u16::MAX as u32, "PIT divisor must fit in 16 bits");
    let mut command: Port<u8> = Port::new(0x43);
    let mut channel0: Port<u8> = Port::new(0x40);
    // Safety: standard PIT ports; no other code touches them. 0x34 = channel
    // 0, low byte then high byte, mode 2 (rate generator: a periodic pulse),
    // binary counting.
    unsafe {
        command.write(0x34);
        channel0.write(divisor as u8);
        channel0.write((divisor >> 8) as u8);
    }
}

/// IRQ0: counts the tick, acknowledges it, then preempts the running task if
/// preemption is on and another task is ready.
///
/// Why a plain `x86-interrupt` handler can switch tasks directly, instead of
/// a naked stub that pushes every register:
/// - The `x86-interrupt` ABI (LLVM's `x86_intrcc`) preserves *every* register
///   the handler body or anything it calls clobbers, saving them in the
///   prologue and restoring them in the epilogue, which is what makes it safe
///   to interrupt code that made no `call`. The interrupted task's rax, rcx,
///   rdx, rsi, rdi, r8-r11 therefore sit on its own stack above `switch`'s
///   frame; `switch` saves rbx, rbp, r12-r15 itself; rip, cs, rflags, rsp and
///   ss are in the CPU's interrupt frame. Together that is the full context.
///   `tests/preemption.rs` checks it by spinning on known values in all of
///   them.
/// - No vector state: the target (`x86_64-seal_os.json`) is `-sse,+soft-float`
///   so the kernel never touches xmm/mmx/x87 registers and there is nothing
///   more to save. (User tasks, if they ever use SSE, will need this revisited.)
/// - IRQ0 has no IST entry and this is ring 0 to ring 0, so the CPU pushes the
///   interrupt frame onto the interrupted task's own stack. Switching away
///   leaves that frame intact there, and resuming the task later simply
///   returns through this function's epilogue and `iretq`, which also restores
///   the task's own RFLAGS (so IF is per-task for preempted tasks).
///
/// Order matters:
/// 1. EOI before switching. Otherwise the PIC's in-service bit for IRQ0 stays
///    set while the next task runs, and the timer never fires again.
/// 2. Nothing here may allocate, free, reap or print: the handler may have
///    interrupted the allocator or a print mid-operation. `select_next` is
///    allocation-free and takes only the scheduler lock, which mainline code
///    only ever holds with interrupts masked, so the ISR can never find it
///    held. `GuardedHeap` panics if this rule is broken. Mainline locks held
///    with interrupts enabled (e.g. a test's log mutex) can be preempted
///    while held; that merely makes the next task that wants it spin until
///    the holder is rescheduled (each spinner is itself preempted in turn),
///    so it costs time, not correctness.
/// 3. `_isr` is not dropped before the switch; `switch_from_isr` saves and
///    restores `ISR_DEPTH` around it instead.
///
/// It is also one of `scheduler::kill`'s safe points: a user task that was
/// killed while it sat in the queue, and was preempted in Ring 3, ends here
/// as soon as it is resumed, before `iretq` would take it back to its code.
extern "x86-interrupt" fn timer_interrupt_handler(
    stack_frame: InterruptStackFrame)
{
    let _isr = IsrGuard::enter();
    TICKS.fetch_add(1, Ordering::Relaxed);

    // Without this, the PIC's in-service bit for IRQ0 never clears, so it
    // never delivers another timer interrupt after this one. The lock is
    // dropped at the end of the statement, before any switch.
    unsafe {
        PICS.lock().notify_end_of_interrupt(InterruptIndex::Timer.as_u8());
    }

    // Charges the tick to the running task and, with preemption on, picks
    // the next one. IF is still 0 (interrupt gate), which the selection
    // requires through `switch`, so no other tick can select again in
    // between.
    if let Some((old_rsp, new_rsp)) = crate::scheduler::on_tick() {
        // Safety: same contract as `yield_now`'s switch; in addition this is
        // a handler on the interrupted task's own stack, EOI is sent and no
        // lock is held.
        unsafe { switch_from_isr(old_rsp, new_rsp) };
    }

    // From here on we may be a task resumed long after it was preempted.
    // Interrupted in Ring 3 means the kernel holds nothing for it (no lock,
    // no half-done syscall), so a pending kill can take effect now. One
    // interrupted in Ring 0 is left alone: it may be mid-syscall holding
    // `MAPPER`, and ends on its way out of the syscall instead.
    if stack_frame.code_segment.rpl() == PrivilegeLevel::Ring3 && crate::scheduler::kill_requested() {
        crate::scheduler::note_kill();
        // Safety: an interrupt handler on this task's own kernel stack (a
        // Ring 3 interruption always lands on RSP0), IF=0, EOI sent, no lock
        // held, and the task is never resumed. User tasks have heap stacks,
        // as `exit_from_isr` requires.
        unsafe { crate::scheduler::exit_from_isr() }
    }
}

/// Reads the scancode the PS/2 controller left on port 0x60 and hands it to
/// `input::push_scancode`, which runs it through the stateful decoder and
/// queues any key it completes for `SYS_READ`. Nothing is printed here. That
/// keeps the handler allocation-free and off the framebuffer lock, and leaves
/// echo to whoever reads the input. The locks it takes (through `input`):
/// the decoder's and the buffer's, then `PICS`, all held by mainline only
/// with IF=0.
extern "x86-interrupt" fn keyboard_interrupt_handler(
    _stack_frame: InterruptStackFrame)
{
    use x86_64::instructions::port::Port;

    let _isr = IsrGuard::enter();
    KEYBOARD_IRQS.fetch_add(1, Ordering::Relaxed);
    let mut port = Port::new(0x60);
    let scancode: u8 = unsafe { port.read() };
    // A full buffer drops the key; never wait for room in an ISR.
    crate::input::push_scancode(scancode);

    // Without this, the PIC's in-service bit for IRQ1 never clears, so it
    // never delivers another keyboard interrupt after this one.
    unsafe {
        PICS.lock().notify_end_of_interrupt(InterruptIndex::Keyboard.as_u8());
    }
}

// Relaxed: a statistic, like `TICKS`.
static KEYBOARD_IRQS: AtomicU64 = AtomicU64::new(0);

/// Keyboard interrupts (IRQ1) taken since boot, one per scancode byte the
/// 8042 delivered. Lets a test that types through the controller
/// (`tests/keyboard_irq.rs`, the stability run) check that every byte it
/// sent arrived as its own interrupt, which also proves each one was
/// acknowledged: the PIC holds back the next IRQ1 until the last one's EOI.
pub fn keyboard_irqs() -> u64 {
    KEYBOARD_IRQS.load(Ordering::Relaxed)
}

// Relaxed: a statistic, like `TICKS`.
static SPURIOUS_IRQS: AtomicU64 = AtomicU64::new(0);

/// Spurious IRQ7s taken since boot.
pub fn spurious_irqs() -> u64 {
    SPURIOUS_IRQS.load(Ordering::Relaxed)
}

/// The 8259 answers an acknowledge with IRQ7's vector when the request that
/// raised its INT line has gone away (line noise, a device that deasserted
/// early), whether or not IRQ7 is masked. Before this handler that vector had
/// no gate, so a spurious IRQ became `#NP`, then `#DF` and a kernel panic;
/// with the containing `#NP` handler alone, it would be an `#NP` with EXT set
/// (a panic) at best, never a user task's fault.
///
/// IRQ7 itself stays masked (`kernel::init`), so anything on this vector is
/// spurious and gets **no EOI**: the PIC set no in-service bit for it, and an
/// EOI would clear the bit of whichever real IRQ is in service instead. If a
/// device on IRQ7 is ever unmasked, this has to read the PIC's in-service
/// register to tell the two apart. The slave's equivalent (IRQ15) can't
/// happen while the cascade line IRQ2 is masked.
extern "x86-interrupt" fn spurious_interrupt_handler(_stack_frame: InterruptStackFrame) {
    let _isr = IsrGuard::enter();
    SPURIOUS_IRQS.fetch_add(1, Ordering::Relaxed);
}

#[test_case]
fn test_timer_ticks_increase() {
    let start = ticks();
    // `hlt` sleeps the CPU until the next interrupt, so this wakes on every
    // timer tick instead of spinning at full speed while waiting.
    while ticks() == start {
        x86_64::instructions::hlt();
    }
    assert!(ticks() > start);
}

#[test_case]
fn test_isr_guard_nests_and_clears() {
    assert!(!in_interrupt());
    {
        let _outer = IsrGuard::enter();
        assert!(in_interrupt());
        {
            let _inner = IsrGuard::enter();
            assert!(in_interrupt());
        }
        assert!(in_interrupt());
    }
    assert!(!in_interrupt());
}
