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

unsafe extern "C" {
    fn getuid() -> u32;
    fn confstr(name: i32, buf: *mut std::ffi::c_char, len: usize) -> usize;
}

/// Make `dir` a folder of this user's that nobody else can enter: created
/// 0700 when it isn't there, and when it is, it must be a real folder (not
/// a link to one) that this user owns; then its mode is set to 0700.
pub fn private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return Err(e),
        _ => {}
    }
    let meta = std::fs::symlink_metadata(dir)?;
    if !meta.file_type().is_dir() {
        return Err(std::io::Error::other("a link or a file is in its place"));
    }
    if meta.uid() != unsafe { getuid() } {
        return Err(std::io::Error::other("it belongs to another user"));
    }
    if meta.mode() & 0o7777 != 0o700 {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// The temporary folder macOS keeps for this user alone
/// (`getconf DARWIN_USER_TEMP_DIR`), whatever `$TMPDIR` says.
fn user_temp_dir() -> Option<PathBuf> {
    const CS_DARWIN_USER_TEMP_DIR: i32 = 65537;
    let mut buf = [0u8; 1024];
    let n = unsafe { confstr(CS_DARWIN_USER_TEMP_DIR, buf.as_mut_ptr().cast(), buf.len()) };
    (1..=buf.len()).contains(&n).then(|| PathBuf::from(String::from_utf8_lossy(&buf[..n - 1]).into_owned()))
}

/// `name` in `tmp`, as a private folder; if it can't be made one there
/// (`tmp` is shared, like /tmp, and someone else got to the name first),
/// in `own` instead.
fn runtime_dir_in(tmp: &Path, own: Option<&Path>, name: &str) -> PathBuf {
    let dir = tmp.join(name);
    if let Err(e) = private_dir(&dir) {
        if let Some(alt) = own.map(|o| o.join(name)).filter(|alt| *alt != dir && private_dir(alt).is_ok()) {
            eprintln!("zenteru: not using {} ({e}); using {}", dir.display(), alt.display());
            return alt;
        }
        eprintln!("zenteru: {} is not private ({e})", dir.display());
    }
    dir
}

/// Per-user runtime dir: `$TMPDIR/zenteru-$UID` (0700), holding the API
/// socket and cookie and each tab's session folder, which its shell reads
/// commands from: it has to be this user's own, not one found under that
/// name (see `runtime_dir_in`).
pub fn runtime_dir() -> PathBuf {
    runtime_dir_in(&std::env::temp_dir(), user_temp_dir().as_deref(), &format!("zenteru-{}", unsafe { getuid() }))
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
    use std::os::unix::fs::PermissionsExt;

    fn mode(p: &Path) -> u32 {
        std::fs::metadata(p).unwrap().permissions().mode() & 0o7777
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

    #[test]
    fn a_private_dir_is_ours_alone() {
        let t = std::env::temp_dir().join(format!("zenteru-platform-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&t);
        std::fs::create_dir_all(&t).unwrap();
        // Made 0700; one that is there and looser is tightened.
        assert!(private_dir(&t.join("new")).is_ok());
        assert_eq!(mode(&t.join("new")), 0o700);
        std::fs::create_dir(t.join("loose")).unwrap();
        std::fs::set_permissions(t.join("loose"), std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(private_dir(&t.join("loose")).is_ok());
        assert_eq!(mode(&t.join("loose")), 0o700);
        // A link under the name, even to a folder of ours, is refused and
        // what it points at is not touched.
        std::fs::create_dir(t.join("elsewhere")).unwrap();
        std::fs::set_permissions(t.join("elsewhere"), std::fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink(t.join("elsewhere"), t.join("link")).unwrap();
        assert!(private_dir(&t.join("link")).is_err());
        assert_eq!(mode(&t.join("elsewhere")), 0o755);
        std::fs::write(t.join("file"), "").unwrap();
        assert!(private_dir(&t.join("file")).is_err());
        // Someone else's folder (root's) is refused.
        assert!(private_dir(Path::new("/usr")).is_err());
        std::fs::remove_dir_all(&t).unwrap();
    }

    #[test]
    fn a_runtime_dir_taken_by_someone_else_is_not_used() {
        let t = std::env::temp_dir().join(format!("zenteru-runtime-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&t);
        let (shared, own, theirs) = (t.join("shared"), t.join("own"), t.join("theirs"));
        for d in [&shared, &own, &theirs] {
            std::fs::create_dir_all(d).unwrap();
        }
        // Nobody in the way: the usual place.
        assert_eq!(runtime_dir_in(&shared, Some(&own), "zenteru-1"), shared.join("zenteru-1"));
        assert_eq!(mode(&shared.join("zenteru-1")), 0o700);
        // The name already leads somewhere else: the user's own folder.
        std::os::unix::fs::symlink(&theirs, shared.join("zenteru-2")).unwrap();
        assert_eq!(runtime_dir_in(&shared, Some(&own), "zenteru-2"), own.join("zenteru-2"));
        assert_eq!(mode(&own.join("zenteru-2")), 0o700);
        assert_eq!(std::fs::read_dir(&theirs).unwrap().count(), 0);
        std::fs::remove_dir_all(&t).unwrap();
        // The folder macOS keeps for this user is there, and is not /tmp.
        let user = user_temp_dir().unwrap();
        assert!(user.is_dir() && !user.starts_with("/tmp") && !user.starts_with("/private/tmp"), "{}", user.display());
    }
}
