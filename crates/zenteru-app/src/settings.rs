//! Persistent user settings: `~/Library/Application Support/zenteru/settings.json`.
//! The settings tab (settings_page.rs) shows and edits them; every change
//! is saved at once.
//!
//! Keys: `sino_display` (ja | ko | sg), `font_size` (9–32), `font` (Latin
//! font name, empty: SF Mono), `splash` (bool), `command_to_black_magic`
//! (bool), `option_chord` (agent | magic | nothing), `default_agent`
//! (helper name, null: last used), `right_cmd_w` (ask | close),
//! `panel_width`, `recent_agent`.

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
    std::fs::write(&p, s.to_string())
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

/// What left ⌥ + right ⌥ opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OptChord {
    /// The agentic helper; Black Magic when none is installed.
    Agent,
    Magic,
    Nothing,
}

impl OptChord {
    pub fn parse(s: &str) -> Option<OptChord> {
        match s {
            "agent" => Some(OptChord::Agent),
            "magic" => Some(OptChord::Magic),
            "nothing" => Some(OptChord::Nothing),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            OptChord::Agent => "agent",
            OptChord::Magic => "magic",
            OptChord::Nothing => "nothing",
        }
    }

    /// From the settings file, reading the older `option_to_agent` switch
    /// when `option_chord` isn't there: off used to mean Black Magic (when
    /// the ⌘ chords were on) and nothing otherwise.
    pub fn from_settings(s: &Json) -> OptChord {
        if let Some(v) = s.get("option_chord").as_str().and_then(OptChord::parse) {
            return v;
        }
        match s.get("option_to_agent").as_bool() {
            Some(false) if s.get("command_to_black_magic").as_bool() == Some(false) => OptChord::Nothing,
            Some(false) => OptChord::Magic,
            _ => OptChord::Agent,
        }
    }
}

/// `on` / `off` for the `@…` switches. Anything else is an error that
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
        assert_eq!(OptChord::from_settings(&j(r#"{"option_chord":"bogus","option_to_agent":false}"#)), OptChord::Magic);
        assert_eq!(OptChord::from_settings(&j(r#"{"option_to_agent":false,"command_to_black_magic":false}"#)), OptChord::Nothing);
        assert_eq!(OptChord::from_settings(&j(r#"{"option_to_agent":true}"#)), OptChord::Agent);
        for v in [OptChord::Agent, OptChord::Magic, OptChord::Nothing] {
            assert_eq!(OptChord::parse(v.as_str()), Some(v));
        }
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
