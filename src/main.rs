use std::env;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

mod ovmf;
use ovmf::{OVMF_CODE, OVMF_VARS};

/// QEMU's isa-debug-exit device turns a written value `v` into exit code `(v << 1) | 1`.
const QEMU_TEST_SUCCESS: i32 = 33; // (0x10 << 1) | 1, see kernel::QemuExitCode::Success

/// How long one test binary may run before the runner calls it hung (#75). Without a limit,
/// a deadlock or a `cli; hlt` waits forever and `cargo test` never finishes or says which
/// binary hung. Timed on an idle machine (2026-11-30, 40 binaries, 111 s in all): booting
/// alone is about 2.2 s, most binaries take 2-3 s, the slowest `task_stacks` 10 s and the lib
/// unit tests 8 s. 60 s, six times the slowest, leaves room for a loaded machine without
/// making a real hang wait long.
const DEFAULT_TEST_BUDGET: Duration = Duration::from_secs(60);

/// Test binaries that are meant to run longer than `DEFAULT_TEST_BUDGET`, by name (the part
/// of `deps/<name>-<hash>` before the hash). Kept here, not in an environment variable, so
/// `cargo test --test stability` just works rather than timing out unless you remember a
/// setting.
const LONG_TESTS: &[(&str, Duration)] = &[
    // Five minutes of uptime plus boot, with a minute to spare for TCG falling behind.
    ("stability", Duration::from_secs(7 * 60)),
];

/// Overrides every test binary's budget for one run, in whole seconds; `0` turns the limit
/// off (for a test you are stepping through with QEMU's monitor, say).
const BUDGET_ENV: &str = "SEAL_TEST_TIMEOUT";

/// Exit code for a binary that ran out of time, as distinct from 1 for one that reported a
/// failure. The same value `timeout(1)` uses, so it reads the same in cargo's
/// "process didn't exit successfully ... (exit status: 124)".
const TIMEOUT_EXIT: i32 = 124;

/// How often the runner checks whether QEMU has exited. Short against any budget, long enough
/// that polling costs nothing.
const POLL_INTERVAL: Duration = Duration::from_millis(50);

/// Where `--image-only` writes when given no path. Anchored to the repo root rather than the
/// working directory so the image lands in the same (gitignored) `dist/` wherever `cargo run`
/// was invoked from.
const DEFAULT_IMAGE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/dist/seal_os.img");

