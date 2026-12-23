//! A session: one pty + one terminal, with a reader thread feeding the
//! parser and a writer thread draining input, so a slow program can never
//! block the UI.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, LockResult, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use crate::input::shell_quote;
use crate::pty::{self, Pty, SpawnOptions};
use crate::term::Terminal;

pub struct SessionConfig<'a> {
    pub id: String,
    pub cols: u16,
    pub rows: u16,
    pub cell_px: (u16, u16),
    pub cwd: Option<&'a Path>,
    /// Run this via `$SHELL -c` instead of an interactive login shell.
    pub command: Option<&'a str>,
    /// Root of the shipped `shell/` integration scripts, if available.
    pub shell_integration: Option<&'a Path>,
    /// Per-session private directory (created 0700, removed on drop).
    pub dir: PathBuf,
    pub api_socket: Option<&'a Path>,
    pub extra_env: Vec<(String, Option<String>)>,
}

/// The terminal behind its lock, with a place in line for everyone but the
/// pty reader.
///
/// A plain mutex is handed to whoever asks first once it is free. During a
/// flood (cat of a large file) that is the reader thread nearly every time:
/// it gives the lock up after each read of at most a kilobyte and asks
/// again a few microseconds later, before a thread that was waiting has
/// woken up. The UI thread, which takes this lock several times a tick for
/// every tab, then waits through many rounds of that.
///
/// `lock` therefore holds a second mutex while it waits, and the reader
/// passes through that one before it takes the lock (`lock_behind`): when
/// someone is waiting the reader stops there until they have the lock.
pub struct TermLock {
    term: Mutex<Terminal>,
    waiting: Mutex<()>,
}

impl TermLock {
    pub fn new(term: Terminal) -> Self {
        Self { term: Mutex::new(term), waiting: Mutex::new(()) }
    }

    /// As `Mutex::lock`. Goes ahead of the pty reader.
    pub fn lock(&self) -> LockResult<MutexGuard<'_, Terminal>> {
        let _waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        self.term.lock()
    }

    /// The pty reader's way in: after anyone who is waiting in `lock`.
    fn lock_behind(&self) -> LockResult<MutexGuard<'_, Terminal>> {
        drop(self.waiting.lock().unwrap_or_else(PoisonError::into_inner));
        self.term.lock()
    }
}

/// Replies to the program's queries that wait to be written to the pty.
/// They wait for as long as the program does not read its tty, and output
/// can ask for them without end (three bytes of query for nine of reply):
/// past this many bytes, new ones are dropped.
const MAX_REPLY_BACKLOG: usize = 256 * 1024;

/// Room for `n` more bytes of replies in the writer's queue? Takes it.
/// (Only the reader thread adds, so checking first cannot overshoot.)
fn reserve_reply(backlog: &AtomicUsize, n: usize) -> bool {
    if backlog.load(Ordering::Acquire) + n > MAX_REPLY_BACKLOG {
        return false;
    }
    backlog.fetch_add(n, Ordering::AcqRel);
    true
}

/// Printed in a tab whose output made the terminal code panic.
const PANIC_NOTICE: &[u8] = b"\r\n\x1b[0;7m zenteru: a bug in the terminal was hit here, and some of this output was lost \x1b[0m\r\n";

/// Run `f` on the terminal, stopping a panic in it here. A panic in the
/// parser or the grid code is a bug, and output from anywhere can be what
/// finds it. Left alone it ends the pty reader thread with the terminal's
/// lock held, which poisons the lock: the main thread's next `lock().unwrap()`
/// then takes down the app and every tab in it. Contained, it costs this
/// tab the rest of that read: the grid is put back into shape and says so.
pub fn contained(t: &mut Terminal, f: impl FnOnce(&mut Terminal)) {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    if catch_unwind(AssertUnwindSafe(|| f(t))).is_err() {
        t.recover();
        if catch_unwind(AssertUnwindSafe(|| t.feed(PANIC_NOTICE))).is_err() {
            t.recover();
        }
    }
}

