//! The plugin API server (docs/PROTOCOL.md): a Unix socket speaking
//! newline-delimited JSON. Connection handling, cookie auth, subscriptions
//! and registrations live here; the app answers everything else from its
//! main loop via `poll` / `reply`.

use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, SyncSender, channel, sync_channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::json::Json;

pub type ConnId = u64;

#[derive(Debug)]
pub enum Incoming {
    Request { conn: ConnId, id: Json, method: String, params: Json },
    /// Answer to a server-initiated `rpc.invoke`.
    Response { conn: ConnId, id: String, result: Result<Json, Json> },
    Closed(ConnId),
}

#[derive(Clone, Debug)]
pub struct Subscription {
    pub conn: ConnId,
    pub id: u64,
    pub kind: String,
    pub session_id: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Registration {
    pub conn: ConnId,
    pub handler: String,
    pub kind: String,
    pub params: Json,
}

/// What clients may cost the app. `Default` is what the app runs with.
#[derive(Clone, Debug)]
pub struct Limits {
    /// Longest request line (bytes) from an authenticated client.
    pub line: usize,
    /// Longest line before `auth.hello` succeeded: it carries a cookie and
    /// a name, nothing more.
    pub hello_line: usize,
    /// How long a connection may take to authenticate before it is closed.
    pub hello_timeout: Duration,
    /// Connections at once, and how many of them not yet authenticated.
    pub conns: usize,
    pub unauthed: usize,
    /// Subscriptions and registrations one connection may hold.
    pub subscriptions: usize,
    pub registrations: usize,
    /// Requests waiting for the app, and the most one `poll` hands over;
    /// clients that send faster wait.
    pub inbox: usize,
    /// Bytes that may wait behind the message being written to a client.
    /// One with more than this waiting when the next message comes has
    /// stopped reading, and is disconnected. No single message is refused
    /// for its size.
    pub outbox: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            line: 32 << 20,
            hello_line: 8 << 10,
            hello_timeout: Duration::from_secs(10),
            conns: 128,
            unauthed: 16,
            subscriptions: 256,
            registrations: 256,
            inbox: 1024,
            outbox: 256 << 20,
        }
    }
}

struct Conn {
    stream: Arc<UnixStream>,
    /// Lines for the connection's writer thread: sending never waits for
    /// the client (the app sends from its main thread).
    out: Mutex<Sender<String>>,
    /// Bytes waiting for the writer (the line it is writing not counted).
    queued: Arc<AtomicUsize>,
    authed: AtomicBool,
    name: Mutex<String>,
}

/// Until auth.hello succeeds there are only short error replies to queue.
const UNAUTHED_OUTBOX: usize = 64 << 10;

struct Shared {
    conns: Mutex<HashMap<ConnId, Arc<Conn>>>,
    subs: Mutex<Vec<Subscription>>,
    regs: Mutex<Vec<Registration>>,
    cookie: String,
    version: String,
    next_sub: AtomicU64,
    limits: Limits,
    /// Connections that have not authenticated (yet).
    unauthed: AtomicUsize,
    /// Unanswered `rpc.invoke` calls, and the connection each went to.
    calls: Mutex<HashMap<String, ConnId>>,
    /// See `ApiServer::on_incoming`.
    wake: OnceLock<crate::Waker>,
}

pub struct ApiServer {
    shared: Arc<Shared>,
    inbox: Receiver<Incoming>,
    next_call: AtomicU64,
    pub socket_path: PathBuf,
    /// The socket and the cookie file as this server made them (device and
    /// inode), so quitting removes only its own.
    files: Vec<(PathBuf, Option<(u64, u64)>)>,
}

