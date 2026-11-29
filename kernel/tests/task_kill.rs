#![no_std]
#![no_main]
#![feature(custom_test_frameworks)]
#![test_runner(kernel::test_runner)]
#![reexport_test_harness_main = "test_main"]

//! #70: `kill`. A kill only marks the task; each test checks the task then
//! ends at one of the safe points `scheduler::kill` lists (a Ring 3 tick, a
//! blocked `read` giving up, a syscall's return, before entering Ring 3),
//! is counted by `user_kills()` and not as an exit or a fault, leaves no
//! lock held, and gives its stack back. Kernel tasks can't be killed, from
//! the kernel or from Ring 3.
//!
//! Tests run in name order, and each sets preemption for itself.

use bootloader_api::BootInfo;
use core::panic::PanicInfo;
use core::sync::atomic::{AtomicBool, Ordering};
use kernel::allocator::used_bytes;
use kernel::interrupts::{ticks, user_faults};
use kernel::memory::{MAPPER, frames_in_use};
use kernel::scheduler::{
    KillError, current_id, finished_count, is_alive, kill, ready_count, set_preemption, spawn, spawn_named,
    user_kills, yield_now,
};
use kernel::syscall::{SyscallError, user_exits};
use kernel::task::TaskId;
use kernel::user::{USER_STACK_TOP, spawn_user};
use kernel::{BOOTLOADER_CONFIG, input, user_program};

// Never yields, never makes a syscall: only a tick can take it off the CPU,
// so only the timer ISR's Ring 3 safe point can end it.
user_program!(spin_program, "2: jmp 2b");

// Blocks in `read` for a key that never comes, then would exit 5.
user_program!(
    reader_program,
    "
    mov eax, 4
    lea rdi, [rsp - 64]
    mov esi, 16
    syscall
    mov eax, 2
    mov edi, 5
    syscall
    ud2
    "
);

// Calls `SYS_SYSINFO` in a loop: every call takes `MAPPER` (with
// interrupts on) to copy the record out, so a tick often lands while it is
// held.
user_program!(
    syscall_loop_program,
    "
2:
    mov eax, 6
    lea rdi, [rsp - 256]
    mov esi, 120
    syscall
    jmp 2b
    "
);