/// Output is fed in pieces of this size, so the time below can be checked.
const FEED_PIECE: usize = 256;

/// The longest the reader keeps the terminal's lock while more output
/// waits: half a frame. A read of ordinary output is parsed well inside it.
const HOLD_BUDGET: Duration = Duration::from_millis(4);

/// Feed one read's worth of output to the terminal; `reply` gets what
/// it answers. Returns how often the lock was taken.
///
/// Ordinary output goes in under one lock, as a whole: a program's screen
/// update is not drawn half way. But some sequences cost a screenful of
/// work for a few bytes (a reset, an erase, a repeat), and a read full of
/// them took the lock for a second at a time, read after read. The main
/// thread takes this lock every frame for every tab, so the whole app
/// stood still for as long as such output came. When the lock has been
/// held for `HOLD_BUDGET` with output left, it is let go and asked for
/// again the reader's way (`TermLock::lock_behind`): whoever waits for
/// it gets it first.
fn feed_fairly(term: &TermLock, bytes: &[u8], mut reply: impl FnMut(Vec<u8>)) -> usize {
    let mut rest = bytes;
    let mut holds = 0;
    while !rest.is_empty() {
        let mut t = term.lock_behind().unwrap();
        let held = Instant::now();
        holds += 1;
        while !rest.is_empty() && held.elapsed() < HOLD_BUDGET {
            let (piece, tail) = rest.split_at(rest.len().min(FEED_PIECE));
            contained(&mut t, |t| t.feed(piece));
            rest = tail;
        }
        let resp = t.take_responses();
        drop(t);
        if !resp.is_empty() {
            reply(resp);
        }
    }
    holds
}

pub struct Session {
    pub id: String,
    pub term: Arc<TermLock>,
    pty: Pty,
    /// Bytes for the pty, and whether they are a reply (counted in the backlog).
    tx: Sender<(Vec<u8>, bool)>,
    pub dir: PathBuf,
    pub exited: Arc<AtomicBool>,
    pub dirty: Arc<AtomicBool>,
    wake: Arc<OnceLock<crate::Waker>>,
    pub shell: String,
    env_names: Vec<String>,
    pub history: Vec<String>,
}

