use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

const OVMF_CODE: &str = "/usr/share/OVMF/x64/OVMF_CODE.4m.fd";
const OVMF_VARS: &str = "/usr/share/OVMF/x64/OVMF_VARS.4m.fd";

/// QEMU's isa-debug-exit device turns a written value `v` into exit code `(v << 1) | 1`.
const QEMU_TEST_SUCCESS: i32 = 33; // (0x10 << 1) | 1, see kernel::QemuExitCode::Success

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

    let vars_copy = out_dir.join("OVMF_VARS.fd");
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
    }

    let status = cmd.status().expect("failed to run qemu-system-x86_64");
    let code = status.code().unwrap_or(1);

    if is_test {
        // Map QEMU's isa-debug-exit code back to a process exit code cargo understands:
        // 0 means the test binary reported success.
        std::process::exit(if code == QEMU_TEST_SUCCESS { 0 } else { 1 });
    } else {
        std::process::exit(code);
    }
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
    std::process::exit(2);
}