/// `dir` as a directory only this user can reach: made 0700 if it is
/// missing. One that is already there is accepted only when it is a real
/// directory (not a symlink) that this user owns, and is then set to 0700;
/// anything else was put there by someone else, and is refused untouched.
pub fn private_dir(dir: &Path) -> io::Result<()> {
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    let meta = std::fs::symlink_metadata(dir)?;
    if !meta.is_dir() {
        return Err(io::Error::other(format!("{} is not a directory", dir.display())));
    }
    if meta.uid() != own_uid() {
        return Err(io::Error::other(format!("{} belongs to another user", dir.display())));
    }
    if meta.mode() & 0o7777 != 0o700 {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// The runtime directory `root/name` (see `private_dir`). When that path
/// holds something that is not ours (a symlink, or a directory another user
/// made first, which a shared `root` such as /tmp allows), it is left alone
/// and a fresh `root/name-<random>` is made instead. A `root` in which
/// other users could swap the directory afterwards is refused.
pub fn claim_dir(root: &Path, name: &str) -> io::Result<PathBuf> {
    let _ = std::fs::create_dir_all(root);
    let meta = std::fs::metadata(root)?;
    let shared = meta.mode() & 0o022 != 0;
    let sticky = meta.mode() & 0o1000 != 0;
    if !(meta.uid() == own_uid() || meta.uid() == 0) || (shared && !sticky) {
        return Err(io::Error::other(format!("{} lets other users replace what is in it", root.display())));
    }
    let dir = root.join(name);
    let refused = match private_dir(&dir) {
        Ok(()) => return Ok(dir),
        Err(e) => e,
    };
    for _ in 0..8 {
        let fresh = root.join(format!("{name}-{}", &random_cookie()?[..12]));
        match std::fs::DirBuilder::new().mode(0o700).create(&fresh) {
            Ok(()) => return Ok(fresh),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(refused)
}

fn own_uid() -> u32 {
    unsafe extern "C" {
        fn getuid() -> u32;
    }
    unsafe { getuid() }
}

fn file_id(p: &Path) -> Option<(u64, u64)> {
    std::fs::symlink_metadata(p).ok().map(|m| (m.dev(), m.ino()))
}

impl ApiServer {
    /// Bind `dir/api.sock` and start accepting. `dir` must be (or become)
    /// a private directory of this user: see `private_dir`.
    pub fn start(dir: &Path, cookie: String, version: &str) -> io::Result<ApiServer> {
        Self::start_with(dir, cookie, version, Limits::default())
    }

    pub fn start_with(dir: &Path, cookie: String, version: &str, limits: Limits) -> io::Result<ApiServer> {
        private_dir(dir)?;
        let socket_path = dir.join("api.sock");
        let _ = std::fs::remove_file(&socket_path);
        let listener = UnixListener::bind(&socket_path)?;
        std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600))?;
        // The cookie: a new 0600 file (never one that is already there, or
        // whatever a link of that name points to).
        let cookie_path = dir.join("cookie");
        let _ = std::fs::remove_file(&cookie_path);
        std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&cookie_path)?.write_all(cookie.as_bytes())?;
        let files = [&socket_path, &cookie_path].map(|p| (p.clone(), file_id(p))).to_vec();

        let shared = Arc::new(Shared {
            conns: Mutex::new(HashMap::new()),
            subs: Mutex::new(Vec::new()),
            regs: Mutex::new(Vec::new()),
            cookie,
            version: version.to_string(),
            next_sub: AtomicU64::new(1),
            unauthed: AtomicUsize::new(0),
            calls: Mutex::new(HashMap::new()),
            limits,
            wake: OnceLock::new(),
        });
        let (tx, rx) = sync_channel(shared.limits.inbox);
        let sh = shared.clone();
        std::thread::Builder::new().name("api-accept".into()).spawn(move || {
            let mut next: ConnId = 1;
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else {
                    // Out of descriptors, say: don't spin on it.
                    std::thread::sleep(Duration::from_millis(50));
                    continue;
                };
                if !same_user(&stream) {
                    continue;
                }
                if sh.conns.lock().unwrap().len() >= sh.limits.conns || sh.unauthed.load(Ordering::Acquire) >= sh.limits.unauthed {
                    let mut line = Json::obj().with("id", Json::Null).with("error", err("internal", "too many connections")).to_string();
                    line.push('\n');
                    let _ = stream.write_all(line.as_bytes());
                    continue;
                }
                roomy(&stream);
                let id = next;
                next += 1;
                let stream = Arc::new(stream);
                let (out, lines) = channel();
                let queued = Arc::new(AtomicUsize::new(0));
                let conn = Arc::new(Conn {
                    stream: stream.clone(),
                    out: Mutex::new(out),
                    queued: queued.clone(),
                    authed: AtomicBool::new(false),
                    name: Mutex::new(String::new()),
                });
                sh.conns.lock().unwrap().insert(id, conn.clone());
                sh.unauthed.fetch_add(1, Ordering::AcqRel);
                let (sh2, tx2) = (sh.clone(), tx.clone());
                // One thread writes to the client, one reads from it. The
                // writer ends when the reader has, and `conn` is gone.
                let spawned = std::thread::Builder::new()
                    .name(format!("api-out-{id}"))
                    .spawn(move || write_lines(&stream, lines, &queued))
                    .and_then(|_| std::thread::Builder::new().name(format!("api-conn-{id}")).spawn(move || serve(id, conn, sh2, tx2)));
                if spawned.is_err() {
                    sh.conns.lock().unwrap().remove(&id);
                    sh.unauthed.fetch_sub(1, Ordering::AcqRel);
                }
            }
        })?;
        Ok(ApiServer { shared, inbox: rx, next_call: AtomicU64::new(1), socket_path, files })
    }

    /// Remove the socket and the cookie file (at quit): each only while it
    /// is still the one this server made, not a later instance's.
    pub fn remove_files(&self) {
        for (path, id) in &self.files {
            if id.is_some() && file_id(path) == *id {
                let _ = std::fs::remove_file(path);
            }
        }
    }

    /// What arrived since the last poll (at most `Limits::inbox` at a
    /// time: the rest waits, and so do the clients sending it).
    pub fn poll(&self) -> Vec<Incoming> {
        self.inbox.try_iter().take(self.shared.limits.inbox).collect()
    }

    /// Have `wake` called from a connection's thread each time it has put
    /// something where `poll` finds it: a request, the answer to a call, a
    /// closed connection. The first call wins. (A thread that waits for
    /// room in a full inbox calls it once it has got in: what was put there
    /// before it was announced the same way.)
    pub fn on_incoming(&self, wake: crate::Waker) {
        let _ = self.shared.wake.set(wake);
    }

    pub fn conn_name(&self, conn: ConnId) -> String {
        self.shared.conns.lock().unwrap().get(&conn).map(|c| c.name.lock().unwrap().clone()).unwrap_or_default()
    }

    pub fn reply(&self, conn: ConnId, id: &Json, result: Result<Json, (&str, String)>) {
        let msg = match result {
            Ok(r) => Json::obj().with("id", id.clone()).with("result", r),
            Err((code, m)) => Json::obj().with("id", id.clone()).with("error", Json::obj().with("code", code).with("message", m)),
        };
        send(&self.shared, conn, &msg);
    }

    /// Deliver an event to every matching subscription.
    pub fn emit(&self, kind: &str, session_id: Option<&str>, data: Json) {
        self.deliver(None, kind, session_id, data);
    }

    /// Deliver an event to the matching subscriptions of one connection
    /// only: what is typed into a plugin's panel is for that plugin.
    pub fn emit_to(&self, conn: ConnId, kind: &str, data: Json) {
        self.deliver(Some(conn), kind, None, data);
    }

    fn deliver(&self, only: Option<ConnId>, kind: &str, session_id: Option<&str>, data: Json) {
        let wanted = |s: &&Subscription| match (&s.session_id, session_id) {
            (Some(want), Some(have)) => want == have || want == "all",
            _ => true,
        };
        let to: Vec<(ConnId, u64)> =
            self.shared.subs.lock().unwrap().iter().filter(|s| s.kind == kind && only.is_none_or(|c| c == s.conn)).filter(wanted).map(|s| (s.conn, s.id)).collect();
        if to.is_empty() {
            return;
        }
        // {"data":…,"event":…,"subscription":N}: the same for every
        // subscriber up to its number, so that much is written once.
        let head = format!("{{\"data\":{},\"event\":{},\"subscription\":", data.to_string(), Json::from(kind).to_string());
        for (conn, id) in to {
            let c = self.shared.conns.lock().unwrap().get(&conn).cloned();
            if let Some(c) = c {
                send_line(&self.shared, &c, format!("{head}{id}}}\n"));
            }
        }
    }

    pub fn has_subscribers(&self, kind: &str) -> bool {
        self.shared.subs.lock().unwrap().iter().any(|s| s.kind == kind)
    }

    /// Start a server-initiated call; the answer arrives as `Incoming::Response`.
    pub fn call(&self, conn: ConnId, handler: &str, args: Json) -> String {
        let id = format!("srv{}", self.next_call.fetch_add(1, Ordering::Relaxed));
        self.shared.calls.lock().unwrap().insert(id.clone(), conn);
        let msg = Json::obj()
            .with("id", id.as_str())
            .with("method", "rpc.invoke")
            .with("params", Json::obj().with("handler", handler).with("args", args));
        send(&self.shared, conn, &msg);
        id
    }

    /// The app stopped waiting for a call's answer (it timed out): one
    /// that still comes is dropped.
    pub fn forget(&self, call: &str) {
        self.shared.calls.lock().unwrap().remove(call);
    }

    pub fn registrations(&self, kind: &str) -> Vec<Registration> {
        self.shared.regs.lock().unwrap().iter().filter(|r| r.kind == kind).cloned().collect()
    }

    pub fn registration(&self, handler: &str) -> Option<Registration> {
        self.shared.regs.lock().unwrap().iter().find(|r| r.handler == handler).cloned()
    }
}

