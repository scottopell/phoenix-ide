//! A bounded backtrace for the panic hooks (REQ-DEPLOY-006B).
//!
//! The hooks run while a thread panics, where a second panic aborts the process.
//! Frame addresses go into a fixed array. Names are added when this binary has
//! them, through a writer that stops at its limit.

use std::ffi::c_void;
use std::fmt::{self, Write as _};

const FRAMES: usize = 64;
const NAMES_BYTES: usize = 12 * 1024;
pub(super) const MESSAGE_BYTES: usize = 4 * 1024;

/// Text that stops growing at its limit, on a character boundary.
pub(super) struct Bounded {
    text: String,
    limit: usize,
}

impl Bounded {
    pub(super) fn of(limit: usize, value: &dyn fmt::Display) -> String {
        let mut bounded = Self {
            text: String::new(),
            limit,
        };
        let _ = write!(bounded, "{value}");
        bounded.text
    }
}

impl fmt::Write for Bounded {
    fn write_str(&mut self, part: &str) -> fmt::Result {
        let room = self.limit.saturating_sub(self.text.len());
        if part.len() <= room {
            self.text.push_str(part);
            return Ok(());
        }
        let end = (0..=room).rev().find(|end| part.is_char_boundary(*end));
        self.text
            .push_str(part.get(..end.unwrap_or(0)).unwrap_or(""));
        Err(fmt::Error)
    }
}

struct Frames {
    addresses: [usize; FRAMES],
    count: usize,
    /// The stack went on after the array was full.
    more: bool,
}

type Visit = extern "C" fn(*mut c_void, *mut c_void) -> i32;

unsafe extern "C" {
    fn _Unwind_Backtrace(trace: Visit, argument: *mut c_void) -> i32;
    fn _Unwind_GetIP(context: *mut c_void) -> usize;
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn _dyld_get_image_header(index: u32) -> *const c_void;
}

extern "C" fn visit(context: *mut c_void, argument: *mut c_void) -> i32 {
    const CONTINUE: i32 = 0;
    const STOP: i32 = 5;
    // SAFETY: `walk` passes a live `Frames`, and the unwinder a live context, for
    // the duration of this call only.
    let (frames, address) = unsafe { (&mut *argument.cast::<Frames>(), _Unwind_GetIP(context)) };
    if let Some(slot) = frames.addresses.get_mut(frames.count) {
        *slot = address;
        frames.count += 1;
        CONTINUE
    } else {
        frames.more = true;
        STOP
    }
}

fn walk() -> Frames {
    let mut frames = Frames {
        addresses: [0; FRAMES],
        count: 0,
        more: false,
    };
    // SAFETY: `visit` neither unwinds nor keeps the pointer.
    unsafe { _Unwind_Backtrace(visit, (&raw mut frames).cast()) };
    frames
}

/// Where this executable was loaded, and what identifies its exact link.
struct Image {
    base: usize,
    id: Option<[u8; 16]>,
}

#[cfg(target_os = "macos")]
fn image() -> Option<Image> {
    const MAGIC: u32 = 0xfeed_facf;
    const LC_UUID: u32 = 0x1b;
    const HEADER: usize = 32;
    // SAFETY: image 0 is the main executable, mapped for the process's lifetime.
    // Its load commands are inside `sizeofcmds` bytes after the header, and every
    // read below is checked against that size.
    unsafe {
        let base = _dyld_get_image_header(0) as usize;
        if base == 0 || (base as *const u32).read_unaligned() != MAGIC {
            return None;
        }
        let count = ((base + 16) as *const u32).read_unaligned();
        let size = ((base + 20) as *const u32).read_unaligned() as usize;
        let mut offset = 0_usize;
        let mut id = None;
        for _ in 0..count {
            if offset + 8 > size {
                break;
            }
            let command = ((base + HEADER + offset) as *const u32).read_unaligned();
            let length = ((base + HEADER + offset + 4) as *const u32).read_unaligned() as usize;
            if command == LC_UUID && length >= 24 && offset + 24 <= size {
                id = Some(((base + HEADER + offset + 8) as *const [u8; 16]).read_unaligned());
                break;
            }
            if length < 8 {
                break;
            }
            offset = offset.saturating_add(length);
        }
        Some(Image { base, id })
    }
}