impl Session {
    pub fn spawn(c: SessionConfig) -> io::Result<Session> {
        fs::create_dir_all(&c.dir)?;
        fs::set_permissions(&c.dir, fs::Permissions::from_mode(0o700))?;
        let shell = pty::default_shell();
        let shell_name = Path::new(&shell).file_name().and_then(|s| s.to_str()).unwrap_or("").to_string();

        let mut env: Vec<(String, Option<String>)> = vec![
            ("TERM".into(), Some("xterm-256color".into())),
            ("COLORTERM".into(), Some("truecolor".into())),
            ("TERM_PROGRAM".into(), Some("zenteru".into())),
            ("TERM_PROGRAM_VERSION".into(), Some(env!("CARGO_PKG_VERSION").into())),
            ("ZENTERU_SESSION_ID".into(), Some(c.id.clone())),
            ("ZENTERU_SESSION_DIR".into(), Some(c.dir.to_string_lossy().into())),
            // Never leak the plugin cookie into shells.
            ("ZENTERU_COOKIE".into(), None),
        ];
        if let Some(s) = c.api_socket {
            env.push(("ZENTERU_API_SOCKET".into(), Some(s.to_string_lossy().into())));
        }
        if std::env::var("LANG").map_or(true, |l| !l.to_ascii_uppercase().contains("UTF")) {
            env.push(("LANG".into(), Some("en_US.UTF-8".into())));
        }
        let mut args = Vec::new();
        let mut login = true;
        let mut program = shell.clone();
        if let Some(cmd) = c.command {
            login = false;
            args = vec!["-l".into(), "-c".into(), cmd.to_string()];
        } else if let Some(si) = c.shell_integration {
            env.push(("ZENTERU_SHELL_DIR".into(), Some(si.to_string_lossy().into())));
            match shell_name.as_str() {
                "zsh" => {
                    env.push(("ZENTERU_ORIG_ZDOTDIR".into(), std::env::var("ZDOTDIR").ok()));
                    env.push(("ZDOTDIR".into(), Some(si.join("zdotdir").to_string_lossy().into())));
                }
                "bash" => {
                    login = false;
                    args = vec!["--rcfile".into(), si.join("bashrc").to_string_lossy().into(), "-i".into()];
                }
                _ => {}
            }
        }
        if !Path::new(&program).exists() {
            program = "/bin/zsh".into();
        }
        env.extend(c.extra_env);
        let home = std::env::var("HOME").ok().map(PathBuf::from);
        let cwd = c.cwd.map(Path::to_path_buf).or(home);
        let p = Pty::spawn(&SpawnOptions {
            program: &program,
            args,
            login,
            cwd: cwd.as_deref(),
            env,
            cols: c.cols,
            rows: c.rows,
            px: (c.cols * c.cell_px.0, c.rows * c.cell_px.1),
        })?;

        let mut t = Terminal::new(c.cols as usize, c.rows as usize);
        t.cell_px = c.cell_px;
        let term = Arc::new(TermLock::new(t));
        let exited = Arc::new(AtomicBool::new(false));
        let dirty = Arc::new(AtomicBool::new(true));

        let (tx, rx) = channel::<(Vec<u8>, bool)>();
        let backlog = Arc::new(AtomicUsize::new(0));
        let mut w = p.writer()?;
        let written = backlog.clone();
        std::thread::Builder::new().name(format!("pty-w-{}", c.id)).spawn(move || {
            for (buf, reply) in rx {
                let r = w.write_all(&buf);
                if reply {
                    written.fetch_sub(buf.len(), Ordering::AcqRel);
                }
                if r.is_err() {
                    break;
                }
            }
        })?;

        let mut r: File = p.reader()?;
        // The reader doesn't keep the terminal alive: a closed tab's grid
        // and scrollback go with the session, even while a program that
        // survived the hang-up still holds the tty. What such a program
        // prints from then on is read and dropped, as it always was.
        let (term2, exited2, dirty2, tx2) = (Arc::downgrade(&term), exited.clone(), dirty.clone(), tx.clone());
        let wake = Arc::new(OnceLock::<crate::Waker>::new());
        let wake2 = wake.clone();
        let woke = move || {
            if let Some(w) = wake2.get() {
                w()
            }
        };
        std::thread::Builder::new().name(format!("pty-r-{}", c.id)).spawn(move || {
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                match r.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let Some(term2) = term2.upgrade() else { continue };
                        feed_fairly(&term2, &buf[..n], |resp| {
                            if reserve_reply(&backlog, resp.len()) {
                                let _ = tx2.send((resp, true));
                            }
                        });
                        // One call for all the output between two looks
                        // at `dirty`: a flood doesn't wake anyone per read.
                        if !dirty2.swap(true, Ordering::AcqRel) {
                            woke();
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            exited2.store(true, Ordering::Release);
            dirty2.store(true, Ordering::Release);
            woke();
        })?;

        Ok(Session { id: c.id, term, pty: p, tx, dir: c.dir, exited, dirty, wake, shell: shell_name, env_names: Vec::new(), history: Vec::new() })
    }

    /// Have `wake` called from the reader thread when the program printed
    /// and `dirty` was clear (so once, until whoever clears it has looked),
    /// and when the session ends. The first call wins. Output from before
    /// this was called is told by `dirty` alone.
    pub fn on_output(&self, wake: crate::Waker) {
        let _ = self.wake.set(wake);
    }

    /// Bytes typed by the user.
    pub fn write(&self, bytes: &[u8]) {
        if !bytes.is_empty() {
            let _ = self.tx.send((bytes.to_vec(), false));
        }
    }

    /// Bytes sent by a plugin: setenvvar variables are skipped for the
    /// next command (see docs/PROTOCOL.md "setenvvar store").
    pub fn write_as_plugin(&self, bytes: &[u8]) {
        if bytes.contains(&b'\r') || bytes.contains(&b'\n') {
            let _ = File::create(self.dir.join("skip-env-once"));
        }
        self.write(bytes);
    }

    pub fn resize(&self, cols: u16, rows: u16, px: (u16, u16)) {
        {
            let mut t = self.term.lock().unwrap();
            t.cell_px = px;
            // Reflow walks everything the output has put on screen: a
            // panic in it would be on the main thread. Should the first
            // try fail, the second works on a grid put back into shape.
            contained(&mut t, |t| t.resize(cols as usize, rows as usize));
            t.resize(cols as usize, rows as usize);
        }
        self.pty.resize(cols, rows, (cols * px.0, rows * px.1));
        self.dirty.store(true, Ordering::Release);
    }

    /// Hang up the shell (the tab is closing).
    pub fn hangup(&self) {
        self.pty.hangup();
    }

    pub fn pid(&self) -> i32 {
        self.pty.pid
    }

    pub fn tty(&self) -> &str {
        &self.pty.tty
    }

    pub fn password_mode(&self) -> bool {
        !self.exited.load(Ordering::Acquire) && self.pty.password_mode()
    }

    pub fn echo_on(&self) -> bool {
        self.pty.echo_on()
    }

    /// Working directory: OSC 7 if reported, else the foreground process's.
    pub fn cwd(&self) -> Option<String> {
        if let Some(c) = self.term.lock().unwrap().prompt.cwd.clone() {
            return Some(c);
        }
        self.pty.foreground_pid().and_then(pty::process_cwd).or_else(|| pty::process_cwd(self.pty.pid))
    }

    /// Name of the foreground job (e.g. "vim"), if not the shell itself.
    pub fn job_name(&self) -> Option<String> {
        let fg = self.pty.foreground_pid()?;
        pty::process_name(fg)
    }

    pub fn is_shell_foreground(&self) -> bool {
        self.pty.foreground_pid().is_none_or(|p| p == self.pty.pid)
    }

    /// The shell itself is reading a command line: its integration marked
    /// the prompt (OSC 133;B), nothing runs in front of it and the
    /// alternate screen is off. Only then are zenteru's private key
    /// sequences (ESC [ 9234 ~ …) read by the widgets bound to them;
    /// anything else in the foreground would take them as typed text.
    pub fn at_prompt(&self) -> bool {
        let t = self.term.lock().unwrap();
        t.prompt.phase == crate::term::PromptPhase::Editing && !t.alt_screen() && self.is_shell_foreground()
    }

    // ---- setenvvar store ----

    pub fn env_set(&mut self, name: &str, value: &str) -> io::Result<()> {
        if !valid_env_name(name) {
            return Err(io::Error::other("invalid variable name"));
        }
        self.env_names.retain(|n| n != name);
        self.env_names.push(name.to_string());
        let mut vals = self.read_env_values();
        vals.retain(|(n, _)| n != name);
        vals.push((name.to_string(), value.to_string()));
        self.write_env(&vals)
    }

    pub fn env_unset(&mut self, name: &str) -> io::Result<()> {
        self.env_names.retain(|n| n != name);
        let mut vals = self.read_env_values();
        vals.retain(|(n, _)| n != name);
        self.write_env(&vals)?;
        // Keep the name listed once so the shell hook unsets it if exported.
        Ok(())
    }

    pub fn env_names(&self) -> &[String] {
        &self.env_names
    }

    fn read_env_values(&self) -> Vec<(String, String)> {
        // Values live only in the 0600 file; parse our own format back.
        let Ok(s) = fs::read_to_string(self.dir.join("env.values")) else { return Vec::new() };
        s.lines()
            .filter_map(|l| {
                let (n, v) = l.split_once('=')?;
                let v = crate::base64::decode(v)?;
                Some((n.to_string(), String::from_utf8(v).ok()?))
            })
            .collect()
    }

    fn write_env(&self, vals: &[(String, String)]) -> io::Result<()> {
        let mut sh = String::from("# zenteru setenvvar — sourced before each user command\n");
        let mut raw = String::new();
        for (n, v) in vals {
            sh.push_str(&format!("export {n}={}\n", shell_quote(v)));
            raw.push_str(&format!("{n}={}\n", crate::base64::encode(v.as_bytes())));
        }
        let names: String = vals.iter().map(|(n, _)| format!("{n}\n")).collect();
        write_private(&self.dir.join("env"), &sh)?;
        write_private(&self.dir.join("env.values"), &raw)?;
        write_private(&self.dir.join("env.names"), &names)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
        // A full scrollback is a couple of hundred megabytes in ten
        // thousand allocations: free it off the caller's (main) thread.
        let term = std::mem::replace(&mut self.term, Arc::new(TermLock::new(Terminal::new(2, 1))));
        let _ = std::thread::Builder::new().name("term-drop".into()).spawn(move || drop(term));
    }
}

fn write_private(p: &Path, s: &str) -> io::Result<()> {
    let tmp = p.with_extension("tmp");
    {
        let mut f = fs::OpenOptions::new().write(true).create(true).truncate(true).open(&tmp)?;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
        f.write_all(s.as_bytes())?;
    }
    fs::rename(tmp, p)
}

pub fn valid_env_name(n: &str) -> bool {
    let mut it = n.chars();
    it.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_') && it.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_backlog_of_unwritten_replies_is_bounded() {
        // The writer is stuck (the program does not read its tty) while
        // output keeps asking: replies are queued up to the limit, then dropped.
        let backlog = AtomicUsize::new(0);
        let queued = (0..100_000).filter(|_| reserve_reply(&backlog, 9)).count();
        assert_eq!(queued, MAX_REPLY_BACKLOG / 9);
        assert!(backlog.load(Ordering::Acquire) <= MAX_REPLY_BACKLOG);
        // Once some are written there is room again.
        backlog.fetch_sub(900, Ordering::AcqRel);
        assert_eq!((0..1000).filter(|_| reserve_reply(&backlog, 9)).count(), 100);
    }

