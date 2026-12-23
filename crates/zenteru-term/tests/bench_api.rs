//! Headless measurements of the plugin API server (api.rs) and json.rs.
//! Ignored by default; run them one at a time, in release mode:
//!
//!   cargo test --release -p zenteru-term --test bench_api -- --ignored --nocapture --test-threads=1
//!
//! Each test uses its own directory under the temp dir (never the app's
//! runtime dir) and prints "bench: ..." lines.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use zenteru_term::api::{ApiServer, Incoming};
use zenteru_term::json::Json;

fn dir(tag: &str) -> PathBuf {
    std::env::temp_dir().join(format!("zt-bench-{tag}-{}", std::process::id()))
}

/// Connect, authenticate, and subscribe to kind (if any). Returns the
/// stream with every answer read off it.
fn client(srv: &ApiServer, kind: Option<&str>) -> UnixStream {
    let s = UnixStream::connect(&srv.socket_path).unwrap();
    let mut w = s.try_clone().unwrap();
    let mut r = BufReader::new(s.try_clone().unwrap());
    let mut line = String::new();
    w.write_all(b"{\"id\":1,\"method\":\"auth.hello\",\"params\":{\"cookie\":\"c\",\"name\":\"bench\"}}\n").unwrap();
    r.read_line(&mut line).unwrap();
    assert!(line.contains("protocol"), "{line}");
    if let Some(kind) = kind {
        line.clear();
        w.write_all(format!("{{\"id\":2,\"method\":\"notify.subscribe\",\"params\":{{\"kind\":\"{kind}\"}}}}\n").as_bytes()).unwrap();
        r.read_line(&mut line).unwrap();
        assert!(line.contains("subscription"), "{line}");
    }
    s
}

fn min_of(runs: usize, mut f: impl FnMut() -> Duration) -> Duration {
    (0..runs).map(|_| f()).min().unwrap()
}

