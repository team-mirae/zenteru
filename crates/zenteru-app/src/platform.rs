//! macOS glue that isn't windowing: pasteboard, the current keyboard input
//! source, notifications, resource paths and Python discovery.

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::process::Command;

use objc2::rc::Retained;
use objc2_app_kit::{NSPasteboard, NSPasteboardTypeFileURL, NSPasteboardTypePNG, NSPasteboardTypeString, NSPasteboardTypeTIFF};
use objc2_core_foundation::CFString;
use objc2_foundation::{NSString, NSURL};

use zenteru_term::base64;
use zenteru_term::json::Json;

pub fn pasteboard() -> Retained<NSPasteboard> {
    NSPasteboard::generalPasteboard()
}

pub fn clipboard_text() -> Option<String> {
    let pb = pasteboard();
    unsafe { pb.stringForType(NSPasteboardTypeString) }.map(|s| s.to_string())
}

pub fn set_clipboard_text(s: &str) {
    let pb = pasteboard();
    pb.clearContents();
    unsafe { pb.setString_forType(&NSString::from_str(s), NSPasteboardTypeString) };
}

/// Files and image data on a pasteboard, as drop-handler items
/// (`{kind:"file", path}` / `{kind:"data", uti, name, base64}`).
pub fn pasteboard_items(pb: &NSPasteboard) -> Vec<Json> {
    let mut items = Vec::new();
    if let Some(list) = pb.pasteboardItems() {
        for item in list.iter() {
            if let Some(url) = unsafe { item.stringForType(NSPasteboardTypeFileURL) } {
                if let Some(u) = NSURL::URLWithString(&url) {
                    if let Some(p) = u.path() {
                        items.push(Json::obj().with("kind", "file").with("path", p.to_string()));
                        continue;
                    }
                }
            }
            for (ty, uti, ext) in [
                (unsafe { NSPasteboardTypePNG }, "public.png", "png"),
                (unsafe { NSPasteboardTypeTIFF }, "public.tiff", "tiff"),
            ] {
                if let Some(data) = item.dataForType(ty) {
                    let bytes = data.to_vec();
                    items.push(
                        Json::obj()
                            .with("kind", "data")
                            .with("uti", uti)
                            .with("name", format!("clipboard.{ext}"))
                            .with("base64", base64::encode(&bytes)),
                    );
                    break;
                }
            }
        }
    }
    items
}

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn TISCopyCurrentKeyboardInputSource() -> *const c_void;
    fn TISGetInputSourceProperty(src: *const c_void, key: *const c_void) -> *const c_void;
    static kTISPropertyInputSourceID: *const c_void;
}

unsafe extern "C" {
    fn CFRelease(p: *const c_void);
}

/// e.g. `com.apple.keylayout.ABC`, `me.sjun.inputmethod.JISKorean.2Set`.
pub fn input_source_id() -> String {
    unsafe {
        let src = TISCopyCurrentKeyboardInputSource();
        if src.is_null() {
            return String::new();
        }
        let v = TISGetInputSourceProperty(src, kTISPropertyInputSourceID);
        let s = if v.is_null() { String::new() } else { (*(v as *const CFString)).to_string() };
        CFRelease(src);
        s
    }
}

pub fn notify(title: &str, body: &str) {
    let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    let script = format!("display notification \"{}\" with title \"{}\"", esc(body), esc(if title.is_empty() { "zenteru" } else { title }));
    let mut cmd = Command::new("/usr/bin/osascript");
    cmd.arg("-e").arg(script);
    run_detached(cmd);
}

/// Run a program nobody waits for the result of. A thread starts it and
/// waits for it: a child that is never waited for stays a zombie until
/// zenteru quits, and starting one is a millisecond the main thread
/// doesn't have to spend.
pub fn run_detached(mut cmd: Command) {
    let _ = std::thread::Builder::new().name("detached".into()).spawn(move || {
        let _ = cmd.status();
    });
}

/// The macOS version, as `sw_vers -productVersion` prints it ("15.2").
pub fn os_version() -> Option<String> {
    unsafe extern "C" {
        fn sysctlbyname(name: *const std::ffi::c_char, oldp: *mut c_void, oldlenp: *mut usize, newp: *const c_void, newlen: usize) -> i32;
    }
    let mut buf = [0u8; 64];
    let mut len = buf.len();
    let r = unsafe { sysctlbyname(c"kern.osproductversion".as_ptr(), buf.as_mut_ptr().cast(), &mut len, std::ptr::null(), 0) };
    if r != 0 {
        return None;
    }
    let s = String::from_utf8_lossy(&buf[..len.min(buf.len())]).trim_end_matches('\0').trim().to_string();
    (!s.is_empty()).then_some(s)
}

