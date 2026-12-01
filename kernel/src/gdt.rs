use x86_64::VirtAddr;
use x86_64::structures::tss::TaskStateSegment;
use x86_64::structures::gdt::{GlobalDescriptorTable, Descriptor};
use x86_64::structures::gdt::SegmentSelector;
use core::cell::UnsafeCell;
use lazy_static::lazy_static;

/// Which TSS IST slot holds the double-fault stack. Shared with
/// `interrupts.rs` and `tests/stack_overflow.rs`, whose IDTs must point their
/// `#DF` entries at the same slot this module populates.
pub const DOUBLE_FAULT_IST_INDEX: u16 = 0;

/// IST slot for NMI. IF=0 doesn't mask an NMI, so one can arrive in the two
/// windows where `syscall::syscall_entry` runs at CPL 0 on the *user's* RSP
/// (design-review item 30). A CPL 0 -> CPL 0 delivery doesn't switch stacks,
/// so without an IST the CPU would push its frame onto whatever Ring 3 left
/// in RSP. The IST makes the CPU load a known-good stack instead.
pub const NMI_IST_INDEX: u16 = 1;

/// IST slot for `#MC`, for the same reason as `NMI_IST_INDEX`: IF doesn't
/// mask it either.
pub const MACHINE_CHECK_IST_INDEX: u16 = 2;

/// IST slot for `#DB` (#79). IF doesn't mask debug exceptions, and one can be
/// held back past the instruction that raised it: `mov ss`/`pop ss` delays
/// its debug trap until after the *next* instruction, so `mov ss` then
/// `syscall` would deliver it at CPL 0 on `syscall_entry`'s first
/// instruction, before the stub has left the user's RSP (CVE-2018-8897).
/// Without an IST the CPU would push the frame wherever Ring 3 pointed RSP,
/// kernel memory included. seal_os isn't exposed today: the dangerous form
/// needs a data breakpoint in DR7, which Ring 3 can't program, and the TF
/// forms (`popf` with TF, then `mov ss`, then `syscall`) raised no CPL 0
/// `#DB` under QEMU's TCG or on an Intel Core Ultra 7 under KVM
/// (`tests/user_exceptions.rs`). Should one ever arrive, it now panics on
/// this stack ("in kernel mode") instead of writing through the user's RSP.
///
/// The kill path for a Ring 3 `#DB` runs here too, and switches away from
/// this stack without coming back (`scheduler::exit_from_isr`): the dead task
/// is never resumed, so nothing left on the stack is needed, and the next
/// `#DB` starts again from the top.
pub const DEBUG_IST_INDEX: u16 = 3;

/// Bytes in each IST stack. Generous because the handlers that run on them
/// panic (`#DF`, `#MC`), and the panic path formats the stack frame.
const IST_STACK_SIZE: usize = 4096 * 5;

/// Top of a fresh, zeroed IST stack. A macro rather than a function so that
/// each use expands to its own `static`: a function's `static` would be one
/// stack shared by every caller. Stacks grow downward, so the top is the
/// *end* of the array. The CPU aligns RSP down to 16 when it delivers onto an
/// IST stack, so the array's alignment doesn't matter.
///
/// Each vector gets its own stack because an IST entry resets RSP to the top
/// on *every* delivery: two vectors sharing one would overwrite each other's
/// frames if one arrived while the other's handler ran (e.g. an NMI during a
/// `#DF` report). The same vector can't nest on its own stack: the CPU blocks
/// further NMIs until the handler's `iretq`, a second `#MC` while one is
/// being handled shuts the CPU down, and `#DF` never returns.
macro_rules! new_ist_stack {
    () => {{
        static mut STACK: [u8; IST_STACK_SIZE] = [0; IST_STACK_SIZE];
        // `&raw const`, never a reference: the CPU writes this memory behind
        // the compiler's back (the project's one `static mut` pattern).
        VirtAddr::from_ptr(&raw const STACK) + IST_STACK_SIZE as u64
    }};
}

/// `UnsafeCell` rather than a `static mut` (project convention) or a `Mutex`:
/// the CPU reads the TSS straight from memory on a ring 3 -> 0 transition and
/// knows nothing of our lock, and the cell tells the compiler those bytes can
/// change behind a shared reference, so it can't cache or elide the writes.
struct Tss(UnsafeCell<TaskStateSegment>);

// Safety: single core. The kernel writes the TSS only from ring 0 with IF=0
// (see `set_rsp0`), so the only other reader, the CPU taking an interrupt from
// ring 3, can't run mid-write. Nothing ever forms a `&TaskStateSegment`; all
// access goes through the raw pointer from `UnsafeCell::get`.
unsafe impl Sync for Tss {}

// Task State Segment: on x86_64 its jobs here are RSP0 (the stack for a
// Ring 3 -> 0 entry, see `set_rsp0`) and the Interrupt Stack Table, alternate
// stacks the CPU switches to for chosen vectors regardless of the current
// stack's state (`#DF`, NMI, `#MC`, `#DB`; see the `*_IST_INDEX` constants).
lazy_static! {
    static ref TSS: Tss = {
        let mut tss = TaskStateSegment::new();
        tss.interrupt_stack_table[DOUBLE_FAULT_IST_INDEX as usize] = new_ist_stack!();
        tss.interrupt_stack_table[NMI_IST_INDEX as usize] = new_ist_stack!();
        tss.interrupt_stack_table[MACHINE_CHECK_IST_INDEX as usize] = new_ist_stack!();
        tss.interrupt_stack_table[DEBUG_IST_INDEX as usize] = new_ist_stack!();
        Tss(UnsafeCell::new(tss))
    };
}

