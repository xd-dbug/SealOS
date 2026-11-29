#![no_std]
#![no_main]
#![feature(custom_test_frameworks)]
#![test_runner(kernel::test_runner)]
#![reexport_test_harness_main = "test_main"]

//! #69: the task listing. `SYS_TASKS` from Ring 3 (records match the tasks
//! that exist, short and bad buffers behave as documented), and the tick
//! accounting behind `ps`'s TICKS column.

use bootloader_api::BootInfo;
use core::panic::PanicInfo;
use core::sync::atomic::{AtomicBool, Ordering};
use kernel::abi::{TASK_INFO_SIZE, TaskInfo, TaskKind, TaskRunState, name_str};
use kernel::interrupts::{ticks, user_faults};
use kernel::scheduler::{
    MAX_TASKS, current_id, finished_count, is_alive, ready_count, set_preemption, spawn_named, task_infos,
    yield_now,
};
use kernel::syscall::SyscallError;
use kernel::user::{USER_STACK_TOP, spawn_user};
use kernel::{BOOTLOADER_CONFIG, user_program};

// rbx = the initial RSP = `USER_STACK_TOP`. Layout below it:
//   [rbx - 8n]          result of call n
//   [rbx - 512 ..]      buffer B: room for 2 records; the 2nd starts with a
//                       sentinel that call 2 (a 1-record len) must not touch
//   [rbx - 1024 ..]     buffer A: room for 8 records
//
// Calls, in order:
//   1  buffer A, len 8 records: the full listing
//   2  buffer B, len 1 record: returns the full count, writes one record
//   3  len 0 with a kernel pointer: just the count, pointer never looked at
//   4  buffer B, len 47: not a whole record
//   5  kernel heap address, len 1 record
//   6  the program's own code page, len 1 record
//   7  (marker 0x600d)
// then exit(0).
user_program!(
    tasks_program,
    "
    mov rbx, rsp
    movabs rax, 0x5a5a5a5a5a5a5a5a
    mov [rbx - 464], rax

    mov eax, 7
    lea rdi, [rbx - 1024]
    mov esi, 384
    syscall
    mov [rbx - 8], rax

    mov eax, 7
    lea rdi, [rbx - 512]
    mov esi, 48
    syscall
    mov [rbx - 16], rax

    mov eax, 7
    movabs rdi, 0xffffc00000000000
    xor esi, esi
    syscall
    mov [rbx - 24], rax

    mov eax, 7
    lea rdi, [rbx - 512]
    mov esi, 47
    syscall
    mov [rbx - 32], rax

    mov eax, 7
    movabs rdi, 0xffffc00000000000
    mov esi, 48
    syscall
    mov [rbx - 40], rax

    mov eax, 7
    movabs rdi, 0x0000008000000000
    mov esi, 48
    syscall
    mov [rbx - 48], rax

    mov qword ptr [rbx - 56], 0x600d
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
    test_main();
    loop {}
}

bootloader_api::entry_point!(test_kernel_main, config = &BOOTLOADER_CONFIG);

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    kernel::test_panic_handler(info)
}

fn result(n: u64) -> u64 {
    // Safety: the user stack stays mapped after the task dies, and the
    // kernel reads it at CPL 0 with SMAP off.
    unsafe { ((USER_STACK_TOP - 8 * n) as *const u64).read_volatile() }
}

fn record_at(address: u64) -> TaskInfo {
    // Safety: as for `result`; any bytes are a valid `TaskInfo`.
    unsafe { (address as *const TaskInfo).read_unaligned() }
}

static STOP: AtomicBool = AtomicBool::new(false);

/// A kernel task that stays queued (yielding) until `STOP`.
extern "C" fn waiting_worker() {
    while !STOP.load(Ordering::Relaxed) {
        yield_now();
    }
}

/// Spins without yielding until `STOP`, so with preemption on it only
/// leaves the CPU when a tick takes it.
extern "C" fn spinning_worker() {
    while !STOP.load(Ordering::Relaxed) {
        core::hint::spin_loop();
    }
}

fn assert_record(record: &TaskInfo, id: u64, kind: TaskKind, state: TaskRunState, name: &str) {
    assert_eq!(record.id, id, "id of {}", name);
    assert_eq!(TaskKind::from_raw(record.kind), Some(kind), "kind of {}", name);
    assert_eq!(TaskRunState::from_raw(record.state), Some(state), "state of {}", name);
    assert_eq!(name_str(&record.name), name);
}

