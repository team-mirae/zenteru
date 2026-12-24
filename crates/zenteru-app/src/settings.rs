//! Persistent user settings: `~/Library/Application Support/zenteru/settings.json`.
//! The settings tab (settings_page.rs) shows and edits them; every change
//! is saved at once.
//!
//! Keys: `theme` (the name of a file in `themes` beside this one, or one of
//! zenteru's own, by its id), `sino_display` (ja | ko | sg), `font_size`
//! (9–32), `font` (Latin font name, empty: SF Mono), `window` (solid |
//! frosted | glass | clear),
//! `splash` (bool), `command_chord` (bool), `option_chord` (agent |
//! commands | nothing), `default_agent` (helper name, null: last used),
//! `right_cmd_w` (ask | close), `panel_width`, `recent_agent`.

use zenteru_term::json::Json;

fn path() -> std::path::PathBuf {
    crate::platform::support_dir().join("settings.json")
}

pub fn load() -> Json {
    std::fs::read_to_string(path()).ok().and_then(|s| Json::parse(&s).ok()).unwrap_or_else(Json::obj)
}

pub fn set(key: &str, value: impl Into<Json>) -> std::io::Result<()> {
    let mut s = load();
    if !matches!(s, Json::Obj(_)) {
        s = Json::obj();
    }
    s.set(key, value);
    let p = path();
    if let Some(dir) = p.parent() {
        std::fs::create_dir_all(dir)?;
    }
    write_whole(&p, &s.to_string())
}

/// All of `text` or the file as it was: written to a file beside it, synced
/// and renamed over it. Writing in place cuts the file to nothing first, and
/// a crash, a full disk or a second zenteru reading at that moment finds
/// half a file, which loads as no settings at all (and the next change
/// then saves only itself). A link in the file's place (settings kept with
/// one's dotfiles) is written through, and the file keeps its mode.
fn write_whole(p: &std::path::Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let target = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let mode = std::fs::metadata(&target).map_or(0o644, |m| std::os::unix::fs::PermissionsExt::mode(&m.permissions()) & 0o777);
    let mut name = target.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{}.tmp", std::process::id()));
    let tmp = target.with_file_name(name);
    let written = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(mode).open(&tmp).and_then(|mut f| {
        f.write_all(text.as_bytes())?;
        f.sync_all()
    });
    let done = written.and_then(|_| std::fs::rename(&tmp, &target));
    if done.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    done
}

pub const FONT_MIN: f64 = 9.0;
pub const FONT_MAX: f64 = 32.0;
pub const FONT_DEFAULT: f64 = 13.0;

/// The font size typed into the settings field: whole or half points,
/// 9–32.
pub fn parse_font_size(s: &str) -> Option<f64> {
    let v: f64 = s.trim().trim_end_matches("pt").trim().parse().ok()?;
    let ok = v.is_finite() && (FONT_MIN..=FONT_MAX).contains(&v) && (v * 2.0).fract() == 0.0;
    ok.then_some(v)
}

/// Shown size: `13`, `13.5`.
pub fn font_size_text(v: f64) -> String {
    if v.fract() == 0.0 { format!("{v:.0}") } else { format!("{v}") }
}

/// How see-through the window is (settings: `window`): the theme's ground
/// over a blur of whatever is behind the window, as much of it as that takes
/// (glass.rs).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Glass {
    /// Opaque: nothing shows through.
    Solid,
    Frosted,
    #[default]
    Glass,
    Clear,
}

impl Glass {
    pub fn parse(s: &str) -> Option<Glass> {
        match s.trim().to_lowercase().as_str() {
            "solid" => Some(Glass::Solid),
            "frosted" => Some(Glass::Frosted),
            "glass" => Some(Glass::Glass),
            "clear" => Some(Glass::Clear),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Glass::Solid => "solid",
            Glass::Frosted => "frosted",
            Glass::Glass => "glass",
            Glass::Clear => "clear",
        }
    }