// The kernel writes three ids below the stack top before this runs:
//   [rbx - 8]   the boot task's    [rbx - 16]  a kernel worker's
//   [rbx - 24]  this task's own
// Results go below them. The last call kills itself and must never return,
// so the store after it and the `exit 99` are never reached.
user_program!(
    killer_program,
    "
    mov rbx, rsp
    mov eax, 8
    mov rdi, [rbx - 8]
    syscall
    mov [rbx - 32], rax
    mov eax, 8
    mov rdi, [rbx - 16]
    syscall
    mov [rbx - 40], rax
    mov eax, 8
    mov edi, 0x7fffffff
    syscall
    mov [rbx - 48], rax
    mov qword ptr [rbx - 56], 0x600d
    mov eax, 8
    mov rdi, [rbx - 24]
    syscall
    mov [rbx - 64], rax
    mov eax, 2
    mov edi, 99
    syscall
    ud2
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

fn user_slot(offset: u64) -> *mut u64 {
    (USER_STACK_TOP - offset) as *mut u64
}

/// `MAPPER` is free: a task killed while holding it would leave it locked
/// for good, and the next syscall touching user memory would hang.
fn assert_mapper_free(step: &str) {
    let mapper = MAPPER.get().expect("MAPPER not initialized");
    assert!(mapper.try_lock().is_some(), "{}: MAPPER is still held", step);
}

/// Halts until `task` has ended, failing after `limit` ticks.
fn wait_for_end(task: TaskId, limit: u64, step: &str) {
    let deadline = ticks() + limit;
    while is_alive(task) {
        assert!(ticks() < deadline, "{}: the task never ended", step);
        x86_64::instructions::hlt();
    }
    // Reap from mainline: a task retired by the timer ISR waits in
    // `finished` until someone yields.
    yield_now();
    assert_eq!(finished_count(), 0, "{}: stack not reaped", step);
}

extern "C" fn does_nothing() {}

/// Runs one throwaway task to completion so one-time allocations are made
/// before a heap baseline is taken.
fn warm_up() {
    spawn(does_nothing).unwrap();
    while ready_count() > 0 {
        yield_now();
    }
}

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn waiting_worker() {
    while !STOP.load(Ordering::Relaxed) {
        yield_now();
    }
}

#[test_case]
fn a_kernel_side_kill_refuses_kernel_and_unknown_tasks() {
    set_preemption(false);
    STOP.store(false, Ordering::Relaxed);
    assert_eq!(kill(current_id().as_u64()), Err(KillError::KernelTask), "the boot task");
    let worker = spawn_named(waiting_worker, "worker").unwrap();
    assert_eq!(kill(worker.as_u64()), Err(KillError::KernelTask), "a kernel worker");
    assert_eq!(kill(u64::MAX), Err(KillError::NoSuchTask));
    STOP.store(true, Ordering::Relaxed);
    while ready_count() > 0 {
        yield_now();
    }
    assert_eq!(kill(worker.as_u64()), Err(KillError::NoSuchTask), "a task that has ended");
}

/// The timer ISR's safe point: the spinner is only ever off the CPU because
/// a tick preempted it in Ring 3, and it ends when it is next resumed.
#[test_case]
fn b_a_ring3_spinner_ends_at_a_tick() {
    set_preemption(true);
    warm_up();
    let heap = used_bytes();
    let (kills, exits, faults) = (user_kills(), user_exits(), user_faults());
    let spinner = spawn_user(spin_program()).expect("spawn_user failed");
    // Let it reach Ring 3 and be preempted there a few times.
    let start = ticks();
    while ticks() < start + 5 {
        x86_64::instructions::hlt();
    }
    assert!(is_alive(spinner));
    assert_eq!(kill(spinner.as_u64()), Ok(()));
    assert_eq!(kill(spinner.as_u64()), Ok(()), "asking twice is harmless");
    wait_for_end(spinner, 50, "spinner");

    assert_eq!(user_kills(), kills + 1, "counted once, as a kill");
    assert_eq!(user_exits(), exits);
    assert_eq!(user_faults(), faults);
    assert_mapper_free("spinner");
    assert_eq!(used_bytes(), heap, "the spinner's stack was not freed");
}

/// The `read` safe point: blocked with no input, the task gives up waiting
/// and ends on its way out of the syscall, without anyone typing a key.
#[test_case]
fn c_a_task_blocked_in_read_ends_without_a_key() {
    set_preemption(false);
    warm_up();
    input::clear();
    let heap = used_bytes();
    let (kills, exits) = (user_kills(), user_exits());
    let reader = spawn_user(reader_program()).expect("spawn_user failed");
    // It blocks in `read` and keeps yielding back.
    for _ in 0..3 {
        yield_now();
    }
    assert!(is_alive(reader), "the reader didn't block");
    assert_eq!(kill(reader.as_u64()), Ok(()));
    // One turn: it sees the mark in its wait loop and ends.
    yield_now();
    assert!(!is_alive(reader), "the reader kept waiting");
    assert_eq!(finished_count(), 0);

    assert_eq!(user_kills(), kills + 1);
    assert_eq!(user_exits(), exits, "it ran on to its exit(5)");
    assert_eq!(input::len(), 0);
    assert_mapper_free("reader");
    assert_eq!(used_bytes(), heap);
}

/// The syscall-return safe point, through `SYS_KILL` itself: Ring 3 may not
/// kill a kernel task, gets `NoSuchTask` for a made-up id, and killing
/// itself ends it before the call returns.
#[test_case]
fn d_ring3_kill_refuses_kernel_tasks_and_can_end_itself() {
    set_preemption(false);
    STOP.store(false, Ordering::Relaxed);
    let (kills, exits, faults) = (user_kills(), user_exits(), user_faults());
    let worker = spawn_named(waiting_worker, "worker").unwrap();
    let killer = spawn_user(killer_program()).expect("spawn_user failed");
    // Safety: the stack is mapped (spawn_user loaded it) and the program
    // hasn't run yet, so nothing else is using these slots.
    unsafe {
        user_slot(8).write_volatile(current_id().as_u64());
        user_slot(16).write_volatile(worker.as_u64());
        user_slot(24).write_volatile(killer.as_u64());
    }
    while is_alive(killer) {
        yield_now();
    }

    let read = |offset| unsafe { user_slot(offset).read_volatile() };
    let denied = SyscallError::PermissionDenied.to_return_value();
    assert_eq!(read(32), denied, "killing the boot task");
    assert_eq!(read(40), denied, "killing a kernel worker");
    assert_eq!(read(48), SyscallError::NoSuchTask.to_return_value(), "a made-up id");
    assert_eq!(read(56), 0x600d, "the program didn't reach its self-kill");
    assert_eq!(read(64), 0, "the self-kill returned to Ring 3");
    assert_eq!(user_kills(), kills + 1);
    assert_eq!(user_exits(), exits, "it ran on to its exit(99)");
    assert_eq!(user_faults(), faults);
    assert!(is_alive(worker), "the refused kill ended the worker anyway");

    STOP.store(true, Ordering::Relaxed);
    while ready_count() > 0 {
        yield_now();
    }
}

/// Killed over and over while it loops in a syscall that holds `MAPPER`
/// with interrupts on: however often a tick lands inside that window, the
/// task only ends once it has let go, so `MAPPER` is free every time and
/// nothing leaks across the rounds.
#[test_case]
fn e_killing_a_task_in_a_syscall_loop_leaves_no_lock_held() {
    set_preemption(true);
    warm_up();
    let kills = user_kills();
    let mut frames = None;
    let mut heap = None;
    for round in 0..5 {
        let task = spawn_user(syscall_loop_program()).expect("spawn_user failed");
        let start = ticks();
        while ticks() < start + 3 {
            x86_64::instructions::hlt();
        }
        assert_eq!(kill(task.as_u64()), Ok(()));
        wait_for_end(task, 50, "syscall loop");
        assert_mapper_free("syscall loop");
        // Round 0 sets the baseline: each load frees the last image first.
        let now = (frames_in_use(), used_bytes());
        if round == 0 {
            frames = Some(now.0);
            heap = Some(now.1);
        } else {
            assert_eq!(Some(now.0), frames, "frames leaked by round {}", round);
            assert_eq!(Some(now.1), heap, "heap leaked by round {}", round);
        }
    }
    assert_eq!(user_kills(), kills + 5);
}
