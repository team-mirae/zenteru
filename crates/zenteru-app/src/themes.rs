//! Themes: the file format, the ones that come with zenteru, and the folder
//! the others are kept in. docs/THEMES.md has the format for whoever
//! writes one.
//!
//! A theme is a JSON file with a ground, a text colour, an accent and the
//! terminal's 16 colours. Every other colour of a window can be given too
//! and is otherwise worked out from those, so a short file is a whole
//! theme. zenteru's own are files like any other, compiled in.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use zenteru_term::json::Json;
use zenteru_text::palette::{Colors, Rgb};

/// The format this zenteru reads (a file's `zenteru_theme`). A colour more
/// is no new format: a zenteru that doesn't know it leaves it out.
const FORMAT: f64 = 1.0;

/// Files larger than this aren't themes.
const MAX_FILE: u64 = 256 * 1024;

/// The themes that come with zenteru: (id, file). The first is what windows
/// are drawn in until another is chosen, or when that one can't be had.
const BUILT_IN: [(&str, &str); 9] = [
    ("sakura-night", include_str!("../themes/sakura-night.json")),
    ("takbon", include_str!("../themes/takbon.json")),
    ("kachi-iro", include_str!("../themes/kachi-iro.json")),
    ("okibi", include_str!("../themes/okibi.json")),
    ("bisaek", include_str!("../themes/bisaek.json")),
    ("tamenuri", include_str!("../themes/tamenuri.json")),
    ("bunpil", include_str!("../themes/bunpil.json")),
    ("noerok", include_str!("../themes/noerok.json")),
    ("usuzumi", include_str!("../themes/usuzumi.json")),
];

/// The colours a file can name.
const NAMES: [&str; 19] = [
    "background",
    "foreground",
    "accent",
    "surface",
    "raised",
    "panel",
    "line",
    "border",
    "label",
    "hint",
    "bar_text",
    "on_accent",
    "warning",
    "info",
    "error",
    "alert",
    "selection",
    "cursor",
    "fullwidth_space",
];

/// What a theme file says.
#[derive(Clone, Debug, PartialEq)]
pub struct File {
    pub name: String,
    pub author: String,
    pub colors: Colors,
    /// Colours it names that zenteru doesn't know: a slip, or a newer one's.
    pub unknown: Vec<String>,
}