    /// Opacity of the ground (1: opaque) over a middling backdrop, and over
    /// any where it isn't known how bright it is behind the window.
    pub fn tint(self) -> f32 {
        match self {
            Glass::Solid => 1.0,
            Glass::Frosted => 0.82,
            Glass::Glass => 0.66,
            Glass::Clear => 0.52,
        }
    }

    /// The same over a backdrop this bright (0 black, 1 white; in a light
    /// theme, this dark): what lets as much light through as `tint` does
    /// over a middling one. Over something dark hardly any light comes
    /// through whatever the tint, so there it stops thinning at some point
    /// and stays a tint.
    pub fn tint_over(self, brightness: f32) -> f32 {
        const MIDDLING: f32 = 0.5;
        let least = match self {
            Glass::Solid => 1.0,
            Glass::Frosted => 0.76,
            Glass::Glass => 0.56,
            Glass::Clear => 0.42,
        };
        let light = (1.0 - self.tint()) * MIDDLING;
        (1.0 - light / brightness.max(light)).max(least)
    }

    /// Radius of the blur behind the window (0: none).
    pub fn blur(self) -> i32 {
        match self {
            Glass::Solid => 0,
            Glass::Frosted => 30,
            Glass::Glass => 40,
            Glass::Clear => 50,
        }
    }

    /// The saved choice, else `ZENTERU_GLASS`, else glass.
    pub fn from_settings(s: &Json) -> Glass {
        s.get("window")
            .as_str()
            .and_then(Glass::parse)
            .or_else(|| std::env::var("ZENTERU_GLASS").ok().and_then(|v| Glass::parse(&v)))
            .unwrap_or_default()
    }
}

/// What left ⌥ + right ⌥ opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OptChord {
    /// The agentic helper; the command palette when none is installed.
    Agent,
    Commands,
    Nothing,
}

impl OptChord {
    /// `magic` is what `commands` was saved as before 0.1.37.
    pub fn parse(s: &str) -> Option<OptChord> {
        match s {
            "agent" => Some(OptChord::Agent),
            "commands" | "magic" => Some(OptChord::Commands),
            "nothing" => Some(OptChord::Nothing),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            OptChord::Agent => "agent",
            OptChord::Commands => "commands",
            OptChord::Nothing => "nothing",
        }
    }

    /// From the settings file, reading the older `option_to_agent` switch
    /// when `option_chord` isn't there: off used to mean the palette (when
    /// the ⌘ chords were on) and nothing otherwise.
    pub fn from_settings(s: &Json) -> OptChord {
        if let Some(v) = s.get("option_chord").as_str().and_then(OptChord::parse) {
            return v;
        }
        match s.get("option_to_agent").as_bool() {
            Some(false) if !cmd_chord(s) => OptChord::Nothing,
            Some(false) => OptChord::Commands,
            _ => OptChord::Agent,
        }
    }
}

/// ⌘ + ⌘ and ⌥ + ⌘ open the command palette: `command_chord`, or the
/// name it was saved under before 0.1.37. On unless switched off.
pub fn cmd_chord(s: &Json) -> bool {
    s.get("command_chord").as_bool().or_else(|| s.get("command_to_black_magic").as_bool()).unwrap_or(true)
}

