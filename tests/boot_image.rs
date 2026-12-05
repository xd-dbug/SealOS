//! #77: boots the disk image you would demo, not a test entry point, and drives its shell the
//! way a person would, with QEMU doing the typing.
//!
//! Every QEMU test under `kernel/tests/` boots `test_kernel_main` or its own entry point, so
//! none of them goes through `BOOTLOADER_CONFIG` → `kernel_main` → `run_shell` →
//! `Supervisor::run(hlt)`. This test builds the image with the runner's `--image-only` (the
//! same `create_image` `cargo run` uses), boots it headless, and types through QMP's
//! `send-key`, which presses keys on QEMU's emulated PS/2 keyboard: the scancodes come
//! through the 8042 and IRQ1 like a real keyboard's, translation and all. What comes back is
//! read from serial, where the shell's `SYS_WRITE` goes as well as to the screen.
//!
//! The screen itself is looked at once, after `fetch`, through QMP's `screendump`: QEMU
//! knows its display's pixel format independently of the kernel, so this is the one test
//! that would catch red and blue being swapped.
//!
//! The real kernel never writes to isa-debug-exit, so the test decides when it is done and
//! kills QEMU itself (`Vm`'s `Drop`). Every wait has a deadline: a boot that breaks fails the
//! test with what serial showed so far, rather than hanging it.
//!
//! Run with the other host tests (`cargo test` at the repo root). Needs `qemu-system-x86_64`
//! and the OVMF files `src/ovmf.rs` names.

#[path = "../src/ovmf.rs"]
mod ovmf;

#[path = "../kernel/src/ansi.rs"]
mod ansi;
#[path = "../kernel/src/color.rs"]
#[allow(dead_code)]
mod color;

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use ansi::{Action, Parser};
use color::{Color, from_ansi};

const RUNNER: &str = env!("CARGO_BIN_EXE_runner");
/// Cargo's scratch directory for integration tests (`target/tmp`).
const SCRATCH: &str = env!("CARGO_TARGET_TMPDIR");

/// From power-on to the first prompt. OVMF plus the bootloader take about two seconds under
/// TCG on an idle machine; the rest is room for a loaded one.
const BOOT_DEADLINE: Duration = Duration::from_secs(90);
/// From the last key of a command to the prompt after its output.
const COMMAND_DEADLINE: Duration = Duration::from_secs(20);
/// How long each key is held down. QEMU queues key events with their delays, so a short
/// hold only makes typing faster; it can't reorder keys.
const KEY_HOLD_MS: u32 = 20;

const PROMPT: &str = "seal> ";

/// The image, built once for every test in this file.
fn image() -> &'static Path {
    static IMAGE: OnceLock<PathBuf> = OnceLock::new();
    IMAGE.get_or_init(|| {
        let path = Path::new(SCRATCH).join("boot_image").join("seal_os.img");
        let output = Command::new(RUNNER)
            .arg("--image-only")
            .arg(&path)
            .output()
            .expect("failed to run the runner");
        assert!(
            output.status.success(),
            "runner --image-only failed: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        path
    })
}

/// One QEMU running the image, with its serial output collected and a QMP connection to
/// type through. Dropping it kills QEMU.
struct Vm {
    machine: &'static str,
    child: Child,
    /// Everything QEMU wrote to serial so far, from the reader thread.
    serial: Arc<Mutex<Vec<u8>>>,
    /// How far `wait_for` has read.
    seen: usize,
    qmp: UnixStream,
    qmp_reader: BufReader<UnixStream>,
    /// Removed again on drop.
    socket: PathBuf,
    /// This VM's own files.
    dir: PathBuf,
}

