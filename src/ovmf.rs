//! Where the UEFI firmware lives. Shared by the runner (`src/main.rs`) and the boot-image test
//! (`tests/boot_image.rs`, through `#[path]`), so the paths are written down once.
//!
//! Hardcoded to the Arch `edk2-ovmf` layout; other distros package the same files elsewhere
//! (Debian/Ubuntu: `/usr/share/OVMF/OVMF_{CODE,VARS}_4M.fd`), so edit these two lines there.

/// The firmware itself, mapped read-only.
pub const OVMF_CODE: &str = "/usr/share/OVMF/x64/OVMF_CODE.4m.fd";

/// The template for the firmware's variable store. QEMU writes to the store it boots with, so
/// every user takes a copy rather than this file.
pub const OVMF_VARS: &str = "/usr/share/OVMF/x64/OVMF_VARS.4m.fd";