/// Read a theme file. The error goes after the file's name: "ink.json has
/// no "name"".
pub fn parse(text: &str) -> Result<File, String> {
    let j = Json::parse(text.trim_start_matches('\u{feff}')).map_err(|e| format!("isn't JSON: {e}"))?;
    match j.get("zenteru_theme").as_f64() {
        Some(FORMAT) => {}
        Some(v) if v > FORMAT => return Err(format!("is for a newer zenteru (theme format {v}, this one reads {FORMAT})")),
        _ => return Err("isn't a zenteru theme: it has no \"zenteru_theme\": 1".into()),
    }
    let name = one_line(j.get("name"));
    if name.is_empty() {
        return Err("has no \"name\"".into());
    }
    let given = j.get("colors");
    let color = |key: &str| match given.get(key) {
        Json::Null => Ok(None),
        v => read_color(v, key).map(Some),
    };
    let must = |key: &str| color(key)?.ok_or_else(|| format!("has no \"{key}\" in \"colors\""));
    let (background, foreground) = (must("background")?, must("foreground")?);
    let accent = match given.get("accent") {
        Json::Arr(ends) if ends.len() == 2 => [read_color(&ends[0], "accent")?, read_color(&ends[1], "accent")?],
        Json::Arr(_) => return Err("has an \"accent\" that is neither one colour nor two".into()),
        _ => [must("accent")?; 2],
    };
    let listed = j.get("ansi").as_arr();
    let mut ansi = [background; 16];
    if listed.len() != ansi.len() {
        return Err(format!("has {} colours in \"ansi\", not 16", listed.len()));
    }
    for (i, v) in listed.iter().enumerate() {
        ansi[i] = read_color(v, &format!("ansi {i}"))?;
    }
    // Whoever chose it couldn't read the settings to choose another.
    let contrast = foreground.contrast(background);
    if contrast < 3.0 {
        return Err(format!("can't be used: its text is hard to tell from its ground ({contrast:.1}:1, and it takes 3:1)"));
    }

    // What the file leaves out: the ground on its way to the text, mostly.
    let light = background.luminance() > foreground.luminance();
    let (black, white) = (Rgb(0, 0, 0), Rgb(255, 255, 255));
    let toward_text = |t: f32| background.lerp(foreground, t);
    let or = |key: &str, other: Rgb| color(key).map(|c| c.unwrap_or(other));
    let on_both = |c: Rgb| c.contrast(accent[0]).min(c.contrast(accent[1]));
    let error = or("error", ansi[1])?;
    let colors = Colors {
        light,
        background,
        foreground,
        accent,
        surface: or("surface", toward_text(0.075))?,
        raised: or("raised", toward_text(0.13))?,
        panel: or("panel", if light { background.lerp(white, 0.5) } else { toward_text(0.04) })?,
        line: or("line", toward_text(0.17))?,
        border: or("border", toward_text(0.46))?,
        label: or("label", toward_text(0.8))?,
        hint: or("hint", toward_text(0.68))?,
        bar_text: or("bar_text", foreground.lerp(if light { black } else { white }, 0.35))?,
        on_accent: or("on_accent", if on_both(background) >= on_both(foreground) { background } else { foreground })?,
        warning: or("warning", ansi[3])?,
        info: or("info", ansi[6])?,
        error,
        alert: or("alert", background.lerp(error, if light { 0.22 } else { 0.32 }))?,
        selection: or("selection", background.lerp(accent[1], if light { 0.28 } else { 0.5 }))?,
        cursor: or("cursor", accent[0])?,
        fullwidth_space: or("fullwidth_space", toward_text(0.15))?,
        overlay: if light { foreground } else { white },
        ansi,
    };
    let unknown = match given {
        Json::Obj(all) => all.keys().filter(|k| !NAMES.contains(&k.as_str())).cloned().collect(),
        _ => Vec::new(),
    };
    Ok(File { name, author: one_line(j.get("author")), colors, unknown })
}

/// `#rrggbb`.
fn read_color(v: &Json, what: &str) -> Result<Rgb, String> {
    let hex = v.as_str().and_then(|s| s.strip_prefix('#')).filter(|h| h.len() == 6 && h.bytes().all(|b| b.is_ascii_hexdigit()));
    match hex.and_then(|h| u32::from_str_radix(h, 16).ok()) {
        Some(n) => Ok(Rgb((n >> 16) as u8, (n >> 8) as u8, n as u8)),
        None => Err(format!("has {} for {what}, and colours are written #rrggbb", v.to_string().chars().take(24).collect::<String>())),
    }
}

/// A name as it can be shown: one line of it, and not a long one.
fn one_line(v: &Json) -> String {
    let text: String = v.as_str().unwrap_or("").chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    text.trim().chars().take(60).collect::<String>().trim_end().to_string()
}

/// A theme there is to choose.
#[derive(Clone, Debug, PartialEq)]
pub struct Theme {
    /// What settings.json remembers it by: the name of its file in the
    /// themes folder ("ink.json"), or one of zenteru's own ("sakura-night").
    pub id: String,
    pub name: String,
    pub author: String,
    /// It came with zenteru.
    pub built_in: bool,
    pub colors: Colors,
}

/// A file as the folder lists it: when one of these changes, it is read again.
type Listed = (PathBuf, Option<SystemTime>, u64);

/// Every theme there is.
#[derive(Clone, Debug)]
pub struct Themes {
    /// zenteru's own, then those of the folder by name.
    pub all: Vec<Theme>,
    /// The folder's other JSON files, and why they are no themes.
    pub unread: Vec<String>,
    files: Vec<Listed>,
}

/// Where the user's themes are kept.
pub fn dir() -> PathBuf {
    crate::platform::support_dir().join("themes")
}

