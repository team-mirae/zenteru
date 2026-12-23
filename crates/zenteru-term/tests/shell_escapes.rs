//! End-to-end, with a real zsh and a real bash: what the shell integration
//! reports about the folder (OSC 7) and the command line (OSC 633;E) arrives
//! whole, and nothing a folder is called or a command line holds is read by
//! the terminal as an escape sequence of its own.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use zenteru_term::session::{Session, SessionConfig};
use zenteru_term::term::PromptPhase;

fn wait(s: &Session, what: &str, f: impl Fn(&Session) -> bool) {
    let t = Instant::now();
    while !f(s) {
        if t.elapsed() > Duration::from_secs(10) {
            let screen: Vec<String> = s.term.lock().unwrap().screen().iter().map(|r| r.text()).collect();
            panic!("timed out waiting for {what}; screen:\n{}", screen.join("\n"));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Type a line and wait for the prompt after it.
fn run(s: &Session, line: &[u8]) {
    let prompts = s.term.lock().unwrap().prompt.marks.len();
    s.write(line);
    s.write(b"\r");
    wait(s, &format!("the prompt after {:?}", String::from_utf8_lossy(line)), |s| {
        let t = s.term.lock().unwrap();
        t.prompt.marks.len() > prompts && t.prompt.phase == PromptPhase::Editing
    });
}

fn check(shell: &str) {
    if !Path::new(shell).exists() {
        return;
    }
    let name = Path::new(shell).file_name().unwrap().to_string_lossy().into_owned();
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../shell").canonicalize().unwrap();
    let tmp = std::env::temp_dir().join(format!("zt-esc-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    // The shell's own files come from a made-up home, never the real one.
    let (home, work) = (tmp.join("home"), tmp.join("work"));
    // (what is typed after `cd `, the folder's name)
    let folders = [
        ("$'a\\a\\e]2;PWNED\\ab'", "a\x07\x1b]2;PWNED\x07b"),
        ("$'new\\nline\\ttab'", "new\nline\ttab"),
        ("'100%한글'", "100%한글"),
        ("'50%20 off'", "50%20 off"),
    ];
    std::fs::create_dir_all(&home).unwrap();
    for (_, folder) in folders {
        std::fs::create_dir_all(work.join(folder)).unwrap();
    }
    let work = work.canonicalize().unwrap();
    // nounset: the hooks must not trip over a variable of their own.
    // No history file either: zsh would write it as it exits, into a folder
    // that is being removed.
    std::fs::write(home.join(".zshrc"), "PS1='%# '\nsetopt nounset\nunset HISTFILE\n").unwrap();
    std::fs::write(home.join(".bash_profile"), "PS1='$ '\nset -u\n").unwrap();
    unsafe {
        std::env::set_var("SHELL", shell);
        std::env::set_var("ZDOTDIR", &home);
    }
    let s = Session::spawn(SessionConfig {
        id: "s1".into(),
        cols: 80,
        rows: 24,
        cell_px: (8, 16),
        cwd: Some(&work),
        command: None,
        shell_integration: Some(&root),
        dir: tmp.join("session"),
        api_socket: None,
        extra_env: vec![("HOME".into(), Some(home.to_string_lossy().into())), ("HISTFILE".into(), Some("/dev/null".into()))],
    })
    .unwrap();
    wait(&s, "the first prompt", |s| s.term.lock().unwrap().prompt.phase == PromptPhase::Editing);
    let cwd = |s: &Session| s.term.lock().unwrap().prompt.cwd.clone().unwrap_or_default();
    let title = |s: &Session| s.term.lock().unwrap().title.clone();
    assert_eq!(cwd(&s), work.to_string_lossy(), "{name}");

    for (typed, folder) in folders {
        run(&s, format!("cd {typed}").as_bytes());
        // The folder as it is, and no window title out of its name.
        assert_eq!((cwd(&s), title(&s)), (work.join(folder).to_string_lossy().into_owned(), String::new()), "{name}: after cd {typed}");
        run(&s, b"cd ..");
        assert_eq!(cwd(&s), work.to_string_lossy(), "{name}");
    }

    // A command line with control characters in it (^V inserts the next
    // key as it is): a BEL, and an ESC that starts a title sequence.
    run(&s, b": x\x16\x07\x16\x1b]2;PWNED\x16\x07y; : z");
    let command = s.term.lock().unwrap().prompt.command.clone().unwrap_or_default();
    assert_eq!((command.as_str(), title(&s).as_str()), (": x\x07\x1b]2;PWNED\x07y; : z", ""), "{name}: the command line reported");
    drop(s);
    // The shell is still on its way out: until it is, the folder may refuse to go.
    for _ in 0..40 {
        if std::fs::remove_dir_all(&tmp).is_ok() || !tmp.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

// One test: both shells are chosen through the SHELL variable of this process.
#[test]
fn folder_names_and_command_lines_are_not_escape_sequences() {
    check("/bin/zsh");
    check("/bin/bash");
}