/// A plugin that subscribed and then stopped reading (busy, stopped in a
/// debugger, deadlocked): how long does the thread that emits wait?
#[test]
#[ignore]
fn stalled_subscriber() {
    let d = dir("stalled");
    let srv = ApiServer::start(&d, "c".into(), "0").unwrap();
    let stalled = client(&srv, Some("layout"));
    const EVENTS: u64 = 20_000;
    let done = Arc::new(AtomicU64::new(0));
    let worst_us = Arc::new(AtomicU64::new(0));
    let finished = Arc::new(AtomicBool::new(false));
    let (done2, worst2, fin2) = (done.clone(), worst_us.clone(), finished.clone());
    let t0 = Instant::now();
    let h = std::thread::spawn(move || {
        for _ in 0..EVENTS {
            let t = Instant::now();
            srv.emit("layout", None, Json::obj());
            worst2.fetch_max(t.elapsed().as_micros() as u64, Ordering::Relaxed);
            done2.fetch_add(1, Ordering::Relaxed);
        }
        fin2.store(true, Ordering::Release);
        srv
    });
    // The emitting thread stands in for the app's main thread: give it 3 s.
    while !finished.load(Ordering::Acquire) && t0.elapsed() < Duration::from_secs(3) {
        std::thread::sleep(Duration::from_millis(5));
    }
    let blocked = !finished.load(Ordering::Acquire);
    let n = done.load(Ordering::Relaxed);
    println!(
        "bench: stalled_subscriber: {n}/{EVENTS} events emitted in {:.1} ms; emitter {}; worst single emit {} us",
        t0.elapsed().as_secs_f64() * 1e3,
        if blocked { "STILL BLOCKED after 3 s (the main thread would be frozen)" } else { "never blocked" },
        worst_us.load(Ordering::Relaxed),
    );
    // Let the emitter go: the plugin goes away.
    drop(stalled);
    let _srv = h.join().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// Subscribers that read as fast as they can: cost of an emit on the
/// emitting (main) thread, and how long until everything is delivered.
#[test]
#[ignore]
fn healthy_subscribers() {
    let d = dir("healthy");
    let srv = ApiServer::start(&d, "c".into(), "0").unwrap();
    const SUBS: usize = 3;
    const EVENTS: usize = 50_000;
    let readers: Vec<std::thread::JoinHandle<usize>> = (0..SUBS)
        .map(|_| {
            let s = client(&srv, Some("prompt"));
            std::thread::spawn(move || {
                let mut r = BufReader::new(s);
                let mut line = String::new();
                let mut n = 0;
                while n < EVENTS {
                    line.clear();
                    if r.read_line(&mut line).unwrap_or(0) == 0 {
                        break;
                    }
                    n += 1;
                }
                n
            })
        })
        .collect();
    let data = Json::obj().with("session_id", "s12").with("state", "running").with("command", "cargo build --release").with("exit_status", Json::Null).with("cwd", "/Users/someone/Projects/zenteru");
    let t0 = Instant::now();
    for _ in 0..EVENTS {
        srv.emit("prompt", Some("s12"), data.clone());
    }
    let emit = t0.elapsed();
    let got: Vec<usize> = readers.into_iter().map(|h| h.join().unwrap()).collect();
    let total = t0.elapsed();
    assert!(got.iter().all(|&n| n == EVENTS), "{got:?}");
    println!(
        "bench: healthy_subscribers: {SUBS} subscribers, {EVENTS} events: {:.2} us per emit on the emitting thread, all delivered after {:.1} ms",
        emit.as_secs_f64() * 1e6 / EVENTS as f64,
        total.as_secs_f64() * 1e3,
    );
    let _ = std::fs::remove_dir_all(&d);
}

/// Nobody subscribed: what an emit costs anyway.
#[test]
#[ignore]
fn no_subscribers() {
    let d = dir("nosubs");
    let srv = ApiServer::start(&d, "c".into(), "0").unwrap();
    let _other = client(&srv, Some("focus"));
    const N: usize = 2_000_000;
    let best = min_of(5, || {
        let t = Instant::now();
        for _ in 0..N {
            srv.emit("layout", None, Json::obj());
        }
        t.elapsed()
    });
    let best_check = min_of(5, || {
        let t = Instant::now();
        let mut any = false;
        for _ in 0..N {
            any |= srv.has_subscribers("screen_update");
        }
        assert!(!any);
        t.elapsed()
    });
    println!(
        "bench: no_subscribers: emit {:.1} ns, has_subscribers {:.1} ns",
        best.as_secs_f64() * 1e9 / N as f64,
        best_check.as_secs_f64() * 1e9 / N as f64
    );
    let _ = std::fs::remove_dir_all(&d);
}

/// A screenful of text as session.get_screen answers it (118 rows of 480
/// cells, half of them Korean / Japanese).
fn screen_reply(rows: usize) -> Json {
    let line: String = "가나다라마바사 zenteru ゼンテール 全角 │ fn main() { println!(\"hello\"); } ".chars().cycle().take(360).collect();
    let lines: Vec<Json> = (0..rows)
        .map(|i| {
            Json::obj()
                .with("line", 10_000 + i)
                .with("rel", i as i64 - rows as i64)
                .with("id", "0193e5a8-7c1e-7b2a-9f3d-5a6b7c8d9e0f")
                .with("landed_ms", 1_766_000_000_000u64)
                .with("text", line.as_str())
                .with("hard_eol", true)
                .with("password", false)
        })
        .collect();
    Json::obj().with("cols", 480).with("rows", rows).with("cursor", Json::obj().with("x", 3).with("y", 117)).with("first_line", 10_000).with("alt_screen", true).with("lines", Json::Arr(lines))
}

/// A large reply to a plugin that reads it at its own pace: how long is
/// the replying (main) thread held?
#[test]
#[ignore]
fn large_reply() {
    let d = dir("reply");
    let srv = ApiServer::start(&d, "c".into(), "0").unwrap();
    let s = client(&srv, None);
    let mut w = s.try_clone().unwrap();
    w.write_all(b"{\"id\":7,\"method\":\"session.get_screen\"}\n").unwrap();
    let (conn, id) = loop {
        if let Some(Incoming::Request { conn, id, .. }) = srv.poll().into_iter().next() {
            break (conn, id);
        }
        std::thread::sleep(Duration::from_millis(1));
    };
    // 10 000 lines: the most session.get_screen returns.
    let reply = screen_reply(10_000);
    let bytes = reply.to_string().len();
    // The plugin: reads 64 KiB at a time, like asyncio, with a little work
    // between reads.
    let reader = std::thread::spawn(move || {
        let mut s = s;
        let mut buf = vec![0u8; 64 * 1024];
        let mut n = 0usize;
        let t = Instant::now();
        while n < bytes {
            match s.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(k) => n += k,
            }
            std::thread::sleep(Duration::from_micros(200));
        }
        (n, t.elapsed())
    });
    let t = Instant::now();
    srv.reply(conn, &id, Ok(reply));
    let held = t.elapsed();
    let (n, took) = reader.join().unwrap();
    println!(
        "bench: large_reply: {:.1} MB reply: replying thread held {:.1} ms; the plugin had read {:.1} MB after {:.1} ms",
        bytes as f64 / 1e6,
        held.as_secs_f64() * 1e3,
        n as f64 / 1e6,
        took.as_secs_f64() * 1e3
    );
    let _ = std::fs::remove_dir_all(&d);
}