fn list(dir: &Path) -> Vec<Listed> {
    let is_theme = |p: &Path| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("json")) && !file_name(p).starts_with('.');
    let entries = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| is_theme(p));
    let mut files: Vec<Listed> = entries
        .map(|p| {
            let m = std::fs::metadata(&p).ok();
            (p, m.as_ref().and_then(|m| m.modified().ok()), m.map_or(0, |m| m.len()))
        })
        .collect();
    files.sort();
    files
}

fn file_name(p: &Path) -> String {
    p.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

fn read_file(path: &Path) -> Result<String, String> {
    let m = std::fs::metadata(path).map_err(|e| format!("can't be read: {e}"))?;
    if !m.is_file() {
        return Err("isn't a file".into());
    }
    if m.len() > MAX_FILE {
        return Err("is too large for a theme".into());
    }
    std::fs::read(path).map_err(|e| format!("can't be read: {e}")).and_then(|b| String::from_utf8(b).map_err(|_| "isn't JSON: it isn't even text".into()))
}

impl Themes {
    /// The ones that come with zenteru.
    pub fn built_in() -> Themes {
        let own = |(id, text): (&str, &str)| {
            let f = parse(text).expect("a built-in theme");
            Theme { id: id.into(), name: f.name, author: f.author, built_in: true, colors: f.colors }
        };
        Themes { all: BUILT_IN.into_iter().map(own).collect(), unread: Vec::new(), files: Vec::new() }
    }

    /// Those and the ones in `dir`.
    pub fn read(dir: &Path) -> Themes {
        let mut t = Themes::built_in();
        t.files = list(dir);
        let mut own = Vec::new();
        for (path, ..) in &t.files {
            let id = file_name(path);
            match read_file(path).and_then(|text| parse(&text)) {
                Ok(f) => own.push(Theme { id, name: f.name, author: f.author, built_in: false, colors: f.colors }),
                Err(why) => t.unread.push(format!("{id} {why}")),
            }
        }
        own.sort_by_cached_key(|t| (t.name.to_lowercase(), t.id.clone()));
        t.all.extend(own);
        t
    }

    /// A file of `dir` came, went or changed since it was read.
    pub fn stale(&self, dir: &Path) -> bool {
        list(dir) != self.files
    }

    pub fn get(&self, id: &str) -> Option<&Theme> {
        self.all.iter().find(|t| t.id == id)
    }

    /// The theme to draw with: `id`, else the first there is.
    pub fn chosen(&self, id: &str) -> &Theme {
        self.get(id).unwrap_or(&self.all[0])
    }

    /// Why windows aren't drawn in the theme `id`, when they aren't.
    pub fn missing(&self, id: &str) -> Option<String> {
        if self.get(id).is_some() {
            return None;
        }
        let unread = self.unread.iter().find(|why| why.strip_prefix(id).is_some_and(|rest| rest.starts_with(' ')));
        let why = match unread {
            Some(why) => why.clone(),
            None if id.ends_with(".json") => format!("{id} isn't in the themes folder"),
            None => format!("this zenteru has no theme called {id}"),
        };
        Some(format!("{why} · using {}", self.all[0].name))
    }

    /// How many are the user's.
    pub fn imported(&self) -> usize {
        self.all.iter().filter(|t| !t.built_in).count()
    }
}

/// Draw with the theme settings.json names: for what runs outside the app
/// (`zenteru info`).
pub fn use_saved() {
    let saved = crate::settings::load();
    zenteru_text::palette::set(Themes::read(&dir()).chosen(saved.get("theme").as_str().unwrap_or_default()).colors);
}

/// What came of importing a file.
#[derive(Clone, Debug, PartialEq)]
pub struct Import {
    pub id: String,
    pub name: String,
    /// It was here before: nothing was copied.
    pub known: bool,
    pub unknown: Vec<String>,
}

/// Copy a theme file into `dir`, as it is, under its theme's name. No file
/// there is ever replaced: another theme of the same name is put beside it.
/// The error starts with the file's name.
pub fn import(from: &Path, dir: &Path, have: &Themes) -> Result<Import, String> {
    let fail = |why: String| format!("{} {why}", file_name(from));
    let text = read_file(from).map_err(fail)?;
    let f = parse(&text).map_err(fail)?;
    if let Some(t) = have.all.iter().find(|t| t.name == f.name && t.author == f.author && t.colors == f.colors) {
        return Ok(Import { id: t.id.clone(), name: f.name, known: true, unknown: f.unknown });
    }
    let couldnt = |e: std::io::Error| fail(format!("can't be copied to {}: {e}", dir.display()));
    std::fs::create_dir_all(dir).map_err(couldnt)?;
    let stem = file_stem(&f.name);
    for n in 1.. {
        let id = if n == 1 { format!("{stem}.json") } else { format!("{stem}-{n}.json") };
        let path = dir.join(&id);
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                use std::io::Write;
                if let Err(e) = file.write_all(text.as_bytes()) {
                    let _ = std::fs::remove_file(&path);
                    return Err(couldnt(e));
                }
                return Ok(Import { id, name: f.name, known: false, unknown: f.unknown });
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(couldnt(e)),
        }
    }
    unreachable!()
}

