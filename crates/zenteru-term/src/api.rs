//! The plugin API server (docs/PROTOCOL.md): a Unix socket speaking
//! newline-delimited JSON. Connection handling, cookie auth, subscriptions
//! and registrations live here; the app answers everything else from its
//! main loop via `poll` / `reply`.

use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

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

/// The most that may wait to be written to one connection. A peer this far
/// behind has stopped reading: it is hung up on, so the queue of a stalled
/// plugin can't grow without bound. (One message may be tens of megabytes:
/// a dropped image travels inline.)
const MAX_QUEUED: usize = 256 << 20;

struct Conn {
    /// Lines on their way to the peer. A thread of the connection's own
    /// writes them (`write_lines`), so nobody who sends, the app's main
    /// thread above all, ever waits for a plugin to read.
    out: Sender<String>,
    /// Bytes in `out` that are not written yet.
    queued: Arc<AtomicUsize>,
    /// For hanging up.
    stream: UnixStream,
    authed: Mutex<bool>,
    name: Mutex<String>,
}

impl Conn {
    fn push(&self, line: String, max_queued: usize) {
        if self.queued.fetch_add(line.len(), Ordering::AcqRel) + line.len() > max_queued {
            // The reader thread sees the hang-up and tidies the connection away.
            let _ = self.stream.shutdown(std::net::Shutdown::Both);
            return;
        }
        let _ = self.out.send(line);
    }
}

struct Shared {
    conns: Mutex<HashMap<ConnId, Arc<Conn>>>,
    subs: Mutex<Vec<Subscription>>,
    regs: Mutex<Vec<Registration>>,
    cookie: String,
    version: String,
    next_sub: AtomicU64,
    max_queued: usize,
}

pub struct ApiServer {
    shared: Arc<Shared>,
    inbox: Receiver<Incoming>,
    next_call: AtomicU64,
    pub socket_path: PathBuf,
}

impl ApiServer {
    /// Bind `dir/api.sock` (dir is created 0700) and start accepting.
    pub fn start(dir: &Path, cookie: String, version: &str) -> io::Result<ApiServer> {
        Self::start_with(dir, cookie, version, MAX_QUEUED)
    }

    fn start_with(dir: &Path, cookie: String, version: &str, max_queued: usize) -> io::Result<ApiServer> {
        std::fs::create_dir_all(dir)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        let socket_path = dir.join("api.sock");
        let _ = std::fs::remove_file(&socket_path);
        let listener = UnixListener::bind(&socket_path)?;
        std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600))?;
        let cookie_path = dir.join("cookie");
        std::fs::write(&cookie_path, &cookie)?;
        std::fs::set_permissions(&cookie_path, std::fs::Permissions::from_mode(0o600))?;

        let shared = Arc::new(Shared {
            conns: Mutex::new(HashMap::new()),
            subs: Mutex::new(Vec::new()),
            regs: Mutex::new(Vec::new()),
            cookie,
            version: version.to_string(),
            next_sub: AtomicU64::new(1),
            max_queued,
        });
        let (tx, rx) = channel();
        let sh = shared.clone();
        std::thread::Builder::new().name("api-accept".into()).spawn(move || {
            let mut next: ConnId = 1;
            for stream in listener.incoming().flatten() {
                if !same_user(&stream) {
                    continue;
                }
                roomy(&stream);
                let id = next;
                next += 1;
                let (Ok(w), Ok(hangup)) = (stream.try_clone(), stream.try_clone()) else { continue };
                let (out, lines) = channel();
                let queued = Arc::new(AtomicUsize::new(0));
                let conn = Arc::new(Conn { out, queued: queued.clone(), stream: hangup, authed: Mutex::new(false), name: Mutex::new(String::new()) });
                if std::thread::Builder::new().name(format!("api-out-{id}")).spawn(move || write_lines(w, lines, queued)).is_err() {
                    continue;
                }
                sh.conns.lock().unwrap().insert(id, conn.clone());
                let (sh2, tx2) = (sh.clone(), tx.clone());
                let _ = std::thread::Builder::new().name(format!("api-conn-{id}")).spawn(move || serve(id, stream, conn, sh2, tx2));
            }
        })?;
        Ok(ApiServer { shared, inbox: rx, next_call: AtomicU64::new(1), socket_path })
    }

    /// Everything that arrived since the last poll.
    pub fn poll(&self) -> Vec<Incoming> {
        self.inbox.try_iter().collect()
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
        let wanted = |s: &&Subscription| match (&s.session_id, session_id) {
            (Some(want), Some(have)) => want == have || want == "all",
            _ => true,
        };
        let to: Vec<(ConnId, u64)> = self.shared.subs.lock().unwrap().iter().filter(|s| s.kind == kind).filter(wanted).map(|s| (s.conn, s.id)).collect();
        if to.is_empty() {
            return;
        }
        // {"data":…,"event":…,"subscription":N}: the same for every
        // subscriber up to its number, so that much is written once.
        let head = format!("{{\"data\":{},\"event\":{},\"subscription\":", data.to_string(), Json::from(kind).to_string());
        for (conn, id) in to {
            let c = self.shared.conns.lock().unwrap().get(&conn).cloned();
            if let Some(c) = c {
                c.push(format!("{head}{id}}}\n"), self.shared.max_queued);
            }
        }
    }

    pub fn has_subscribers(&self, kind: &str) -> bool {
        self.shared.subs.lock().unwrap().iter().any(|s| s.kind == kind)
    }

    /// Start a server-initiated call; the answer arrives as `Incoming::Response`.
    pub fn call(&self, conn: ConnId, handler: &str, args: Json) -> String {
        let id = format!("srv{}", self.next_call.fetch_add(1, Ordering::Relaxed));
        let msg = Json::obj()
            .with("id", id.as_str())
            .with("method", "rpc.invoke")
            .with("params", Json::obj().with("handler", handler).with("args", args));
        send(&self.shared, conn, &msg);
        id
    }

    pub fn registrations(&self, kind: &str) -> Vec<Registration> {
        self.shared.regs.lock().unwrap().iter().filter(|r| r.kind == kind).cloned().collect()
    }

    pub fn registration(&self, handler: &str) -> Option<Registration> {
        self.shared.regs.lock().unwrap().iter().find(|r| r.handler == handler).cloned()
    }
}

