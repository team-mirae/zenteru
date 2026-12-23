//! `zenteru sudo-auth`: let sudo accept Touch ID and/or a YubiKey.
//!
//! macOS reads `/etc/pam.d/sudo_local` (it survives OS updates) from
//! `/etc/pam.d/sudo`. We add
//!
//!   auth  sufficient  pam_tid.so                          (Touch ID)
//!   auth  sufficient  /opt/homebrew/lib/pam/pam_u2f.so cue  (YubiKey, FIDO2/U2F)
//!
//! Both are `sufficient`, so the password still works as a fallback.
//! Nothing is changed without showing the file and asking first; the write
//! goes through `sudo tee`, and the previous file is backed up.
//!
//! Only the two lines above, in exactly that form, are ours to add, rewrite
//! or remove. Any other rule stays as it is and where it is, one for these
//! modules included (`auth required pam_u2f.so`, a line with more
//! options), and a new line never goes above a rule that is not
//! `sufficient`: a `sufficient` module that succeeds ends the chain, so
//! above a `required` one it would let touch id skip it.

use std::io::{self, BufRead, Write};
use std::path::Path;
use std::process::{Command, Stdio};

const SUDO_LOCAL: &str = "/etc/pam.d/sudo_local";
/// By full path: whatever `sudo` is first on PATH gets typed a password.
const SUDO: &str = "/usr/bin/sudo";
const U2F_PATHS: &[&str] = &["/opt/homebrew/lib/pam/pam_u2f.so", "/usr/local/lib/pam/pam_u2f.so"];

struct Opts {
    touch_id: bool,
    yubikey: bool,
    dry_run: bool,
    yes: bool,
}

fn ask(q: &str) -> bool {
    print!("{q} [y/N] ");
    let _ = io::stdout().flush();
    let mut s = String::new();
    let _ = io::stdin().lock().read_line(&mut s);
    matches!(s.trim(), "y" | "Y" | "yes")
}

fn u2f_module() -> Option<&'static str> {
    U2F_PATHS.iter().copied().find(|p| Path::new(p).exists())
}

/// pamu2fcfg from the Homebrew that holds the module (…/lib/pam/pam_u2f.so
/// → …/bin/pamu2fcfg) rather than the first on PATH: what it prints becomes
/// the list of keys sudo accepts.
fn pamu2fcfg_for(module: &str) -> Option<std::path::PathBuf> {
    let cfg = Path::new(module).ancestors().nth(3)?.join("bin/pamu2fcfg");
    cfg.is_file().then_some(cfg)
}

/// The file as it is now: empty when there is none yet. One that is there
/// but can't be read (or isn't text) is an error, never "empty": the
/// rewrite would drop every rule it holds, without a backup.
fn read_existing(read: io::Result<String>) -> Result<String, String> {
    match read {
        Ok(text) => Ok(text),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(format!("can't read {SUDO_LOCAL} ({e}), so it is left alone: rewriting it unseen would drop the rules in it.")),
    }
}

fn u2f_keys_path() -> std::path::PathBuf {
    let home = std::env::var("HOME").unwrap_or_default();
    let base = std::env::var("XDG_CONFIG_HOME").map(std::path::PathBuf::from).unwrap_or_else(|_| Path::new(&home).join(".config"));
    base.join("Yubico/u2f_keys")
}

const TID: &str = "pam_tid.so";
const U2F: &str = "pam_u2f.so";

/// A line of a pam.d file that is a rule (not blank, not a comment):
/// (facility, control, module, options).
fn rule(line: &str) -> Option<(&str, &str, &str, Vec<&str>)> {
    let mut words = line.split_whitespace();
    let (facility, control, module) = (words.next()?, words.next()?, words.next()?);
    (!facility.starts_with('#')).then(|| (facility, control, module, words.collect()))
}

/// The control of `line` if it is an `auth` rule for the module `name`
/// (given by file name or by path).
fn auth_control<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    let (facility, control, module, _) = rule(line)?;
    (facility == "auth" && module.rsplit('/').next() == Some(name)).then_some(control)
}

/// How sudo uses the module `name` now: the control of its first `auth`
/// rule in the file (`sufficient` is what this tool writes), None if off.
fn state<'a>(existing: &'a str, name: &str) -> Option<&'a str> {
    existing.lines().find_map(|l| auth_control(l, name))
}

/// Is `line` one this tool writes (and so may rewrite or remove)? The
/// module it is for, then.
fn ours(line: &str) -> Option<&'static str> {
    match rule(line)? {
        ("auth", "sufficient", TID, options) if options.is_empty() => Some(TID),
        ("auth", "sufficient", module, options) if options == ["cue"] && (module == U2F || U2F_PATHS.contains(&module)) => Some(U2F),
        _ => None,
    }
}