/// A theme's name as a file's: "Sakura Night" → "sakura-night".
fn file_stem(name: &str) -> String {
    let mut s = String::new();
    for c in name.to_lowercase().chars() {
        if c.is_alphanumeric() {
            s.push(c);
        } else if !s.is_empty() && !s.ends_with('-') {
            s.push('-');
        }
    }
    let s: String = s.trim_end_matches('-').chars().take(48).collect();
    if s.is_empty() { "theme".into() } else { s }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::Glass;
    use zenteru_text::palette::SAKURA_NIGHT;

    const SHORT: &str = r##"{
        "zenteru_theme": 1,
        "name": "Paper",
        "colors": {"background": "#ffffff", "foreground": "#000000", "accent": "#0000ff"},
        "ansi": ["#000000", "#aa0000", "#006600", "#665500", "#0000aa", "#880088", "#006666", "#777777",
                 "#555555", "#cc0000", "#007700", "#776600", "#0000cc", "#990099", "#007777", "#ffffff"]
    }"##;

    fn changed(from: &str, to: &str) -> String {
        assert!(SHORT.contains(from), "{from}");
        SHORT.replacen(from, to, 1)
    }

    #[test]
    fn built_in_themes_read_whole() {
        let t = Themes::built_in();
        assert_eq!(t.all.len(), BUILT_IN.len());
        for ((id, text), theme) in BUILT_IN.iter().zip(&t.all) {
            assert_eq!(&theme.id, id);
            assert_eq!(parse(text).unwrap().unknown, [""; 0], "{id}");
            assert_eq!(file_stem(&theme.name), *id, "an id is its theme's name");
            assert!(!theme.author.is_empty() && theme.name == theme.name.to_lowercase(), "{id}");
        }
        let mut names: Vec<&str> = t.all.iter().map(|t| t.name.as_str()).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), t.all.len());
        // What is drawn with before any file is read is the first of them.
        assert_eq!(t.chosen("nothing like it").colors, SAKURA_NIGHT);
        assert_eq!(t.chosen("sakura-night").colors, SAKURA_NIGHT);
    }

    #[test]
    fn a_short_file_is_a_whole_theme() {
        let f = parse(SHORT).unwrap();
        assert_eq!((f.name.as_str(), f.author.as_str(), f.unknown.len()), ("Paper", "", 0));
        let c = f.colors;
        assert!(c.light);
        assert_eq!(c.accent, [Rgb(0, 0, 255); 2]);
        assert_eq!(c.surface, Rgb(236, 236, 236));
        assert_eq!(c.panel, Rgb(255, 255, 255));
        assert_eq!((c.error, c.warning, c.info), (c.ansi[1], c.ansi[3], c.ansi[6]));
        assert_eq!((c.on_accent, c.cursor, c.overlay), (Rgb(255, 255, 255), Rgb(0, 0, 255), Rgb(0, 0, 0)));
        // The same the other way round is a dark one.
        let dark = parse(&changed(r##""background": "#ffffff", "foreground": "#000000""##, r##""background": "#000000", "foreground": "#ffffff""##)).unwrap().colors;
        assert!(!dark.light);
        assert_eq!((dark.surface, dark.overlay), (Rgb(19, 19, 19), Rgb(255, 255, 255)));
        // What is given counts, and an accent can have two ends.
        let f = parse(&changed(r##""accent": "#0000ff""##, r##""accent": ["#0000FF", "#00ff00"], "label": "#123456", "lable": "#123456""##)).unwrap();
        assert_eq!(f.colors.accent, [Rgb(0, 0, 255), Rgb(0, 255, 0)]);
        assert_eq!((f.colors.label, f.unknown), (Rgb(0x12, 0x34, 0x56), vec!["lable".to_string()]));
    }

    #[test]
    fn what_is_wrong_with_a_file_is_said() {
        let why = |text: &str| parse(text).unwrap_err();
        assert!(why("no").starts_with("isn't JSON: "));
        assert!(why("[]").starts_with("isn't a zenteru theme"));
        assert!(why(&changed(r#""zenteru_theme": 1"#, r#""zenteru_theme": "1""#)).starts_with("isn't a zenteru theme"));
        assert_eq!(why(&changed(r#""zenteru_theme": 1"#, r#""zenteru_theme": 2"#)), "is for a newer zenteru (theme format 2, this one reads 1)");
        assert_eq!(why(&changed(r#""name": "Paper""#, r#""name": " \n""#)), "has no \"name\"");
        assert_eq!(why(&changed(r##""foreground": "#000000", "##, "")), "has no \"foreground\" in \"colors\"");
        assert_eq!(why(&changed(r##""foreground": "#000000""##, r##""foreground": "black""##)), "has \"black\" for foreground, and colours are written #rrggbb");
        for bad in ["#fff", "#12345", "#1234567", "#12345g", "123456", "#+12345", "#한글"] {
            assert!(why(&changed(r##""accent": "#0000ff""##, &format!(r##""accent": "#0000ff", "cursor": "{bad}""##))).contains("for cursor"), "{bad}");
        }
        assert_eq!(why(&changed(r##""#000000", "#aa0000", "##, "")), "has 14 colours in \"ansi\", not 16");
        assert_eq!(why(&changed(r##""#aa0000""##, "7")), "has 7 for ansi 1, and colours are written #rrggbb");
        assert!(why(&changed(r##""accent": "#0000ff""##, r##""accent": []"##)).contains("neither one colour nor two"));
        // A theme that would leave the settings page unreadable.
        assert!(why(&changed(r##""foreground": "#000000""##, r##""foreground": "#eeeeee""##)).starts_with("can't be used: its text is hard to tell from its ground (1.2:1"));
        assert!(parse(&format!("\u{feff}{SHORT}")).is_ok(), "a byte order mark is no matter");
    }

    #[test]
    fn the_folder() {
        let d = std::env::temp_dir().join(format!("zenteru-themes-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let (dir, elsewhere) = (d.join("themes"), d.join("downloads"));
        std::fs::create_dir_all(&elsewhere).unwrap();
        let none = Themes::read(&dir);
        assert_eq!((none.imported(), none.unread.len(), none.stale(&dir)), (0, 0, false), "no folder yet");
        let ids = |t: &Themes| t.all.iter().filter(|t| !t.built_in).map(|t| t.id.clone()).collect::<Vec<_>>();

        // Imported under its theme's name, byte for byte, and only once.
        let from = elsewhere.join("some download (1).JSON");
        std::fs::write(&from, SHORT).unwrap();
        let i = import(&from, &dir, &none).unwrap();
        assert_eq!((i.id.as_str(), i.name.as_str(), i.known), ("paper.json", "Paper", false));
        assert_eq!(std::fs::read_to_string(dir.join("paper.json")).unwrap(), SHORT);
        assert!(none.stale(&dir));
        let have = Themes::read(&dir);
        assert!(import(&from, &dir, &have).unwrap().known);
        assert_eq!((ids(&have), have.stale(&dir)), (vec!["paper.json".to_string()], false));
        // Another of that name goes beside it.
        std::fs::write(&from, changed("#0000ff", "#ff0000")).unwrap();
        assert_eq!(import(&from, &dir, &have).unwrap().id, "paper-2.json");
        // One of zenteru's own is here already, whatever its file is called.
        std::fs::write(&from, BUILT_IN[0].1).unwrap();
        assert_eq!(import(&from, &dir, &have).unwrap(), Import { id: "sakura-night".into(), name: "sakura night".into(), known: true, unknown: vec![] });

        // By name, after zenteru's own; what is no theme is told, once.
        std::fs::write(dir.join("z.json"), changed("Paper", "ash")).unwrap();
        std::fs::write(dir.join("broken.json"), "{").unwrap();
        std::fs::write(dir.join(".hidden.json"), "{").unwrap();
        std::fs::write(dir.join("notes.txt"), "{").unwrap();
        std::fs::create_dir(dir.join("folder.json")).unwrap();
        std::fs::write(dir.join("large.json"), " ".repeat(MAX_FILE as usize + 1)).unwrap();
        std::fs::write(dir.join("picture.json"), [0x89, 0xff]).unwrap();
        let t = Themes::read(&dir);
        assert_eq!(ids(&t), ["z.json", "paper-2.json", "paper.json"]);
        assert_eq!(t.all[..BUILT_IN.len()], Themes::built_in().all);
        assert_eq!(t.unread.len(), 4, "{:?}", t.unread);
        assert!(t.unread[0].starts_with("broken.json isn't JSON: "));
        assert_eq!(t.unread[1..], ["folder.json isn't a file", "large.json is too large for a theme", "picture.json isn't JSON: it isn't even text"]);
        assert_eq!(t.chosen("z.json").name, "ash");
        assert_eq!((t.missing("z.json"), t.missing("sakura-night")), (None, None));
        assert_eq!(t.missing("folder.json").unwrap(), "folder.json isn't a file · using sakura night");
        assert_eq!(t.missing("folder").unwrap(), "this zenteru has no theme called folder · using sakura night");
        assert_eq!(t.missing("gone.json").unwrap(), "gone.json isn't in the themes folder · using sakura night");
        // Nothing is copied when it can't be used.
        let why = import(&dir.join("broken.json"), &elsewhere, &t).unwrap_err();
        assert!(why.starts_with("broken.json isn't JSON: "));
        assert!(import(&elsewhere.join("gone.json"), &dir, &t).unwrap_err().starts_with("gone.json can't be read: "));
        assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 1);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn names_as_files() {
        assert_eq!(file_stem("Sakura Night"), "sakura-night");
        assert_eq!(file_stem("  a/../b: c.json "), "a-b-c-json");
        assert_eq!(file_stem("벚꽃 夜"), "벚꽃-夜");
        assert_eq!(file_stem("…"), "theme");
        assert_eq!(file_stem(&"x".repeat(500)).len(), 48);
        assert_eq!(one_line(&Json::from("a\nb\u{1b}[31m")), "a b [31m");
    }

    // ---- the vectors a theme is measured by (docs/THEMES.md) -------------

    type C = [f32; 3];

    fn f(c: Rgb) -> C {
        [c.0, c.1, c.2].map(|v| v as f32)
    }

    fn mix(a: C, b: C, t: f32) -> C {
        [0, 1, 2].map(|i| a[i] + (b[i] - a[i]) * t)
    }

    fn linear(c: C) -> C {
        c.map(|v| if v / 255.0 <= 0.04045 { v / 255.0 / 12.92 } else { ((v / 255.0 + 0.055) / 1.055).powf(2.4) })
    }

    fn contrast(a: C, b: C) -> f32 {
        let light = |c: C| { let l = linear(c); 0.2126 * l[0] + 0.7152 * l[1] + 0.0722 * l[2] + 0.05 };
        light(a).max(light(b)) / light(a).min(light(b))
    }

    /// How far apart two colours look (distance in OKLab), to an eye whose
    /// cones see `by`.
    fn apart(a: C, b: C, by: Option<[C; 3]>) -> f32 {
        let lab = |c: C| {
            let mut l = linear(c);
            if let Some(m) = by {
                l = [0, 1, 2].map(|i| (m[i][0] * l[0] + m[i][1] * l[1] + m[i][2] * l[2]).clamp(0.0, 1.0));
            }
            let cone = |k: C| (k[0] * l[0] + k[1] * l[1] + k[2] * l[2]).cbrt();
            let [l, m, s] = [cone([0.412_221_47, 0.536_332_54, 0.051_445_995]), cone([0.211_903_5, 0.680_699_55, 0.107_396_96]), cone([0.088_302_46, 0.281_718_84, 0.629_978_7])];
            [0.210_454_26 * l + 0.793_617_8 * m - 0.004_072_047 * s, 1.977_998_5 * l - 2.428_592_2 * m + 0.450_593_7 * s, 0.025_904_037 * l + 0.782_771_77 * m - 0.808_675_77 * s]
        };
        let (a, b) = (lab(a), lab(b));
        (0..3).map(|i| (a[i] - b[i]).powi(2)).sum::<f32>().sqrt()
    }

    /// A red-green colour-blind eye: protanopia, deuteranopia (Machado 2009).
    const PROTAN: [C; 3] = [[0.152286, 1.052583, -0.204868], [0.114503, 0.786281, 0.099216], [-0.003882, -0.048116, 1.051998]];
    const DEUTAN: [C; 3] = [[0.367322, 0.860646, -0.227968], [0.280085, 0.672501, 0.047413], [-0.01182, 0.04294, 0.968881]];

    /// Every vector a theme doesn't meet: (its name, what was measured).
    fn missed(c: &Colors) -> Vec<(&'static str, f32)> {
        let solid = vec![(Glass::Solid, 0.0)];
        let over = |modes: &[Glass]| modes.iter().flat_map(|g| [0.0, 0.25, 0.5, 0.75, 1.0].map(|b| (*g, b))).collect::<Vec<_>>();
        let glassy = over(&[Glass::Frosted, Glass::Glass]);
        let thin = over(&[Glass::Frosted, Glass::Glass, Glass::Clear]);
        let all = [solid.clone(), thin.clone()].concat();
        let every_grey: Vec<_> = (0..=100).flat_map(|b| [Glass::Frosted, Glass::Glass].map(|g| (g, b as f32 / 100.0))).collect();
        let tint = |(g, b): (Glass, f32)| g.tint_over(if c.light { 1.0 - b } else { b });
        let (bg, fg) = (f(c.background), f(c.foreground));
        let ground = |on: (Glass, f32)| mix([255.0 * on.1; 3], bg, tint(on));
        let bar = |on: (Glass, f32), t: f32| {
            let s = crate::ui::stain(c, t);
            mix(ground(on), [s[0], s[1], s[2]].map(|v| v * 255.0), s[3])
        };
        let worst = |on: &[(Glass, f32)], v: &dyn Fn((Glass, f32)) -> f32| on.iter().map(|o| v(*o)).fold(f32::MAX, f32::min);
        let least = |of: &mut dyn Iterator<Item = f32>| of.fold(f32::MAX, f32::min);
        let on_ground = |text: C, on: &[(Glass, f32)]| worst(on, &|o| contrast(text, ground(o)));
        let ansi = |i: usize| f(c.ansi[i]);
        let ends = [0.0, 0.5, 1.0];
        let chosen = mix(f(c.panel), f(c.selection), 0.72);
        let dim = mix(fg, bg, 0.45);
        let pairs = || (1..7).flat_map(|i| (i + 1..7).map(move |j| (i, j)));
        let button = |o| least(&mut [0.7, 1.0].into_iter().map(|t| contrast(f(c.bar_text), mix(bar(o, t), f(c.overlay), 0.1))));
        let measured = [
            // The terminal's own text.
            ("body-solid", contrast(fg, bg), 7.0),
            ("body-glass", on_ground(fg, &thin), 6.5),
            ("dim-solid", contrast(dim, bg), 4.5),
            ("dim-glass", on_ground(dim, &glassy), 2.5),
            ("bright-black-solid", contrast(ansi(8), bg), 4.5),
            ("bright-black-glass", on_ground(ansi(8), &glassy), 2.5),
            ("ansi-solid", least(&mut (1..7).map(|i| contrast(ansi(i), bg))), 4.5),
            ("bright-solid", least(&mut (9..15).map(|i| contrast(ansi(i), bg))), 4.5),
            ("ansi-glass", least(&mut (1..7).map(|i| on_ground(ansi(i), &thin))), 3.0),
            ("white-on-black", contrast(ansi(7), ansi(0)), 4.5),
            ("on-ansi", least(&mut (1..7).map(|i| contrast(ansi(0), ansi(i)).max(contrast(ansi(15), ansi(i))))), 4.5),
            ("selected", contrast(fg, f(c.selection)), 4.5),
            ("block-cursor", contrast(bg, f(c.cursor)), 4.5),
            // The window around it.
            ("label", on_ground(f(c.label), &thin), 4.5),
            ("status", worst(&all, &|o| contrast(f(c.label), mix(ground(o), f(c.surface), crate::ui::chrome(tint(o))))), 4.5),
            ("bar", worst(&all, &|o| least(&mut ends.into_iter().map(|t| contrast(f(c.bar_text), bar(o, t))))), 4.5),
            ("button", worst(&all, &button), 4.5),
            ("gap", worst(&[solid.clone(), over(&[Glass::Glass])].concat(), &|o| least(&mut [0.0, 0.5].into_iter().map(|t| contrast(ground(o), bar(o, t))))), 1.2),
            ("hint", contrast(f(c.hint), f(c.panel)), 4.5),
            ("chosen-row", contrast(fg, chosen), 4.5),
            ("chosen-edge", contrast(chosen, f(c.panel)), 1.3),
            ("accent-text", least(&mut c.accent.into_iter().map(|a| contrast(f(c.on_accent), f(a)))), 4.5),
            ("safe-button", contrast(bg, fg), 4.5),
            ("border", contrast(f(c.border), bg), 3.0),
            ("raised", contrast(fg, f(c.raised)), 7.0),
            // What colour alone says.
            ("warning", contrast(f(c.warning), bg), 4.5),
            ("error", contrast(f(c.error), bg), 4.5),
            ("banner", contrast(fg, f(c.alert)), 6.0),
            ("accent-vs-error", least(&mut c.accent.into_iter().map(|a| apart(f(a), f(c.error), None))), 0.12),
            ("hues", least(&mut pairs().map(|(i, j)| apart(ansi(i), ansi(j), None))), 0.1),
            ("diff", apart(ansi(1), ansi(2), Some(PROTAN)).min(apart(ansi(1), ansi(2), Some(DEUTAN))), 0.1),
            ("zenkaku", contrast(f(c.fullwidth_space), bg), 1.15),
            // Those were the design audit's 32. The review of the eight themes
            // after sakura night found four things they don't see.
            ("menu-row", least(&mut ends.into_iter().map(|t| contrast(f(c.on_accent), mix(f(c.surface), mix(f(c.accent[0]), f(c.accent[1]), t), crate::ui::MENU_CHOSEN)))), 4.5),
            ("grey-on-grey", contrast(ansi(7), ansi(8)), 2.5),
            ("selected-colour", least(&mut (1..7).map(|i| contrast(ansi(i), f(c.selection)))), 2.5),
            ("zenkaku-glass", worst(&every_grey, &|o| apart(f(c.fullwidth_space), ground(o), None)), 0.04),
        ];
        let mut missed: Vec<_> = measured.into_iter().filter(|(_, v, least)| v < least).map(|(id, v, _)| (id, v)).collect();
        if contrast(f(c.fullwidth_space), bg) > 2.0 {
            missed.push(("zenkaku", contrast(f(c.fullwidth_space), bg)));
        }
        missed
    }

    #[test]
    fn built_in_themes_meet_the_vectors() {
        for t in Themes::built_in().all {
            let missed = missed(&t.colors);
            // sakura night is older than the vectors.
            let known: &[&str] = match t.id.as_str() {
                "sakura-night" => &["bright-black-solid", "bright-black-glass", "border", "accent-vs-error", "hues", "menu-row", "zenkaku-glass"],
                _ => &[],
            };
            assert_eq!(missed.iter().map(|m| m.0).collect::<Vec<_>>(), known, "{}: {missed:?}", t.name);
        }
    }
}