#[cfg(target_os = "linux")]
fn image() -> Option<Image> {
    // The program headers follow the ELF header in every executable we link.
    const PROGRAM_HEADERS: usize = 64;
    // SAFETY: reads the auxiliary vector of this process.
    let headers = usize::try_from(unsafe { libc::getauxval(libc::AT_PHDR) }).ok()?;
    let base = headers.checked_sub(PROGRAM_HEADERS)?;
    (headers != 0).then_some(Image { base, id: None })
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn image() -> Option<Image> {
    None
}

/// Whether most frames have a name. A stripped executable still resolves each of its
/// addresses, on macOS to the symbol of its own header, and has system frames that
/// do have one.
fn has_names(backtrace: &str) -> bool {
    let mut named = 0_usize;
    let mut unnamed = 0_usize;
    for line in backtrace.lines() {
        let Some((number, name)) = line.split_once(": ") else {
            continue;
        };
        if number.trim().parse::<u32>().is_err() {
            continue;
        }
        match name.trim() {
            "" | "<unknown>" | "__mh_execute_header" | "_mh_execute_header" => unnamed += 1,
            _ => named += 1,
        }
    }
    named > unnamed
}

/// Where the thread was: written before anything is resolved.
pub(super) struct Trace {
    pub(super) addresses: String,
    deep: bool,
}

impl Trace {
    /// Addresses with what is needed to name them later.
    pub(super) fn capture() -> Self {
        let frames = walk();
        let mut text = String::with_capacity(FRAMES * 22 + 256);
        let _ = write!(
            text,
            "build {} {}",
            env!("CARGO_PKG_VERSION"),
            env!("PHOENIX_GIT_SHA")
        );
        if let Some(image) = image() {
            let _ = write!(text, " base {:#x}", image.base);
            if let Some(id) = image.id {
                let _ = write!(text, " uuid {}", uuid::Uuid::from_bytes(id));
            }
        }
        text.push_str("\nframes");
        for address in frames.addresses.iter().take(frames.count) {
            let _ = write!(text, " {address:#x}");
        }
        if frames.more {
            text.push_str(" ...");
        }
        Self {
            addresses: text,
            deep: frames.more,
        }
    }

    /// Function names, or why there are none. This can be slow: a local build
    /// resolves them from its debug information.
    pub(super) fn names(&self) -> String {
        #[cfg(test)]
        tests::before_names();
        if self.deep {
            // Capturing names stores every frame of the stack.
            return "names omitted: deep stack".to_owned();
        }
        names(&std::backtrace::Backtrace::force_capture())
    }
}

fn names(backtrace: &dyn fmt::Display) -> String {
    let names = Bounded::of(NAMES_BYTES, backtrace);
    if has_names(&names) {
        names
    } else {
        "names unavailable in this binary".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Endless;
    impl fmt::Display for Endless {
        fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
            loop {
                out.write_str("more ")?;
            }
        }
    }

    #[test]
    fn text_stops_at_its_limit_on_a_character_boundary() {
        assert_eq!(Bounded::of(5, &"abc"), "abc");
        assert_eq!(Bounded::of(3, &"abc"), "abc");
        assert_eq!(Bounded::of(2, &"abc"), "ab");
        assert_eq!(Bounded::of(0, &"abc"), "");
        assert_eq!(Bounded::of(2, &"aé"), "a");
        assert_eq!(Bounded::of(4, &"aéé"), "aé");
        for limit in 0..8 {
            let text = Bounded::of(limit, &"aéé€");
            assert!(text.len() <= limit && "aéé€".starts_with(&text));
        }
        assert_eq!(Bounded::of(12, &Endless), "more more mo");
    }

    #[test]
    fn names_stop_at_their_limit() {
        let long = format!("   0: {}\n", "n".repeat(2 * NAMES_BYTES));
        let text = names(&long);
        assert_eq!(text.len(), NAMES_BYTES);
        assert!(text.starts_with("   0: nnn"));
    }

    #[test]
    fn a_stripped_executable_has_no_names() {
        let stripped = "   0: __mh_execute_header\n   1: __mh_execute_header\n";
        assert!(!has_names(stripped));
        assert!(!has_names("   0: <unknown>\n   1: <unknown>\n"));
        assert!(!has_names("disabled backtrace: none"));
        assert!(!has_names(""));
        assert!(!has_names(&format!(
            "{stripped}   2: __pthread_cond_wait\n"
        )));
        assert!(has_names("   0: a::b\n   1: c::d\n   2: <unknown>\n"));
        assert!(has_names("   0: a::b\n             at src/lib.rs:3:1\n"));
    }

    #[inline(never)]
    fn at_depth(depth: usize) -> String {
        if depth == 0 {
            let trace = Trace::capture();
            return format!("{}\n{}", trace.addresses, trace.names());
        }
        std::hint::black_box(at_depth(std::hint::black_box(depth - 1)))
    }

    #[test]
    fn a_deep_stack_keeps_the_innermost_frames_and_captures_no_names() {
        let text = at_depth(2_000);
        assert!(text.len() < 4 * 1024, "{}", text.len());
        assert!(text.contains("names omitted: deep stack"), "{text}");
        let line = text
            .lines()
            .find(|line| line.starts_with("frames"))
            .unwrap();
        assert_eq!(line.matches("0x").count(), FRAMES);
    }

    #[test]
    fn a_shallow_stack_has_addresses_inside_the_image_and_names() {
        let text = std::thread::spawn(|| {
            let trace = Trace::capture();
            format!("{}\n{}", trace.addresses, trace.names())
        })
        .join()
        .unwrap();
        assert!(text.len() <= NAMES_BYTES + 4 * 1024);
        assert!(text.starts_with(concat!("build ", env!("CARGO_PKG_VERSION"), " ")));
        let hex = |word: &str| usize::from_str_radix(word.trim_start_matches("0x"), 16).unwrap();
        let base = hex(text
            .split("base ")
            .nth(1)
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap());
        let frames: Vec<usize> = text
            .lines()
            .find(|line| line.starts_with("frames"))
            .unwrap()
            .split_whitespace()
            .filter(|word| word.starts_with("0x"))
            .map(hex)
            .collect();
        assert!(frames.len() > 2, "{text}");
        let here = Trace::capture as fn() -> Trace as usize;
        assert!(here > base);
        assert!(
            frames.iter().any(|frame| frame.abs_diff(here) < 64 * 1024),
            "{text}"
        );
        let unqualified_macos_symbol = cfg!(target_os = "macos")
            && text
                .lines()
                .zip(text.lines().skip(1))
                .any(|(frame, source)| {
                    frame
                        .trim()
                        .split_once(": ")
                        .is_some_and(|(_, symbol)| symbol == "names")
                        && source.trim_start().starts_with("at ")
                        && source.contains("/logging/backtrace.rs:")
                });
        assert!(
            text.contains("Trace::capture")
                || text.contains("Trace>::capture")
                || text.contains("Trace::names")
                || text.contains("Trace>::names")
                || unqualified_macos_symbol,
            "{text}"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_image_names_this_exact_link() {
        let id = uuid::Uuid::from_bytes(image().unwrap().id.unwrap());
        let output = std::process::Command::new("/usr/bin/dwarfdump")
            .arg("--uuid")
            .arg(std::env::current_exe().unwrap())
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stdout).to_lowercase();
        assert!(text.contains(&id.to_string()), "{id} {text}");
    }

    fn down(depth: usize) -> usize {
        assert!(std::hint::black_box(depth) > 0, "bottom");
        std::hint::black_box(down(depth - 1)) + 1
    }

    /// Holds the named child where names would be resolved.
    pub(super) fn before_names() {
        let kind = std::env::var_os("PHOENIX_TEST_PANICKING_CHILD");
        if kind.as_deref() == Some(std::ffi::OsStr::new("stuck")) {
            loop {
                std::thread::park();
            }
        }
        // Another failure is recorded while this panic's names are resolved.
        if kind.as_deref() == Some(std::ffi::OsStr::new("overtaken")) {
            let _ = crate::logging::record_fatal_diagnostic("a newer failure");
        }
    }

    #[test]
    fn names_do_not_replace_a_newer_fatal_record() {
        let dir = tempfile::tempdir().unwrap();
        let (log, fatal) = (dir.path().join("a.log"), dir.path().join("fatal"));
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "--nocapture",
                "logging::backtrace::tests::panicking_child",
            ])
            .env("PHOENIX_TEST_PANICKING_CHILD", "overtaken")
            .env("PHOENIX_LOG_FILE", &log)
            .env("PHOENIX_FATAL_LOG_FILE", &fatal)
            .env("PHOENIX_LOG_STDOUT", "false")
            .env("PHOENIX_TRACE_EXPORTER", "none")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            std::fs::read_to_string(&fatal).unwrap(),
            "fatal: a newer failure\n"
        );
        assert!(std::fs::read_to_string(&log)
            .unwrap()
            .contains("panic.names"));
    }

    #[test]
    fn what_is_known_is_written_before_names_are_resolved() {
        let dir = tempfile::tempdir().unwrap();
        let (log, fatal) = (dir.path().join("a.log"), dir.path().join("fatal"));
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "--nocapture",
                "logging::backtrace::tests::panicking_child",
            ])
            .env("PHOENIX_TEST_PANICKING_CHILD", "stuck")
            .env("PHOENIX_LOG_FILE", &log)
            .env("PHOENIX_FATAL_LOG_FILE", &fatal)
            .env("PHOENIX_LOG_STDOUT", "false")
            .env("PHOENIX_TRACE_EXPORTER", "none")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let deadline = phoenix_time::Instant::now() + std::time::Duration::from_secs(30);
        let written = |path: &std::path::Path| {
            std::fs::read_to_string(path)
                .is_ok_and(|text| text.contains("a plain panic") && text.contains("frames 0x"))
        };
        while !(written(&log) && written(&fatal)) && phoenix_time::Instant::now() < deadline {
            std::thread::yield_now();
        }
        let both = (written(&log), written(&fatal));
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(both, (true, true));
    }

    /// The process that `a_panic_is_recorded_...` starts. Does nothing otherwise.
    #[test]
    fn panicking_child() {
        let Some(kind) = std::env::var_os("PHOENIX_TEST_PANICKING_CHILD") else {
            return;
        };
        crate::logging::install_fatal_diagnostic_hook();
        let config = crate::logging::process_log_config()
            .clone()
            .prepare()
            .unwrap();
        let handles = crate::logging::init(&config).unwrap();
        let outcome = std::thread::spawn(move || {
            if kind == "long" {
                std::panic::panic_any("x".repeat(1024 * 1024));
            }
            if kind == "deep" {
                down(3_000);
            }
            if kind == "opaque" {
                std::panic::panic_any(7_u8);
            }
            panic!("a plain panic");
        })
        .join();
        assert!(outcome.is_err());
        drop(handles);
    }

    /// This test executable, or a copy without its symbols, as releases are.
    fn executable(kind: &str, directory: &std::path::Path) -> std::path::PathBuf {
        let this = std::env::current_exe().unwrap();
        if kind != "stripped" {
            return this;
        }
        let copy = directory.join("stripped");
        std::fs::copy(this, &copy).unwrap();
        let run = |program: &str, arguments: &[&str]| {
            let status = std::process::Command::new(program)
                .args(arguments)
                .arg(&copy)
                .status()
                .unwrap();
            assert!(status.success(), "{program}");
        };
        run("strip", &[]);
        #[cfg(target_os = "macos")]
        run("codesign", &["--force", "--sign", "-"]);
        copy
    }

    #[test]
    fn a_panic_is_recorded_in_the_log_and_in_the_fatal_record_within_bounds() {
        for (kind, says) in [
            ("plain", "a plain panic"),
            ("long", "xxxx"),
            ("deep", "names omitted: deep stack"),
            ("opaque", "Any"),
            ("stripped", "names unavailable in this binary"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (log, fatal) = (dir.path().join("a.log"), dir.path().join("fatal"));
            let output = std::process::Command::new(executable(kind, dir.path()))
                .args([
                    "--exact",
                    "--nocapture",
                    "logging::backtrace::tests::panicking_child",
                ])
                .env("PHOENIX_TEST_PANICKING_CHILD", kind)
                .env("PHOENIX_LOG_FILE", &log)
                .env("PHOENIX_FATAL_LOG_FILE", &fatal)
                .env("PHOENIX_LOG_STDOUT", "false")
                .env("PHOENIX_TRACE_EXPORTER", "none")
                .output()
                .unwrap();
            assert!(output.status.success(), "{kind}: {output:?}");
            let line = std::fs::read_to_string(&log)
                .unwrap()
                .lines()
                .find(|line| line.contains("panic.backtrace"))
                .unwrap_or_else(|| panic!("{kind}: no backtrace was logged"))
                .to_owned();
            let fields = serde_json::from_str::<serde_json::Value>(&line).unwrap();
            let logged = fields["fields"]["panic.backtrace"]
                .as_str()
                .unwrap()
                .to_owned();
            let recorded = std::fs::read_to_string(&fatal).unwrap();
            assert!(recorded.contains(&logged), "{kind}: {recorded}");
            assert!(
                line.contains(says) || recorded.contains(says),
                "{kind}: {line}"
            );
            assert!(logged.contains("\nframes 0x"), "{kind}: {logged}");
            let named = std::fs::read_to_string(&log)
                .unwrap()
                .lines()
                .find(|line| line.contains("panic.names"))
                .unwrap_or_else(|| panic!("{kind}: no names were logged"))
                .to_owned();
            let named = serde_json::from_str::<serde_json::Value>(&named).unwrap();
            let named = named["fields"]["panic.names"].as_str().unwrap();
            assert!(recorded.contains(named), "{kind}: {recorded}");
            if kind == "plain" {
                assert!(named.contains("panicking_child"), "{named}");
            }
            assert!(
                line.len() < 64 * 1024 && recorded.len() < 24 * 1024,
                "{kind}"
            );
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(stderr.contains("panicked at"), "{kind}: the chain was cut");
        }
    }
}