/// Cooperative (preemption off), so the queue order when the program makes
/// its calls is known: it runs after both workers have yielded, which
/// leaves the boot task, then worker A, then worker B queued behind it.
#[test_case]
fn listing_matches_the_tasks_that_exist() {
    set_preemption(false);
    assert_eq!(TASK_INFO_SIZE, 48, "TaskInfo changed size: update the program's lengths");
    STOP.store(false, Ordering::Relaxed);
    let faults = user_faults();
    let boot = current_id().as_u64();
    let a = spawn_named(waiting_worker, "worker-a").unwrap().as_u64();
    let b = spawn_named(waiting_worker, "worker-b").unwrap().as_u64();
    let program = spawn_user(tasks_program()).expect("spawn_user failed");
    while is_alive(program) {
        yield_now();
    }

    assert_eq!(result(1), 4, "full listing count");
    let listing: [TaskInfo; 4] = core::array::from_fn(|i| record_at(USER_STACK_TOP - 1024 + (i * 48) as u64));
    assert_record(&listing[0], program.as_u64(), TaskKind::User, TaskRunState::Running, "user");
    assert_record(&listing[1], boot, TaskKind::Kernel, TaskRunState::Ready, "idle");
    assert_record(&listing[2], a, TaskKind::Kernel, TaskRunState::Ready, "worker-a");
    assert_record(&listing[3], b, TaskKind::Kernel, TaskRunState::Ready, "worker-b");
    // Slots past the count were left alone (the stack starts zeroed).
    assert_eq!(record_at(USER_STACK_TOP - 1024 + 4 * 48), TaskInfo::zeroed());

    assert_eq!(result(2), 4, "a short buffer still gets the full count");
    assert_eq!(record_at(USER_STACK_TOP - 512), listing[0], "the one record that fit");
    // Safety: as for `result`.
    let sentinel = unsafe { ((USER_STACK_TOP - 464) as *const u64).read_volatile() };
    assert_eq!(sentinel, 0x5a5a_5a5a_5a5a_5a5a, "wrote past the length it was given");

    assert_eq!(result(3), 4, "len 0 counts without touching the pointer");
    assert_eq!(result(4), SyscallError::InvalidArgument.to_return_value(), "47 bytes");
    assert_eq!(result(5), SyscallError::BadAddress.to_return_value(), "kernel address");
    assert_eq!(result(6), SyscallError::BadAddress.to_return_value(), "read-only code page");
    assert_eq!(result(7), 0x600d, "the program did not reach its marker");
    assert_eq!(user_faults(), faults);

    STOP.store(true, Ordering::Relaxed);
    while ready_count() > 0 {
        yield_now();
    }
    assert_eq!(finished_count(), 0);
}

fn ticks_of(records: &[TaskInfo], id: u64) -> u64 {
    records.iter().find(|record| record.id == id).expect("task missing from the listing").ticks
}

/// Every tick goes to whoever was running when it fired: with preemption
/// on, the boot task (halted between ticks) and a spinning worker take
/// turns, so both counts grow, and no count ever goes down.
#[test_case]
fn ticks_are_charged_to_the_running_task() {
    set_preemption(true);
    STOP.store(false, Ordering::Relaxed);
    let boot = current_id().as_u64();
    let worker = spawn_named(spinning_worker, "spinner").unwrap().as_u64();

    let mut first = [TaskInfo::zeroed(); MAX_TASKS];
    let count = task_infos(&mut first);
    assert_eq!(count, 2);
    let start = ticks();
    while ticks() < start + 20 {
        x86_64::instructions::hlt();
    }
    let mut second = [TaskInfo::zeroed(); MAX_TASKS];
    assert_eq!(task_infos(&mut second), 2);

    let (boot_before, boot_after) = (ticks_of(&first[..count], boot), ticks_of(&second[..2], boot));
    let (worker_before, worker_after) = (ticks_of(&first[..count], worker), ticks_of(&second[..2], worker));
    assert!(boot_after > boot_before, "boot task: {} -> {}", boot_before, boot_after);
    assert!(worker_after > worker_before, "spinner: {} -> {}", worker_before, worker_after);
    // Each of the 20 ticks was charged to exactly one of the two.
    let charged = (boot_after - boot_before) + (worker_after - worker_before);
    assert!((19..=22).contains(&charged), "{} ticks charged over ~20", charged);

    STOP.store(true, Ordering::Relaxed);
    while ready_count() > 0 {
        yield_now();
    }
}
