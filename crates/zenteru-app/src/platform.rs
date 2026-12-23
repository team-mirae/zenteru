//! macOS glue that isn't windowing: pasteboard, the current keyboard input
//! source, notifications, resource paths and Python discovery.

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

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
    fn TISSelectInputSource(src: *const c_void) -> i32;
    static kTISPropertyInputSourceID: *const c_void;
}

unsafe extern "C" {
    fn CFRelease(p: *const c_void);
}

/// A keyboard layout or input method, as the input menu lists them.
pub struct InputSource(*const c_void);

impl InputSource {
    /// The one that is selected now.
    pub fn current() -> Option<InputSource> {
        let src = unsafe { TISCopyCurrentKeyboardInputSource() };
        (!src.is_null()).then_some(InputSource(src))
    }

    /// e.g. `com.apple.keylayout.ABC`, `me.sjun.inputmethod.JISKorean.2Set`.
    pub fn id(&self) -> String {
        unsafe {
            let v = TISGetInputSourceProperty(self.0, kTISPropertyInputSourceID);
            if v.is_null() { String::new() } else { (*(v as *const CFString)).to_string() }
        }
    }

    pub fn select(&self) {
        unsafe { TISSelectInputSource(self.0) };
    }
}

impl Drop for InputSource {
    fn drop(&mut self) {
        unsafe { CFRelease(self.0) };
    }
}

pub fn input_source_id() -> String {
    InputSource::current().map(|s| s.id()).unwrap_or_default()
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
    let s = zenteru_term::pty::hostname().trim().to_string();
    (!s.is_empty()).then_some(s)
}

/// Notifications that terminal output asks for (OSC 9, OSC 777) start a
/// process each, and any program can ask. A tab gets a few at once, then
/// one every few seconds; what comes faster is dropped.
pub struct NotifyGate {
    tokens: f64,
    at: Instant,
}

impl NotifyGate {
    const BURST: f64 = 3.0;
    const EVERY: Duration = Duration::from_secs(5);

    pub fn new(now: Instant) -> NotifyGate {
        NotifyGate { tokens: Self::BURST, at: now }
    }

    /// May a notification go out at `now`?
    pub fn allow(&mut self, now: Instant) -> bool {
        let earned = now.saturating_duration_since(self.at).as_secs_f64() / Self::EVERY.as_secs_f64();
        self.tokens = (self.tokens + earned).min(Self::BURST);
        self.at = now;
        if self.tokens < 1.0 {
            return false;
        }
        self.tokens -= 1.0;
        true
    }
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

    #[test]
    fn output_notifications_are_rate_limited() {
        let t0 = Instant::now();
        let mut g = NotifyGate::new(t0);
        // A flood of OSC 9 gets a burst through, not a process each.
        assert_eq!((0..100_000).filter(|_| g.allow(t0)).count(), 3);
        // Then one every five seconds.
        assert!(!g.allow(t0 + Duration::from_secs(4)));
        assert!(g.allow(t0 + Duration::from_secs(5)));
        assert!(!g.allow(t0 + Duration::from_secs(5)));
        // A quiet tab has its burst back, and no more than that.
        let later = t0 + Duration::from_secs(3600);
        assert_eq!((0..100).filter(|_| g.allow(later)).count(), 3);
    }
}