/// json.rs: serialise and parse the messages the app sends most.
#[test]
#[ignore]
fn json_cost() {
    let screen = screen_reply(118);
    let text = screen.to_string();
    const N: usize = 300;
    let ser = min_of(7, || {
        let t = Instant::now();
        for _ in 0..N {
            std::hint::black_box(screen.to_string());
        }
        t.elapsed()
    });
    let par = min_of(7, || {
        let t = Instant::now();
        for _ in 0..N {
            std::hint::black_box(Json::parse(&text).unwrap());
        }
        t.elapsed()
    });
    let clone = min_of(7, || {
        let t = Instant::now();
        for _ in 0..N {
            std::hint::black_box(screen.clone());
        }
        t.elapsed()
    });
    println!(
        "bench: json_cost: screen reply {} bytes: serialise {:.1} us ({:.0} MB/s), parse {:.1} us ({:.0} MB/s), clone {:.1} us",
        text.len(),
        ser.as_secs_f64() * 1e6 / N as f64,
        text.len() as f64 * N as f64 / ser.as_secs_f64() / 1e6,
        par.as_secs_f64() * 1e6 / N as f64,
        text.len() as f64 * N as f64 / par.as_secs_f64() / 1e6,
        clone.as_secs_f64() * 1e6 / N as f64,
    );
    let small = r#"{"id":4812,"method":"session.get_variable","params":{"session_id":"s12","name":"session.path"}}"#;
    const M: usize = 200_000;
    let par = min_of(7, || {
        let t = Instant::now();
        for _ in 0..M {
            std::hint::black_box(Json::parse(small).unwrap());
        }
        t.elapsed()
    });
    let v = Json::parse(small).unwrap();
    let ser = min_of(7, || {
        let t = Instant::now();
        for _ in 0..M {
            std::hint::black_box(v.to_string());
        }
        t.elapsed()
    });
    let build = min_of(7, || {
        let t = Instant::now();
        for i in 0..M {
            std::hint::black_box(Json::obj().with("event", "keystroke").with("subscription", 3).with("data", Json::obj().with("session_id", "s12").with("characters", "a").with("modifiers", Json::Arr(vec![])).with("key_code", i)));
        }
        t.elapsed()
    });
    println!(
        "bench: json_cost: request {} bytes: parse {:.0} ns, serialise {:.0} ns; build a keystroke event {:.0} ns",
        small.len(),
        par.as_secs_f64() * 1e9 / M as f64,
        ser.as_secs_f64() * 1e9 / M as f64,
        build.as_secs_f64() * 1e9 / M as f64,
    );
}

/// A request answered by a loop that polls 120 times a second (the app's
/// tick): how long a plugin waits for each answer.
#[test]
#[ignore]
fn request_round_trip_at_120hz() {
    let d = dir("rt");
    let srv = ApiServer::start(&d, "c".into(), "0").unwrap();
    let s = client(&srv, None);
    let stop = Arc::new(AtomicBool::new(false));
    let stop2 = stop.clone();
    let tick = std::thread::spawn(move || {
        let mut next = Instant::now();
        while !stop2.load(Ordering::Acquire) {
            for inc in srv.poll() {
                if let Incoming::Request { conn, id, .. } = inc {
                    srv.reply(conn, &id, Ok(Json::obj().with("value", "x")));
                }
            }
            // Like the app's timer: every 1/120 s, whatever the work took.
            next += Duration::from_micros(8333);
            std::thread::sleep(next.saturating_duration_since(Instant::now()));
        }
    });
    let mut w = s.try_clone().unwrap();
    let mut r = BufReader::new(s);
    let mut line = String::new();
    const N: usize = 200;
    let mut lat: Vec<f64> = Vec::new();
    for i in 0..N {
        // Requests come at any point of a tick.
        std::thread::sleep(Duration::from_micros(1000 + (i as u64 * 7919) % 8333));
        let t = Instant::now();
        w.write_all(format!("{{\"id\":{},\"method\":\"session.get_variable\",\"params\":{{}}}}\n", 10 + i).as_bytes()).unwrap();
        line.clear();
        r.read_line(&mut line).unwrap();
        lat.push(t.elapsed().as_secs_f64() * 1e3);
    }
    stop.store(true, Ordering::Release);
    tick.join().unwrap();
    lat.sort_by(|a, b| a.partial_cmp(b).unwrap());
    println!(
        "bench: request_round_trip_at_120hz: {N} requests: median {:.2} ms, mean {:.2} ms, p95 {:.2} ms, max {:.2} ms",
        lat[N / 2],
        lat.iter().sum::<f64>() / N as f64,
        lat[N * 95 / 100],
        lat[N - 1]
    );
    let _ = std::fs::remove_dir_all(&d);
}