impl Vm {
    /// Boots the image on QEMU machine type `machine` (`pc` or `q35`). Each VM gets its own
    /// directory, with its own copy of the image and of the firmware's variable store (QEMU locks
    /// both for writing), and its own QMP socket.
    fn boot(machine: &'static str) -> Vm {
        let dir = Path::new(SCRATCH).join(format!("boot_image-{machine}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let disk = dir.join("seal_os.img");
        fs::copy(image(), &disk).expect("copying the image");
        let vars = dir.join("OVMF_VARS.fd");
        fs::copy(ovmf::OVMF_VARS, &vars).expect("copying the OVMF variable store");
        // In the system temp directory, not `dir`: a unix socket's path has room for about 107
        // bytes, which a checkout in a deep directory overflows (the fresh-clone check in #79
        // found that). The process id keeps two `cargo test` runs apart.
        let socket = std::env::temp_dir().join(format!("seal_os-qmp-{}-{machine}.sock", std::process::id()));
        let _ = fs::remove_file(&socket);

        let mut child = Command::new("qemu-system-x86_64")
            .args(["-machine", machine, "-m", "128M", "-display", "none", "-no-reboot"])
            .arg("-drive")
            .arg(format!("if=pflash,format=raw,readonly=on,file={}", ovmf::OVMF_CODE))
            .arg("-drive")
            .arg(format!("if=pflash,format=raw,file={}", vars.display()))
            .arg("-drive")
            .arg(format!("format=raw,file={}", disk.display()))
            .args(["-serial", "stdio"])
            .arg("-qmp")
            .arg(format!("unix:{},server=on,wait=off", socket.display()))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("failed to start qemu-system-x86_64");

        let serial = Arc::new(Mutex::new(Vec::new()));
        let mut stdout = child.stdout.take().unwrap();
        let sink = Arc::clone(&serial);
        thread::spawn(move || {
            let mut chunk = [0u8; 4096];
            while let Ok(count) = stdout.read(&mut chunk) {
                if count == 0 {
                    break;
                }
                // Serial lines end in `\r\n` (the shell writes `\n`); kept as `\n` only, so the
                // expected text reads the way the shell's own tests write it.
                sink.lock().unwrap().extend(chunk[..count].iter().filter(|&&b| b != b'\r'));
            }
        });

        // The socket appears once QEMU has parsed its arguments.
        let started = Instant::now();
        let qmp = loop {
            match UnixStream::connect(&socket) {
                Ok(stream) => break stream,
                Err(e) if started.elapsed() < Duration::from_secs(10) => {
                    if let Ok(Some(status)) = child.try_wait() {
                        panic!("qemu ({machine}) exited before its QMP socket was up: {status}");
                    }
                    let _ = e;
                    thread::sleep(Duration::from_millis(50));
                }
                Err(e) => panic!("no QMP socket from qemu ({machine}): {e}"),
            }
        };
        qmp.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let qmp_reader = BufReader::new(qmp.try_clone().unwrap());
        let mut vm = Vm { machine, child, serial, seen: 0, qmp, qmp_reader, socket, dir };
        // A greeting, then commands are refused until capabilities are negotiated.
        vm.qmp_line();
        vm.qmp_command(r#"{"execute": "qmp_capabilities"}"#);
        vm
    }

    fn qmp_line(&mut self) -> String {
        let mut line = String::new();
        self.qmp_reader
            .read_line(&mut line)
            .unwrap_or_else(|e| panic!("qemu ({}) QMP: {e}", self.machine));
        line
    }

    /// Sends one QMP command and waits for its answer, skipping the asynchronous events QEMU
    /// may send in between.
    fn qmp_command(&mut self, json: &str) {
        writeln!(self.qmp, "{json}").unwrap();
        loop {
            let line = self.qmp_line();
            if line.contains("\"return\"") {
                return;
            }
            if line.contains("\"error\"") || line.is_empty() {
                panic!("qemu ({}) refused {json}: {line:?}", self.machine);
            }
        }
    }

    /// Types `text` on the emulated keyboard, one `send-key` per character.
    fn type_text(&mut self, text: &str) {
        for c in text.chars() {
            let keys = qcodes(c)
                .iter()
                .map(|code| format!(r#"{{"type": "qcode", "data": "{code}"}}"#))
                .collect::<Vec<_>>()
                .join(", ");
            self.qmp_command(&format!(
                r#"{{"execute": "send-key", "arguments": {{"keys": [{keys}], "hold-time": {KEY_HOLD_MS}}}}}"#
            ));
        }
    }

    /// Waits until `needle` appears in serial output after what earlier waits consumed, and
    /// returns the output up to and including it. Fails at the deadline, or if QEMU exits,
    /// with everything serial has shown.
    fn wait_for(&mut self, needle: &str, deadline: Duration) -> String {
        let started = Instant::now();
        loop {
            {
                let serial = self.serial.lock().unwrap();
                let fresh = String::from_utf8_lossy(&serial[self.seen..]).into_owned();
                if let Some(at) = fresh.find(needle) {
                    let end = at + needle.len();
                    // `at`/`end` index the lossy copy; map back by its byte length, which is
                    // the same where nothing was replaced (the kernel writes ASCII).
                    self.seen += end.min(serial.len() - self.seen);
                    return fresh[..end].to_string();
                }
            }
            let exited = self.child.try_wait().unwrap();
            if exited.is_some() || started.elapsed() > deadline {
                let serial = self.serial.lock().unwrap();
                panic!(
                    "qemu ({}): {} waiting for {needle:?}; serial output so far:\n{}",
                    self.machine,
                    match exited {
                        Some(status) => format!("exited ({status})"),
                        None => format!("nothing after {:?}", deadline),
                    },
                    String::from_utf8_lossy(&serial)
                );
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// Types a command line and returns what the shell printed for it, up to and including
    /// the next prompt.
    fn run(&mut self, line: &str) -> String {
        self.type_text(line);
        self.type_text("\n");
        self.wait_for(&format!("{line}\n"), COMMAND_DEADLINE);
        self.wait_for(PROMPT, COMMAND_DEADLINE)
    }

    /// The colours on the screen now, with how many pixels have each.
    fn screen_colors(&mut self) -> HashMap<[u8; 3], usize> {
        let file = self.dir.join("screen.ppm");
        self.qmp_command(&format!(
            r#"{{"execute": "screendump", "arguments": {{"filename": "{}"}}}}"#,
            file.display()
        ));
        // `P6`, the size and the largest value on three lines, then R, G, B bytes.
        let dump = fs::read(&file).expect("reading the screen dump");
        let mut parts = dump.splitn(4, |&byte| byte == b'\n');
        assert_eq!(parts.next(), Some(&b"P6"[..]), "not a PPM file");
        let (_size, max) = (parts.next(), parts.next());
        assert_eq!(max, Some(&b"255"[..]), "not one byte per channel");
        let mut colors = HashMap::new();
        for pixel in parts.next().expect("no pixels").chunks_exact(3) {
            *colors.entry([pixel[0], pixel[1], pixel[2]]).or_insert(0) += 1;
        }
        colors
    }
}

/// `text` as the console shows it, without its colour sequences.
fn visible(text: &str) -> String {
    let mut parser = Parser::new();
    text.chars()
        .filter_map(|c| match parser.feed(c) {
            Action::Draw(c) => Some(c),
            _ => None,
        })
        .collect()
}

impl Drop for Vm {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_file(&self.socket);
    }
}

/// The QEMU key codes (`QKeyCode`) that type `c` on a US layout. Just what the script types.
fn qcodes(c: char) -> Vec<&'static str> {
    const LETTERS: [&str; 26] = [
        "a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "m", "n", "o", "p", "q", "r", "s", "t", "u",
        "v", "w", "x", "y", "z",
    ];
    const DIGITS: [&str; 10] = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"];
    match c {
        'a'..='z' => vec![LETTERS[c as usize - 'a' as usize]],
        'A'..='Z' => vec!["shift", LETTERS[c as usize - 'A' as usize]],
        '0'..='9' => vec![DIGITS[c as usize - '0' as usize]],
        ' ' => vec!["spc"],
        '\n' => vec!["ret"],
        '-' => vec!["minus"],
        '.' => vec!["dot"],
        '!' => vec!["shift", "1"],
        _ => panic!("no key for {c:?} in this test's table"),
    }
}

/// The whole session: boot to the prompt, run each built-in that only reads, then `exit 3`,
/// after which the supervisor must bring up a new shell.
fn shell_session(machine: &'static str) {
    let mut vm = Vm::boot(machine);
    vm.wait_for(PROMPT, BOOT_DEADLINE);

    // Typed through the real keyboard path, Shift included, and echoed back.
    let echo = vm.run("echo Typed by QEMU!");
    assert_eq!(echo, "Typed by QEMU!\nseal> ", "{machine}: echo");

    let help = vm.run("help");
    assert!(help.starts_with("built-in commands:\n"), "{machine}: help: {help:?}");
    for command in ["help", "echo [args]", "uptime", "fetch", "ps", "kill <id>", "hangman [n]", "exit [code]"] {
        assert!(help.contains(&format!("  {command}")), "{machine}: help lacks {command}: {help:?}");
    }

    // Values that change between runs are checked by shape.
    let uptime = vm.run("uptime");
    let seconds = uptime
        .strip_prefix("up ")
        .and_then(|rest| rest.strip_suffix(" s\nseal> "))
        .and_then(|value| value.parse::<f64>().ok())
        .unwrap_or_else(|| panic!("{machine}: uptime: {uptime:?}"));
    assert!(seconds > 0.0, "{machine}: uptime {seconds}");

    let fetch = visible(&vm.run("fetch"));
    for field in ["OS         seal_os x86_64", "Kernel     seal_os 0.1.0", "CPU        ", "Memory     ", "Heap       "] {
        assert!(fetch.contains(field), "{machine}: fetch lacks {field:?}: {fetch}");
    }
    // `kernel_main` runs nothing but the idle task and the shell.
    assert!(fetch.contains("Tasks      2 / 8"), "{machine}: fetch task count: {fetch}");

    // Cyan logo, yellow labels, in the right byte order: with red and blue swapped, each would
    // come out as a colour that nothing on this screen has.
    let colors = vm.screen_colors();
    for code in [33, 36] {
        let Color { r, g, b } = from_ansi(code).unwrap();
        let count = |pixel: [u8; 3]| colors.get(&pixel).copied().unwrap_or(0);
        // Any at all: the logo's thin strokes cover only about twenty pixels completely.
        assert!(count([r, g, b]) > 0, "{machine}: nothing on screen in colour {code} after fetch");
        assert_eq!(count([b, g, r]), 0, "{machine}: colour {code} drawn with red and blue swapped");
    }

    let ps = vm.run("ps");
    let mut rows = ps.lines();
    assert_eq!(rows.next(), Some("  ID  KIND    STATE       TICKS  NAME"), "{machine}: ps: {ps}");
    let shell: Vec<&str> = rows.next().unwrap_or("").split_whitespace().collect();
    let idle: Vec<&str> = rows.next().unwrap_or("").split_whitespace().collect();
    assert!(shell.len() == 5 && shell[1..3] == ["user", "running"] && shell[4] == "shell", "{machine}: ps: {ps}");
    assert!(idle.len() == 5 && idle[1..3] == ["kernel", "ready"] && idle[4] == "idle", "{machine}: ps: {ps}");
    assert_eq!(rows.next(), Some(PROMPT), "{machine}: ps listed more tasks: {ps}");

    // The supervisor reports the exit (on serial too) and starts a new shell.
    vm.type_text("exit 3\n");
    vm.wait_for("shell exited with 3; restarting it", COMMAND_DEADLINE);
    vm.wait_for(PROMPT, COMMAND_DEADLINE);
    let echo = vm.run("echo back");
    assert_eq!(echo, "back\nseal> ", "{machine}: the restarted shell");
}

/// QEMU's default machine (i440FX), what `cargo run` and the kernel tests boot.
#[test]
fn shell_session_on_pc() {
    shell_session("pc");
}

/// Q35, the chipset of the demo VM (README "Running in your own VM").
#[test]
fn shell_session_on_q35() {
    shell_session("q35");
}