    #[test]
    fn a_panic_while_feeding_stays_in_its_tab() {
        let term = TermLock::new(Terminal::new(100, 4));
        {
            let mut t = term.lock_behind().unwrap();
            t.feed(b"before\r\n");
            // What a bug in the parser would do, half way through a read.
            contained(&mut t, |t| {
                t.feed(b"half a li");
                panic!("simulated terminal bug");
            });
        }
        // The lock is not poisoned (that is what took every tab down)…
        assert!(!term.term.is_poisoned());
        let mut t = term.lock().unwrap();
        // …the tab says what happened, and goes on working.
        let text: String = t.scrollback.iter().chain(t.screen()).map(|r| r.text() + "\n").collect();
        assert!(text.contains("before") && text.contains("a bug in the terminal was hit here"), "{text}");
        contained(&mut t, |t| t.feed(b"\x1b[2J\x1b[Hafter"));
        assert_eq!(t.screen()[0].text(), "after");
    }

    #[test]
    fn a_read_of_expensive_output_does_not_keep_the_lock() {
        // A screenful of copies for nine bytes, over and over: as many as
        // take some forty times the budget to parse on this machine and
        // in this build, and no fewer than fill sixteen pieces.
        let repeat = b"\x1b[65535b";
        let per_budget = {
            let mut t = Terminal::new(200, 60);
            t.feed(b"x");
            let (start, mut n) = (Instant::now(), 0);
            while start.elapsed() < HOLD_BUDGET {
                t.feed(repeat);
                n += 1;
            }
            n
        };
        let term = Arc::new(TermLock::new(Terminal::new(200, 60)));
        let flood = [b"x".as_slice(), &repeat.repeat((40 * per_budget).max(16 * FEED_PIECE / repeat.len() + 1))].concat();
        let done = Arc::new(AtomicBool::new(false));
        // Someone else who wants the lock, as the main thread does each frame.
        let (t2, d2) = (term.clone(), done.clone());
        let other = std::thread::spawn(move || {
            let mut got = 0;
            while !d2.load(Ordering::Acquire) {
                let _t = t2.lock().unwrap();
                got += 1;
            }
            got
        });
        let holds = feed_fairly(&term, &flood, |_| {});
        done.store(true, Ordering::Release);
        let got = other.join().unwrap();
        assert!(holds >= 8, "the lock was taken {holds} times for the whole read");
        assert!(got >= 8, "the other thread got the lock {got} times meanwhile");
        // Replies come out whichever way the output is cut up.
        let mut replies = Vec::new();
        feed_fairly(&term, &b"\x1b[c".repeat(2000), |r| replies.extend(r));
        assert_eq!(replies, b"\x1b[?62;22c".repeat(2000));
        // Nothing to feed, nothing taken.
        assert_eq!(feed_fairly(&term, b"", |_| {}), 0);
    }