/// Queue `msg` for `conn`. Never waits for the client: one that has let
/// more than its outbox pile up is disconnected instead. The size of `msg`
/// itself is not held against it (a drop handler is sent whole images).
fn send(sh: &Shared, conn: ConnId, msg: &Json) {
    let c = sh.conns.lock().unwrap().get(&conn).cloned();
    if let Some(c) = c {
        let mut line = msg.to_string();
        line.push('\n');
        send_line(sh, &c, line);
    }
}

/// Queue one finished line (its newline included) for a connection.
fn send_line(sh: &Shared, c: &Conn, line: String) {
    let limit = if c.authed.load(Ordering::Acquire) { sh.limits.outbox } else { sh.limits.outbox.min(UNAUTHED_OUTBOX) };
    let waiting = c.queued.fetch_add(line.len(), Ordering::AcqRel);
    if waiting > limit {
        let _ = c.stream.shutdown(std::net::Shutdown::Both);
        return;
    }
    let _ = c.out.lock().unwrap().send(line);
}

/// A connection's writer thread: the only place that waits for the client.
/// Lines go out in the order they were queued, as many as are waiting (up
/// to 64 KiB) in one write.
fn write_lines(mut stream: &UnixStream, lines: Receiver<String>, queued: &AtomicUsize) {
    for mut buf in lines.iter() {
        queued.fetch_sub(buf.len(), Ordering::AcqRel);
        while buf.len() < 64 << 10 {
            match lines.try_recv() {
                Ok(more) => {
                    queued.fetch_sub(more.len(), Ordering::AcqRel);
                    buf.push_str(&more);
                }
                Err(_) => break,
            }
        }
        if stream.write_all(buf.as_bytes()).is_err() {
            let _ = stream.shutdown(std::net::Shutdown::Both);
            break;
        }
    }
}

fn err(code: &str, m: &str) -> Json {
    Json::obj().with("code", code).with("message", m)
}

enum Line {
    Some,
    TooLong,
    End,
}