/// Queue a message for a connection. Never blocks: see `Conn`.
fn send(sh: &Shared, conn: ConnId, msg: &Json) {
    let c = sh.conns.lock().unwrap().get(&conn).cloned();
    if let Some(c) = c {
        let mut line = msg.to_string();
        line.push('\n');
        c.push(line, sh.max_queued);
    }
}

/// The writing side of a connection: lines go out in the order they were
/// queued, as many as are waiting in one write. Ends when the connection
/// is gone (its `Conn` dropped) or can't be written to.
fn write_lines(mut stream: UnixStream, lines: Receiver<String>, queued: Arc<AtomicUsize>) {
    for mut buf in lines.iter() {
        while buf.len() < 64 << 10 {
            match lines.try_recv() {
                Ok(more) => buf.push_str(&more),
                Err(_) => break,
            }
        }
        let ok = stream.write_all(buf.as_bytes()).is_ok();
        queued.fetch_sub(buf.len(), Ordering::AcqRel);
        if !ok {
            let _ = stream.shutdown(std::net::Shutdown::Both);
            return;
        }
    }
}

fn err(code: &str, m: &str) -> Json {
    Json::obj().with("code", code).with("message", m)
}

fn serve(id: ConnId, stream: UnixStream, conn: Arc<Conn>, sh: Arc<Shared>, tx: Sender<Incoming>) {
    let reader = BufReader::new(stream);
    for line in reader.split(b'\n') {
        let Ok(line) = line else { break };
        if line.len() > 32 << 20 {
            break;
        }
        let Ok(text) = String::from_utf8(line) else { continue };
        if text.trim().is_empty() {
            continue;
        }
        let msg = match Json::parse(&text) {
            Ok(m) => m,
            Err(e) => {
                send(&sh, id, &Json::obj().with("id", Json::Null).with("error", err("bad_request", &e)));
                continue;
            }
        };
        let rid = msg.get("id").clone();
        // A response to one of our calls?
        if msg.get("method").is_null() {
            if let Some(s) = rid.as_str() {
                let result = if msg.get("error").is_null() { Ok(msg.get("result").clone()) } else { Err(msg.get("error").clone()) };
                if *conn.authed.lock().unwrap() {
                    let _ = tx.send(Incoming::Response { conn: id, id: s.to_string(), result });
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
                *conn.authed.lock().unwrap() = true;
                *conn.name.lock().unwrap() = params.get("name").as_str().unwrap_or("plugin").to_string();
                reply(Ok(Json::obj().with("app", "zenteru").with("version", sh.version.as_str()).with("protocol", 1)));
            } else {
                reply(Err(err("unauthorized", "bad cookie")));
            }
            continue;
        }
        if !*conn.authed.lock().unwrap() {
            reply(Err(err("unauthorized", "call auth.hello first")));
            continue;
        }
        match method.as_str() {
            "notify.subscribe" => {
                let Some(kind) = params.get("kind").as_str() else {
                    reply(Err(err("bad_request", "kind required")));
                    continue;
                };
                let sid = sh.next_sub.fetch_add(1, Ordering::Relaxed);
                sh.subs.lock().unwrap().push(Subscription {
                    conn: id,
                    id: sid,
                    kind: kind.to_string(),
                    session_id: params.get("session_id").as_str().map(String::from),
                });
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
                let mut regs = sh.regs.lock().unwrap();
                regs.retain(|r| r.handler != handler);
                regs.push(Registration { conn: id, handler: handler.to_string(), kind: kind.to_string(), params: params.clone() });
                drop(regs);
                reply(Ok(Json::obj()));
                // Let the app refresh menus / keybindings.
                let _ = tx.send(Incoming::Request { conn: id, id: Json::Null, method: "_registered".into(), params });
            }
            "rpc.unregister" => {
                let handler = params.get("handler").as_str().unwrap_or("");
                sh.regs.lock().unwrap().retain(|r| !(r.conn == id && r.handler == handler));
                reply(Ok(Json::obj()));
            }
            _ => {
                let _ = tx.send(Incoming::Request { conn: id, id: rid, method, params });
            }
        }
    }
    sh.conns.lock().unwrap().remove(&id);
    sh.subs.lock().unwrap().retain(|s| s.conn != id);
    sh.regs.lock().unwrap().retain(|r| r.conn != id);
    let _ = tx.send(Incoming::Closed(id));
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

/// A random hex cookie from /dev/urandom.
pub fn random_cookie() -> String {
    use std::io::Read;
    let mut b = [0u8; 24];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        let _ = f.read_exact(&mut b);
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};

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
        let srv = ApiServer::start_with(&dir, "secret".into(), "0.1.0", 64 << 10).unwrap();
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
