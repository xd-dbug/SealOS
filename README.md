# SealOS

A hobby x86_64 kernel written in Rust, built as pre-capstone / capstone (PRO390) coursework. Boots via UEFI in QEMU, with a security-conscious design target (privilege separation, syscalls, and — as stretch goals — capability-based access control and ASLR).

## Status

**Working right now:**
- Boots via UEFI (OVMF firmware) in QEMU to a graphical framebuffer
- Text output to the framebuffer (`println!`/`print!`) via software-rendered glyphs — not legacy VGA text mode, which isn't available under UEFI/GOP boot (see `docs/superpowers/specs/2026-07-09-vga-text-mode-design.md` for why)
- Colour on that console: programs send ANSI sequences (`ESC[33m` for yellow, `ESC[0m` back to white; six colours), which `kernel/src/ansi.rs` picks out of the text one character at a time. `fetch` uses them for its logo and labels. When a program ends, however it ends, the kernel sets the console back to white
- Serial output over COM1 (`serial_println!`/`serial_print!`) via `uart_16550`
- GDT with kernel and user (Ring 3) segments in `sysret` order, dedicated Interrupt Stack Table (IST) stacks for double faults, NMI and machine checks, and a per-task TSS RSP0 updated on every task switch
- IDT with a handler for every CPU exception vector (Ring 3 faults kill the task, Ring 0 faults panic; the per-vector policy is a table in `kernel/src/interrupts.rs`), plus timer (IRQ0, PIT at 100 Hz), keyboard (IRQ1) and spurious-IRQ7 handlers behind remapped PICs
- Physical memory management (bump + free-list physical frame allocator), paging (`OffsetPageTable` virtual memory mapper), and a kernel heap allocator (`linked_list_allocator`, exposing `Box`/`Vec`/`String` via `extern crate alloc`) — Layers 2–3 complete
- Higher-half kernel: the kernel image is linked at `0xffff_ffff_8000_0000` (PML4 entry 511), all physical memory is mapped at `0xffff_8000_0000_0000`, and the heap lives at `0xffff_c000_0000_0000`, leaving the whole lower half free for future user address spaces
- Kernel threads (Layer 4, Weeks 1-2): heap-backed task stacks, a naked-asm context switch, and a round-robin scheduler with a capped (`MAX_TASKS = 8`), allocation-free run queue; tasks can yield cooperatively, exit, or be preempted by the 10 ms timer tick. Heap use inside an interrupt handler is a checked panic (`allocator::GuardedHeap`)
- Ring 3 (Layer 5, Week 3): one user image (code + NX stack) mapped in PML4[1] with `USER_ACCESSIBLE`, entered via `iretq` from an ordinary scheduled task; the timer preempts it, and any exception from Ring 3 (`#GP`, `#PF`, and since Week 7 `#DE`, `#UD`, `#DB` and the rest) kills only that task. All tasks share one user image and one page table
- Syscalls (Layer 5, Week 4): `syscall`/`sysret` entry on the task's own kernel stack, with the ABI documented in `kernel/src/syscall.rs`; `write(ptr, len)` (to serial, after checking every page of the buffer is mapped user-accessible), `exit(code)` and `yield()`. Unknown numbers and bad pointers return error codes instead of faulting
- User ELF programs (Layer 5, Week 5): a separate `user/` crate (own target spec and linker script, static non-PIE `ET_EXEC` with R-X / R-- / RW- segments) is built by `kernel/build.rs` and embedded with `include_bytes!`; `kernel/src/elf.rs` validates it as untrusted input (allocation-free, one error per check, W^X enforced) and `user::spawn_user_elf` maps its segments with per-segment permissions and runs it from `e_entry`
- A shell (Layer 6, Week 6): the keyboard ISR queues decoded keys in a fixed, allocation-free buffer instead of printing them; `read(ptr, len)` hands them to Ring 3 (blocking while none are waiting, and refusing any buffer the program itself couldn't write); `write` now also draws on the framebuffer console, which understands backspace. `cargo run` boots into `user/src/bin/shell.rs`: a `seal> ` prompt, line editing with backspace, and the built-ins `help`, `echo`, `uptime` and `exit [code]`
- Shell hardening (Layer 6, Week 7): an overlong line is refused instead of running the part that fit; Ctrl-C cancels a line and Ctrl-D at an empty prompt exits (the keyboard now delivers Ctrl+letter as control bytes); `exit` refuses signed, oversized and non-numeric codes; the console scrolls instead of clearing; and `kernel/src/supervisor.rs` restarts the shell after any exit or fault, drops type-ahead meant for the old one, and gives up only after three crashes in a row on startup
- Stretch commands (buffer week): `fetch` (a neofetch-style report: kernel, uptime, CPU, memory, heap, screen, tasks, beside an ASCII seal), `ps` (every live task with its kind, state, CPU ticks and name) and `kill <id>`. Three new syscalls back them: `sysinfo` and `tasks` copy fixed-layout records (defined once in `user/src/abi.rs` and compiled by both the kernel and user programs) into a validated user buffer, and `kill` marks a user task, which then ends itself at a safe point (the return from a syscall, or a timer tick in Ring 3) so it never dies holding a kernel lock. Kernel tasks can't be killed, and when the shell kills itself the supervisor starts a new one
- Hangman (stretch): `hangman` picks a word from a built-in list and takes one key per guess, drawing the gallows, the word so far, the wrong letters and the lives left after each; `hangman <n>` replays the same word. The rules live in `user/src/hangman.rs`, with no syscalls, so they're tested on the host; the shell now keeps the keys from each `read` in one buffer, so a guess typed in the same burst as the command reaches the game
- Stability and end-to-end testing (Week 9): a five-minute run (`cargo test --test stability` in `kernel/`) keeps the supervised shell busy with every built-in, malformed input, floods, self-kills and restarts, under timer preemption, beside a kernel task churning the heap, with half its keys typed through the 8042 and the real keyboard interrupt; heap, frames and tasks return to their baseline after every one of its ~3400 shell runs. A host test boots the shipped disk image on QEMU's `pc` and `q35` machines and types into its shell through QEMU's emulated keyboard. The test runner now times out a hung test binary (60 s, exit status 124) instead of waiting forever, and `#DB` runs on its own interrupt stack (the CVE-2018-8897 pattern)
- A custom `#[no_std]` test harness: unit tests inside `kernel/src/`, plus integration tests (`basic_boot`, `should_panic`, `stack_overflow`, `page_fault`, `heap_allocation`, `higher_half`, `task_stacks`, `context_switch`, `cooperative_yield`, `run_queue`, `task_exit`, `preemption`, `isr_heap_safety`, `general_protection`, `gdt_rsp0`, `user_pages`, `ring3_gp`, `ring3_page_fault`, `ring3_preemption`, `ring3_faults`, `syscall_entry`, `syscall_dispatch`, `syscall_write`, `syscall_exit_yield`, `elf_loader`, `elf_exec`, `input_buffer`, `console`, `syscall_read`, `shell_session`, `user_exceptions`, `kernel_invalid_opcode`, `shell_restart`, `shell_malformed_input`, `syscall_sysinfo`, `syscall_tasks`, `task_kill`, `shell_stretch_session`, `hangman_session`, `keyboard_irq`, `kernel_debug_ist`, plus the opt-in `stability` run) that boot a real kernel image in QEMU and report pass/fail over the `isa-debug-exit` device, and a host-side test that boots the shipped disk image
- `cargo run` and `cargo test` both work end-to-end, cross-compiling the kernel and launching QEMU automatically

**Not implemented yet:**
- Clearing the bootloader's leftover lower-half identity mapping (PML4[0]) before per-process page tables (see the "Done" table below)
- Per-process address spaces, and so a shell that can run other programs (the shell has built-ins only). Ring 3 exists but every user task shares one user image and page table; kernel tasks are threads on that same table, and their stacks have no guard page (an overflow is only caught by a canary check at switch time)

If something in the code looks unfinished or stubbed, it probably is — this project is under active, weekly development. Check the commit history rather than assuming this list is current by the time you read it.

 **Done**

Every subsystem in `kernel/src/` checked line-by-line against the actual repo state and its passing tests, since "done" is easy to over-claim from memory. Organized by the pre-capstone Layer 1–3 scope (bootloader, framebuffer/serial, GDT/IDT, hardware interrupts, physical memory, paging, heap). Each row cites the code/test that backs it — recheck it yourself if it matters for something you're relying on, since this decays the same way the bullets above do. Layer 4+ (kernel-thread scheduling, Ring 3, syscalls, a shell) started 2026-10-05; that work (kernel-thread scheduling in Weeks 1-2, Ring 3 in Week 3, syscalls in Week 4, ELF loading in Week 5, the shell in Weeks 6-7) is described in the bullets above and the "Testing" list below and isn't evaluated in these tables.

Current test suite backing all the "proven" claims below: **146 tests across 42 test binaries** (the `lib` and `main` unit-test binaries plus 40 integration binaries: 138 `#[test_case]`s, and the eight `harness = false` binaries counting one each) (`cargo test` from `kernel/`), all passing as of 2026-12-03, plus the opt-in `stability` and `hang` binaries and 69 host tests (`cargo test` at the repo root).

**1. Bootloader / boot handoff** — done:

| Item | Status | Evidence |
|---|---|---|
| UEFI boot via `bootloader`/OVMF | Done | `bootloader = { version = "0.11.16", features = ["uefi"] }`; `entry_point!(kernel_main, config = &BOOTLOADER_CONFIG)` in `main.rs` |
| `BootInfo` handoff (framebuffer, physical-memory offset, memory map) | Done | Consumed in `main.rs::kernel_main` and every `kernel/tests/*.rs` entry point |
| Boot ordering enforced (`gdt` → IDT → PIC → PIT → frame allocator → mapper → heap → scheduler → `sti`) | Done | `kernel::init()` in `lib.rs`; order is convention-enforced only, not type-enforced (see `docs/design-review-2026-07-21.md` item 3 — local file, not in git) |
| Kernel loaded in the higher half of the address space | Done | See item 6 below; the target spec links the kernel at `0xffff_ffff_8000_0000` |

**2. Framebuffer + serial output** — fully done:

| Item | Status | Evidence |
|---|---|---|
| UEFI GOP framebuffer text writer | Done | `framebuffer.rs`: software glyph blitting via `noto-sans-mono-bitmap`, not legacy VGA text mode (unavailable under UEFI/GOP — see `docs/superpowers/specs/2026-07-09-vga-text-mode-design.md`) |
| `print!`/`println!` macros | Done | `framebuffer.rs`, guarded with `without_interrupts` so an exception handler's own `print!` can't deadlock against a held lock |
| Serial output over COM1 | Done | `serial.rs` via `uart_16550`; `serial_print!`/`serial_println!` macros, same `without_interrupts` guard |
| Proven working | Done | `test_println_simple`, `test_println_many` (`framebuffer.rs`); serial output additionally exercised implicitly by every integration test's `[ok]`/`[failed]` report |

**3. GDT / IDT / CPU exceptions** — done, with one known gap:

| Item | Status | Evidence |
|---|---|---|
| GDT with kernel code/data, user data/code segments + TSS | Done | `gdt.rs`; proven by `kernel/tests/gdt_rsp0.rs` (RSP0 tracks the running task) and the `ring3_*` tests |
| Dedicated IST stacks for double faults, NMI and `#MC` | Done | `gdt.rs`'s `DOUBLE_FAULT_IST_INDEX`, `NMI_IST_INDEX`, `MACHINE_CHECK_IST_INDEX`, wired to `interrupts.rs`'s handlers |
| Breakpoint (`#BP`) handler | Done | `interrupts.rs`; proven by `test_breakpoint_exception` |
| Double fault (`#DF`) handler | Done | Proven by `kernel/tests/stack_overflow.rs` (deliberate stack overflow, confirmed caught rather than triple-faulting) |
| Page fault (`#PF`) handler | Done | Proven by `kernel/tests/page_fault.rs` (deliberate unmapped-address access, confirmed caught rather than triple-faulting/hanging); a Ring 3 `#PF` kills the task (`ring3_page_fault.rs`, `ring3_faults.rs`) |
| The remaining exception vectors (`#DE`, `#DB`, NMI, `#OF`, `#BR`, `#UD`, `#NM`, `#TS`, `#NP`, `#SS`, `#MF`, `#AC`, `#MC`, `#XM`, `#VE`, `#CP`, `#HV`, `#VC`, `#SX`) | Done (W7) | `interrupts.rs`'s `user_fault_handler!` and the policy table above it; proven by `kernel/tests/user_exceptions.rs` (Ring 3 `#DE`, `#UD`, `#DB`, a non-canonical stack push; NMI and spurious IRQ7 return) and `kernel_invalid_opcode.rs` (Ring 0 `#UD` panics). `#SS`/`#AC` can't be raised from Ring 3 under QEMU's TCG emulator |
| General-protection fault (`#GP`) handler | Done | `interrupts.rs`; reports the selector error code and whether ring 0 or ring 3 faulted, then panics for Ring 0 faults and kills only the task for Ring 3 faults. Proven by `kernel/tests/general_protection.rs`, `ring3_gp.rs`, `ring3_faults.rs` (non-canonical access, confirmed caught by the real handler rather than escalating to `#DF`) |

**4. Hardware interrupts (PIC / timer / keyboard)** — implemented, keyboard unproven by automated test:

| Item | Status | Evidence |
|---|---|---|
| PIC remapping (vectors 32/40, off the colliding BIOS defaults) | Done | `interrupts.rs`'s `PIC_1_OFFSET`/`PIC_2_OFFSET`, `PICS.lock().initialize()` in `kernel::init()` |
| Timer (IRQ0) handler + EOI | Done | `timer_interrupt_handler`, `AtomicU64` tick counter, PIT programmed to 100 Hz by `init_pit`; proven by `test_timer_ticks_increase` (and, for preemption, `kernel/tests/preemption.rs`) |
| Keyboard (IRQ1) handler + EOI | Done (W9) | `keyboard_interrupt_handler` reads the scancode and hands it to `input::push_scancode`, which decodes it via `pc-keyboard` (Ctrl+letter mapped to control bytes) and queues the bytes for `SYS_READ` (it no longer prints). `kernel/tests/keyboard_irq.rs` makes the 8042 raise IRQ1 (command `0xD2`) and checks every printable character, the control chords and a full buffer arrive through the handler, one interrupt per scancode, which also proves the EOI (without it no second IRQ1 arrives); `tests/boot_image.rs` types through QEMU's emulated keyboard into the shipped image |
| Spurious IRQ7 | Done (W7) | `spurious_interrupt_handler` counts it and sends no EOI; before W7 the vector had no gate, so a spurious IRQ escalated to `#DF`. Proven by `kernel/tests/user_exceptions.rs` |

**5. Physical memory manager** — fully done:

| Item | Status | Evidence |
|---|---|---|
| Bump allocator over `Usable` `BootInfo` regions | Done | `memory.rs`'s `BootInfoFrameAllocator` |
| Free-list reclamation (`FrameDeallocator`) | Done | Same type; freed frames store their own next-pointer in their backing memory |
| Proven working | Done | `test_allocate_frames_distinct_and_aligned`, `test_allocate_across_region_boundary`, `test_deallocate_frame_is_reused_before_bump_cursor_advances` |

**6. Paging / virtual memory** — done (higher-half kernel placement added since the earlier audit), with one known gap (PML4[0]). Two things get called "paging"; both are now proven:

| Item | Status | Evidence |
|---|---|---|
| Physical-memory offset mapping | Done | `BOOTLOADER_CONFIG` opts into `Mapping::FixedAddress(PHYSICAL_MEMORY_OFFSET)` (`0xffff_8000_0000_0000`); `memory::init` builds an `OffsetPageTable` over it |
| Frame allocator backing new mappings | Done | `BootInfoFrameAllocator`, exercised by 3 passing tests above plus `test_map_unused_page_and_translate_write`'s live `map_to`/`unmap` round-trip |
| Every `map_to`/`unmap` call site flushes correctly | Done | Audited this session (`memory.rs`, `allocator.rs`) — all three call sites flush appropriately for how the mapping is used afterward |
| Recursive page tables | N/A by design | This project uses `OffsetPageTable` via the bootloader's fixed-address physical-memory mapping instead — a second, unused implementation was deliberately skipped, not a gap |
| Kernel itself loaded in the higher half | Done | `kernel/x86_64-seal_os.json` sets `code-model: kernel`, `relocation-model: static`, and `--image-base=0xffffffff80000000` (static ET_EXEC), so the kernel loads at the top 2 GiB. `BOOTLOADER_CONFIG` pins the physical-memory map to `0xffff_8000_0000_0000` and the bootloader's dynamic mappings (stack, boot info, framebuffer) into PML4 entries 257..384 (half-open). Proven by `kernel/tests/higher_half.rs` |
| Address-space layout | Done | Lower half (PML4 0..256, half-open) reserved for user space; phys map at 256; bootloader dynamic mappings 257..384; heap (`HEAP_START = 0xffff_c000_0000_0000`) at 384; kernel image at 511 |
| Bootloader's PML4[0] identity mapping | Known gap | The bootloader's identity mapping of its `context_switch` code and GDT frame is still present in the lower half; safe to clear after `gdt::init()`, but must be dealt with before Ring 3 per-process page tables |

**7. Kernel heap allocator** — fully done:

| Item | Status | Evidence |
|---|---|---|
| Heap region reserved | Done | `HEAP_START`/`HEAP_SIZE` constants in `kernel/src/allocator.rs` |
| Heap actually mapped | Done | `init_heap`'s per-page `Mapper::map_to` loop, backed by `FRAME_ALLOCATOR`, called once from `kernel::init()` |
| Allocator implementation | Done | `linked_list_allocator::LockedHeap` (the linked-list option of the three Oppermann covers) |
| Registered as global | Done | `#[global_allocator] static ALLOCATOR: GuardedHeap`, a `LockedHeap` wrapper that panics on heap use from interrupt context |
| `alloc` crate usable | Done | `extern crate alloc;` in `lib.rs`; no explicit `#[alloc_error_handler]` — this toolchain's default OOM-abort behavior (stable since ~Rust 1.68) covers it, confirmed by a clean `cargo build` with no missing-lang-item error |
| Proven working | Done | 7 `#[test_case]`s in `kernel/src/allocator.rs` (`Box`/`Vec` round-trips, a 10,000-cycle stress test, an alignment audit, a fragmentation check) plus 3 more in the dedicated-boot `kernel/tests/heap_allocation.rs` (`Box`, `Vec`, `String`) |

**Not evaluated (out of scope, Layer 4+):** the Week 1-2 kernel-thread scheduler (`task.rs`, `context.rs`, `scheduler.rs`) the Week 3 Ring 3 support (`user.rs`, the GDT user segments) the Week 4 syscalls (`syscall.rs`), the Week 5 ELF loader and the Week 6 shell (`input.rs`, `user/src/bin/shell.rs`) are covered only by their integration tests, not by the tables above — not a gap in this checklist, just outside what pre-capstone is claiming.

## Architecture

Three independent Cargo projects live in this repo:

```
.
├── Cargo.toml          # "runner" — a std host binary
├── build.rs             # cross-compiles kernel/ as part of the runner's own build
├── src/main.rs           # builds a UEFI disk image and launches QEMU
└── kernel/
    ├── Cargo.toml       # "kernel" — the actual no_std, no_main OS
    ├── .cargo/config.toml   # points kernel's `cargo test` runner back at ../target/debug/runner
    ├── x86_64-seal_os.json  # custom target spec (softfloat, no SSE/MMX, no red zone, kernel code model, linked at `0xffff_ffff_8000_0000`)
    └── src/
        ├── main.rs       # kernel entry point
        ├── lib.rs        # shared init, panic handling, test harness
        ├── framebuffer.rs # the text console: glyphs, scrolling, current colour
        ├── ansi.rs       # finds colour sequences in the console's output (host-tested)
        ├── color.rs      # Color, the ANSI colour table, mixing text with its background (host-tested)
        ├── serial.rs
        ├── gdt.rs
        ├── interrupts.rs
        ├── memory.rs     # physical frame allocator + OffsetPageTable mapper
        ├── allocator.rs  # kernel heap (#[global_allocator])
        ├── task.rs       # Task/TaskId, heap-backed stacks
        ├── context.rs    # naked context switch, new-task trampoline
        ├── scheduler.rs  # round-robin run queue, spawn/yield/exit, timer preemption hook, per-task RSP0
        ├── user.rs       # Ring 3 image mapping (raw + ELF), spawn_user/spawn_user_elf/enter_user, user-pointer checks
        ├── syscall.rs    # syscall/sysret entry stub, the syscall ABI, write/exit/yield/read/uptime/sysinfo/tasks/kill
        ├── input.rs      # keyboard decoder + fixed input buffer: the ISR pushes, SYS_READ pops
        ├── supervisor.rs # keeps the shell running: restart policy, crash-loop guard
        ├── sysinfo.rs    # the snapshot SYS_SYSINFO copies out
        ├── elf.rs        # allocation-free ELF64 validation
        └── programs.rs   # user programs embedded with include_bytes!
└── user/                # "seal_user" — Ring 3 programs, built by kernel/build.rs
    ├── x86_64-seal_os-user.json  # softfloat, small code model + PIC, red zone on
    ├── linker.ld        # static ET_EXEC at 0x80_0040_0000, one PT_LOAD per permission set
    └── src/
        ├── lib.rs       # syscall wrappers, print!, panic handler, entry! (_start)
        ├── abi.rs       # SysInfo/TaskInfo records, shared with the kernel (which includes this file)
        ├── line.rs      # the shell's line editor and parser (no syscalls; host-tested)
        ├── commands.rs  # built-in lookup, `exit`'s, `kill`'s and `hangman`'s argument rules (no syscalls; host-tested)
        ├── hangman.rs   # hangman's rules, board and word list (no syscalls; host-tested)
        ├── report.rs    # what fetch and ps print (no syscalls; host-tested)
        ├── bin/hello.rs # the W5 proof program
        └── bin/shell.rs # the shell: prompt, built-ins
```

**Why separate crates:** `kernel` needs its own target spec, its own `build-std` configuration, and `no_std`. Keeping it a fully separate Cargo project (its own `target/` directory, its own `.cargo/config.toml`) avoids a workspace deadlock where a nested `cargo build` inside `build.rs` blocks on the same build lock as the outer build. `user/` is separate for the same reason one level down (`kernel/build.rs` builds it into `user/target`), and because user programs need a different target: linked low in the user half, not at the kernel's address with `code-model: kernel`.

**The `runner` crate does double duty:**
1. Run directly (`cargo run` at the repo root) — `build.rs` cross-compiles the kernel, and `runner` boots the resulting ELF in QEMU.
2. Run indirectly, as the `runner` configured in `kernel/.cargo/config.toml` — when you `cargo test` inside `kernel/`, Cargo invokes the prebuilt `../target/debug/runner` binary with the test ELF's path as an argument. `runner` detects test binaries (they live under a `deps/` directory) and wires up the `isa-debug-exit` QEMU device plus headless serial output, translating the VM's exit code back into a `cargo test` pass/fail.

**UEFI only.** BIOS boot is not supported — `bootloader = "0.11"` is configured with `default-features = false, features = ["uefi"]`, matching the framebuffer-only design above.

## Requirements

- **Rust nightly**, pinned via `rust-toolchain.toml` (currently `nightly-2026-07-19`) with the `rust-src` component — `rustup` will fetch this automatically the first time you build
- **QEMU** (`qemu-system-x86_64` on your `PATH`)
- **binutils** (`readelf`), for the host test that checks the built user programs (`tests/user_elf.rs`)
- **OVMF UEFI firmware** — `src/ovmf.rs` (shared by the runner and the boot-image test) currently expects it at `/usr/share/OVMF/x64/OVMF_CODE.4m.fd` and `/usr/share/OVMF/x64/OVMF_VARS.4m.fd` (the Arch `edk2-ovmf` package layout; other distros, e.g. Debian/Ubuntu's `ovmf`, lay the files out differently). If your firmware lives elsewhere, you'll need to edit those constants directly for now — there's no environment-variable override yet.

## Build & run

```sh
# Boot the kernel in QEMU (builds kernel/ first via build.rs)
cargo run

# Run the kernel's unit + integration tests (also boots QEMU, headless,
# and reports results via the isa-debug-exit device). Needs the runner built
# first: run `cargo build` or `cargo run` at the repo root once.
cd kernel && cargo test

# The five-minute stability run (opt-in; SEAL_STABILITY_MS=20000 for a short one)
cd kernel && cargo test --test stability

# Host-side tests, including booting the shipped disk image on pc and q35
cargo test

# Write the bootable disk image without booting it (default: dist/seal_os.img)
cargo run -- --image-only [path]
```

Each kernel test binary gets 60 s (`task_stacks`, the slowest, takes about 10): one that never reports a result is killed and fails with exit status 124 and a "timed out" message from the runner, rather than hanging `cargo test`. `SEAL_TEST_TIMEOUT=<seconds>` overrides the budget for a run (0 for none), and `LONG_TESTS` in `src/main.rs` gives the stability run seven minutes.

Both commands cross-compile against the custom `x86_64-seal_os.json` target using `-Z build-std`, which is why the toolchain must be nightly with `rust-src` installed.

### Running in your own VM

`cargo run` builds a disk image and boots it, but the image is a complete installed disk on its own: a GPT disk whose only partition is an EFI System Partition holding the bootloader at `\EFI\BOOT\BOOTX64.EFI` (the path UEFI firmware tries with no boot entry), the kernel and its boot config. `--image-only` writes that image as a build output, so any VM manager can boot it. In virt-manager: **New VM → Import existing disk image** → choose the `.img`, OS "Generic", 256 MiB and 1 vCPU (the kernel uses one CPU) → **Customize before install** → Overview → Firmware: **UEFI**, then **Apply** (it can't be changed after the first boot; with BIOS firmware the VM hangs at "Booting from Hard Disk...", because the image's MBR is only a GPT placeholder with no boot code), and remove the **NIC**: the kernel has no network driver, and with the NIC attached the VM won't start unless libvirt's `default` network is running (on Arch, that network needs the `dnsmasq` package). Tested under KVM on both the i440FX and Q35 chipsets, with the keyboard working. The kernel never writes to its disk, so every boot is a fresh install.

## Testing

Tests run inside the actual kernel environment rather than on the host, since most of this code can't run under a normal OS. Two kinds exist:

- **Unit tests** (`#[test_case]` functions inside `kernel/src/`, e.g. `framebuffer.rs`, `interrupts.rs`, `allocator.rs`, `memory.rs`) — compiled into the kernel binary itself under `cfg(test)`
- **Integration tests** (`kernel/tests/*.rs`) — each is its own tiny kernel image with its own entry point, boots independently in QEMU:
  - `basic_boot.rs` — smoke test that the kernel reaches framebuffer init and can print
  - `should_panic.rs` — confirms a deliberately failing assertion is correctly detected as a failure
  - `stack_overflow.rs` — deliberately overflows the kernel stack and confirms it's caught as a double fault via the IST-backed handler, rather than triple-faulting the VM
  - `page_fault.rs` — deliberately dereferences an unmapped address and confirms it's caught as a page fault rather than triple-faulting/hanging the VM
  - `higher_half.rs` — asserts the kernel stack, boot info, framebuffer, heap, and physical-memory map all live in the upper half, and that PML4 entries 256/384/511 are populated
  - `heap_allocation.rs` — runs a full `kernel::init()` (heap included) and exercises `Box`/`Vec`/`String` end-to-end through the real global allocator
  - `task_stacks.rs` — per-task stacks are distinct, 16-aligned, in bounds, canary-intact, and freed/reused across create-drop cycles
  - `context_switch.rs` — round-trips `switch` into a fresh task frame and back, checking callee-saved registers survive
  - `cooperative_yield.rs` — two/three threads yield in an exact interleaving, including early-return tasks
  - `run_queue.rs` — exact round-robin order, and `spawn` erroring (then recovering) past `MAX_TASKS` and on heap exhaustion
  - `task_exit.rs` — explicit `exit()` (also from a nested call), prompt reaping, and heap usage returning exactly to baseline after repeated spawn/exit
  - `preemption.rs` — CPU-bound tasks that never yield still all progress under the timer tick, with all registers surviving preemption, heap churn, and cooperative and preempted tasks mixed
  - `isr_heap_safety.rs` — confirms that allocating from interrupt context is detected and panics, while normal allocation still works
  - `general_protection.rs` — a Ring 0 `#GP` reaches the real handler instead of escalating to `#DF`
  - `gdt_rsp0.rs` — the scheduler keeps the TSS's RSP0 on the running task's kernel stack
  - `user_pages.rs` — user mappings are `USER_ACCESSIBLE` at every level, stack is NX, kernel pages stay supervisor-only
  - `ring3_gp.rs`, `ring3_page_fault.rs`, `ring3_faults.rs` — privilege violations from Ring 3 are caught, kill only the offending task, and the kernel carries on
  - `ring3_preemption.rs` — a spinning Ring 3 task is preempted by the timer tick
  - `syscall_entry.rs` — a Ring 3 `syscall` comes back at CPL 3 with a result in `rax` and every preserved register intact, and the handler runs as mainline code on the task's kernel stack
  - `syscall_dispatch.rs` — unknown syscall numbers return an error and the program keeps running, and a known one beside them still dispatches
  - `syscall_write.rs` — `write` prints a valid user buffer (to serial and the framebuffer) and rejects kernel, non-canonical, wrapping, unmapped and straddling ranges
  - `syscall_exit_yield.rs` — the W4 deliverable: one user program writes, yields to a kernel task, writes again and exits with a code, in an exact interleaving, with its stack reaped
  - `elf_loader.rs` — ELF segments are mapped with permissions from `p_flags`, file bytes copied, `.bss` zeroed, and a reload reuses exactly the previous frames
  - `elf_exec.rs` — the W5 deliverable: the embedded `hello` ELF runs at Ring 3, checks its own `.data`/`.bss`, and exits cleanly; a corrupted copy is rejected before anything is mapped
  - `input_buffer.rs` — the keyboard buffer keeps order across wraparound, never returns a stale byte, drops the newest key when full, and maps keys to terminal bytes (Ctrl+C/Ctrl+D as control bytes, through the real scancode decoder)
  - `console.rs` — the console cursor after text, newline, backspace (also at column 0), and after a Ring 3 `write`; output past the last row scrolls up one line instead of clearing; colour sequences colour the text after them, also when split or broken
  - `syscall_read.rs` — `read` fills a writable user buffer, returns short when less is buffered, blocks until input arrives, and rejects kernel, non-canonical, read-only and straddling buffers without consuming input
  - `shell_session.rs` — the W6 deliverable: scripted keystrokes drive the embedded shell and the transcript of everything it writes (echo and backspace included) matches exactly; `exit 7` ends it cleanly
  - `user_exceptions.rs` — Ring 3 `#DE`, `#UD`, `#DB` (also with TF set into `syscall`, with and without `mov ss`), a Ring 3 `int3` (a `#GP`) and a non-canonical stack push each kill only their task, through the right handler, while a kernel task keeps running
  - `kernel_invalid_opcode.rs` — the same kind of exception from Ring 0 still panics
  - `kernel_debug_ist.rs` — a `#DB` with a wrecked stack pointer still reaches its handler, because it runs on its own interrupt stack
  - `keyboard_irq.rs` — keys typed through the 8042 controller arrive through the real IRQ1 handler, one interrupt per scancode (see the keyboard row above)
  - `shell_restart.rs` — the supervisor restarts the shell after exits and faults without leaking heap or frames, drops type-ahead, stops after three quick crashes in a row, and sets the console back to white after a program that ended in colour
  - `syscall_sysinfo.rs` — `sysinfo` reports exactly the kernel's own heap, frame, screen and task numbers, and rejects bad pointers and wrong lengths without writing anything
  - `syscall_tasks.rs` — `tasks` lists every live task with the right id, kind, state and name (the caller first), counts what didn't fit a short buffer, rejects bad buffers; ticks are charged to whichever task was running
  - `task_kill.rs` — a killed Ring 3 spinner ends at a tick, a task blocked in `read` ends without a key, a task looping in a syscall ends with no lock held (five times, nothing leaked); kernel tasks can't be killed, from the kernel or Ring 3; a program killing itself never returns
  - `shell_stretch_session.rs` — the stretch deliverable: `help`, `fetch`, `ps` and refused `kill`s typed into the supervised shell, checked against the kernel's own values, then the shell kills itself, the supervisor reports a kill, nothing leaked, and a new shell comes back to a prompt
  - `hangman_session.rs` — seeded games of `hangman` typed into the embedded shell, against an exact transcript: a guess typed in the same burst as the command, wrong guesses, repeats, uppercase, ignored keys, a win, a loss, Ctrl-C and refused seeds, each ending back at the prompt
  - `shell_malformed_input.rs` — the W7 deliverable: control bytes, invalid UTF-8, a 200-character line, 17 arguments, near-miss names, Ctrl-C, bad `exit` codes and a flood bigger than the input buffer, after which `echo ok` prints `ok`, the transcript matches exactly, nothing faulted, and Ctrl-D exits cleanly
  - `stability.rs` (opt-in, `cargo test --test stability`) — the W9 deliverable: five minutes of shell sessions under preemption (see "Status"), checking heap, frames, tasks and the fault, kill, exit and dropped-key counters after every shell run, and ending with a summary
  - `hang.rs` (opt-in) — hangs on purpose, to check the runner's timeout by hand: `SEAL_TEST_TIMEOUT=5 cargo test --test hang` should fail after five seconds with exit status 124
- **Host tests** (`cargo test` from the repo root) — `tests/ansi.rs`: the console's colour sequence parser and colour mixing (`kernel/src/ansi.rs`, `color.rs`); `tests/user_elf.rs`: `readelf` confirms each built user program is a static x86_64 `ET_EXEC` with W^X segments in the user half; `tests/shell_line.rs`: the shell's line editor and parser (`user/src/line.rs`), compiled for the host, including every byte value in every editor state; `tests/shell_commands.rs`: built-in lookup and the `exit`/`kill`/`hangman` argument rules (`user/src/commands.rs`); `tests/hangman.rs`: hangman's rules, its exact board and its word choice (`user/src/hangman.rs`); `tests/shell_report.rs`: the shared records (`user/src/abi.rs`) and the exact `fetch`/`ps` output (`user/src/report.rs`); `tests/boot_image.rs`: builds the disk image with `--image-only`, boots it headless on QEMU's `pc` and `q35` machines, types `echo`, `help`, `uptime`, `fetch`, `ps` and `exit 3` through QMP's `send-key` (the emulated keyboard, the real interrupt path) and checks the replies on serial, including the supervisor's restart, and `fetch`'s colours in a screenshot; and the runner's own unit tests (test-binary names and time budgets)

A test binary reports success or failure by writing an exit code to QEMU's `isa-debug-exit` I/O port; `runner` reads QEMU's process exit code and translates it back into something `cargo test` understands.

## Roadmap

Pre-capstone (Layers 1–3, done apart from the gaps listed under "Not implemented yet") → capstone (Weeks 1–10, now underway): process scheduling, Ring 3 privilege separation, syscalls, a basic shell. Capability-based access control, memory-safe syscalls, and ASLR are stretch goals. See the capstone proposal doc for the full schedule.

## License

MIT — see [LICENSE](LICENSE).
