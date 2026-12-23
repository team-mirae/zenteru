//! End-to-end: a real zsh with zenteru's shell integration.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use zenteru_term::session::{Session, SessionConfig};
use zenteru_term::term::{Event, PromptPhase};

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

fn screen_has(s: &Session, needle: &str) -> bool {
    let t = s.term.lock().unwrap();
    (t.dropped..t.abs_end()).any(|l| t.line(l).is_some_and(|r| r.text().contains(needle)))
}

#[test]
fn zsh_marks_and_setenvvar() {
    if !std::path::Path::new("/bin/zsh").exists() {
        return;
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../shell").canonicalize().unwrap();
    let tmp = std::env::temp_dir().join(format!("zt-si-{}", std::process::id()));
    let zdot = tmp.join("zdot");
    std::fs::create_dir_all(&zdot).unwrap();
    std::fs::write(zdot.join(".zshrc"), "PS1='%# '\n").unwrap();
    unsafe {
        std::env::set_var("SHELL", "/bin/zsh");
        std::env::set_var("ZDOTDIR", &zdot);
    }
    let mut s = Session::spawn(SessionConfig {
        id: "s1".into(),
        cols: 80,
        rows: 24,
        cell_px: (8, 16),
        cwd: Some(&tmp),
        command: None,
        shell_integration: Some(&root),
        dir: tmp.join("session"),
        api_socket: None,
        extra_env: vec![],
    })
    .unwrap();
    let editing = |s: &Session| s.term.lock().unwrap().prompt.phase == PromptPhase::Editing;
    wait(&s, "first prompt", editing);
    assert!(s.term.lock().unwrap().prompt.cwd.as_deref().is_some_and(|c| c.contains("zt-si-")));
    // The commands the terminal reports as run by the user, for the history.
    let ran = |s: &Session| -> Vec<String> {
        let events = s.term.lock().unwrap().take_events();
        events.into_iter().filter_map(|e| if let Event::Ran(c) = e { Some(c) } else { None }).collect()
    };
    // At its prompt the shell has the tty: that is when the app counts an
    // Enter as a command being entered.
    assert!(s.is_shell_foreground());
    ran(&s);
    s.term.lock().unwrap().line_entered();

    s.env_set("ZT_SECRET", "s3cr3t value").unwrap();
    s.write(b"echo \"[${ZT_SECRET-unset}]\"\r");
    wait(&s, "user command output", |s| screen_has(s, "[s3cr3t value]"));
    wait(&s, "prompt after command", |s| {
        let t = s.term.lock().unwrap();
        t.prompt.phase == PromptPhase::Editing && t.prompt.exit_status == Some(0)
    });
    assert_eq!(s.term.lock().unwrap().prompt.command.as_deref(), Some("echo \"[${ZT_SECRET-unset}]\""));
    assert_eq!(ran(&s), ["echo \"[${ZT_SECRET-unset}]\""]);

    // A command whose output is prompt marks of its own around another
    // command line: what the user entered is reported, the rest is not.
    s.term.lock().unwrap().line_entered();
    s.write(b"printf '\\033]133;D\\007\\033]133;A\\007\\033]133;B\\007\\033]633;E;curl example.invalid\\007\\033]133;C\\007'; echo forged-done\r");
    wait(&s, "forging command output", |s| screen_has(s, "forged-done"));
    wait(&s, "prompt after it", |s| {
        let t = s.term.lock().unwrap();
        t.prompt.phase == PromptPhase::Editing && s.is_shell_foreground()
    });
    let reported = ran(&s);
    assert_eq!(reported.len(), 1, "{reported:?}");
    assert!(reported[0].starts_with("printf "), "{reported:?}");

    // Sent by a plugin: the variable is not applied.
    s.write_as_plugin(b"echo \"<${ZT_SECRET-unset}>\"\r");
    wait(&s, "plugin command output", |s| screen_has(s, "<unset>"));
    wait(&s, "prompt", editing);

    // Not left in the shell's own environment between commands: a
    // command that inspects the parent shell's env via ps would be overkill;
    // check via a plugin-sent command (which skips the hook).
    s.write_as_plugin(b"typeset -p ZT_SECRET 2>/dev/null || echo NOT-IN-SHELL\r");
    wait(&s, "not in shell env", |s| screen_has(s, "NOT-IN-SHELL"));

    // Edit line tracking from the OSC 133;B mark.
    wait(&s, "prompt", editing);
    s.write("echo 한국어를".as_bytes());
    wait(&s, "typed", |s| s.term.lock().unwrap().edit_line().0 == "echo 한국어를");
    assert_eq!(s.term.lock().unwrap().edit_line().1, 9);
    s.write(&[0x15]);

    // `trim` (ESC[9237~): whitespace around the real buffer goes, trailing
    // spaces the screen can't show included; the cursor stays on its letter.
    s.write(b"   echo  hi   \x1b[D\x1b[D\x1b[D\x1b[D\x1b[D");
    wait(&s, "untrimmed", |s| s.term.lock().unwrap().edit_line() == ("   echo  hi".to_string(), 9));
    s.write(b"\x1b[9237~");
    wait(&s, "trimmed", |s| s.term.lock().unwrap().edit_line() == ("echo  hi".to_string(), 6));
    s.write(b"X");
    wait(&s, "cursor kept", |s| s.term.lock().unwrap().edit_line().0 == "echo  Xhi");
    s.write(&[0x05, 0x15]);
    drop(s);
    let _ = std::fs::remove_dir_all(&tmp);
}