/// This Mac's host name, as `hostname` prints it (`mini.local`).
pub fn hostname() -> Option<String> {
    unsafe extern "C" {
        fn gethostname(name: *mut std::ffi::c_char, len: usize) -> i32;
    }
    let mut buf = [0u8; 256];
    if unsafe { gethostname(buf.as_mut_ptr().cast(), buf.len() - 1) } != 0 {
        return None;
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    let s = String::from_utf8_lossy(&buf[..end]).trim().to_string();
    (!s.is_empty()).then_some(s)
}

/// Where `plugins/`, `python/` and `shell/` live: the app bundle's
/// Resources, or the source tree when run with `cargo run` (VS Code,
/// RustRover, …). `ZENTERU_RESOURCES` overrides.
pub fn resources_dir() -> PathBuf {
    if let Ok(p) = std::env::var("ZENTERU_RESOURCES") {
        return PathBuf::from(p);
    }
    // Resolve symlinks (~/.local/bin/zenteru → …/zenteru.app/Contents/MacOS/zenteru).
    if let Ok(exe) = std::env::current_exe().and_then(|e| e.canonicalize()) {
        if let Some(res) = exe.parent().and_then(Path::parent).map(|c| c.join("Resources")) {
            if res.join("plugins").is_dir() {
                return res;
            }
        }
    }
    // crates/zenteru-app → workspace root.
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap_or_else(|_| PathBuf::from("."))
}

/// Per-user runtime dir: `$TMPDIR/zenteru-$UID` (0700), holding the API
/// socket and cookie.
pub fn runtime_dir() -> PathBuf {
    unsafe extern "C" {
        fn getuid() -> u32;
    }
    std::env::temp_dir().join(format!("zenteru-{}", unsafe { getuid() }))
}

pub fn support_dir() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    PathBuf::from(home).join("Library/Application Support/zenteru")
}

pub fn cache_dir() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    PathBuf::from(home).join("Library/Caches/zenteru")
}

pub fn log_dir() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    PathBuf::from(home).join("Library/Logs/zenteru")
}

/// A Python 3.11+ for plugins. GUI apps get a minimal PATH, so look in the
/// usual places before trusting `python3` on PATH.
pub fn find_python() -> Option<PathBuf> {
    let mut cands: Vec<PathBuf> = Vec::new();
    if let Ok(p) = std::env::var("ZENTERU_PYTHON") {
        cands.push(p.into());
    }
    for p in ["/opt/homebrew/bin/python3", "/usr/local/bin/python3"] {
        cands.push(p.into());
    }
    if let Ok(path) = std::env::var("PATH") {
        cands.extend(path.split(':').map(|d| Path::new(d).join("python3")));
    }
    cands.push("/usr/bin/python3".into());
    cands.into_iter().find(|p| {
        p.exists()
            && Command::new(p)
                .args(["-c", "import sys; sys.exit(0 if sys.version_info >= (3, 11) else 1)"])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
    })
}

/// The enclosing `.app` bundle of the running binary, if any.
pub fn app_bundle() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    let bundle = exe.parent()?.parent()?.parent()?;
    (bundle.extension().is_some_and(|e| e == "app")).then(|| bundle.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn printed(program: &str, args: &[&str]) -> String {
        let out = Command::new(program).args(args).output().unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    #[test]
    fn a_detached_program_is_reaped() {
        let dir = std::env::temp_dir().join(format!("zt-detached-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let note = dir.join("pid");
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c").arg("echo $$ > \"$0\"").arg(&note);
        run_detached(cmd);
        unsafe extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }
        // Signal 0 reaches a zombie too: it fails only once the program
        // has ended and been waited for.
        let reaped = (0..500).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(10));
            let pid = std::fs::read_to_string(&note).ok().and_then(|s| s.trim().parse::<i32>().ok());
            pid.is_some_and(|pid| {
                let alive = unsafe { kill(pid, 0) };
                alive != 0
            })
        });
        assert!(reaped, "the program was left a zombie");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn version_and_host_name_match_the_commands() {
        assert_eq!(os_version().unwrap(), printed("/usr/bin/sw_vers", &["-productVersion"]));
        assert_eq!(hostname().unwrap(), printed("/bin/hostname", &[]));
    }
}
