//! ⌘-click / ⌃-click on terminal text. A link opens in the default browser,
//! a folder in a new tab, a script in a new tab after a countdown you can
//! cancel, and any other file in its default app. A file that would launch
//! something else when opened (a .terminal, .inetloc, .webloc, .jar, an
//! alias) is shown in Finder instead; and an OSC 8 link only runs a
//! script, launches an application or opens a folder when its text names
//! that file, as a path on screen does. A link whose text is a web address
//! on another host than the one it leads to is asked about first.
//!
//! What's under the pointer: an OSC 8 hyperlink if the cell has one, else
//! the word there (soft-wrapped rows joined), with surrounding quotes and
//! punctuation trimmed. A word counts when it's a URL or names something
//! that exists, relative to the shell's folder. `path:12:3` (compiler
//! output) finds `path`.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use zenteru_term::lineref::{self, LineRef};
use zenteru_term::term::Terminal;

#[derive(Debug, PartialEq)]
pub enum Target {
    Url(String),
    Dir(PathBuf),
    Script(PathBuf),
    File(PathBuf),
    /// A file that launches something of its own choosing when opened
    /// (`LAUNCHERS`): it is shown in Finder instead.
    Reveal(PathBuf),
    /// An OSC 8 link to something that would run, under text that does
    /// not name it: refused.
    Unnamed(PathBuf),
    /// An OSC 8 link whose text is a web address on one host (`says`)
    /// while it leads to another, or to a file (`leads`): asked about.
    Mislabeled { says: String, leads: String },
}

/// The target under absolute line `abs`, column `col`.
pub fn target_at(t: &Terminal, abs: u64, col: usize, cwd: Option<&Path>) -> Option<Target> {
    if let Some(uri) = link_at(t, abs, col) {
        let target = classify(&uri, cwd)?;
        // A link's text need not say where it goes, and for a page or a
        // document that is the usual thing. But what runs (a script after
        // its countdown, an application, the shell of a new tab in some
        // folder) runs because the user read its name and clicked it, as
        // with a path printed on screen: the text has to be that name.
        let runs = match &target {
            Target::Script(p) | Target::Dir(p) => Some(p),
            Target::File(p) if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("app")) => Some(p),
            _ => None,
        };
        let label = label_at(t, abs, col).unwrap_or_default();
        if let Some(p) = runs.filter(|p| !names(&label, p, cwd)) {
            return Some(Target::Unnamed(p.clone()));
        }
        // Text that is itself a web address says where the link goes:
        // one that goes to another host, or to a file, is the oldest
        // trick there is. The user is told both and asked.
        if let Some(says) = web_host(&label) {
            let leads = match &target {
                Target::Url(u) if host_of(u).as_deref() == Some(says.as_str()) => None,
                Target::Url(u) => Some(u.clone()),
                Target::File(p) => Some(p.to_string_lossy().into_owned()),
                _ => None,
            };
            if let Some(leads) = leads {
                return Some(Target::Mislabeled { says, leads });
            }
        }
        return Some(target);
    }
    classify(&word_at(t, abs, col)?, cwd)
}

/// The host of a URL, lower-case, without user, port or a leading www.
fn host_of(url: &str) -> Option<String> {
    let rest = &url[url.find("://")? + 3..];
    let authority = rest.split(['/', '?', '#', '\\']).next().unwrap_or("");
    let host = authority.rsplit('@').next().unwrap_or("");
    let host = if host.starts_with('[') { host.split_inclusive(']').next().unwrap_or("") } else { host.split(':').next().unwrap_or("") };
    let host = host.trim_end_matches('.').to_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    (!host.is_empty()).then(|| host.to_string())
}

/// The host a link's text names, when the text is a web address.
fn web_host(label: &str) -> Option<String> {
    let word = trim_word(label.trim());
    if has_scheme(&word) {
        host_of(&word)
    } else if word.starts_with("www.") && word[4..].contains('.') {
        host_of(&format!("https://{word}"))
    } else {
        None
    }
}

/// Does a link's text name `path`: its file name, the end of its path,
/// or a path that leads to it?
fn names(label: &str, path: &Path, cwd: Option<&Path>) -> bool {
    let one = |text: &str| {
        let word = trim_word(text.trim());
        let l = word.trim_end_matches('/');
        let rel = l.strip_prefix("./").unwrap_or(l);
        !rel.is_empty() && ((!rel.starts_with('/') && path.ends_with(rel)) || matches!(classify(l, cwd), Some(Target::Script(p) | Target::Dir(p) | Target::File(p)) if p == path))
    };
    // The whole text, the same without the quotes ls puts around a name
    // with spaces, or one word of it (an icon or a note beside the name).
    let label = label.trim();
    let unquoted = ['\'', '"'].into_iter().find_map(|q| label.strip_prefix(q)?.strip_suffix(q));
    one(label) || unquoted.is_some_and(one) || label.split_whitespace().any(one)
}