/// Custom `cargo run`/`cargo test` runner: boots the kernel (or a test binary)
/// in QEMU via UEFI, translating the VM's exit code to a cargo-friendly one.
/// With `--image-only [path]` it writes the bootable disk image and stops instead.
fn main() {
    // Cargo invokes a configured `runner` as `<runner> <path-to-executable>`. When we're
    // run that way (from kernel/.cargo/config.toml), argv[1] is the kernel or test binary
    // to boot. When we're run directly via `cargo run` at the repo root, there's no argv[1]
    // and we fall back to the kernel ELF that our own build.rs just cross-compiled.
    let mut args = env::args().skip(1);
    let kernel_elf = match args.next() {
        Some(flag) if flag == "--image-only" => {
            let out = args.next().map_or_else(|| PathBuf::from(DEFAULT_IMAGE), PathBuf::from);
            if let Some(extra) = args.next() {
                usage_error(&format!("unexpected argument after the image path: {extra}"));
            }
            write_image_only(Path::new(env!("KERNEL_ELF")), &out);
            return;
        }
        // Without this, a misspelled flag would be taken for a kernel path and fail later
        // with a less obvious "failed to create UEFI disk image".
        Some(flag) if flag.starts_with("--") => usage_error(&format!("unknown flag: {flag}")),
        Some(path) => PathBuf::from(path),
        None => PathBuf::from(env!("KERNEL_ELF")),
    };

    // Test binaries (unit test harnesses and integration tests) are always placed under a
    // `deps/` directory by cargo; the normal kernel binary is not. We use that to decide
    // whether to wire up the QEMU test-exit device and run headless.
    let is_test = kernel_elf
        .parent()
        .and_then(|p| p.file_name())
        .is_some_and(|name| name == "deps");

    let out_dir = PathBuf::from(env!("RUNNER_OUT_DIR"));

    let image_name = format!(
        "uefi-{}.img",
        kernel_elf.file_name().unwrap().to_string_lossy()
    );
    let uefi_path = out_dir.join(image_name);
    create_image(&kernel_elf, &uefi_path);

    // One copy per binary, beside its image: QEMU locks the variable store it boots with,
    // so two runs sharing one copy (the stability run in the background while another test
    // binary or `cargo run` starts) would have the second refuse to start.
    let vars_copy = out_dir.join(format!(
        "OVMF_VARS-{}.fd",
        kernel_elf.file_name().unwrap().to_string_lossy()
    ));
    if !vars_copy.exists() {
        std::fs::copy(OVMF_VARS, &vars_copy).expect("failed to copy OVMF vars file");
    }

    let mut cmd = Command::new("qemu-system-x86_64");
    cmd.arg("-drive")
        .arg(format!("if=pflash,format=raw,readonly=on,file={OVMF_CODE}"));
    cmd.arg("-drive")
        .arg(format!("if=pflash,format=raw,file={}", vars_copy.display()));
    cmd.arg("-drive")
        .arg(format!("format=raw,file={}", uefi_path.display()));

    if is_test {
        cmd.arg("-device")
            .arg("isa-debug-exit,iobase=0xf4,iosize=0x04");
        cmd.arg("-serial").arg("stdio");
        cmd.arg("-display").arg("none");
        // No test reads the keyboard through serial, and with a terminal on stdin QEMU puts
        // it in raw mode, which a timed-out (killed) QEMU never gets to undo.
        cmd.stdin(Stdio::null());
    }

    // Worked out before QEMU starts, so a bad `SEAL_TEST_TIMEOUT` is reported before anything
    // boots. Not for `cargo run`: with a display, QEMU runs until the window is closed.
    let budget = is_test.then(|| {
        let name = test_name(&kernel_elf);
        let budget = test_budget(name, env::var(BUDGET_ENV).ok().as_deref())
            .unwrap_or_else(|message| usage_error(&message));
        (name, budget)
    });

    let mut child = cmd.spawn().expect("failed to run qemu-system-x86_64");
    let started = Instant::now();
    let status = match budget {
        Some((name, budget)) => {
            let status = wait_with_budget(&mut child, name, budget);
            // For the long runs, real time to set beside the uptime the kernel reports (under
            // TCG the PIT follows QEMU's virtual clock, which is meant to track real time).
            if LONG_TESTS.iter().any(|(long, _)| *long == name) {
                eprintln!("runner: `{name}` ran for {:.1} s of wall-clock time", started.elapsed().as_secs_f64());
            }
            status
        }
        None => child.wait().expect("failed to wait for qemu-system-x86_64"),
    };
    let code = status.code().unwrap_or(1);

    if is_test {
        // Map QEMU's isa-debug-exit code back to a process exit code cargo understands:
        // 0 means the test binary reported success.
        std::process::exit(if code == QEMU_TEST_SUCCESS { 0 } else { 1 });
    } else {
        std::process::exit(code);
    }
}

/// The test binary's name without the hash cargo appends: `deps/stability-3f2a…` → `stability`.
/// The unit-test harnesses come out as `kernel`. Only a hex tail is taken for a hash, so a name
/// that has a `-` of its own keeps it.
fn test_name(binary: &Path) -> &str {
    let file = binary.file_name().and_then(|name| name.to_str()).unwrap_or("");
    match file.rsplit_once('-') {
        Some((name, hash)) if !hash.is_empty() && hash.bytes().all(|b| b.is_ascii_hexdigit()) => name,
        _ => file,
    }
}

/// The budget for test binary `name`: `env` (the value of `SEAL_TEST_TIMEOUT`, if set) wins,
/// then `LONG_TESTS`, then `DEFAULT_TEST_BUDGET`. `Ok(None)` means no limit.
fn test_budget(name: &str, env: Option<&str>) -> Result<Option<Duration>, String> {
    if let Some(value) = env {
        return match value.trim().parse::<u64>() {
            Ok(0) => Ok(None),
            Ok(seconds) => Ok(Some(Duration::from_secs(seconds))),
            Err(_) => Err(format!("{BUDGET_ENV} must be whole seconds (0 for no limit), not {value:?}")),
        };
    }
    let budget = LONG_TESTS
        .iter()
        .find(|(long, _)| *long == name)
        .map_or(DEFAULT_TEST_BUDGET, |&(_, budget)| budget);
    Ok(Some(budget))
}

