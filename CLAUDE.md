# seal_os

A capstone project: a bare-metal `no_std` x86_64 kernel, built by following the
["Writing an OS in Rust"](https://os.phil-opp.com) tutorial series, then extended past it for the
capstone (Layer 4+, see "Current phase" below).

Note: `.claude/` (the subagent and skill definitions) is gitignored and local-only, so on a fresh
clone the agents in "Available subagents" below won't exist.

## Repo layout

Three crates, not a Cargo workspace (all `edition = "2024"`):

- **Root (`Cargo.toml`, name `runner`)** — a normal `std` host binary. Its `build.rs`
  cross-compiles `kernel/` to the custom bare-metal target; its `src/main.rs` builds a UEFI disk
  image (via the `bootloader` crate) and launches `qemu-system-x86_64` with OVMF firmware. This
  same binary is also wired up (via `kernel/.cargo/config.toml`'s `runner = ...`) as the
  `cargo run`/`cargo test` runner *for the kernel crate itself*.
- **`kernel/`** — the actual `#![no_std]`, `#![no_main]` kernel crate. Custom target spec
  `kernel/x86_64-seal_os.json` (bare metal, softfloat, no redzone, `panic-strategy: abort`),
  built with `build-std = ["core", "compiler_builtins", "alloc"]` and
  `build-std-features = ["compiler-builtins-mem"]`. `alloc` is what makes `Box`/`Vec`/`String`
  usable on top of the kernel heap.
- **`user/` (package `seal_user`)** — user programs (Layer 5 W5). Own target spec
  `user/x86_64-seal_os-user.json` (softfloat like the kernel, but small code model + PIC, red zone
  on) and `user/linker.ld` (static non-PIE `ET_EXEC` at `USER_ELF_BASE = 0x80_0040_0000`, one
  page-aligned `PT_LOAD` each for R-X, R--, RW-). `src/lib.rs` is the runtime (syscall wrappers
  mirroring `syscall.rs`'s ABI, `print!`, a panic handler that exits 101, `entry!` for a naked
  `_start`); `src/line.rs` is the shell's syscall-free line editor and parser and `src/commands.rs`
  its built-in table and `exit`/`kill`/`hangman` argument rules (W6/W7, both tested on the host);
  `src/hangman.rs` is the game's rules, board and word list (#73, syscall-free, host-tested);
  `src/abi.rs` holds the `SysInfo`/`TaskInfo` records `SYS_SYSINFO`/`SYS_TASKS` copy out, and the
  kernel compiles that same file as `kernel::abi` via `#[path]` (so it must stay `core`-only with
  no `crate::` paths); `src/report.rs` is what `fetch`/`ps` print (syscall-free, host-tested; colour
  sequences go *around* padded fields, never inside, since `{:<width$}` would count them);
  `src/bin/*.rs` are the programs (`hello`, `shell`). `kernel/build.rs` builds it (nested `cargo build
  --release` with its own `--target-dir user/target`, never the kernel's: the outer cargo holds
  that lock) and `kernel/src/programs.rs` embeds the result with `include_bytes!`.

## Build / run / test

- `cargo run` (from repo root) — builds the kernel, boots it in QEMU with a display.
  `cargo run -- --image-only [path]` writes the same UEFI disk image (one shared
  `create_image` in `src/main.rs`) to `path` (default `dist/seal_os.img` at the repo root,
  gitignored; a relative `path` is relative to the working directory) and exits without
  QEMU, for booting in a VM you set up yourself (README "Running in your own VM"). Run it from
  the repo root: inside `user/` or `kernel/`, their `.cargo/config.toml` retargets the runner's
  own build to bare metal.
- `cd kernel && cargo test` — runs the QEMU-based test suite headless. **Requires the runner to
  already be built**: `kernel/.cargo/config.toml` points at the prebuilt `../target/debug/runner`,
  so on a clean checkout run `cargo build` (or `cargo run`) from the repo root first. Each test
  binary boots in its own QEMU instance; results are reported over a virtual serial port and via
  QEMU's `isa-debug-exit` device, translated back into a normal 0/1 process exit code for cargo.
  **Time budget (W9, #75)**: the runner waits for a test binary's QEMU at most
  `DEFAULT_TEST_BUDGET` (60 s; the slowest binary, `task_stacks`, takes ~10 s), then kills it,
  prints "timed out ... and was killed" on stderr and exits **124** (vs 1 for a reported failure).
  `LONG_TESTS` in `src/main.rs` lists binaries allowed longer, by name with cargo's `-<hash>`
  stripped (`stability`: 7 min; the runner also prints its wall-clock time);
  `SEAL_TEST_TIMEOUT=<seconds>` overrides every budget for one run (0 = no limit). QEMU's stdin
  is `/dev/null` for tests, so a killed QEMU can't leave the terminal in raw mode, and each binary
  gets its own copy of the OVMF variable store (`OVMF_VARS-<binary>.fd` beside its image), so two
  QEMUs can run at once. **Opt-in binaries** (`test = false`, run with `cargo test --test
  <name>`): `stability` (the 5-minute run, #78; `SEAL_STABILITY_MS=<ms>` at build time shortens
  it) and `hang` (`SEAL_TEST_TIMEOUT=5 cargo test --test hang` must fail with 124).
  `cargo test` from the repo root runs the runner's unit tests (test names, budgets) and seven
  host-side test files: `tests/ansi.rs` (`kernel/src/ansi.rs` and `color.rs`, via `#[path]`), `tests/user_elf.rs` (checks the
  built user ELFs with `readelf`, so needs binutils), `tests/shell_line.rs` (the shell's
  editor/parser, `user/src/line.rs` included with `#[path]`), `tests/shell_commands.rs`
  (`user/src/commands.rs`, the same way), `tests/hangman.rs` (`user/src/hangman.rs`, the same
  way), `tests/shell_report.rs` (`user/src/abi.rs` and
  `user/src/report.rs`; it declares `abi` at its root because `report.rs` reaches it as
  `crate::abi`) and `tests/boot_image.rs` (#77: builds the image with
  `env!("CARGO_BIN_EXE_runner") --image-only`, boots it headless on QEMU `pc` and `q35` in
  parallel, each with its own image/vars copy under `CARGO_TARGET_TMPDIR` and its QMP socket in
  the system temp dir (a unix socket path must fit ~107 bytes; a deep checkout overflowed it), types
  through QMP `send-key` (emulated PS/2 keyboard → 8042 → IRQ1), reads the shell's replies from
  serial (`\r` stripped), checks `fetch`'s colours in a QMP `screendump` (the only test that would
  catch the framebuffer's red and blue being swapped), and kills QEMU itself; every wait has a
  deadline; ~5 s).
  For the full exit-code plumbing and how to tell a real test failure apart from a triple fault
  or hang, see the `qemu-test-diagnostician` agent below.
- Requires a pinned nightly toolchain (`rust-toolchain.toml`: `nightly-2026-07-19`, includes
  `rust-src`) and OVMF UEFI firmware. The firmware paths are **hardcoded** in `src/ovmf.rs`
  (`OVMF_CODE`/`OVMF_VARS`, shared by the runner and `tests/boot_image.rs` via `#[path]`) to the
  Arch `edk2-ovmf` layout,
  `/usr/share/OVMF/x64/OVMF_{CODE,VARS}.4m.fd` — there's no env-var override, so other distros
  need those constants edited.

## Architecture notes

- **Boot flow**: bootloader → `entry_point!`-registered fn (`kernel_main` in `kernel/src/main.rs`,
  `test_kernel_main` in `lib.rs`) → `framebuffer::init` →
  `kernel::init(physical_memory_offset, memory_regions)`, which runs, in order:
  1. `gdt::init()`
  2. `interrupts::init_idt()`
  3. `syscall::init()` (EFER.SCE, STAR/LSTAR/SFMASK; STAR is built from the GDT selectors)
  4. PIC init + unmask (IRQ0 timer, IRQ1 keyboard only)
  5. `interrupts::init_pit()` (PIT channel 0 at `TIMER_HZ` = 100 Hz, i.e. 10 ms slices)
  6. frame allocator → `memory::FRAME_ALLOCATOR`
  7. page-table mapper → `memory::MAPPER`
  8. `allocator::init_heap` (needs both globals above)
  9. `scheduler::init()` (wraps the running context as the boot task and turns timer preemption
     on; allocates, so after the heap)
  10. `sti` (interrupts enabled last)

  **This ordering is required but only convention-enforced, not compiler-enforced** —
  `gdt::init()` must run first because the double-fault IDT entry references the TSS's IST, which
  must already be loaded; the heap needs the mapper and frame allocator live; the scheduler
  needs the heap; `sti` must come
  after every handler, the remapped PIC vectors and the PIT rate are in place, and after
  `scheduler::init()` so the timer ISR never lazily initializes (allocates) the scheduler. `init` takes individual
  `BootInfo` fields rather than `&BootInfo` so callers can still reborrow `boot_info.framebuffer`
  as `&'static mut` (see the doc comment on `kernel::init`).
- **`BOOTLOADER_CONFIG` gotcha**: any entry point that calls `kernel::init()` must register with
  `entry_point!(fn, config = &BOOTLOADER_CONFIG)`. That config maps all physical memory at
  `Mapping::FixedAddress(PHYSICAL_MEMORY_OFFSET)` (`0xffff_8000_0000_0000`, the start of the
  higher half) and pins the bootloader's dynamic mappings into the upper half; without it
  `physical_memory_offset` is absent and the `expect` in the entry point panics at boot. The kernel
  image itself is linked at `0xffff_ffff_8000_0000`, leaving the whole lower half free for future
  user address spaces (see the doc comments in `lib.rs`).
- **Memory**: `kernel/src/memory.rs` — `BootInfoFrameAllocator` over the bootloader's memory
  regions, plus an `OffsetPageTable` mapper built from the physical-memory offset; both live in
  `OnceCell<Mutex<_>>` globals (`FRAME_ALLOCATOR`, `MAPPER`). `kernel/src/allocator.rs` — the
  `#[global_allocator]` is `GuardedHeap`, a `linked_list_allocator::LockedHeap` wrapper (see
  "Interrupt context" below), at a fixed `HEAP_START = 0xffff_c000_0000_0000`,
  `HEAP_SIZE = 100 KiB`. Task stacks come out of this heap too (10 KiB each);
  `scheduler::MAX_TASKS = 8` encodes that budget, so `HEAP_SIZE`, `STACK_SIZE` and `MAX_TASKS`
  change together.
- **Tasks and scheduling (Layer 4)**: kernel threads on a shared page table, switched
  cooperatively (`yield_now`) or preempted by the IRQ0 tick.
  - `kernel/src/task.rs` — `Task`/`TaskId`/`TaskState`; heap-backed `STACK_SIZE` (10 KiB) stacks
    with a canary at the bottom (no guard page possible on heap memory); fallible
    `Task::try_with_stack`/`Task::spawn(entry)`. Since the stretch commands each task also has a
    `TaskKind` (kernel/user), a name (boot task `idle`, `spawn` → `kernel`, `spawn_named`, user
    tasks `user` or what `spawn_user_elf_named` was given), a tick count and a kill flag.
  - `kernel/src/context.rs` — naked `switch(old_rsp, new_rsp)` saving only callee-saved registers
    (rbx, rbp, r12–r15) on the outgoing stack; `init_stack` builds a new task's first frame so the
    first `switch` `ret`s into `task_trampoline`: `sti` → `task_started` (`reap`) → `entry` → a
    return routes to `scheduler::exit`.
  - `kernel/src/scheduler.rs` — round-robin over a `lazy_static` `Mutex<Scheduler>` with
    `ready`/`finished` preallocated to `MAX_TASKS` (pushes never allocate). `spawn` returns
    `Result<TaskId, SpawnError>`; `exit()` ends a task from any call depth; `Scheduler::rotate` is
    the one selection step, shared by `exit` and by `select_next` (used by `yield_now` and the
    timer ISR);
    `set_preemption(bool)` toggles preemption. Invariants:
    - the lock is **always dropped before `switch`** (the resumed task would deadlock on it);
    - `yield_now`/`exit` keep IF=0 from selection through `switch` (a tick in that window would
      re-select before `saved_rsp` is written);
    - IF is per-task state: a preempted task gets it back via `iretq`, a yielder via its own
      `without_interrupts`, a fresh task via the trampoline's `sti`;
    - a finished task's stack is freed by *another* task (`reap`: end of `yield_now`, start of
      `spawn`, `task_started`), never by code running on it and never in an ISR.
- **Interrupt context**: every handler creates `interrupts::IsrGuard` as its first statement
  (bumps `ISR_DEPTH`). `GuardedHeap` panics on alloc/free while `in_interrupt()`, and takes the
  heap lock only under `without_interrupts`. `ISR_DEPTH` describes the running context, so an
  ISR-driven task switch goes through `interrupts::switch_from_isr` (swap to 0 → `switch` →
  restore), never a plain `switch` or an early guard drop. An ISR may take only locks mainline
  holds with IF=0 (`SCHEDULER`, `input.rs`'s `INPUT` and `KEYBOARD` decoder, the framebuffer
  `WRITER` for the exception handlers that print, the serial port's lock for the timer ISR's
  kill report, and `PICS`, so any mainline `PICS.lock()` after `sti` needs
  `without_interrupts`), and sends EOI before switching. **NMI ignores IF, so its
  handler takes no lock at all** (it only bumps `nmi_count()`).
- **Exceptions (W7, #64)**: every vector the `x86_64` crate lets us set has a handler; the
  per-vector policy is a table above `user_fault_handler!` in `interrupts.rs`. "Contain": from
  CPL 3 the task is retired (`kill_user_task` → `scheduler::exit_from_isr`, same `ISR_DEPTH`
  hand-off via `switch_from_isr`; frees nothing, `reap` frees later), counted in `user_faults()`,
  with the vector in `last_user_fault()`; from CPL 0 it panics with a `concat!`ed literal message
  (`"EXCEPTION: <NAME> in kernel mode"`). Exceptions: CPL 0 `#PF` halts, `#BP` at CPL 0 reports and
  resumes (a Ring 3 `int3` is a `#GP`: every gate is DPL 0, so `breakpoint_handler` has no CPL 3
  branch since W9), `#DF`/`#MC` always panic, NMI is counted and ignored. A selector-format error code
  (`#TS`/`#NP`/`#SS`/`#GP`) with EXT set panics even from CPL 3 (the CPU faulted delivering an
  external event, not running the user's instruction). The handler signature must match whether
  the CPU pushes an error code (the macro's `error_code`/`selector_error_code` forms). `#DF`, NMI,
  `#MC` and `#DB` have their own IST stacks (`gdt::{DOUBLE_FAULT,NMI,MACHINE_CHECK,DEBUG}_IST_INDEX`,
  from `new_ist_stack!`), since NMI/`#MC` can land in the syscall stub's user-RSP windows, and a
  `#DB` held back by `mov ss` could be delivered there on purpose (CVE-2018-8897; W9, #79; not
  reachable today, see `DEBUG_IST_INDEX`). The Ring 3 `#DB` kill therefore runs on an IST stack:
  `exit_from_isr`/`switch_from_isr` allow that only for a task that never resumes. Vector 39
  (spurious IRQ7) has a handler that sends no EOI. QEMU's TCG raises `#GP`, not `#SS`, for a
  non-canonical stack access and doesn't do `#AC`, so no test reaches those handlers.
- **Ring 3 (Layer 5 W3)**:
  - GDT order is fixed by `sysret`: null, kernel code, kernel data, user data, user code, TSS.
    `gdt::init` loads SS/DS/ES with kernel data. The TSS lives in an `UnsafeCell` wrapper;
    `gdt::set_rsp0` (IF=0 only) is called by `Scheduler::rotate` with the incoming task's
    `stack_top` (boot task skipped: no heap stack, never enters Ring 3), so a Ring 3 → 0 entry
    lands on that task's own kernel stack.
  - `kernel/src/user.rs` — one user image in PML4[1] (not PML4[0], the bootloader's identity
    map): code page at `USER_CODE_START = 0x80_0000_0000`, a gap page, then a 4-page NX stack
    ending at `USER_STACK_TOP`. `USER_ACCESSIBLE` at all four levels; code is copied via the
    phys-offset mapping. `map_user_program` unmaps/frees the previous image, so there is **one
    shared user image, no per-process address space**, and `spawn_user` must not be called
    while an earlier user task could still run. `user_program!` assembles test programs.
  - `spawn_user` → ordinary task → `enter_user` (`iretq` to CPL 3, IF=1, IOPL 0, GPRs cleared,
    DS/ES = user data). SMAP/SMEP are off (kernel reads user memory freely).
- **Syscalls (Layer 5 W4)**: `kernel/src/syscall.rs` holds the ABI table (number in `rax`, args
  `rdi`/`rsi`/`rdx`/`r10`/`r8`/`r9`, result in `rax`, errors as negated `SyscallError`, only
  `rcx`/`r11` clobbered; `SYS_WRITE` 1, `SYS_EXIT` 2, `SYS_YIELD` 3, `SYS_READ` 4, `SYS_UPTIME` 5,
  `SYS_SYSINFO` 6, `SYS_TASKS` 7, `SYS_KILL` 8, 0 reserved; errors `NoSuchSyscall` 1,
  `BadAddress` 2, `InvalidArgument` 3, `NoSuchTask` 4, `PermissionDenied` 5).
  - `syscall_entry` (naked, LSTAR) runs with SFMASK's IF/TF/DF/AC/NT cleared, parks the user RSP
    in a global slot, loads `KERNEL_STACK` (mirrored from RSP0 by `rotate` via
    `syscall::set_kernel_stack`), pushes a `SyscallFrame`, reloads kernel DS/ES, `sti`, calls
    `syscall_handler`; then `cli` before restoring the user RSP and `sysretq`. Syscall context is
    **mainline, not interrupt context** (no `IsrGuard`), so handlers may allocate, yield and exit.
    A non-canonical return RIP kills the task instead of `sysretq` (counted in `user_faults()`).
    Kernel code must never execute `syscall`.
  - `SYS_WRITE` goes through `user::with_user_bytes` (no overflow, below `USER_SPACE_END`, every
    page `PRESENT | USER_ACCESSIBLE` at all four levels, `MAPPER` held across the read) to serial
    and the framebuffer console (W6), plus a test-only `syscall::set_write_tap`. `SYS_EXIT` → `scheduler::exit` and bumps
    `user_exits()`/`last_exit_code()`, separate from `user_faults()`.
- **ELF loading (Layer 5 W5)**: `kernel/src/elf.rs` validates a file as untrusted input,
  allocation-free (fixed `[LoadSegment; MAX_LOAD_SEGMENTS = 4]`, reads fields byte-wise since
  `include_bytes!` data is align 1): ELF64/LE/`ET_EXEC`/`EM_X86_64`, phdr table in bounds,
  `PT_INTERP`/`PT_DYNAMIC` rejected, and per `PT_LOAD` `filesz <= memsz`, in-file, page-congruent,
  no `vaddr + memsz` overflow, inside `USER_CODE_START..USER_SPACE_END` (PML4[1] up), clear of the
  stack, not W+X, ascending with no shared page, `MAX_IMAGE_PAGES = 256` total; `e_entry` in an
  executable segment. One `ElfError` variant per check. `user::load_elf(&Elf)` /
  `spawn_user_elf(bytes)` map it through `user::map_image`, which `map_user_program` (raw asm,
  now a one-segment image) shares: leaf flags from `p_flags`, each frame zeroed and filled through
  the phys-offset map *before* `map_to`, rollback to nothing mapped on failure, the mapped
  segment pages recorded in `LOADED` so the next load frees exactly those (plus the fixed stack),
  and the entry point stored in `ENTRY` for the argument-less `user_task_entry`. A file that fails
  `parse` never reaches the page tables. The stack is still the fixed W3 one, below the ELF.
- **Shell and keyboard input (Layer 6 W6, hardened in W7)**:
  - `kernel/src/input.rs` — the keyboard ISR no longer prints; it reads port 0x60 and calls
    `push_scancode`, which runs the `pc_keyboard` decoder (`KEYBOARD`, moved here from
    `interrupts.rs` in W7 so tests can feed it scancodes) with `CONTROL_HANDLING =
    MapLettersToUnicode`: Ctrl+letter arrives as its control byte (Ctrl-C `0x03`, Ctrl-D `0x04`;
    deliberately also Ctrl-H = backspace, Ctrl-J/Ctrl-M = Enter). `push_key` maps a `DecodedKey`
    to bytes (Enter `\n`, Backspace `0x08`, Unicode as UTF-8, `\r` folded to `\n`, `RawKey`s
    dropped) into a fixed 256-byte ring behind a const-initialized `spin::Mutex` (two producers,
    the ISR and the test hook `input::inject`, so not a lock-free SPSC ring), every access under
    `without_interrupts`. Full buffer: the **newest** key is dropped, whole (never half a UTF-8
    sequence), and counted in `dropped()`. Echo is the reader's job. `clear()` returns how many
    bytes it discarded. The IRQ1 handler bumps `interrupts::keyboard_irqs()` (W9) before reading
    the port, one per scancode, which lets the 8042 tests check one interrupt per byte.
  - `SYS_READ(ptr, len)` — `user::with_user_bytes_mut` requires `PRESENT | USER_ACCESSIBLE |
    WRITABLE` at all four levels (so `read` can't be aimed at read-only text) and validates
    *before* any input is taken; a bad pointer returns `BadAddress` and eats no keystroke. With
    nothing buffered it blocks by polling: `yield_now` in a loop with no lock held (no wait
    queues); `len == 0` returns 0 at once. `SYS_UPTIME` returns `interrupts::uptime_ms()`.
  - Console: `framebuffer::Writer` treats `\x08` as cursor-back-one-cell (stops at column 0,
    like a VT100; erasing is `"\x08 \x08"`). A newline or wrap on the last row scrolls up one
    text line (W7, #65) by copying the framebuffer within itself (`copy_within`, ~3.8 MiB, ~0.8 ms
    under TCG, all with IF=0 since `_print` masks interrupts); nothing clears the screen except
    `init` and the test hook `framebuffer::clear()`. Test hooks: `cursor()`/`columns()`/`rows()`
    (character cells), `row_fingerprint(row)` (FNV-1a of a text row's pixels), `row_is_blank`,
    `row_has_color(row, color)` (any pixel exactly that colour; thin glyphs may have none).
  - Colour: every character goes through `ansi::Parser` (`kernel/src/ansi.rs`), which picks out
    `ESC [ <number> m`; `color::from_ansi` knows 0 (white) and 31–36, other codes change nothing.
    Parser and colour live in `Writer`, so a sequence may be split across `SYS_WRITE`s. ESC
    always restarts a sequence, a broken one ends at the first character that doesn't fit, and the
    number saturates. `framebuffer::reset_color()` (white, parser back to the start) is called by the
    supervisor when a program has ended and by the exception handlers before their report, so a
    program killed in colour doesn't colour the kernel's text or eat its first letter. `write_pixel` uses plain stores on
    purpose: `copy_from_slice` per pixel made text ~2.7x slower in the unoptimized kernel (now
    ~0.06 ms a character under TCG, with IF=0).
  - `user/src/bin/shell.rs` (embedded as `programs::SHELL`) — prompt `seal> `, reads through
    `SYS_READ`, echoes what the line editor accepts, built-ins `help`, `echo`, `uptime`, `fetch`,
    `ps`, `kill <id>`, `hangman [n]`, `exit [code]` from one `commands::BUILTINS` table (exact, case-sensitive `find_builtin`); unknown
    names print `<name>: command not found`. The editor (`user/src/line.rs`) is ASCII-only with
    a fixed 100-byte line and 16 arguments. W7: bytes past the cap are *counted* (`overflow`), not
    stored or echoed; Enter on such a line is `Action::TooLong` (`line too long (max 100)`), and
    backspace removes unseen bytes first, so erasing back under the cap makes the line valid
    again. Ctrl-C is `Action::Cancel` (`^C`, new prompt, also clears an overlong line); Ctrl-D is
    `Action::EndOfInput` on an empty line (prints `exit`, exits 0) and ignored otherwise.
    `commands::exit_code`: digits only, `0..=u64::MAX`; signs (`+5`, `-1`), overflow, non-digits
    and two arguments are refused with distinct messages. No `run <program>` (single image).
    Keys come one at a time from `Keys` (#73), the shell's one buffer for what `read` returned,
    which `run` passes to built-ins that read keys themselves: a guess typed in the same burst as
    `hangman<Enter>` must reach the game, not wait in `main`'s loop for the next prompt.
  - `hangman [n]` (#73) — `user/src/hangman.rs` holds the rules: `Game` stores only the word and
    a `u32` of tried letters (bit 0 = `a`), everything else (masked word, wrong guesses, lives,
    won/lost) is worked out from them. `feed(byte)` → `Outcome`: ignored once the game is over,
    Ctrl-C `Cancel`, uppercase folded to lowercase, non-letters `Ignore`, a letter already tried
    `Repeat` (no life lost; checked before the letter is recorded), else `Correct`/`Wrong`, or
    `Won`/`Lost` on the deciding guess; `MAX_LIVES = 6`. `render` draws the gallows with the word,
    wrong letters (alphabetical: order isn't kept) and lives beside it, no trailing spaces.
    `pick_word(seed)` takes a fixed `WORDS` list through SplitMix64's mixing step, since the
    default seed, `uptime_ms()`, moves in 10 ms steps; `hangman <n>` replays a word
    (`commands::hangman_seed`, the `exit` number rules).
  - `kernel/src/supervisor.rs` (W7, #62) — `kernel_main` → `run_shell` → `Supervisor::run(hlt)`;
    the boot task is the idle task (`yield_now` + `idle`). Any ending (exit with any code, a
    `kill`, or a fault) is reported and restarted; a kill (`Ended::Killed`) is not a crash; `MAX_QUICK_CRASHES = 3` crashes in a row (fault, or exit
    101) each within `STARTUP_GRACE_MS = 1000` of starting stop it (`Stopped::CrashLoop`). Input
    left in the buffer is discarded before each start (no type-ahead into a new shell). It waits
    on the task with `scheduler::is_alive(id)` and classifies the ending by the
    `user_exits()`/`scheduler::user_kills()`/`user_faults()` deltas (sound only with one user task
    at a time).
- **System info, task list and `kill` (stretch, #67–#71)**:
  - `SYS_SYSINFO(ptr, len)` — `len` must be exactly `abi::SYSINFO_SIZE` (120) or
    `InvalidArgument`; `sysinfo::snapshot()` reads each value under its own lock in turn (no
    lock held across another), *then* `with_user_bytes_mut` copies it out, so `MAPPER` never
    nests the scheduler/heap/framebuffer locks. The CPU name is not in it: `cpuid` is
    unprivileged, so `fetch` calls `abi::cpu_brand` itself. `memory::frames_total()` is counted
    once at init by arithmetic (a lib test checks it against `usable_frames().count()`).
  - `SYS_TASKS(ptr, len)` — `scheduler::task_infos` builds one `abi::TaskInfo` per live task (the
    caller first, `Running`, then the queue in run order; finished tasks left out; kernel tasks
    listed) into a fixed `[_; MAX_TASKS]` under the scheduler lock, then copies out. `len` must be
    whole records (`TASK_INFO_SIZE` 48) or `InvalidArgument`; `len == 0` just counts; it returns
    the total count, so a short buffer can tell. Ticks are charged by `scheduler::on_tick` (the
    timer ISR's one scheduler call: charge `current`, then rotate if preemption is on; a no-op
    until `init` sets `INITIALIZED`, so the ISR never runs the allocating lazy init).
  - `SYS_KILL(id)` → `scheduler::kill(raw id)`: user tasks only (`KernelTask` →
    `PermissionDenied`, unknown/ended → `NoSuchTask`), and it only *marks*. The task ends itself
    at a safe point: `syscall_handler` calls `exit_if_killed()` after every dispatch (so a
    self-kill never returns), `SYS_READ`'s poll loop gives up when `kill_requested()`, the timer
    ISR retires a resumed task whose frame shows CPL 3 (`note_kill` + `exit_from_isr`), and
    `user_task_entry` checks before the first `iretq`. Never retire a queued task directly: it
    may have been preempted inside `with_user_bytes` holding `MAPPER`. Counted in
    `scheduler::user_kills()` when the task actually ends. The program
    is a `Spawner` fn, so tests pass raw faulting programs; `run_once` drives one run.
- **Text output**: the kernel renders text by software-blitting glyphs onto a UEFI GOP pixel
  framebuffer (`kernel/src/framebuffer.rs`, via `noto-sans-mono-bitmap`), not the legacy VGA text
  buffer at `0xb8000` — that address doesn't exist under a UEFI-only `bootloader` 0.11+ setup. See
  `docs/superpowers/specs/2026-07-09-vga-text-mode-design.md` for the full rationale (this one
  file *is* tracked in git despite `/docs` being gitignored — it was committed before the ignore
  rule). Serial output (`kernel/src/serial.rs`, `uart_16550`) is what tests report through; it
  ends lines in `\r\n`. The real kernel's panic handler (`main.rs`) prints to serial first, then
  the screen (W9), so a headless boot (the boot-image test, a VM with `-serial`) shows why it
  stopped instead of just going quiet.
- **Testing**: unit tests (`#[test_case]`) in the `lib.rs` and `main.rs` test binaries, plus
  forty-one integration test binaries under `kernel/tests/` in the default suite and two opt-in ones
  (`stability`, `hang`; see "Build / run / test"), each with different semantics.
  Eight (`should_panic`, `stack_overflow`, `page_fault`, `isr_heap_safety`, `general_protection`,
  `ring3_page_fault`, `kernel_invalid_opcode`, `kernel_debug_ist`; also the opt-in `hang`) set
  `harness = false` in
  `kernel/Cargo.toml`; the rest use the normal custom test harness, which runs a binary's
  `#[test_case]`s **in name order, not file order**. Tests that assert an exact
  interleaving (`cooperative_yield`, `run_queue`, `task_exit`, `syscall_exit_yield`, `elf_exec`, `console`,
  `syscall_read`, `shell_session`, `shell_restart`, `shell_malformed_input`, `syscall_sysinfo`,
  `shell_stretch_session`, `hangman_session`) call `scheduler::set_preemption(false)` after `kernel::init()`; a tick
  would otherwise reorder them (`syscall_tasks` and `task_kill` set it per test). **Heap-allocating tests must go in an integration
  binary, not the lib unit-test binary**: the `memory.rs` frame-allocator tests corrupt the lib
  binary's heap for any test that runs after them (design-review item 15).
  - `basic_boot.rs` — smoke test; framebuffer init only, does **not** call `kernel::init()`
    (and doesn't pass `BOOTLOADER_CONFIG`, so it couldn't without also adding that).
  - `heap_allocation.rs` — full `kernel::init()` (heap included, so it passes
    `BOOTLOADER_CONFIG`), then exercises `Box`/`Vec`/`String` end-to-end.
  - `should_panic.rs` — inverted: reaching its panic handler *is* success.
  - `stack_overflow.rs` — calls only `gdt::init()` + a test-local `TEST_IDT` to verify the IST
    double-fault mechanism catches a blown stack instead of triple-faulting.
  - `page_fault.rs` — calls only `gdt::init()` + a test-local `TEST_IDT` whose `#PF` handler exits
    QEMU with success, verifying a write to an unmapped address is caught.
  - `higher_half.rs` — full `kernel::init()`; asserts kernel code, stack, heap, framebuffer and the
    physical-memory map all live in the upper half and the lower-half PML4 entries are free.
  - `task_stacks.rs` — full `kernel::init()`; per-task stacks are distinct, 16-aligned, in bounds,
    canary-intact, and freed/reused across create-drop cycles.
  - `context_switch.rs` — full `kernel::init()`; round-trips `switch` into an `init_stack` frame
    and back, checking callee-saved registers survive and the task's stack is aligned.
  - `cooperative_yield.rs` — full `kernel::init()`; the W1 deliverable proof: two/three threads
    log and `yield_now` in an exact interleaving (`A B A B A B`), including early-return tasks.
  - `run_queue.rs` — full init; exact `1234` order with four tasks; `spawn` past the cap and on
    heap exhaustion errors, then recovers.
  - `task_exit.rs` — full init; `exit()` explicit and nested, a fresh task sees no pending finished
    tasks, heap returns exactly to baseline (`allocator::used_bytes`) after spawn/exit cycles.
  - `isr_heap_safety.rs` — full init, then a test-local `int3` handler allocates under an
    `IsrGuard`; reaching the panic handler with the interrupt-context message is success.
  - `general_protection.rs` — full init, keeping the kernel's real IDT; a non-canonical read
    must reach the panic handler with the `#GP` handler's kernel-mode message (not a `#DF`).
  - `gdt_rsp0.rs` — full init; `rotate` keeps RSP0 on the running task's stack (across yield and preemption), selector indices/RPLs, and
    SS/DS/ES loaded with kernel data.
  - `user_pages.rs` — full init; user mappings carry `USER_ACCESSIBLE` at every level, leaf
    permissions (NX stack), code bytes, remap replaces the image, PML4[1] is the only user entry.
  - `ring3_gp.rs` — full init; the Ring 3 entry proof: the program checks it runs at CPL 3, then
    `hlt` raises `#GP`, which kills only that task.
  - `ring3_page_fault.rs` — test-local IDT; a Ring 3 read of the (mapped, supervisor-only) heap faults as a
    protection `#PF` (P=1, user bit) at `HEAP_START`.
  - `ring3_preemption.rs` — full init; a never-yielding Ring 3 counter is preempted by the timer tick
    with its register intact (also asserts SMAP off).
  - `ring3_faults.rs` — full init; Ring 3 `#GP`/`#PF` kill the task (`user_faults()`), the
    kernel and other tasks carry on, and the stack is reaped.
  - `syscall_entry.rs` — full init; the #38 proof: a Ring 3 `syscall` returns at CPL 3 with the
    result in `rax` and every preserved register, RSP and DS intact; a `SYS_WRITE` tap checks the
    handler runs mainline (IF=1, no ISR depth, kernel DS/ES, DF clear, on the task's kernel stack)
    and that the user's DF comes back.
  - `syscall_dispatch.rs` — full init; unknown numbers (0, 6, huge) return `NoSuchSyscall` and the
    program keeps running; `SYS_UPTIME` next to them still dispatches. The "first unused" number
    moves whenever a syscall is added.
  - `syscall_write.rs` — full init; a valid buffer reaches the write tap; kernel, non-canonical,
    first-non-user, wrapping, unmapped and page-straddling ranges return `BadAddress`.
  - `syscall_exit_yield.rs` — full init, preemption off; the W4 deliverable: write, yield, write,
    exit(42) interleaved with a kernel task (`1a2b`), exit code recorded, `user_faults()`
    unchanged, stack reaped back to the heap baseline.
  - `elf_loader.rs` — full init; #50: `load_elf` leaf flags follow `p_flags` (text not W, data
    NX), file bytes copied and `.bss`/page tails zero (also after dirtying and reloading), entry
    from `e_entry`, a reload reuses exactly the freed frames, a rejected file leaves the image
    alone, and switching between raw and ELF loads unmaps the other image.
  - `elf_exec.rs` — full init, preemption off; the W5 deliverable: a corrupted copy is rejected
    before anything is mapped, then the embedded `hello` ELF runs at Ring 3, its writes reach the
    tap, it checks its own `.data`/`.bss` statics and exits 42, `user_faults()` unchanged, stack
    reaped to the heap baseline.
  - `input_buffer.rs` — full init; #52: FIFO order (also across wraparound), an empty or drained
    buffer reads nothing, a full one drops the newest byte and keeps the rest, a multi-byte key
    is never split, and `push_key`'s key-to-byte mapping; #61: Ctrl chords through
    `push_scancode` (set 1 scancodes, the real decoder) become `0x03`/`0x04`/BS/`\n`.
  - `console.rs` — full init, preemption off; #54: the console cursor after text, newline,
    backspace, the rub-out sequence, backspace at column 0 and across a wrapped line, and after
    a Ring 3 `SYS_WRITE`; colour sequences (each colour, split across writes, unsupported and
    broken ones, `reset_color` after half of one); #65: a newline and a wrap on the last row scroll by one line (row
    fingerprints move up, bottom row blank, cursor stays on the last row), then it calls
    `framebuffer::clear()` so name-ordered tests after it still have rows below them.
  - `syscall_read.rs` — full init, preemption off; #53: kernel, non-canonical, read-only-code,
    past-the-stack and wrapping buffers return `BadAddress` with input waiting and consume none
    of it (the good reads then get all of it, in order), short reads, `len == 0`, and a read
    with nothing buffered blocks until another task injects input.
  - `shell_session.rs` — full init, preemption off; the W6 deliverable: scripted keys through
    `input::inject` (some pre-buffered, some while the shell is blocked) against the embedded
    shell; the write-tap transcript matches exactly (echo, rub-out, unknown command, `help`),
    `exit 7` is recorded, `user_faults()` unchanged, stack reaped to the heap baseline.
  - `user_exceptions.rs` — full init, preemption on; #64: Ring 3 `#DE`, `#UD`, `#DB` (`popfq`
    with TF; W9 adds TF set into `syscall`, with and without `mov ss` before it, which raise no
    CPL 0 `#DB` under TCG or KVM, and a Ring 3 `int3`, killed as `#GP`) each kill only their task,
    checked through `last_user_fault()`, while a
    never-yielding kernel worker keeps advancing; a non-canonical stack push is accepted as
    `#SS` (hardware) or `#GP` (QEMU TCG); `int 2` (NMI) and `int 39` (spurious IRQ7) return and
    count; heap back to baseline.
  - `kernel_invalid_opcode.rs` — harness = false, full init; a Ring 0 `ud2` must reach the
    panic handler with exactly `"EXCEPTION: INVALID OPCODE in kernel mode"`, from the handler.
  - `kernel_debug_ist.rs` — harness = false, full init; #79: RSP set non-canonical, then `int 1`
    from Ring 0 must reach `"EXCEPTION: DEBUG in kernel mode"` from the handler, which it can
    only do on its own IST stack (without one it was a double fault).
  - `keyboard_irq.rs` — full init, preemption off; #76: keys sent through the 8042 (`0xD2`,
    "write keyboard output buffer") arrive through the real IRQ1 handler: a line, every printable
    character with Shift, BS/Enter/Ctrl-C/Ctrl-D, held keys, an untranslated set-1 code, and a
    full buffer dropping keys in the handler while interrupts keep coming; one `keyboard_irqs()`
    per scancode (which also proves the EOI); typing with IF=0 is an error, not a hang. The
    typing helper is `kernel/tests/common/ps2.rs` (each user says `#[path = "common/ps2.rs"]
    mod ps2;`): test equipment, kept out of `kernel/src`, where a `#[cfg(test)]` item would be
    invisible to integration tests anyway. Every wait in it has a 250 ms deadline.
  - `shell_restart.rs` — full init, preemption off; #62: `Supervisor::run_once` with planned
    programs (the shell, raw fault / panic-exit / clean-exit / slow-fault programs): exit codes
    reported across cycles with heap *and* `memory::frames_in_use()` unchanged, type-ahead
    dropped, a fault followed by a working prompt, the crash-loop guard tripping after three and
    resetting after a clean exit or a crash past the grace period, and a program that faults or
    exits in yellow, mid-sequence, leaving the console white.
  - `shell_malformed_input.rs` — full init, preemption off; the W7 deliverable (#63): control
    bytes, non-ASCII/invalid UTF-8, a 200-character line, 16/17 arguments, near-miss names,
    blank lines, Ctrl-C (also on an overlong line), erasing an overflow, refused `exit` codes and
    a >256-byte flood (`dropped()` counts the excess, a multi-byte key whole), then `echo ok`;
    the transcript matches exactly, `user_faults()` unchanged, Ctrl-D exits 0, stack reaped.
  - `syscall_sysinfo.rs` — full init, preemption off; #67: the program's record equals the
    kernel's own heap/frame/screen/task values *exactly* (it yields right after the call, so
    nothing changes in between); kernel, non-canonical, read-only, past-the-top buffers →
    `BadAddress`, lengths 119/121/0 → `InvalidArgument`, and nothing written by any of them.
  - `syscall_tasks.rs` — full init; #69: with two named kernel workers queued, the listing is
    the program (user, running), `idle`, `worker-a`, `worker-b` with the right ids; a one-record
    buffer gets the full count and one record (the next slot untouched); `len 0` counts; 47 bytes
    and bad pointers are refused; with preemption on, ticks go to whichever task was running.
  - `task_kill.rs` — full init; #70: kernel-side kill refuses kernel/unknown/ended tasks; a Ring 3
    spinner ends at a tick, a task blocked in `read` ends without a key, a Ring 3 program gets
    `PermissionDenied` for kernel tasks and never returns from killing itself; a task looping in
    `SYS_SYSINFO` (holding `MAPPER` with IF=1) is killed five times with `MAPPER` free, and heap
    and frames level, after each.
  - `shell_stretch_session.rs` — full init, preemption off; #71, the stretch deliverable: through
    `Supervisor::run_once`, `help`, `fetch` and `ps` (checked by shape against the kernel's own
    values and `abi::cpu_brand`, with `fetch`'s colour sequences taken out), refused `kill`s, then `kill <shell id>`: `Ended::Killed`, heap
    and frames back to baseline, and the next run comes back to a prompt.
  - `hangman_session.rs` — full init, preemption off; #73: `hangman 39` ("seal", pinned by a host
    test) played in the embedded shell through `input::inject` against an exact transcript: a
    guess typed ahead with the command reaches the game, a wrong guess, an uppercase repeat,
    ignored keys, a win with a command typed after it (run at the next prompt), a loss, Ctrl-C,
    refused seeds, and an unseeded game (word read back from what Ctrl-C gives away). It includes
    `user/src/hangman.rs` with `#[path]`, so a mirror `Game` supplies the expected boards.
  - `stability.rs` — opt-in (`cargo test --test stability`), full init, **preemption on**; #78,
    the W9 deliverable: `Supervisor::run_once` cycles until `uptime_ms()` passes 300 000, rotating
    `Builtins` (help, echo, uptime, fetch, ps, `exit n`), `Malformed` (overlong line, control/DEL/
    non-ASCII bytes, Ctrl-C, a 300-key flood with IF=0, refused commands, Ctrl-D), `Kill` (`ps`
    then `kill <own id>`) and `Quick` (`exit`), with keys injected or typed through `common/ps2.rs`
    on alternate turns of the rotation, beside a `churn` kernel task allocating on the heap. The
    script steps only when the transcript ends with the prompt and no key is unread (the idle
    closure runs on every switch back, not only when the shell blocks); `fetch`/`ps`/`uptime`
    are checked by shape. After every cycle, with `churn` parked by a ticket handshake: heap,
    frames, task count at baseline; faults never move; kills/exits/`dropped()` move only as
    scripted. Prints a summary (2026-11-30, final code: 3461 cycles, 15 576 commands, 274 218
    scancodes, 300.0 s uptime in 302.4 s wall clock).
  - `hang.rs` — opt-in, harness = false; #75: `cli; hlt` forever, so the runner's budget is what
    ends it (exit status 124).
  - `preemption.rs` — full init, preemption on; the W2 deliverable proof: CPU-bound
    never-yielding tasks hit exact totals within a tick budget, all GPRs survive preemption, heap
    churn, fresh-task IF, preemption-off never switches, and cooperative + preempted tasks mixed.

## Known design debt

`docs/design-review-2026-07-21.md` is a self-authored punch list of known rough edges (duplicated
boot-sequence logic across `main.rs`/`lib.rs`/`tests/*`, the implicit `kernel::init` ordering
dependency, duplicated IDT-building boilerplate in the test binaries, memory/heap items, a few
others). Treat it as a living document — the `kernel-docs-sync` agent keeps it in sync as
findings get addressed. Items 15–23 cover Layer 4 debt: W1 15–19 (lib-test heap corruption, no stack
guard page, stack size, `Task` getter visibility; 18, lazy reaping, is addressed) and W2 20–23
(preempted-only tasks don't reap, per-task RSP0 [21, addressed], preemption test gaps), and
Layer 5 W3 24–29 (single shared user image, `spawn_user` vs. a live user task, SMAP/SMEP off,
CPL 0 `#PF` halts, DS/ES left as user data [27, addressed for syscalls], `USER_FAULTS` vs.
`sys_exit` [28, addressed]), and W4 30–34 (single-CPU syscall slots, `with_user_bytes` holding
`MAPPER`/reading in place, no test for the non-canonical-`sysret` kill, no per-process exit
status or fd, and missing exception handlers that let Ring 3 escalate to a `#DF` panic, addressed in W7), and W5 35–37 (fixed
user stack outside the ELF with no argv/auxv, the shared `LOADED`/`ENTRY` single-image globals,
hand-copied `USER_ELF_BASE`/syscall numbers between `user/` and the kernel), and W6 38–43
(`SYS_READ` polls instead of sleeping on a wait queue, one global input buffer with no owner,
EOF or control keys, console limits [no scroll, backspace stops at column 0, ASCII-only editor],
the shell can't run programs and its respawn policy lives in `kernel_main`, `SYS_WRITE` blits
glyphs with `MAPPER` held and IF=0, and the real IRQ1/scancode path has no automated test), and W7
44–48 (exception handlers no QEMU test can reach [`#SS`/`#AC` under TCG], the supervisor's
counter-based classification and its guard ignoring quick clean exits, an overlong line's unseen
bytes, the full-framebuffer scroll under IF=0, NMI only counted and `#MC` panicking through a lock),
and the stretch commands' 49–53 (`kill` deferred/user-only/no signals, any user task may kill any
other, `SYS_SYSINFO` not one atomic snapshot, sampled ticks, syscall numbers still hand-copied
though the records are shared), and W9's 54–58 (the runner's budget is a name table, the
stability run is one scripted workload on one configuration, the boot-image test leans on QEMU's
QMP and serial, a CPL 0 `#DB` on `syscall_entry` would still panic, the 8042 helper assumes
QEMU's controller).
Item 6's heap-in-ISR hazard, item 9 (`#GP` handler) and item 34 (every exception vector) are
addressed; W7 also addressed parts of 30 (NMI/`#MC` IST), 39 (control keys, type-ahead across
restarts), 40 (scrolling), 41 (lifecycle in `supervisor.rs`) and 43 (decoder tested); W9
addressed 43's IRQ1 gap and more of 30 (`#DB` IST). Unlike the spec above, this file is untracked (`/docs` is gitignored), so
it's a local reference only and won't exist on a fresh clone.

## Conventions

- Doc comments are sparse and rationale-first — explain *why*, not *what* (well-named identifiers
  already say what). Compare `kernel/src/gdt.rs`: "Must run before `interrupts::init_idt`, which
  relies on the TSS's IST already being live." This project intentionally comments more than
  typical defaults elsewhere, since it's a learning-focused capstone — don't strip comments down
  to nothing.
- Shared/static state uses `lazy_static!` + `spin::Mutex`/`conquer_once::spin::OnceCell`, not bare
  `static mut`. Other sanctioned forms: atomics (`TICKS`, `ISR_DEPTH`, `PREEMPTION`, `USER_FAULTS`,
  `LAST_USER_FAULT`, `NMIS`, `SPURIOUS_IRQS`, `KEYBOARD_IRQS`, and
  `syscall.rs`'s `KERNEL_STACK`/`USER_RSP`, which the entry stub reads/writes as plain `u64`s via
  `sym`, plus `USER_EXITS`/`LAST_EXIT_CODE`, `user.rs`'s `ENTRY`, `input.rs`'s `DROPPED` and
  `scheduler.rs`'s `USER_KILLS`/`INITIALIZED`), a const-initialized `spin::Mutex` where no lazy init is needed (`PICS`, `input.rs`'s `INPUT`), `gdt.rs`'s `Tss(UnsafeCell<..>)` wrapper (the CPU reads the TSS directly; written only with IF=0), the
  `#[global_allocator]` `GuardedHeap` (its `LockedHeap` has its own internal lock), and test-local `lazy_static!` IDTs in integration tests. The one `static mut` exception,
  `gdt.rs`'s IST stacks (one per `new_ist_stack!` expansion: `#DF`, NMI, `#MC`, `#DB`), is accessed
  only via `&raw const`/`&raw mut`, never a reference — see `kernel-safety-reviewer` for the full
  rule.

## Current phase

As of 2026-10-05 the capstone has started: active work is **Layer 4+**, built on top of the
finished tutorial layers.

- **Layer 1-3 (foundation, still fair game to fix/refactor):** bootloader/boot handoff,
  framebuffer + serial output, GDT/IDT + CPU exceptions, hardware interrupts
  (PIC/keyboard/timer), physical memory manager, paging/virtual memory, kernel heap allocator.
- **Layer 4+ (current focus):** process control blocks, context switching, scheduling,
  Ring 3 / privilege separation, syscalls, shell (W6 built it, W7 hardened it; see "Shell and
  keyboard input" above), then W9's stability and end-to-end testing (runner timeouts, the 8042
  IRQ1 test, the 5-minute run, the boot-image test, the `#DB` IST).

Completion status is tracked on the project board (below) and in the burndown sheet and proposal
doc (outside this repo) — not in this file. If status matters for a task, check the board or ask
the user rather than assuming.

## Working style

- **Project board**: [Capstone Project Board](https://github.com/users/xd-dbug/projects/2)
  (user project #2, owner `xd-dbug`; issues live in the `xd-dbug/Capstone` repo, which is this
  repo's `origin`). When asked to start working on the project, check the board first for the
  current week's tasks — items are grouped by the `Week` iteration field, with weekly parent
  issues titled `W<n>: ...` and their sub-issues. Via CLI:
  `gh project item-list 2 --owner xd-dbug`.
- **Teaching mode is the default.** Unless explicitly asked to write the code, the task is to help
  with learning and understanding: don't default to giving answers — guide toward the correct
  answer, use pseudocode to build understanding, and only show real code once the user
  understands the approach. This also governs subagents: don't delegate to
  `kernel-feature-implementer` (which writes code) unless the user has explicitly asked for the
  code to be written; `kernel-concept-explainer` fits teaching mode.
- Leave the `🤖 Generated with Claude Code` comment out of pull requests.


## Available subagents

| Agent | Use for |
|---|---|
| `kernel-feature-implementer` | Writing new kernel features/subsystems that match existing conventions (only when code was explicitly requested — see "Working style") |
| `kernel-safety-reviewer` | Reviewing unsafe Rust / interrupt / GDT / PIC correctness (auto-suggests itself on risky diffs) |
| `kernel-concept-explainer` | Learning how/why a kernel subsystem works |
| `kernel-docs-sync` | Updating doc comments and reconciling `docs/design-review-2026-07-21.md` |
| `qemu-test-diagnostician` | Diagnosing a failed or hung `cargo test` run (auto-suggests itself on test failure) |