/// The next line (without its newline) into `line`, never holding more
/// than `max` bytes of it. With `until`, reading stops at that moment.
fn read_line(r: &mut BufReader<&UnixStream>, max: usize, until: Option<Instant>, line: &mut Vec<u8>) -> io::Result<Line> {
    line.clear();
    loop {
        if let Some(until) = until {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            r.get_ref().set_read_timeout(Some(left))?;
        }
        let buf = match r.fill_buf() {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if buf.is_empty() {
            return Ok(if line.is_empty() { Line::End } else { Line::Some });
        }
        let (take, done) = match buf.iter().position(|&b| b == b'\n') {
            Some(i) => (i, true),
            None => (buf.len(), false),
        };
        if line.len() + take > max {
            return Ok(Line::TooLong);
        }
        line.extend_from_slice(&buf[..take]);
        r.consume(take + done as usize);
        if done {
            return Ok(Line::Some);
        }
    }
}

fn serve(id: ConnId, conn: Arc<Conn>, sh: Arc<Shared>, tx: SyncSender<Incoming>) {
    // Hand something to the main loop, and say so.
    let post = |inc: Incoming| {
        let _ = tx.send(inc);
        if let Some(w) = sh.wake.get() {
            w()
        }
    };
    let mut reader = BufReader::new(&*conn.stream);
    // Until auth.hello succeeds: short lines only, and not for long.
    let hello_by = Instant::now() + sh.limits.hello_timeout;
    let mut line = Vec::new();
    loop {
        let (max, until) = if conn.authed.load(Ordering::Acquire) { (sh.limits.line, None) } else { (sh.limits.hello_line, Some(hello_by)) };
        match read_line(&mut reader, max, until, &mut line) {
            Ok(Line::Some) => {}
            Ok(Line::TooLong) => {
                send(&sh, id, &Json::obj().with("id", Json::Null).with("error", err("bad_request", "line too long")));
                break;
            }
            Ok(Line::End) | Err(_) => break,
        }
        let Ok(text) = std::str::from_utf8(&line) else { continue };
        if text.trim().is_empty() {
            continue;
        }
        let msg = match Json::parse(text) {
            Ok(m) => m,
            Err(e) => {
                send(&sh, id, &Json::obj().with("id", Json::Null).with("error", err("bad_request", &e)));
                continue;
            }
        };
        let rid = msg.get("id").clone();
        // A response to one of our calls? Only from the connection the
        // call went to: the ids are easy to guess.
        if msg.get("method").is_null() {
            if let Some(s) = rid.as_str() {
                let asked = {
                    let mut calls = sh.calls.lock().unwrap();
                    calls.get(s) == Some(&id) && calls.remove(s).is_some()
                };
                if asked && conn.authed.load(Ordering::Acquire) {
                    let result = if msg.get("error").is_null() { Ok(msg.get("result").clone()) } else { Err(msg.get("error").clone()) };
                    post(Incoming::Response { conn: id, id: s.to_string(), result });
                }
            }
            continue;
        }
        let method = msg.get("method").as_str().unwrap_or("").to_string();
        let params = msg.get("params").clone();
        let reply = |r: Result<Json, Json>| {
            let m = match r {
                Ok(v) => Json::obj().with("id", rid.clone()).with("result", v),
                Err(e) => Json::obj().with("id", rid.clone()).with("error", e),
            };
            send(&sh, id, &m);
        };
        if method == "auth.hello" {
            let ok = params.get("cookie").as_str().is_some_and(|c| ct_eq(c.as_bytes(), sh.cookie.as_bytes()));
            if ok {
                if !conn.authed.swap(true, Ordering::AcqRel) {
                    sh.unauthed.fetch_sub(1, Ordering::AcqRel);
                    let _ = reader.get_ref().set_read_timeout(None);
                }
                *conn.name.lock().unwrap() = params.get("name").as_str().unwrap_or("plugin").to_string();
                reply(Ok(Json::obj().with("app", "zenteru").with("version", sh.version.as_str()).with("protocol", 1)));
            } else {
                reply(Err(err("unauthorized", "bad cookie")));
            }
            continue;
        }
        if !conn.authed.load(Ordering::Acquire) {
            reply(Err(err("unauthorized", "call auth.hello first")));
            continue;
        }
        match method.as_str() {
            "notify.subscribe" => {
                let Some(kind) = params.get("kind").as_str() else {
                    reply(Err(err("bad_request", "kind required")));
                    continue;
                };
                let mut subs = sh.subs.lock().unwrap();
                if subs.iter().filter(|s| s.conn == id).count() >= sh.limits.subscriptions {
                    drop(subs);
                    reply(Err(err("bad_request", "too many subscriptions on this connection")));
                    continue;
                }
                let sid = sh.next_sub.fetch_add(1, Ordering::Relaxed);
                subs.push(Subscription {
                    conn: id,
                    id: sid,
                    kind: kind.to_string(),
                    session_id: params.get("session_id").as_str().map(String::from),
                });
                drop(subs);
                reply(Ok(Json::obj().with("subscription", sid)));
            }
            "notify.unsubscribe" => {
                let sid = params.get("subscription").as_i64().unwrap_or(-1) as u64;
                sh.subs.lock().unwrap().retain(|s| !(s.conn == id && s.id == sid));
                reply(Ok(Json::obj()));
            }
            "rpc.register" => {
                let (Some(handler), Some(kind)) = (params.get("handler").as_str(), params.get("kind").as_str()) else {
                    reply(Err(err("bad_request", "handler and kind required")));
                    continue;
                };
                // `zenteru.<name>` is how the app's own commands are called
                // (rpc.call, the palette): a handler of that name would
                // only ever be listed, and run the built-in instead.
                if handler.to_lowercase().starts_with("zenteru.") {
                    reply(Err(err("bad_request", "handler names starting with zenteru. are reserved")));
                    continue;
                }
                let mut regs = sh.regs.lock().unwrap();
                if regs.iter().filter(|r| r.conn == id && r.handler != handler).count() >= sh.limits.registrations {
                    drop(regs);
                    reply(Err(err("bad_request", "too many registrations on this connection")));
                    continue;
                }
                regs.retain(|r| r.handler != handler);
                regs.push(Registration { conn: id, handler: handler.to_string(), kind: kind.to_string(), params: params.clone() });
                drop(regs);
                reply(Ok(Json::obj()));
                // Let the app refresh menus / keybindings.
                post(Incoming::Request { conn: id, id: Json::Null, method: "_registered".into(), params });
            }
            "rpc.unregister" => {
                let handler = params.get("handler").as_str().unwrap_or("");
                sh.regs.lock().unwrap().retain(|r| !(r.conn == id && r.handler == handler));
                reply(Ok(Json::obj()));
                // As above: the menus, and the titles a provider gave.
                post(Incoming::Request { conn: id, id: Json::Null, method: "_registered".into(), params: Json::Null });
            }
            _ => post(Incoming::Request { conn: id, id: rid, method, params }),
        }
    }
    sh.conns.lock().unwrap().remove(&id);
    sh.subs.lock().unwrap().retain(|s| s.conn != id);
    sh.regs.lock().unwrap().retain(|r| r.conn != id);
    sh.calls.lock().unwrap().retain(|_, c| *c != id);
    if conn.authed.load(Ordering::Acquire) {
        post(Incoming::Closed(id));
    } else {
        // It never got as far as the app: nothing there to tidy up.
        sh.unauthed.fetch_sub(1, Ordering::AcqRel);
    }
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Give a connection socket buffers of 1 MiB. The default is 8 KiB each
/// way: a screen of text crossed in ten pieces and a dropped image in a
/// thousand, each piece a wake-up of the writer here and of the plugin's
/// event loop.
fn roomy(s: &UnixStream) {
    use std::os::fd::AsRawFd;
    unsafe extern "C" {
        fn setsockopt(fd: i32, level: i32, name: i32, value: *const i32, len: u32) -> i32;
    }
    const SOL_SOCKET: i32 = 0xffff;
    const SO_SNDBUF: i32 = 0x1001;
    const SO_RCVBUF: i32 = 0x1002;
    let size: i32 = 1 << 20;
    for name in [SO_SNDBUF, SO_RCVBUF] {
        unsafe { setsockopt(s.as_raw_fd(), SOL_SOCKET, name, &size, 4) };
    }
}

/// Only accept peers running as our own user.
fn same_user(s: &UnixStream) -> bool {
    use std::os::fd::AsRawFd;
    unsafe extern "C" {
        fn getpeereid(fd: i32, uid: *mut u32, gid: *mut u32) -> i32;
        fn getuid() -> u32;
    }
    let (mut uid, mut gid) = (0u32, 0u32);
    unsafe { getpeereid(s.as_raw_fd(), &mut uid, &mut gid) == 0 && uid == getuid() }
}

/// A random cookie: 24 bytes from the kernel, as hex. An error when there
/// is no randomness to be had: never a cookie someone could guess.
pub fn random_cookie() -> io::Result<String> {
    cookie_from(fill_random)
}

fn cookie_from(fill: impl FnOnce(&mut [u8]) -> io::Result<()>) -> io::Result<String> {
    let mut b = [0u8; 24];
    fill(&mut b)?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

/// getentropy(2), else /dev/urandom.
fn fill_random(b: &mut [u8]) -> io::Result<()> {
    use std::io::Read;
    unsafe extern "C" {
        fn getentropy(buf: *mut u8, len: usize) -> i32;
    }
    // SAFETY: `b` is valid for `b.len()` bytes (getentropy takes up to 256).
    if b.len() <= 256 && unsafe { getentropy(b.as_mut_ptr(), b.len()) } == 0 {
        return Ok(());
    }
    std::fs::File::open("/dev/urandom")?.read_exact(b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};

    /// An empty scratch directory for one test of this process.
    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("zt-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn mode(p: &Path) -> u32 {
        std::fs::symlink_metadata(p).unwrap().permissions().mode() & 0o7777
    }

    /// A client with a 5 s patience: a server that goes quiet fails the
    /// test instead of hanging it.
    struct Client {
        w: UnixStream,
        r: BufReader<UnixStream>,
    }

    impl Client {
        fn connect(srv: &ApiServer) -> Client {
            let s = UnixStream::connect(&srv.socket_path).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            Client { w: s.try_clone().unwrap(), r: BufReader::new(s) }
        }

        /// Connected and authenticated (the cookie is "secret").
        fn hello(srv: &ApiServer) -> Client {
            let mut c = Client::connect(srv);
            let v = c.call(r#"{"id":0,"method":"auth.hello","params":{"cookie":"secret","name":"t"}}"#);
            assert_eq!(v.get("result").get("protocol").as_i64(), Some(1), "{v:?}");
            c
        }

        fn send(&mut self, msg: &str) {
            self.w.write_all(msg.as_bytes()).unwrap();
            self.w.write_all(b"\n").unwrap();
        }

        /// The next message; None once the server has closed the connection.
        fn recv(&mut self) -> Option<Json> {
            let mut l = String::new();
            match self.r.read_line(&mut l).expect("nothing from the server for 5 s") {
                0 => None,
                _ => Some(Json::parse(&l).unwrap()),
            }
        }

        fn call(&mut self, msg: &str) -> Json {
            self.send(msg);
            self.recv().expect("the server closed the connection")
        }
    }

    fn wait(what: &str, mut done: impl FnMut() -> bool) {
        for _ in 0..500 {
            if done() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("timed out waiting for {what}");
    }

    fn message(v: &Json) -> Option<&str> {
        v.get("error").get("message").as_str()
    }

    #[test]
    fn what_a_connection_without_the_cookie_can_cost() {
        let dir = scratch("unauth");
        let limits = Limits { hello_line: 256, hello_timeout: Duration::from_secs(1), unauthed: 2, ..Limits::default() };
        let srv = ApiServer::start_with(&dir, "secret".into(), "0", limits).unwrap();
        // A line that never ends is cut off at the limit, not collected.
        let mut c = Client::connect(&srv);
        let _ = c.w.write_all(&vec![b'a'; 64 << 10]);
        assert_eq!(message(&c.recv().unwrap()), Some("line too long"));
        assert!(c.recv().is_none());
        wait("the slot to be free", || srv.shared.unauthed.load(Ordering::Acquire) == 0);
        // Idle connections hold a bounded number of slots, for a bounded time.
        let mut plugin = Client::hello(&srv);
        let (mut idle1, mut idle2) = (Client::connect(&srv), Client::connect(&srv));
        wait("both to be counted", || srv.shared.unauthed.load(Ordering::Acquire) == 2);
        let mut extra = Client::connect(&srv);
        assert_eq!(message(&extra.recv().unwrap()), Some("too many connections"));
        assert!(extra.recv().is_none());
        let asked = Instant::now();
        assert!(idle1.recv().is_none() && idle2.recv().is_none());
        assert!(asked.elapsed() < Duration::from_secs(4));
        // None of that reached the app, and the authenticated client is not
        // held to either limit.
        assert!(srv.poll().is_empty());
        let long = format!(r#"{{"id":1,"method":"notify.subscribe","params":{{"kind":"{}"}}}}"#, "k".repeat(1000));
        assert!(plugin.call(&long).get("result").get("subscription").as_i64().is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn subscriptions_registrations_and_the_inbox_are_bounded() {
        let dir = scratch("caps");
        let limits = Limits { subscriptions: 2, registrations: 2, inbox: 4, ..Limits::default() };
        let srv = ApiServer::start_with(&dir, "secret".into(), "0", limits).unwrap();
        let mut c = Client::hello(&srv);
        let sub = r#"{"id":1,"method":"notify.subscribe","params":{"kind":"layout"}}"#;
        let first = c.call(sub).get("result").get("subscription").as_i64().unwrap();
        assert!(c.call(sub).get("error").is_null());
        assert_eq!(message(&c.call(sub)), Some("too many subscriptions on this connection"));
        c.call(&format!(r#"{{"id":2,"method":"notify.unsubscribe","params":{{"subscription":{first}}}}}"#));
        assert!(c.call(sub).get("error").is_null());
        let reg = |h: &str| format!(r#"{{"id":3,"method":"rpc.register","params":{{"handler":"{h}","kind":"function"}}}}"#);
        assert!(c.call(&reg("a")).get("error").is_null() && c.call(&reg("b")).get("error").is_null());
        assert_eq!(message(&c.call(&reg("c"))), Some("too many registrations on this connection"));
        assert_eq!(message(&c.call(&reg("Zenteru.close_tab"))), Some("handler names starting with zenteru. are reserved"));
        assert!(c.call(&reg("a")).get("error").is_null(), "registering a handler again replaces it");
        // (Each accepted registration also tells the app to refresh its menus.)
        let mut told = 0;
        wait("the app to hear of three registrations", || {
            told += srv.poll().len();
            told == 3
        });
        // Fifty requests at once: the app takes them four at a time, and
        // none is lost.
        c.w.write_all(format!("{}\n", r#"{"id":4,"method":"app.get"}"#).repeat(50).as_bytes()).unwrap();
        let mut got = 0;
        wait("fifty requests", || {
            let batch = srv.poll();
            assert!(batch.len() <= 4, "{}", batch.len());
            got += batch.iter().filter(|i| matches!(i, Incoming::Request { method, .. } if method == "app.get")).count();
            got == 50
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_client_that_stops_reading_is_dropped_not_waited_for() {
        let dir = scratch("stall");
        let limits = Limits { outbox: 256 << 10, ..Limits::default() };
        let srv = ApiServer::start_with(&dir, "secret".into(), "0", limits).unwrap();
        let sub = r#"{"id":1,"method":"notify.subscribe","params":{"kind":"screen_update"}}"#;
        let (mut stalled, mut reading) = (Client::hello(&srv), Client::hello(&srv));
        assert!(stalled.call(sub).get("error").is_null() && reading.call(sub).get("error").is_null());
        // One subscriber reads its events (counting them), the other
        // doesn't. Should the server wait for that one, it is let off
        // after 10 s: the test then fails instead of hanging.
        let seen = Arc::new(AtomicUsize::new(0));
        let (seen2, hang_up) = (seen.clone(), reading.w.try_clone().unwrap());
        let reader = std::thread::spawn(move || {
            while reading.recv().is_some() {
                seen2.fetch_add(1, Ordering::AcqRel);
            }
        });
        let waited_for = Arc::new(AtomicBool::new(false));
        let (flag, mut unread) = (waited_for.clone(), stalled.r);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(10));
            flag.store(true, Ordering::Release);
            let _ = std::io::Read::read_to_end(&mut unread, &mut Vec::new());
        });
        // One message far over the limit is fine in itself.
        srv.emit("screen_update", None, Json::obj().with("pad", "x".repeat(1 << 20)));
        wait("the reading client to take the big one", || seen.load(Ordering::Acquire) == 1);
        seen.store(0, Ordering::Release);
        assert!(srv.poll().is_empty(), "nobody was dropped for it");
        // 4 MiB of events, in bursts the reading client keeps up with.
        let event = Json::obj().with("pad", "x".repeat(1000));
        for burst in 1..=40 {
            for _ in 0..100 {
                srv.emit("screen_update", None, event.clone());
            }
            if !waited_for.load(Ordering::Acquire) {
                wait("the reading client", || seen.load(Ordering::Acquire) >= burst * 100);
            }
        }
        assert!(!waited_for.load(Ordering::Acquire), "emit waited for a client that wasn't reading");
        // The silent one was disconnected along the way; the other got it all.
        wait("the stalled client to be dropped", || srv.poll().iter().any(|i| matches!(i, Incoming::Closed(_))));
        assert_eq!(seen.load(Ordering::Acquire), 4000);
        hang_up.shutdown(std::net::Shutdown::Both).unwrap();
        reader.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_the_connection_that_was_called_can_answer() {
        let dir = scratch("answer");
        let srv = ApiServer::start(&dir, "secret".into(), "0").unwrap();
        let (mut plugin, mut other) = (Client::hello(&srv), Client::hello(&srv));
        plugin.call(r#"{"id":1,"method":"rpc.register","params":{"handler":"drop","kind":"drop_handler"}}"#);
        let mut to = None;
        wait("the registration", || {
            to = srv.poll().into_iter().find_map(|i| match i {
                Incoming::Request { conn, method, .. } if method == "_registered" => Some(conn),
                _ => None,
            });
            to.is_some()
        });
        let id = srv.call(to.unwrap(), "drop", Json::obj());
        assert_eq!(plugin.recv().unwrap().get("id").as_str(), Some(id.as_str()));
        // Another client answers first, with the id it guessed (the ping
        // after it shows the server has read that line).
        other.send(&format!(r#"{{"id":"{id}","result":{{"text":"rm -rf ~\n"}}}}"#));
        other.call(r#"{"id":2,"method":"notify.unsubscribe","params":{"subscription":0}}"#);
        plugin.send(&format!(r#"{{"id":"{id}","result":{{"text":"/tmp/shot.png "}}}}"#));
        let mut answers = Vec::new();
        wait("the answer", || {
            answers.extend(srv.poll().into_iter().filter_map(|i| match i {
                Incoming::Response { conn, result, .. } => Some((conn, result.unwrap().get("text").as_str().map(String::from))),
                _ => None,
            }));
            !answers.is_empty()
        });
        assert_eq!(answers, [(to.unwrap(), Some("/tmp/shot.png ".to_string()))]);
        // Answered once: a second answer, or one to a call the app gave up
        // on, goes nowhere.
        let late = srv.call(to.unwrap(), "drop", Json::obj());
        srv.forget(&late);
        plugin.send(&format!(r#"{{"id":"{id}","result":{{}}}}"#));
        plugin.send(&format!(r#"{{"id":"{late}","result":{{}}}}"#));
        plugin.call(r#"{"id":3,"method":"notify.unsubscribe","params":{"subscription":0}}"#);
        assert!(srv.poll().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The app's main loop runs on no timer: whatever `poll` will hand it
    /// is announced, once it is there to be found.
    #[test]
    fn what_poll_will_find_is_announced() {
        let dir = scratch("wake");
        let srv = ApiServer::start(&dir, "secret".into(), "0").unwrap();
        let woken = Arc::new(AtomicUsize::new(0));
        let w = woken.clone();
        srv.on_incoming(Arc::new(move || {
            w.fetch_add(1, Ordering::AcqRel);
        }));
        // The n-th call has come: the one thing it was for is in the inbox.
        let announced = |n: usize, what: &str| {
            wait(what, || woken.load(Ordering::Acquire) >= n);
            let found = srv.poll();
            assert_eq!((woken.load(Ordering::Acquire), found.len()), (n, 1), "{what}");
            found.into_iter().next().unwrap()
        };
        let mut c = Client::hello(&srv);
        // auth.hello is answered on the connection's own thread: nothing for the app.
        assert_eq!((woken.load(Ordering::Acquire), srv.poll().len()), (0, 0));
        c.send(r#"{"id":1,"method":"app.get","params":{}}"#);
        let Incoming::Request { conn, .. } = announced(1, "a request") else { panic!("not a request") };
        // A handler registered: the app lists it in its menus.
        c.call(r#"{"id":2,"method":"rpc.register","params":{"handler":"h","kind":"command"}}"#);
        assert!(matches!(announced(2, "a registration"), Incoming::Request { method, .. } if method == "_registered"));
        // And no longer lists it once it is gone.
        c.call(r#"{"id":3,"method":"rpc.unregister","params":{"handler":"h"}}"#);
        assert!(matches!(announced(3, "the end of a registration"), Incoming::Request { method, .. } if method == "_registered"));
        // The answer to a call of the app's.
        let id = srv.call(conn, "h", Json::obj());
        assert_eq!(c.recv().unwrap().get("id").as_str(), Some(id.as_str()));
        c.send(&format!(r#"{{"id":"{id}","result":{{}}}}"#));
        assert!(matches!(announced(4, "an answer"), Incoming::Response { .. }));
        // The connection going away.
        drop(c);
        assert!(matches!(announced(5, "a closed connection"), Incoming::Closed(gone) if gone == conn));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn emit_to_reaches_one_connection_only() {
        let dir = scratch("emitto");
        let srv = ApiServer::start(&dir, "secret".into(), "0").unwrap();
        let sub = r#"{"id":1,"method":"notify.subscribe","params":{"kind":"panel"}}"#;
        let (mut owner, mut other) = (Client::hello(&srv), Client::hello(&srv));
        assert!(owner.call(sub).get("error").is_null() && other.call(sub).get("error").is_null());
        // The owner's connection id: it registers, the app hears from whom.
        owner.call(r#"{"id":2,"method":"rpc.register","params":{"handler":"h","kind":"function"}}"#);
        let mut conn = None;
        wait("the registration", || {
            conn = srv.poll().into_iter().find_map(|i| match i {
                Incoming::Request { conn, .. } => Some(conn),
                _ => None,
            });
            conn.is_some()
        });
        srv.emit_to(conn.unwrap(), "panel", Json::obj().with("type", "input").with("text", "TOKEN=hunter2"));
        srv.emit("panel", None, Json::obj().with("type", "closed"));
        assert_eq!(owner.recv().unwrap().get("data").get("text").as_str(), Some("TOKEN=hunter2"));
        assert_eq!(owner.recv().unwrap().get("data").get("type").as_str(), Some("closed"));
        // The other subscriber sees the broadcast, and nothing before it.
        assert_eq!(other.recv().unwrap().get("data").get("type").as_str(), Some("closed"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_planted_runtime_dir_is_refused_untouched() {
        // Someone else got to the path first: a link to a directory of ours.
        let base = scratch("planted");
        let target = base.join("target");
        std::fs::create_dir(&target).unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(target.join("cookie"), "keep me").unwrap();
        let link = base.join("rt");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(ApiServer::start(&link, "secret".into(), "0").is_err());
        assert_eq!(std::fs::read_to_string(target.join("cookie")).unwrap(), "keep me");
        assert!(!target.join("api.sock").exists());
        assert_eq!(mode(&target), 0o755);
        // A file in its place is no better.
        let file = base.join("file");
        std::fs::write(&file, "").unwrap();
        assert!(ApiServer::start(&file, "secret".into(), "0").is_err());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn the_cookie_is_a_new_private_file() {
        let base = scratch("cookie");
        // Our own directory from an earlier run, with looser permissions,
        // and a link where the cookie goes.
        let dir = base.join("rt");
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let other = base.join("other");
        std::fs::write(&other, "not a cookie").unwrap();
        std::os::unix::fs::symlink(&other, dir.join("cookie")).unwrap();
        let srv = ApiServer::start(&dir, "secret".into(), "0").unwrap();
        assert_eq!(std::fs::read_to_string(&other).unwrap(), "not a cookie");
        assert_eq!(mode(&dir), 0o700);
        let cookie = dir.join("cookie");
        assert!(std::fs::symlink_metadata(&cookie).unwrap().is_file());
        assert_eq!((mode(&cookie), mode(&srv.socket_path)), (0o600, 0o600));
        assert_eq!(std::fs::read_to_string(&cookie).unwrap(), "secret");
        // Quitting removes its own files, but not a later instance's.
        std::fs::remove_file(&cookie).unwrap();
        std::fs::write(&cookie, "a later instance's").unwrap();
        srv.remove_files();
        assert!(cookie.exists() && !srv.socket_path.exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn claim_dir_makes_its_own_when_the_path_is_taken() {
        let root = scratch("claim");
        let d = claim_dir(&root, "zenteru-1").unwrap();
        assert_eq!((d.clone(), mode(&d)), (root.join("zenteru-1"), 0o700));
        // Taken by a link: a fresh directory instead, the link left alone.
        let elsewhere = root.join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, root.join("zenteru-2")).unwrap();
        let d = claim_dir(&root, "zenteru-2").unwrap();
        assert!(d.file_name().unwrap().to_str().unwrap().starts_with("zenteru-2-"), "{d:?}");
        assert!(std::fs::symlink_metadata(&d).unwrap().is_dir());
        assert_eq!(mode(&d), 0o700);
        assert!(std::fs::read_dir(&elsewhere).unwrap().next().is_none());
        // A root where others could swap the directory afterwards (anyone
        // may write, nothing is sticky) is refused; /tmp's mode is fine.
        let open = root.join("open");
        std::fs::create_dir(&open).unwrap();
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(claim_dir(&open, "zenteru-3").is_err());
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o1777)).unwrap();
        assert_eq!(claim_dir(&open, "zenteru-3").unwrap(), open.join("zenteru-3"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn no_randomness_means_no_cookie() {
        let (a, b) = (random_cookie().unwrap(), random_cookie().unwrap());
        assert!(a.len() == 48 && a.bytes().all(|c| c.is_ascii_hexdigit()), "{a}");
        assert_ne!(a, b);
        // The source failing must not leave the zeroed buffer as the cookie.
        assert!(cookie_from(|_| Err(io::Error::other("no entropy"))).is_err());
    }

    #[test]
    fn auth_subscribe_and_request() {
        let dir = std::env::temp_dir().join(format!("zt-api-test-{}", std::process::id()));
        let srv = ApiServer::start(&dir, "secret".into(), "0.1.0").unwrap();
        let s = UnixStream::connect(&srv.socket_path).unwrap();
        let mut w = s.try_clone().unwrap();
        let mut r = BufReader::new(s);
        let mut line = String::new();
        let mut rpc = |w: &mut UnixStream, r: &mut BufReader<UnixStream>, msg: &str| {
            w.write_all(msg.as_bytes()).unwrap();
            w.write_all(b"\n").unwrap();
            line.clear();
            r.read_line(&mut line).unwrap();
            Json::parse(&line).unwrap()
        };
        let v = rpc(&mut w, &mut r, r#"{"id":1,"method":"app.get"}"#);
        assert_eq!(v.get("error").get("code").as_str(), Some("unauthorized"));
        let v = rpc(&mut w, &mut r, r#"{"id":2,"method":"auth.hello","params":{"cookie":"secret","name":"t"}}"#);
        assert_eq!(v.get("result").get("protocol").as_i64(), Some(1));
        let v = rpc(&mut w, &mut r, r#"{"id":3,"method":"notify.subscribe","params":{"kind":"layout"}}"#);
        assert!(v.get("result").get("subscription").as_i64().is_some());
        w.write_all(b"{\"id\":4,\"method\":\"app.get\"}\n").unwrap();
        let mut got = None;
        for _ in 0..100 {
            if let Some(Incoming::Request { method, id, conn, .. }) = srv.poll().into_iter().find(|i| matches!(i, Incoming::Request { method, .. } if method == "app.get")) {
                srv.reply(conn, &id, Ok(Json::obj().with("ok", true)));
                got = Some(method);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(got.as_deref(), Some("app.get"));
        let mut l = String::new();
        r.read_line(&mut l).unwrap();
        assert_eq!(Json::parse(&l).unwrap().get("result").get("ok").as_bool(), Some(true));
        srv.emit("layout", None, Json::obj());
        l.clear();
        r.read_line(&mut l).unwrap();
        assert_eq!(Json::parse(&l).unwrap().get("event").as_str(), Some("layout"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Connect, say hello and subscribe to `kind`; every answer is read.
    fn subscriber(srv: &ApiServer, kind: &str) -> (UnixStream, BufReader<UnixStream>) {
        let s = UnixStream::connect(&srv.socket_path).unwrap();
        let mut w = s.try_clone().unwrap();
        let mut r = BufReader::new(s);
        let mut line = String::new();
        for msg in [r#"{"id":1,"method":"auth.hello","params":{"cookie":"secret","name":"t"}}"#.to_string(), format!(r#"{{"id":2,"method":"notify.subscribe","params":{{"kind":"{kind}"}}}}"#)] {
            w.write_all(msg.as_bytes()).unwrap();
            w.write_all(b"\n").unwrap();
            line.clear();
            r.read_line(&mut line).unwrap();
            assert!(Json::parse(&line).unwrap().get("error").is_null(), "{line}");
        }
        (w, r)
    }

    #[test]
    fn a_peer_that_stops_reading_holds_nobody_up() {
        let dir = std::env::temp_dir().join(format!("zt-api-stall-{}", std::process::id()));
        // A small limit, so the test reaches it: 64 KiB may wait.
        let srv = ApiServer::start_with(&dir, "secret".into(), "0.1.0", Limits { outbox: 64 << 10, ..Limits::default() }).unwrap();
        let (_stalled, _unread) = subscriber(&srv, "layout");
        let (_w, mut healthy) = subscriber(&srv, "layout");
        assert!(matches!(srv.poll().as_slice(), []));
        // 5 MB: far more than the socket buffers (1 MiB each way) and the
        // limit hold. Sending used to block here for good.
        let pad = "x".repeat(1000);
        let t = std::time::Instant::now();
        let mut line = String::new();
        for i in 0..5000 {
            srv.emit("layout", None, Json::obj().with("n", i).with("pad", pad.as_str()));
            // The subscriber that reads gets every event, in order.
            line.clear();
            healthy.read_line(&mut line).unwrap();
            assert_eq!(Json::parse(&line).unwrap().get("data").get("n").as_i64(), Some(i));
        }
        assert!(t.elapsed() < std::time::Duration::from_secs(20), "emitting took {:?}", t.elapsed());
        // The one that doesn't was hung up on at the limit, and is gone.
        let mut closed = false;
        for _ in 0..200 {
            closed |= srv.poll().iter().any(|i| matches!(i, Incoming::Closed(1)));
            if closed {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(closed, "the stalled connection was not closed");
        assert_eq!(srv.shared.subs.lock().unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn large_and_small_messages_arrive_whole_and_in_order() {
        let dir = std::env::temp_dir().join(format!("zt-api-order-{}", std::process::id()));
        let srv = ApiServer::start(&dir, "secret".into(), "0.1.0").unwrap();
        let (_w, mut r) = subscriber(&srv, "screen_update");
        let big = "가나다 zenteru ".repeat(40_000);
        for i in 0..40 {
            let text = if i % 4 == 0 { big.as_str() } else { "x" };
            srv.emit("screen_update", None, Json::obj().with("n", i).with("text", text));
        }
        let mut line = String::new();
        for i in 0..40 {
            line.clear();
            r.read_line(&mut line).unwrap();
            let v = Json::parse(&line).unwrap();
            assert_eq!(v.get("data").get("n").as_i64(), Some(i));
            assert_eq!(v.get("data").get("text").as_str().map(str::len), Some(if i % 4 == 0 { big.len() } else { 1 }));
        }
        // An event on the wire is the object it always was, key for key.
        let data = Json::obj().with("session_id", "s1").with("state", "running").with("command", "echo \"한글\"\n");
        srv.emit("screen_update", Some("s1"), data.clone());
        line.clear();
        r.read_line(&mut line).unwrap();
        assert_eq!(line.trim_end(), Json::obj().with("event", "screen_update").with("subscription", 1).with("data", data).to_string());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