/// The IST stack top the CPU loads for `index`, for tests that check a
/// handler really ran on its own stack.
pub fn ist_stack_top(index: u16) -> VirtAddr {
    // Safety: a plain copy out through the raw pointer, as in `rsp0`.
    unsafe { (*TSS.0.get()).interrupt_stack_table[index as usize] }
}

/// Sets the stack the CPU switches to on a ring 3 -> 0 interrupt. Callers
/// must have IF=0: RSP0 has to change in the same uninterrupted step as the
/// scheduler's choice of the next task, or a tick in between would leave it
/// pointing at the wrong task's stack.
pub fn set_rsp0(top: VirtAddr) {
    debug_assert!(
        !x86_64::instructions::interrupts::are_enabled(),
        "set_rsp0 with interrupts enabled"
    );
    // Safety: the `Sync` invariant on `Tss` holds here (IF=0, one core). Raw
    // place assignment, so no reference to the TSS exists alongside the write
    // (and the packed field is stored unaligned-safely by the compiler).
    unsafe { (*TSS.0.get()).privilege_stack_table[0] = top; }
}

/// Current RSP0, for tests to check that the scheduler keeps it on the
/// running task's kernel stack.
pub fn rsp0() -> VirtAddr {
    // Safety: a plain copy out through the raw pointer; no reference is formed.
    unsafe { (*TSS.0.get()).privilege_stack_table[0] }
}

// Global Descriptor Table: legacy x86 segmentation structure that long mode
// still requires a minimal instance of. Built alongside its selectors so both
// stay in sync (the selectors are meaningless without this exact GDT loaded).
//
// Order is fixed by `syscall`/`sysret` (W4): STAR gives one base for kernel
// (CS = base, SS = base+8) and one for user (SS = base+8, CS = base+16, in
// 64-bit `sysret`), hence kernel code, kernel data, user data, user code.
lazy_static! {
    static ref GDT: (GlobalDescriptorTable, Selectors) = {
        let mut gdt = GlobalDescriptorTable::new();
        let kernel_code = gdt.append(Descriptor::kernel_code_segment());
        let kernel_data = gdt.append(Descriptor::kernel_data_segment());
        let user_data = gdt.append(Descriptor::user_data_segment());
        let user_code = gdt.append(Descriptor::user_code_segment());
        // Safety: `TSS` is a `'static` that is never moved or dropped, so the
        // base address the descriptor records stays valid for the CPU's reads.
        let tss = gdt.append(unsafe { Descriptor::tss_segment_unchecked(TSS.0.get()) });
        (gdt, Selectors { kernel_code, kernel_data, user_data, user_code, tss })
    };
}

struct Selectors {
    kernel_code: SegmentSelector,
    kernel_data: SegmentSelector,
    user_data: SegmentSelector,
    user_code: SegmentSelector,
    tss: SegmentSelector,
}

/// Kernel code selector (RPL 0).
pub fn kernel_code_selector() -> SegmentSelector {
    GDT.1.kernel_code
}

/// Kernel data selector (RPL 0).
pub fn kernel_data_selector() -> SegmentSelector {
    GDT.1.kernel_data
}

/// User data selector (RPL 3), for the SS/DS an `iretq` into ring 3 loads.
pub fn user_data_selector() -> SegmentSelector {
    GDT.1.user_data
}

/// User code selector (RPL 3), for the CS an `iretq` into ring 3 loads.
pub fn user_code_selector() -> SegmentSelector {
    GDT.1.user_code
}

/// Loads the GDT and points the segment registers and TSS at its selectors.
/// Must run before `interrupts::init_idt`, which relies on the TSS's IST
/// already being live.
pub fn init() {
    use x86_64::instructions::tables::load_tss;
    use x86_64::instructions::segmentation::{CS, DS, ES, SS, Segment};

    GDT.0.load();
    unsafe {
        CS::set_reg(GDT.1.kernel_code);
        load_tss(GDT.1.tss);

        // GDT.0.load() only updates GDTR; segment registers keep whatever
        // selector value they already held from the bootloader's own GDT.
        // Those old values now alias whatever sits at the same index in *our*
        // GDT (possibly a user or TSS descriptor) instead of a kernel data
        // segment. SS isn't validated until it's next reloaded, which `iretq`
        // does on every interrupt return, so a stale value would #GP on the
        // first one. NULL would be legal for SS at CPL0 in long mode (the CPU
        // loads it itself on a ring 3 -> 0 interrupt), but a real kernel data
        // descriptor matches the selector `syscall` will load from STAR. DS/ES
        // get the same so no stale index lingers.
        SS::set_reg(GDT.1.kernel_data);
        DS::set_reg(GDT.1.kernel_data);
        ES::set_reg(GDT.1.kernel_data);
    }
}