/// The modules of the `auth` rules that have to pass whatever comes after
/// them (`required`, `requisite`, `binding`): the ones a `sufficient`
/// line above them would skip.
fn must_pass(existing: &str) -> Vec<&str> {
    existing.lines().filter_map(rule).filter(|r| r.0 == "auth" && !matches!(r.1, "sufficient" | "optional")).map(|r| r.2).collect()
}

/// The new file content. Our lines are kept where they are, rewritten, or
/// dropped (`touch_id` false, `u2f` None); every other rule is kept as it
/// is, in its place. A module that has no `auth` rule yet gets ours, below
/// the last rule that isn't `sufficient` (see the top of this file).
pub fn plan(existing: &str, touch_id: bool, u2f: Option<&str>) -> String {
    let tid_line = "auth       sufficient     pam_tid.so".to_string();
    let u2f_line = u2f.map(|m| format!("auth       sufficient     {m} cue"));
    let mut body: Vec<String> = Vec::new();
    for l in existing.lines() {
        let t = l.trim();
        if t.starts_with('#') || t.is_empty() {
            continue;
        }
        let line = match ours(t) {
            Some(TID) => touch_id.then(|| tid_line.clone()),
            Some(_) => u2f_line.clone(),
            None => Some(l.to_string()),
        };
        // Ours, written twice: once is enough.
        body.extend(line.filter(|line| ours(line).is_none() || !body.contains(line)));
    }
    let has = |body: &[String], name: &str| body.iter().any(|l| auth_control(l, name).is_some());
    let mut new = Vec::new();
    if touch_id && !has(&body, TID) {
        new.push(tid_line);
    }
    if let Some(l) = u2f_line.filter(|_| !has(&body, U2F)) {
        new.push(l);
    }
    let at = body.iter().rposition(|l| rule(l).is_some_and(|r| r.0 == "auth" && r.1 != "sufficient")).map_or(0, |i| i + 1);
    body.splice(at..at, new);
    let mut out = String::from("# sudo_local: local config file which survives system update and is included for sudo\n");
    out.push_str("# managed in part by `zenteru sudo-auth`.\n");
    for l in body {
        out.push_str(&l);
        out.push('\n');
    }
    out
}