/// An image dropped or pasted onto a session goes to the drop handlers
/// inline, as base64: what the main thread does to send an 8 MB one
/// (platform::pasteboard_items, app.rs try_drop, ApiServer::call).
#[test]
#[ignore]
fn image_drop_cost() {
    let image: Vec<u8> = (0..8_000_000u32).map(|i| (i.wrapping_mul(2654435761) >> 24) as u8).collect();
    let time = |f: &mut dyn FnMut()| min_of(5, || {
        let t = Instant::now();
        f();
        t.elapsed()
    })
    .as_secs_f64() * 1e3;
    let mut b64 = String::new();
    let encode = time(&mut || b64 = zenteru_term::base64::encode(&image));
    let items = Json::Arr(vec![Json::obj().with("kind", "data").with("uti", "public.png").with("name", "clipboard.png").with("base64", b64.as_str())]);
    let clone = time(&mut || {
        std::hint::black_box(items.clone());
    });
    let msg = Json::obj().with("id", "srv1").with("method", "rpc.invoke").with("params", Json::obj().with("handler", "fileholder.drop").with("args", Json::obj().with("items", items.clone())));
    let mut text = String::new();
    let serialise = time(&mut || text = msg.to_string());
    let parse = time(&mut || {
        std::hint::black_box(Json::parse(&text).unwrap());
    });
    let mut back = Vec::new();
    let decode = time(&mut || back = zenteru_term::base64::decode(&b64).unwrap());
    assert_eq!(back.len(), image.len());
    println!(
        "bench: image_drop_cost: 8 MB image: base64 encode {encode:.1} ms, clone of the items {clone:.1} ms, serialise {serialise:.1} ms ({:.1} ms on the main thread per handler asked); parse {parse:.1} ms, base64 decode {decode:.1} ms",
        encode + clone + serialise
    );
}

/// The real Python client against the real server: what a plugin waits for
/// a small answer and for a screen of text. The server side answers at
/// once (no tick), so this is the cost of the two ends and the socket.
/// Needs python3 on PATH; the client is the one in python/zenteru.
#[test]
#[ignore]
fn python_client_round_trips() {
    let d = dir("py");
    let srv = ApiServer::start(&d, "c".into(), "0").unwrap();
    let sock = srv.socket_path.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let stop2 = stop.clone();
    let (screen, scrollback) = (screen_reply(118), screen_reply(10_000));
    let answer = std::thread::spawn(move || {
        while !stop2.load(Ordering::Acquire) {
            for inc in srv.poll() {
                if let Incoming::Request { conn, id, method, params } = inc {
                    let r = match (method.as_str(), params.get("count").is_null()) {
                        ("session.get_screen", true) => screen.clone(),
                        ("session.get_screen", false) => scrollback.clone(),
                        _ => Json::obj().with("value", "x"),
                    };
                    srv.reply(conn, &id, Ok(r));
                }
            }
            std::thread::sleep(Duration::from_micros(20));
        }
    });
    let script = r#"
import asyncio, time
import zenteru

async def main():
    conn = await zenteru.Connection.async_create(name="bench")
    out = []
    for label, method, params, n in (
        ("a variable", "session.get_variable", {"session_id": "s1"}, 2000),
        ("a screen (81 KB)", "session.get_screen", {"session_id": "s1"}, 500),
        ("10000 lines (6.9 MB)", "session.get_screen", {"session_id": "s1", "count": 10000}, 5),
    ):
        best = float("inf")
        for _ in range(3):
            t = time.perf_counter()
            for _ in range(n):
                await conn.async_call(method, params)
            best = min(best, (time.perf_counter() - t) / n)
        out.append(f"{label} {best * 1e6:.0f} us")
    print("; ".join(out))
    await conn.async_close()

asyncio.run(main())
"#;
    let python_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../python");
    let out = std::process::Command::new("python3")
        .args(["-c", script])
        .env("PYTHONPATH", &python_dir)
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env("ZENTERU_API_SOCKET", &sock)
        .env("ZENTERU_COOKIE", "c")
        .output()
        .unwrap();
    stop.store(true, Ordering::Release);
    answer.join().unwrap();
    println!(
        "bench: python_client_round_trips (answers come at once): {}{}",
        String::from_utf8_lossy(&out.stdout).trim(),
        String::from_utf8_lossy(&out.stderr).trim()
    );
    let _ = std::fs::remove_dir_all(&d);
}
