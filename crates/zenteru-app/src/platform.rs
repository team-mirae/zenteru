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
    spawn_detached(Command::new("/usr/bin/osascript").arg("-e").arg(script));
}

/// Start a helper (osascript, open) without waiting for it here, and wait
/// for it on a thread of its own: a child that is spawned and let go of is
/// never reaped, and stays a zombie until zenteru quits (one for every
/// notification a program in a tab sends). Returns its pid.
pub fn spawn_detached(cmd: &mut Command) -> Option<u32> {
    let mut child = cmd.spawn().ok()?;
    let pid = child.id();
    let _ = std::thread::Builder::new().name("reap".into()).stack_size(128 << 10).spawn(move || {
        let _ = child.wait();
    });
    Some(pid)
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
/// socket and cookie and the per-session files. It is only ever a
/// directory of our own (`zenteru_term::api::claim_dir`): when someone
/// else got to that path first, a fresh one next to it; when `$TMPDIR` is
/// unset, not absolute or open to tampering, the temporary directory macOS
/// keeps for this user, then /tmp. `None`: nowhere to put one.
pub fn runtime_dir() -> Option<PathBuf> {
    unsafe extern "C" {
        fn getuid() -> u32;
    }
    let name = format!("zenteru-{}", unsafe { getuid() });
    let mut roots: Vec<PathBuf> = std::env::var_os("TMPDIR").map(PathBuf::from).filter(|t| t.is_absolute()).into_iter().collect();
    roots.extend(user_temp_dir());
    roots.push("/tmp".into());
    for root in roots {
        match zenteru_term::api::claim_dir(&root, &name) {
            Ok(dir) => {
                if dir != root.join(&name) {
                    eprintln!("zenteru: {} is not ours; using {}", root.join(&name).display(), dir.display());
                }
                return Some(dir);
            }
            Err(e) => eprintln!("zenteru: no runtime dir in {}: {e}", root.display()),
        }
    }
    None
}

/// The per-user temporary directory of macOS (`getconf DARWIN_USER_TEMP_DIR`).
fn user_temp_dir() -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    unsafe extern "C" {
        fn confstr(name: i32, buf: *mut u8, len: usize) -> usize;
    }
    const CS_DARWIN_USER_TEMP_DIR: i32 = 65537;
    let mut buf = vec![0u8; 1024];
    // SAFETY: confstr writes at most `len` bytes (NUL included) into `buf`.
    let n = unsafe { confstr(CS_DARWIN_USER_TEMP_DIR, buf.as_mut_ptr(), buf.len()) };
    (n > 1 && n <= buf.len()).then(|| {
        buf.truncate(n - 1);
        PathBuf::from(std::ffi::OsString::from_vec(buf))
    })
}

/// The home directory: `$HOME` when it is an absolute path, else the
/// account's own. Plugins, settings and Python's bytecode cache are loaded
/// from under it, so it is never a place others can write to (/tmp) or one
/// that depends on where the app was started (a relative path).
fn home_dir() -> PathBuf {
    home_from(std::env::var_os("HOME"), || Some(PathBuf::from(objc2_foundation::NSHomeDirectory().to_string())))
}

fn home_from(env: Option<std::ffi::OsString>, account: impl FnOnce() -> Option<PathBuf>) -> PathBuf {
    let absolute = |p: &PathBuf| p.is_absolute();
    // Nothing usable at all: a directory nobody can write to.
    env.map(PathBuf::from).filter(absolute).or_else(|| account().filter(absolute)).unwrap_or_else(|| PathBuf::from("/var/empty"))
}

pub fn support_dir() -> PathBuf {
    home_dir().join("Library/Application Support/zenteru")
}

pub fn cache_dir() -> PathBuf {
    home_dir().join("Library/Caches/zenteru")
}

pub fn log_dir() -> PathBuf {
    home_dir().join("Library/Logs/zenteru")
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
        cands.extend(path_dirs(&path).map(|d| d.join("python3")));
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

/// The directories of a `PATH` that are absolute. An empty or relative
/// entry means the working directory, and each candidate found is run
/// (to ask its version): not whatever `python3` lies where the app was
/// started.
fn path_dirs(path: &str) -> impl Iterator<Item = &Path> {
    path.split(':').map(Path::new).filter(|d| d.is_absolute())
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

    #[test]
    fn home_is_never_shared_or_relative() {
        let account = || Some(PathBuf::from("/Users/account"));
        assert_eq!(home_from(Some("/Users/me".into()), account), Path::new("/Users/me"));
        // Unset, empty or relative: the account's home, not /tmp or the cwd.
        assert_eq!(home_from(None, account), Path::new("/Users/account"));
        assert_eq!(home_from(Some("".into()), account), Path::new("/Users/account"));
        assert_eq!(home_from(Some("somewhere/else".into()), account), Path::new("/Users/account"));
        assert_eq!(home_from(None, || None), Path::new("/var/empty"));
        assert_eq!(home_from(None, || Some("".into())), Path::new("/var/empty"));
        // What the app uses on this machine is absolute too.
        assert!(support_dir().is_absolute() && log_dir().is_absolute() && cache_dir().is_absolute());
    }

    #[test]
    fn python_is_not_looked_for_in_the_working_directory() {
        let dirs: Vec<&Path> = path_dirs("/opt/homebrew/bin::.:bin:../x:/usr/bin:").collect();
        assert_eq!(dirs, [Path::new("/opt/homebrew/bin"), Path::new("/usr/bin")]);
    }

    #[test]
    fn a_helper_nobody_waits_for_is_still_reaped() {
        unsafe extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }
        let pid = spawn_detached(&mut Command::new("/usr/bin/true")).unwrap() as i32;
        // kill(pid, 0) answers for a zombie too; only a reaped child is gone.
        let gone = (0..200).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(10));
            (unsafe { kill(pid, 0) }) != 0
        });
        assert!(gone, "pid {pid} is still there (a zombie)");
    }
}