pub fn run(args: &[String]) -> i32 {
    let mut o = Opts { touch_id: true, yubikey: false, dry_run: false, yes: false };
    for a in args {
        match a.as_str() {
            "--yubikey" => o.yubikey = true,
            "--yubikey-only" => {
                o.yubikey = true;
                o.touch_id = false
            }
            "--no-touchid" => o.touch_id = false,
            "--dry-run" => o.dry_run = true,
            "--yes" | "-y" => o.yes = true,
            "-h" | "--help" => {
                println!(
                    "zenteru sudo-auth [--yubikey] [--yubikey-only] [--no-touchid] [--dry-run] [--yes]\n\n\
                     lets sudo accept touch id (pam_tid) and/or a yubikey (pam_u2f) via {SUDO_LOCAL}.\n\
                     the password keeps working as a fallback. nothing is written without confirmation."
                );
                return 0;
            }
            other => {
                eprintln!("unknown option {other}; see --help");
                return 2;
            }
        }
    }
    let existing = match read_existing(std::fs::read_to_string(SUDO_LOCAL)) {
        Ok(text) => text,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    println!("zenteru sudo-auth — touch id / yubikey for sudo\n");
    // A rule of the user's own for one of the modules (another control,
    // more options) is reported, and left as it is.
    let on = |control: &str| if control == "sufficient" { "already on".to_string() } else { format!("on, as `{control}` (your own rule: left as it is)") };
    println!("  touch id (pam_tid):  {}", state(&existing, TID).map_or("off".to_string(), on));
    let u2f = u2f_module();
    println!("  yubikey (pam_u2f):   {}", match (state(&existing, U2F), u2f) {
        (Some(control), _) => on(control),
        (None, Some(p)) => format!("available ({p})"),
        (None, None) => "module not installed (brew install pam-u2f)".to_string(),
    });
    let guards = must_pass(&existing);
    if !guards.is_empty() {
        println!("\n{SUDO_LOCAL} has rules that must pass ({}). new lines go below them, so they can't be skipped.", guards.join(", "));
    }

    let mut u2f_line = None;
    if o.yubikey {
        match u2f {
            Some(m) => {
                u2f_line = Some(m);
                let keys = u2f_keys_path();
                if !keys.exists() {
                    println!("\nyour yubikey isn't registered yet ({}).", keys.display());
                    let cfg = pamu2fcfg_for(m);
                    if cfg.is_some() && (o.yes || ask("register it now with pamu2fcfg (touch the key when it blinks)?")) && !o.dry_run {
                        let _ = std::fs::create_dir_all(keys.parent().unwrap());
                        // Registered only once the key is in the file.
                        let registered = cfg.and_then(|cfg| Command::new(cfg).output().ok()).filter(|out| out.status.success()).is_some_and(|out| std::fs::write(&keys, &out.stdout).is_ok());
                        if registered {
                            println!("registered → {}", keys.display());
                        } else {
                            eprintln!("pamu2fcfg failed; register later with: pamu2fcfg > {}", keys.display());
                            eprintln!("not enabling pam_u2f without a registered key (it would just be skipped).");
                            u2f_line = None;
                        }
                    } else {
                        println!("register later with:  mkdir -p {} && pamu2fcfg > {}", keys.parent().unwrap().display(), keys.display());
                    }
                }
            }
            None => {
                println!("\nto use a yubikey, first install the pam module:\n  brew install pam-u2f\n  mkdir -p ~/.config/Yubico && pamu2fcfg > ~/.config/Yubico/u2f_keys\nthen run `zenteru sudo-auth --yubikey` again.");
            }
        }
    }
    if !o.touch_id && u2f_line.is_none() {
        println!("\nnothing to enable.");
        return 0;
    }
    let new = plan(&existing, o.touch_id, u2f_line);
    if new.trim() == existing.trim() {
        println!("\n{SUDO_LOCAL} is already set up.");
        return 0;
    }
    println!("\nproposed {SUDO_LOCAL}:\n");
    for l in new.lines() {
        println!("    {l}");
    }
    if o.dry_run {
        println!("\n(dry run — nothing written)");
        return 0;
    }
    if !o.yes && !ask("\nwrite it? sudo will ask for your password once (zenteru shows it as a password field)") {
        println!("cancelled.");
        return 1;
    }
    if !existing.is_empty() {
        // No backup, no rewrite: sudo refused or was cancelled, or the copy failed.
        let backup = format!("{SUDO_LOCAL}.zenteru-backup");
        if !Command::new(SUDO).args(["/bin/cp", SUDO_LOCAL, &backup]).status().is_ok_and(|s| s.success()) {
            eprintln!("couldn't back {SUDO_LOCAL} up to {backup}; nothing changed.");
            return 1;
        }
    }
    let mut child = match Command::new(SUDO).args(["/usr/bin/tee", SUDO_LOCAL]).stdin(Stdio::piped()).stdout(Stdio::null()).spawn() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("could not run sudo: {e}");
            return 1;
        }
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(new.as_bytes());
    }
    match child.wait() {
        Ok(s) if s.success() => {
            println!("done. try `sudo -k; sudo true` — touch id / your yubikey should be offered.");
            0
        }
        _ => {
            eprintln!("writing {SUDO_LOCAL} failed; nothing changed.");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOMEBREW: &str = "/opt/homebrew/lib/pam/pam_u2f.so";

    fn rules(p: &str) -> Vec<&str> {
        p.lines().filter(|l| !l.starts_with('#')).collect()
    }

    #[test]
    fn a_rule_that_must_pass_is_kept_and_stays_first() {
        // Key and password, set up by hand. Touch id may stand in for the
        // password; it must not stand in for the key.
        let p = plan("auth required pam_u2f.so\n", true, None);
        assert_eq!(rules(&p), ["auth required pam_u2f.so", "auth       sufficient     pam_tid.so"]);
        // Asking for the yubikey as well adds no second rule for it.
        let p = plan("auth required pam_u2f.so\n", true, Some(HOMEBREW));
        assert_eq!(rules(&p), ["auth required pam_u2f.so", "auth       sufficient     pam_tid.so"]);
        let p = plan("auth requisite pam_duo.so\nauth sufficient pam_other.so\n", true, Some(HOMEBREW));
        assert_eq!(rules(&p), ["auth requisite pam_duo.so", "auth       sufficient     pam_tid.so", "auth       sufficient     /opt/homebrew/lib/pam/pam_u2f.so cue", "auth sufficient pam_other.so"]);
    }

    #[test]
    fn a_rule_with_options_of_its_own_is_kept() {
        let own = "auth sufficient pam_u2f.so cue pinverification=1 authfile=/etc/u2f_keys";
        for u2f in [None, Some(HOMEBREW)] {
            let p = plan(&format!("{own}\n"), true, u2f);
            assert_eq!(rules(&p), ["auth       sufficient     pam_tid.so", own]);
        }
    }

    #[test]
    fn pam_reattach_stays_above_touch_id() {
        let p = plan("auth optional pam_reattach.so\n", true, None);
        assert_eq!(rules(&p), ["auth optional pam_reattach.so", "auth       sufficient     pam_tid.so"]);
    }

    #[test]
    fn a_file_that_cannot_be_read_is_not_an_empty_one() {
        assert_eq!(read_existing(Ok("auth required pam_u2f.so\n".into())).as_deref(), Ok("auth required pam_u2f.so\n"));
        assert_eq!(read_existing(Err(io::ErrorKind::NotFound.into())).as_deref(), Ok(""));
        for kind in [io::ErrorKind::PermissionDenied, io::ErrorKind::InvalidData] {
            let err = read_existing(Err(kind.into())).unwrap_err();
            assert!(err.contains("left alone"), "{err}");
        }
    }

    #[test]
    fn pamu2fcfg_comes_from_beside_the_module() {
        let brew = std::env::temp_dir().join(format!("zenteru-sudo-auth-test-{}", std::process::id()));
        let module = brew.join("lib/pam/pam_u2f.so");
        std::fs::create_dir_all(brew.join("lib/pam")).unwrap();
        std::fs::create_dir_all(brew.join("bin")).unwrap();
        assert_eq!(pamu2fcfg_for(module.to_str().unwrap()), None);
        std::fs::write(brew.join("bin/pamu2fcfg"), "").unwrap();
        assert_eq!(pamu2fcfg_for(module.to_str().unwrap()), Some(brew.join("bin/pamu2fcfg")));
        assert_eq!(pamu2fcfg_for("pam_u2f.so"), None);
        std::fs::remove_dir_all(&brew).unwrap();
        assert!(Path::new(SUDO).is_absolute());
    }

    #[test]
    fn our_lines_follow_the_flags() {
        let both = plan("", true, Some(HOMEBREW));
        assert_eq!(rules(&both), ["auth       sufficient     pam_tid.so", "auth       sufficient     /opt/homebrew/lib/pam/pam_u2f.so cue"]);
        // Again: nothing to change.
        assert_eq!(plan(&both, true, Some(HOMEBREW)), both);
        // --yubikey-only, and plain sudo-auth after --yubikey: the other line goes.
        assert_eq!(rules(&plan(&both, false, Some(HOMEBREW))), ["auth       sufficient     /opt/homebrew/lib/pam/pam_u2f.so cue"]);
        assert_eq!(rules(&plan(&both, true, None)), ["auth       sufficient     pam_tid.so"]);
        // A line of ours from an intel mac is rewritten where it stands, and
        // one written twice is written once.
        let p = plan("auth sufficient /usr/local/lib/pam/pam_u2f.so cue\nauth sufficient pam_tid.so\nauth sufficient pam_tid.so\n", true, Some(HOMEBREW));
        assert_eq!(rules(&p), ["auth       sufficient     /opt/homebrew/lib/pam/pam_u2f.so cue", "auth       sufficient     pam_tid.so"]);
    }

    #[test]
    fn what_is_on_is_read_from_the_rules() {
        // Apple's template, copied as it comes: the line is commented out.
        let template = "# sudo_local: local config file which survives system update and is included for sudo\n# uncomment following line to enable Touch ID for sudo\n#auth       sufficient     pam_tid.so\n";
        assert_eq!(state(template, TID), None);
        assert_eq!(state("auth sufficient pam_tid.so\n", TID), Some("sufficient"));
        assert_eq!(state("auth required /opt/homebrew/lib/pam/pam_u2f.so\n", U2F), Some("required"));
        assert_eq!(state("session optional pam_u2f.so\n", U2F), None);
        let mixed = "auth optional pam_reattach.so\nauth required pam_u2f.so\nauth sufficient pam_tid.so\naccount required pam_permit.so\n";
        assert_eq!(must_pass(mixed), ["pam_u2f.so"]);
    }

    #[test]
    fn plan_keeps_other_lines_and_dedups() {
        let old = "# sudo_local\nauth sufficient pam_tid.so\nauth optional pam_reattach.so\n";
        let p = plan(old, true, Some("/opt/homebrew/lib/pam/pam_u2f.so"));
        assert_eq!(p.matches("pam_tid.so").count(), 1);
        assert!(p.contains("pam_u2f.so cue"));
        assert!(p.contains("pam_reattach.so"));
        let tid = p.find("pam_tid").unwrap();
        assert!(tid < p.find("pam_reattach").unwrap());
    }
}