fn link_at(t: &Terminal, abs: u64, col: usize) -> Option<String> {
    let row = t.line(abs)?;
    let mut c = col.min(t.cols - 1);
    if c > 0 && row.cells[c].is_spacer() {
        c -= 1;
    }
    let id = row.cells[c].link;
    (id != 0).then(|| t.link(id).map(String::from)).flatten()
}

fn is_delim(s: &str) -> bool {
    let Some(c) = s.chars().next() else { return true };
    c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '<' | '>' | '|' | '\u{2500}'..='\u{259F}')
}

/// The cells of the logical line through `abs` (soft-wrapped rows joined,
/// spacers skipped) as (text, link id), and the index of the clicked one.
fn line_cells(t: &Terminal, abs: u64, col: usize) -> Option<(Vec<(String, u16)>, usize)> {
    let mut start = abs;
    while start > t.dropped && t.line(start - 1).is_some_and(|r| r.wrapped) {
        start -= 1;
    }
    let mut cells: Vec<(String, u16)> = Vec::new();
    let mut at = None;
    let mut l = start;
    while let Some(row) = t.line(l) {
        // Every column up to the margin: a row is blank past what it stores.
        for i in 0..t.cols {
            let c = &row.cells[i];
            if c.is_spacer() {
                if l == abs && i == col {
                    at = cells.len().checked_sub(1);
                }
                continue;
            }
            if l == abs && i == col {
                at = Some(cells.len());
            }
            let mut s = String::new();
            c.push_text(&mut s);
            cells.push((s, c.link));
        }
        if !row.wrapped {
            break;
        }
        l += 1;
    }
    Some((cells, at?))
}

/// The word around the click, over soft-wrapped rows, trimmed.
fn word_at(t: &Terminal, abs: u64, col: usize) -> Option<String> {
    let (cells, at) = line_cells(t, abs, col)?;
    if is_delim(&cells[at].0) {
        return None;
    }
    let a = (0..at).rev().take_while(|&i| !is_delim(&cells[i].0)).last().unwrap_or(at);
    let b = (at..cells.len()).take_while(|&i| !is_delim(&cells[i].0)).last().unwrap_or(at);
    let word = trim_word(&cells[a..=b].iter().map(|c| c.0.as_str()).collect::<String>());
    (!word.is_empty()).then_some(word)
}

/// The text of the hyperlink under the click: the run of cells around it
/// that carry the same link.
fn label_at(t: &Terminal, abs: u64, col: usize) -> Option<String> {
    let (cells, at) = line_cells(t, abs, col)?;
    let id = cells[at].1;
    let a = (0..at).rev().take_while(|&i| cells[i].1 == id).last().unwrap_or(at);
    let b = (at..cells.len()).take_while(|&i| cells[i].1 == id).last().unwrap_or(at);
    Some(cells[a..=b].iter().map(|c| c.0.as_str()).collect())
}

/// Drop wrapping brackets and trailing sentence punctuation; a closing
/// bracket stays when the word opened it (`wiki/Foo_(bar)`).
pub fn trim_word(w: &str) -> String {
    let mut s = w.trim_start_matches(['(', '[', '{']);
    loop {
        let before = s.len();
        s = s.trim_end_matches(['.', ',', ';', ':', '!', '?']);
        for (open, close) in [('(', ')'), ('[', ']'), ('{', '}')] {
            if s.ends_with(close) && s.matches(open).count() < s.matches(close).count() {
                s = &s[..s.len() - 1];
            }
        }
        if s.len() == before {
            break;
        }
    }
    // A URL inside a word (`href=https://…`, `<https://…>`).
    if let Some(i) = s.find("://") {
        let head = &s[..i];
        let from = head.rfind(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))).map_or(0, |j| j + 1);
        if from < i {
            return s[from..].to_string();
        }
    }
    s.to_string()
}

fn has_scheme(s: &str) -> bool {
    let Some(i) = s.find("://") else { return false };
    let scheme = &s[..i];
    i + 3 < s.len()
        && scheme.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
}