    #[test]
    fn env_names_validated() {
        assert!(valid_env_name("API_KEY"));
        assert!(!valid_env_name("1X"));
        assert!(!valid_env_name("A-B"));
        assert!(!valid_env_name("A;rm"));
    }

    #[test]
    fn at_prompt_follows_the_shell_marks() {
        let dir = std::env::temp_dir().join(format!("zt-sess-prompt-{}", std::process::id()));
        let s = Session::spawn(SessionConfig {
            id: "s1".into(),
            cols: 40,
            rows: 5,
            cell_px: (8, 16),
            cwd: None,
            // Nothing marked; then a prompt (A, B); then a command running (C).
            command: Some("sleep 0.3; printf '\\033]133;A\\007$ \\033]133;B\\007'; sleep 1.5; printf '\\033]133;C\\007run'; sleep 1"),
            shell_integration: None,
            dir: dir.clone(),
            api_socket: None,
            extra_env: vec![],
        })
        .unwrap();
        let wait = |what: &str, done: &dyn Fn() -> bool| {
            for _ in 0..1000 {
                if done() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            panic!("timed out waiting for {what}");
        };
        assert!(!s.at_prompt(), "no prompt was marked yet");
        wait("the prompt", &|| s.at_prompt());
        wait("the command", &|| s.term.lock().unwrap().screen()[0].text().contains("run"));
        assert!(!s.at_prompt(), "a command is running");
        drop(s);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn output_and_the_end_are_announced_once_per_look() {
        // The app's main loop runs on no timer: the reader tells it.
        let dir = std::env::temp_dir().join(format!("zt-sess-wake-{}", std::process::id()));
        let s = Session::spawn(SessionConfig {
            id: "s1".into(),
            cols: 40,
            rows: 5,
            cell_px: (8, 16),
            cwd: None,
            // Each line typed at it is answered with a word, the last with its end.
            command: Some("stty -echo; printf ready; read x; printf one; read x; printf two; read x; printf three; read x"),
            shell_integration: None,
            dir: dir.clone(),
            api_socket: None,
            extra_env: vec![],
        })
        .unwrap();
        let woken = Arc::new(AtomicUsize::new(0));
        let w = woken.clone();
        s.on_output(Arc::new(move || {
            w.fetch_add(1, Ordering::AcqRel);
        }));
        let wait = |what: &str, done: &dyn Fn() -> bool| {
            for _ in 0..1000 {
                if done() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            panic!("timed out waiting for {what}");
        };
        let shows = |word: &str| s.term.lock().unwrap().screen()[0].text().contains(word);
        let calls = || woken.load(Ordering::Acquire);
        wait("the program", &|| shows("ready"));
        // (A new session starts out dirty: whatever came so far was not announced, or once.)
        std::thread::sleep(std::time::Duration::from_millis(50));
        woken.store(0, Ordering::Release);
        // Looked at, as a tick does; then output: one call.
        s.dirty.store(false, Ordering::Release);
        s.write(b"\n");
        wait("the first call", &|| calls() == 1);
        assert!(shows("one") && s.dirty.load(Ordering::Acquire));
        // More output before anyone has looked: no second call.
        s.write(b"\n");
        wait("more output", &|| shows("two"));
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert_eq!(calls(), 1);
        // Looked at again: the next output is announced again.
        s.dirty.store(false, Ordering::Release);
        s.write(b"\n");
        wait("the second call", &|| calls() == 2);
        assert!(shows("three"));
        // The end is announced whether or not anyone has looked.
        s.write(b"\n");
        wait("the end", &|| s.exited.load(Ordering::Acquire) && calls() == 3);
        assert!(s.dirty.load(Ordering::Acquire));
        drop(s);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_waiting_thread_gets_the_terminal_before_the_reader_does_again() {
        use std::sync::mpsc::channel;
        let lock = Arc::new(TermLock::new(Terminal::new(10, 2)));
        let order = Arc::new(Mutex::new(Vec::new()));
        // The reader has the terminal, as it does for most of a flood.
        let held = lock.lock_behind().unwrap();
        let (l, o) = (lock.clone(), order.clone());
        let waiter = std::thread::spawn(move || {
            let _t = l.lock().unwrap();
            o.lock().unwrap().push("waiter");
        });
        // Wait until the other thread is in line for it.
        while lock.waiting.try_lock().is_ok() {
            std::thread::yield_now();
        }
        // The reader lets go and asks again at once, from another thread
        // here so that this one can watch: it must come second.
        let (l, o) = (lock.clone(), order.clone());
        let (asking, asked) = channel();
        let reader = std::thread::spawn(move || {
            asking.send(()).unwrap();
            let _t = l.lock_behind().unwrap();
            o.lock().unwrap().push("reader");
        });
        asked.recv().unwrap();
        drop(held);
        waiter.join().unwrap();
        reader.join().unwrap();
        assert_eq!(*order.lock().unwrap(), ["waiter", "reader"]);
    }

    #[test]
    fn spawn_runs_command_and_env_store() {
        let dir = std::env::temp_dir().join(format!("zt-sess-{}", std::process::id()));
        let mut s = Session::spawn(SessionConfig {
            id: "s1".into(),
            cols: 40,
            rows: 5,
            cell_px: (8, 16),
            cwd: None,
            command: Some("printf '한글 OK'; sleep 1"),
            shell_integration: None,
            dir: dir.clone(),
            api_socket: None,
            extra_env: vec![],
        })
        .unwrap();
        for _ in 0..200 {
            if s.term.lock().unwrap().screen()[0].text().contains("OK") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(s.term.lock().unwrap().screen()[0].text(), "한글 OK");
        s.env_set("TOKEN", "a b'c").unwrap();
        let sh = fs::read_to_string(dir.join("env")).unwrap();
        assert!(sh.contains("export TOKEN='a b'\\''c'"));
        assert_eq!(fs::metadata(dir.join("env")).unwrap().permissions().mode() & 0o777, 0o600);
        s.env_unset("TOKEN").unwrap();
        assert!(!fs::read_to_string(dir.join("env")).unwrap().contains("TOKEN"));
        drop(s);
        assert!(!dir.exists());
    }

    #[test]
    fn a_closed_session_frees_its_terminal_at_once() {
        let dir = std::env::temp_dir().join(format!("zt-sess-free-{}", std::process::id()));
        // A program that ignores the hang-up and keeps the tty open.
        let s = Session::spawn(SessionConfig {
            id: "s1".into(),
            cols: 40,
            rows: 5,
            cell_px: (8, 16),
            cwd: None,
            command: Some("trap '' HUP; printf ready; sleep 3"),
            shell_integration: None,
            dir: dir.clone(),
            api_socket: None,
            extra_env: vec![],
        })
        .unwrap();
        for _ in 0..300 {
            if s.term.lock().unwrap().screen()[0].text().contains("ready") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let term = Arc::downgrade(&s.term);
        drop(s);
        let freed = (0..100).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(10));
            term.strong_count() == 0
        });
        assert!(freed, "the terminal outlived its session");
    }
}