/// Waits for QEMU like `Child::wait`, but gives up at the end of `budget`: kills QEMU, says so
/// on stderr, and exits with `TIMEOUT_EXIT`. std has no wait-with-timeout, so this polls
/// `try_wait`; a watchdog thread would need the same kill-and-reap at the end anyway.
fn wait_with_budget(child: &mut Child, name: &str, budget: Option<Duration>) -> ExitStatus {
    let Some(budget) = budget else {
        return child.wait().expect("failed to wait for qemu-system-x86_64");
    };
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait().expect("failed to wait for qemu-system-x86_64") {
            return status;
        }
        if started.elapsed() >= budget {
            break;
        }
        std::thread::sleep(POLL_INTERVAL);
    }
    // Reap it as well as kill it: until `wait` returns, the killed QEMU is a zombie that
    // still counts as running, and cargo would start the next binary beside it.
    let _ = child.kill();
    let _ = child.wait();
    // After whatever the binary printed, so it reads as the last line of that binary's log.
    // The last test name it printed is the one that hung.
    eprintln!();
    eprintln!(
        "runner: test binary `{name}` timed out after {}s and was killed: it never reported \
         a result through isa-debug-exit (a hang, a deadlock, or interrupts off in a `hlt` \
         loop), as opposed to a failed assertion",
        budget.as_secs()
    );
    eprintln!("runner: to give it longer, set {BUDGET_ENV}=<seconds> (0 for no limit), or add it to LONG_TESTS in src/main.rs");
    std::process::exit(TIMEOUT_EXIT);
}

/// The one place the disk image is built, so the image `--image-only` hands to a VM manager
/// is byte-for-byte what `cargo run` boots: a GPT disk whose only partition is an EFI System
/// Partition holding the bootloader at `\EFI\BOOT\BOOTX64.EFI` (the removable-media path any
/// UEFI firmware tries without a boot entry), the kernel and its boot config.
fn create_image(kernel_elf: &Path, out: &Path) {
    let mut boot_config = bootloader::BootConfig::default();
    boot_config.frame_buffer_logging = false;

    bootloader::UefiBoot::new(kernel_elf)
        .set_boot_config(&boot_config)
        .create_disk_image(out)
        .expect("failed to create UEFI disk image");
}

/// `--image-only`: the "installed disk" for a VM you set up yourself (virt-manager, plain
/// QEMU, ...), as a build output rather than a by-product of booting it here. The kernel never
/// writes to its disk, so this one file boots as a fresh install every time.
fn write_image_only(kernel_elf: &Path, out: &Path) {
    if let Some(dir) = out.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).expect("failed to create the image's directory");
    }
    create_image(kernel_elf, out);

    let bytes = std::fs::metadata(out).map_or(0, |meta| meta.len());
    println!(
        "wrote {} ({:.1} MiB)",
        out.display(),
        bytes as f64 / (1024.0 * 1024.0)
    );
    println!("boot it in any x86_64 VM with UEFI firmware (OVMF); BIOS firmware won't find it");
}

fn usage_error(message: &str) -> ! {
    eprintln!("runner: {message}");
    eprintln!("usage: runner [KERNEL_ELF]            boot a kernel in QEMU (default: the one build.rs built)");
    eprintln!("       runner --image-only [IMAGE]    write the bootable disk image and exit");
    eprintln!("                                      (default: {DEFAULT_IMAGE})");
    eprintln!("a test binary (one under deps/) gets {}s, or {BUDGET_ENV}=<seconds> (0: no limit)", DEFAULT_TEST_BUDGET.as_secs());
    std::process::exit(2);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_name_drops_cargos_hash() {
        assert_eq!(test_name(Path::new("target/x86_64-seal_os/debug/deps/stability-3f2a9c0d11e4b7a8")), "stability");
        assert_eq!(test_name(Path::new("deps/kernel-0123456789abcdef")), "kernel");
        assert_eq!(test_name(Path::new("deps/shell_stretch_session-99aa")), "shell_stretch_session");
    }

    #[test]
    fn test_name_keeps_a_dash_that_is_not_a_hash() {
        assert_eq!(test_name(Path::new("deps/no-hash-here")), "no-hash-here");
        assert_eq!(test_name(Path::new("deps/trailing-")), "trailing-");
        assert_eq!(test_name(Path::new("deps/plain")), "plain");
    }

    #[test]
    fn budget_is_the_default_unless_listed_as_long() {
        assert_eq!(test_budget("heap_allocation", None), Ok(Some(DEFAULT_TEST_BUDGET)));
        let stability = LONG_TESTS.iter().find(|(name, _)| *name == "stability").unwrap().1;
        assert!(stability > Duration::from_secs(5 * 60), "the stability run is 5 minutes of uptime");
        assert_eq!(test_budget("stability", None), Ok(Some(stability)));
    }

    #[test]
    fn the_environment_overrides_every_budget() {
        assert_eq!(test_budget("heap_allocation", Some("5")), Ok(Some(Duration::from_secs(5))));
        assert_eq!(test_budget("stability", Some(" 30 ")), Ok(Some(Duration::from_secs(30))));
        assert_eq!(test_budget("stability", Some("0")), Ok(None), "0 is no limit");
        assert!(test_budget("x", Some("ten")).is_err());
        assert!(test_budget("x", Some("-1")).is_err());
        assert!(test_budget("x", Some("")).is_err());
    }
}