/// What a word (or link URI) is, if anything.
pub fn classify(raw: &str, cwd: Option<&Path>) -> Option<Target> {
    // Schemes have no case: FILE:// is a file URL too, not some other
    // scheme for `open` to make sense of.
    if let Some(rest) = raw.get(..7).filter(|s| s.eq_ignore_ascii_case("file://")).map(|_| &raw[7..]) {
        // file://host/path: the host is ours (or empty).
        let path = &rest[rest.find('/')?..];
        return path_target(Path::new(&percent_decode(path)));
    }
    if has_scheme(raw) || (raw.starts_with("mailto:") && raw.contains('@')) {
        return Some(Target::Url(raw.to_string()));
    }
    if raw.starts_with("www.") && raw[4..].contains('.') {
        return Some(Target::Url(format!("https://{raw}")));
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let mut tries = vec![raw.to_string()];
    // file.rs:12:3, file.rs:12, file.rs:12:3:
    let mut s = raw.trim_end_matches(':');
    for _ in 0..2 {
        match s.rsplit_once(':') {
            Some((head, n)) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => {
                s = head;
                tries.push(s.to_string());
            }
            _ => break,
        }
    }
    // git diff's a/… and b/…
    for p in [raw.strip_prefix("a/"), raw.strip_prefix("b/")].into_iter().flatten() {
        tries.push(p.to_string());
    }
    for t in tries {
        let p = if t == "~" {
            home.clone()?
        } else if let Some(r) = t.strip_prefix("~/") {
            home.as_ref()?.join(r)
        } else if t.starts_with('/') {
            PathBuf::from(&t)
        } else {
            cwd?.join(&t)
        };
        if let Some(target) = path_target(&p) {
            return Some(target);
        }
    }
    None
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn path_target(p: &Path) -> Option<Target> {
    let meta = std::fs::metadata(p).ok()?;
    let p = std::fs::canonicalize(p).ok()?;
    let ext = p.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase);
    if meta.is_dir() {
        // Bundles (Foo.app, Bar.pages) open like files.
        let bundle = matches!(ext.as_deref(), Some("app" | "bundle" | "pages" | "numbers" | "key" | "rtfd" | "xcodeproj" | "xcworkspace" | "playground"));
        return Some(if bundle { Target::File(p) } else { Target::Dir(p) });
    }
    if launches(&p, ext.as_deref()) {
        return Some(Target::Reveal(p));
    }
    Some(if is_script(&p, &meta, ext.as_deref()) { Target::Script(p) } else { Target::File(p) })
}

/// Files that, opened, start something of their own choosing rather than
/// show themselves: Terminal settings (they hold a command line), internet
/// and file locations (a URL of any scheme, any file), Java archives.
const LAUNCHERS: &[&str] = &["terminal", "inetloc", "fileloc", "webloc", "url", "jar", "jnlp"];

/// One of `LAUNCHERS`, or a Finder alias (which opens what it points at).
fn launches(p: &Path, ext: Option<&str>) -> bool {
    if ext.is_some_and(|e| LAUNCHERS.contains(&e)) {
        return true;
    }
    let mut head = [0u8; 12];
    let n = std::fs::File::open(p).and_then(|mut f| std::io::Read::read(&mut f, &mut head)).unwrap_or(0);
    n == 12 && &head[..4] == b"book" && &head[8..] == b"mark"
}

const SHELLS: &[&str] = &["sh", "bash", "zsh", "ksh", "dash", "fish", "csh", "tcsh"];

/// A shell script by extension or `#!`, or any executable with a `#!` or
/// Mach-O header (so a program never launches in another app unasked).
fn is_script(p: &Path, meta: &std::fs::Metadata, ext: Option<&str>) -> bool {
    use std::os::unix::fs::PermissionsExt;
    if ext.is_some_and(|e| SHELLS.contains(&e) || e == "command" || e == "tool") {
        return true;
    }
    let mut head = [0u8; 256];
    let n = std::fs::File::open(p).and_then(|mut f| std::io::Read::read(&mut f, &mut head)).unwrap_or(0);
    let head = &head[..n];
    let exec = meta.permissions().mode() & 0o111 != 0;
    if let Some(line) = head.strip_prefix(b"#!") {
        let line = String::from_utf8_lossy(line.split(|&b| b == b'\n').next().unwrap_or(&[])).into_owned();
        let mut words = line.split_whitespace();
        let mut prog = words.next().unwrap_or("").rsplit('/').next().unwrap_or("");
        if prog == "env" {
            prog = words.find(|w| !w.starts_with('-')).unwrap_or("");
        }
        return exec || SHELLS.contains(&prog);
    }
    let macho = head.len() >= 4 && matches!(head[..4], [0xcf, 0xfa, 0xed, 0xfe] | [0xce, 0xfa, 0xed, 0xfe] | [0xca, 0xfe, 0xba, 0xbe]);
    exec && macho
}

// ---- the countdown before a clicked script runs ---------------------------

pub const COUNTDOWN: Duration = Duration::from_secs(3);

/// A script waiting to run in a fresh tab. The notice is printed before
/// the shell's first prompt and rewritten in place each second, so the
/// shell's line editor is never disturbed.
pub struct Countdown {
    /// The row the notice starts on (`Row::id`; survives scrolling and reflow).
    pub row: u128,
    /// What gets typed into the shell when time is up.
    pub line: String,
    pub started: Instant,
    pub shown: u64,
}

pub fn countdown_text(secs: u64) -> String {
    let unit = if secs == 1 { "second" } else { "seconds" };
    format!("executing shell script in {secs} {unit}. press any key or abort to cancel.")
}

pub const CANCELLED: &str = "cancelled: the shell script was not executed.";
pub const EXECUTING: &str = "executing shell script.";

/// Print the notice (dim) with what will be typed under it (`typed`: it
/// is what the user decides on), and return the id of the row the notice
/// starts on.
pub fn print_notice(t: &mut Terminal, typed: &str) -> u128 {
    let (line, _) = t.cursor_abs();
    let typed: String = typed.chars().filter(|c| !c.is_control()).collect();
    t.feed(format!("\x1b[2m{}\x1b[0m\r\n\x1b[2m{typed}\x1b[0m\r\n", countdown_text(COUNTDOWN.as_secs())).as_bytes());
    t.line(line).map_or(0, |r| r.id)
}

/// Rewrite the notice's text in place, blanking what's left of the old one.
pub fn rewrite_notice(t: &mut Terminal, row: u128, text: &str) {
    let Some(&abs) = lineref::resolve(t, &LineRef::Id(row)).first() else { return };
    let width = countdown_text(COUNTDOWN.as_secs()).chars().count().max(CANCELLED.len());
    let mut chars = text.chars().chain(std::iter::repeat(' ')).take(width);
    let mut l = abs;
    loop {
        let Some(r) = t.line_mut(l) else { return };
        let wrapped = r.wrapped;
        for cell in r.cells.iter_mut() {
            let Some(c) = chars.next() else { return };
            cell.c = c;
            cell.extra = None;
        }
        if !wrapped {
            return;
        }
        l += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn term(text: &str, cols: usize) -> Terminal {
        let mut t = Terminal::new(cols, 5);
        t.feed(text.as_bytes());
        t
    }

    #[test]
    fn trims_words() {
        assert_eq!(trim_word("(https://example.com/a)."), "https://example.com/a");
        assert_eq!(trim_word("https://en.wikipedia.org/wiki/Foo_(bar),"), "https://en.wikipedia.org/wiki/Foo_(bar)");
        assert_eq!(trim_word("href=https://x.io/y"), "https://x.io/y");
        assert_eq!(trim_word("src/main.rs:12:3:"), "src/main.rs:12:3");
    }

    #[test]
    fn urls() {
        assert_eq!(classify("https://example.com", None), Some(Target::Url("https://example.com".into())));
        assert_eq!(classify("www.example.com", None), Some(Target::Url("https://www.example.com".into())));
        assert_eq!(classify("mailto:a@b.c", None), Some(Target::Url("mailto:a@b.c".into())));
        assert_eq!(classify("://nope", None), None);
        assert_eq!(classify("nothing-here-at-all", Some(Path::new("/"))), None);
    }

    #[test]
    fn words_and_links_on_screen() {
        let t = term("see https://example.com/x, ok", 80);
        assert_eq!(word_at(&t, 0, 8).as_deref(), Some("https://example.com/x"));
        assert_eq!(word_at(&t, 0, 3), None);
        // Soft-wrapped across rows.
        let t = term("go https://example.com/long/path now", 20);
        assert_eq!(word_at(&t, 1, 2).as_deref(), Some("https://example.com/long/path"));
        // OSC 8: the link's URI, not its text.
        let t = term("\x1b]8;;https://example.com/\x07click\x1b]8;;\x07 here", 80);
        assert_eq!(target_at(&t, 0, 2, None), Some(Target::Url("https://example.com/".into())));
        assert_eq!(target_at(&t, 0, 7, None), None);
        // Past the end of a line there is nothing to click, whatever the
        // line ends in (the row holds no cells there).
        let t = term("\x1b]8;;https://example.com/\x07click", 80);
        assert_eq!(target_at(&t, 0, 4, None), Some(Target::Url("https://example.com/".into())));
        assert_eq!((target_at(&t, 0, 5, None), target_at(&t, 0, 79, None), target_at(&t, 1, 3, None)), (None, None, None));
    }

    #[test]
    fn paths() {
        let d = std::env::temp_dir().join(format!("zt-click-{}", std::process::id()));
        std::fs::create_dir_all(d.join("sub")).unwrap();
        let d = std::fs::canonicalize(&d).unwrap();
        std::fs::write(d.join("notes.txt"), "hi").unwrap();
        std::fs::write(d.join("run.sh"), "echo hi").unwrap();
        std::fs::write(d.join("tool"), "#!/usr/bin/env python3\n").unwrap();
        std::fs::write(d.join("lib.py"), "#!/usr/bin/env python3\n").unwrap();
        std::fs::set_permissions(d.join("tool"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let c = Some(d.as_path());
        assert_eq!(classify("sub", c), Some(Target::Dir(d.join("sub"))));
        assert_eq!(classify("./sub/", c), Some(Target::Dir(d.join("sub"))));
        assert_eq!(classify("notes.txt:3:1", c), Some(Target::File(d.join("notes.txt"))));
        assert_eq!(classify("b/notes.txt", c), Some(Target::File(d.join("notes.txt"))));
        assert_eq!(classify("run.sh", c), Some(Target::Script(d.join("run.sh"))));
        assert_eq!(classify("tool", c), Some(Target::Script(d.join("tool"))));
        assert_eq!(classify("lib.py", c), Some(Target::File(d.join("lib.py"))));
        let url = format!("file://localhost{}", d.join("notes.txt").display()).replace("notes", "%6Eotes");
        assert_eq!(classify(&url, None), Some(Target::File(d.join("notes.txt"))));
        assert_eq!(classify("missing.txt", c), None);
        std::fs::remove_dir_all(&d).unwrap();
    }

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("zt-click-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::canonicalize(&d).unwrap()
    }

    #[test]
    fn a_file_url_is_a_file_whatever_its_case() {
        // FILE:// was taken for some other scheme and handed to `open` as a
        // URL: a script behind it ran in Terminal, with no countdown.
        let d = scratch("case");
        std::fs::write(d.join("run.command"), "echo hi").unwrap();
        for scheme in ["file", "FILE", "File"] {
            assert_eq!(classify(&format!("{scheme}://{}/run.command", d.display()), None), Some(Target::Script(d.join("run.command"))), "{scheme}");
        }
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn files_that_launch_something_are_shown_not_opened() {
        let d = scratch("launch");
        for name in ["x.terminal", "y.inetloc", "z.webloc", "w.jar", "u.URL", "v.fileloc"] {
            std::fs::write(d.join(name), "x").unwrap();
            assert_eq!(classify(name, Some(&d)), Some(Target::Reveal(d.join(name))), "{name}");
        }
        // A Finder alias opens whatever it points at.
        std::fs::write(d.join("notes"), b"book\0\0\0\0mark\0\0\0\0rest").unwrap();
        assert_eq!(classify("notes", Some(&d)), Some(Target::Reveal(d.join("notes"))));
        std::fs::write(d.join("plain.txt"), "book").unwrap();
        assert_eq!(classify("plain.txt", Some(&d)), Some(Target::File(d.join("plain.txt"))));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_link_must_name_what_it_would_run() {
        let d = scratch("named");
        std::fs::write(d.join("run.sh"), "echo hi").unwrap();
        std::fs::create_dir_all(d.join("Tool.app")).unwrap();
        std::fs::create_dir_all(d.join("sub")).unwrap();
        std::fs::write(d.join("doc.txt"), "hi").unwrap();
        let link = |file: &str, text: &str| term(&format!("\x1b]8;;file://{}/{file}\x07{text}\x1b]8;;\x07 after", d.display()), 120);
        let at = |t: &Terminal| target_at(t, 0, 2, Some(Path::new("/")));
        // Text that says something else: nothing runs, launches or opens a shell.
        assert_eq!(at(&link("run.sh", "https://docs.example.com/guide")), Some(Target::Unnamed(d.join("run.sh"))));
        assert_eq!(at(&link("Tool.app", "click here")), Some(Target::Unnamed(d.join("Tool.app"))));
        assert_eq!(at(&link("sub", "release notes")), Some(Target::Unnamed(d.join("sub"))));
        // Text that is the file's name or path (ls --hyperlink, fd, eza): as before.
        assert_eq!(at(&link("run.sh", "run.sh")), Some(Target::Script(d.join("run.sh"))));
        assert_eq!(at(&link("run.sh", &format!("{}/run.sh", d.display()))), Some(Target::Script(d.join("run.sh"))));
        assert_eq!(at(&link("Tool.app", "Tool.app")), Some(Target::File(d.join("Tool.app"))));
        assert_eq!(at(&link("sub", "sub/")), Some(Target::Dir(d.join("sub"))));
        // As ls quotes a name with a space in it, and with an icon beside the name.
        std::fs::write(d.join("my run.sh"), "echo hi").unwrap();
        assert_eq!(at(&link("my%20run.sh", "'my run.sh'")), Some(Target::Script(d.join("my run.sh"))));
        assert_eq!(at(&link("sub", "\u{f07b} sub")), Some(Target::Dir(d.join("sub"))));
        // Only the linked text counts, not what touches it (ls -F's "*").
        let t = term(&format!("\x1b]8;;file://{}/run.sh\x07run.sh\x1b]8;;\x07* x", d.display()), 120);
        assert_eq!(at(&t), Some(Target::Script(d.join("run.sh"))));
        // A document or a web page behind any text is the usual thing.
        assert_eq!(at(&link("doc.txt", "the notes")), Some(Target::File(d.join("doc.txt"))));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_link_whose_text_is_another_address_is_asked_about() {
        let link = |uri: &str, text: &str| term(&format!("\x1b]8;;{uri}\x07{text}\x1b]8;;\x07 after"), 120);
        let at = |t: &Terminal| target_at(t, 0, 2, None);
        let mislabeled = |says: &str, leads: &str| Some(Target::Mislabeled { says: says.into(), leads: leads.into() });
        // The text is a web address, and the link goes to another host.
        assert_eq!(at(&link("https://evil.example/login", "https://github.com/login")), mislabeled("github.com", "https://evil.example/login"));
        assert_eq!(at(&link("https://github.com.evil.example/", "www.github.com")), mislabeled("github.com", "https://github.com.evil.example/"));
        // A user name that looks like the host, a port, a backslash: still the other host.
        assert_eq!(at(&link("https://github.com@evil.example/", "https://github.com/")), mislabeled("github.com", "https://github.com@evil.example/"));
        assert_eq!(at(&link("https://evil.example:443\\@github.com/", "https://github.com/")), mislabeled("github.com", "https://evil.example:443\\@github.com/"));
        // The same host, with or without www, in any case, at any path: opened.
        assert_eq!(at(&link("https://www.GitHub.com:443/a/b?c#d", "https://github.com/a")), Some(Target::Url("https://www.GitHub.com:443/a/b?c#d".into())));
        // Text that is no address is the web's usual way.
        assert_eq!(at(&link("https://example.com/docs", "the docs")), Some(Target::Url("https://example.com/docs".into())));
        assert_eq!(at(&link("https://gcc.gnu.org/onlinedocs/x", "-Wformat")), Some(Target::Url("https://gcc.gnu.org/onlinedocs/x".into())));
        // A file behind a web address.
        let d = scratch("mislabeled");
        std::fs::write(d.join("page.html"), "x").unwrap();
        let t = link(&format!("file://{}/page.html", d.display()), "https://example.com/page");
        assert_eq!(at(&t), mislabeled("example.com", &d.join("page.html").to_string_lossy()));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn notice_rewrites_in_place() {
        let mut t = Terminal::new(40, 6);
        let id = print_notice(&mut t, "sh /tmp/x/run.sh");
        t.feed(b"$ ");
        rewrite_notice(&mut t, id, &countdown_text(1));
        let both = |t: &Terminal| t.line(0).unwrap().text() + &t.line(1).unwrap().text();
        assert_eq!(both(&t), countdown_text(1));
        rewrite_notice(&mut t, id, CANCELLED);
        assert_eq!(both(&t), CANCELLED);
        // What will be typed is on the row below, and stays there.
        assert_eq!(t.line(2).unwrap().text(), "sh /tmp/x/run.sh");
        assert_eq!(t.line(3).unwrap().text(), "$");
    }
}