/// `on` / `off` for the palette's switches. Anything else is an error that
/// names both.
pub fn on_off(arg: &str) -> Option<bool> {
    match arg.trim().to_lowercase().as_str() {
        "on" => Some(true),
        "off" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_is_replaced_whole() {
        use std::os::unix::fs::PermissionsExt;
        let d = std::env::temp_dir().join(format!("zenteru-settings-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("dotfiles")).unwrap();
        let names = |dir: &std::path::Path| {
            let mut n: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
            n.sort();
            n
        };
        // New, then replaced; its mode is kept and nothing is left beside it.
        let f = d.join("settings.json");
        write_whole(&f, "{\"a\":1}").unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o600)).unwrap();
        write_whole(&f, "{\"a\":2}").unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "{\"a\":2}");
        assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(names(&d), ["dotfiles", "settings.json"]);
        // A link stays a link: what it points at gets the text.
        let real = d.join("dotfiles/zenteru.json");
        std::fs::write(&real, "{}").unwrap();
        std::fs::remove_file(&f).unwrap();
        std::os::unix::fs::symlink(&real, &f).unwrap();
        write_whole(&f, "{\"a\":3}").unwrap();
        assert!(std::fs::symlink_metadata(&f).unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read_to_string(&real).unwrap(), "{\"a\":3}");
        assert_eq!(names(&d.join("dotfiles")), ["zenteru.json"]);
        // A write that can't be made leaves the old text.
        std::fs::set_permissions(d.join("dotfiles"), std::fs::Permissions::from_mode(0o500)).unwrap();
        assert!(write_whole(&f, "{\"a\":4}").is_err());
        assert_eq!(std::fs::read_to_string(&real).unwrap(), "{\"a\":3}");
        std::fs::set_permissions(d.join("dotfiles"), std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn font_sizes() {
        assert_eq!(parse_font_size("13"), Some(13.0));
        assert_eq!(parse_font_size(" 13.5 "), Some(13.5));
        assert_eq!(parse_font_size("14pt"), Some(14.0));
        assert_eq!(parse_font_size("9"), Some(9.0));
        assert_eq!(parse_font_size("32"), Some(32.0));
        for bad in ["8", "33", "13.3", "", "abc", "NaN", "inf"] {
            assert_eq!(parse_font_size(bad), None, "{bad}");
        }
        assert_eq!(font_size_text(13.0), "13");
        assert_eq!(font_size_text(13.5), "13.5");
    }

    #[test]
    fn opt_chord_from_settings() {
        let j = |s: &str| Json::parse(s).unwrap();
        assert_eq!(OptChord::from_settings(&j("{}")), OptChord::Agent);
        assert_eq!(OptChord::from_settings(&j(r#"{"option_chord":"nothing"}"#)), OptChord::Nothing);
        assert_eq!(OptChord::from_settings(&j(r#"{"option_chord":"bogus","option_to_agent":false}"#)), OptChord::Commands);
        assert_eq!(OptChord::from_settings(&j(r#"{"option_to_agent":false,"command_to_black_magic":false}"#)), OptChord::Nothing);
        assert_eq!(OptChord::from_settings(&j(r#"{"option_to_agent":false,"command_chord":false}"#)), OptChord::Nothing);
        assert_eq!(OptChord::from_settings(&j(r#"{"option_to_agent":true}"#)), OptChord::Agent);
        // What 0.1.36 and earlier saved.
        assert_eq!(OptChord::from_settings(&j(r#"{"option_chord":"magic"}"#)), OptChord::Commands);
        for v in [OptChord::Agent, OptChord::Commands, OptChord::Nothing] {
            assert_eq!(OptChord::parse(v.as_str()), Some(v));
        }
    }

    #[test]
    fn cmd_chord_reads_the_old_key_too() {
        let j = |s: &str| Json::parse(s).unwrap();
        assert!(cmd_chord(&j("{}")));
        assert!(!cmd_chord(&j(r#"{"command_to_black_magic":false}"#)));
        assert!(!cmd_chord(&j(r#"{"command_chord":false}"#)));
        assert!(cmd_chord(&j(r#"{"command_chord":true,"command_to_black_magic":false}"#)));
    }

    #[test]
    fn glass_values() {
        for v in [Glass::Solid, Glass::Frosted, Glass::Glass, Glass::Clear] {
            assert_eq!(Glass::parse(v.as_str()), Some(v));
            assert_eq!(v.tint() >= 1.0, v.blur() == 0, "{v:?}: opaque exactly when nothing is blurred");
        }
        assert_eq!(Glass::parse(" Clear "), Some(Glass::Clear));
        assert_eq!(Glass::parse("see-through"), None);
        assert_eq!(Glass::default(), Glass::Glass);
    }

    #[test]
    fn switches_take_on_or_off_only() {
        assert_eq!(on_off("on"), Some(true));
        assert_eq!(on_off(" OFF "), Some(false));
        for bad in ["", "toggle", "true", "1"] {
            assert_eq!(on_off(bad), None);
        }
    }
}
