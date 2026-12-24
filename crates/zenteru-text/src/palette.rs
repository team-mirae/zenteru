//! The colours zenteru draws with, in 24-bit RGB. One set of them is in use
//! at a time, by the whole process (`current`, `set`). The app takes them from
//! theme files (zenteru-app themes.rs, docs/THEMES.md); until it has, and
//! where it can't, they are those of "sakura night": team-mirae/zencode's
//! palette with its pink → violet gradient, on sumi, a near-black ink.

use std::sync::RwLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    pub fn lerp(self, other: Rgb, t: f32) -> Rgb {
        let mix = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t).round() as u8;
        Rgb(mix(self.0, other.0), mix(self.1, other.1), mix(self.2, other.2))
    }

    /// Relative luminance as WCAG has it: 0 black, 1 white.
    pub fn luminance(self) -> f32 {
        let l = [self.0, self.1, self.2].map(|v| {
            let v = v as f32 / 255.0;
            if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
        });
        0.2126 * l[0] + 0.7152 * l[1] + 0.0722 * l[2]
    }

    /// WCAG contrast of two colours: 1 (none) to 21.
    pub fn contrast(self, other: Rgb) -> f32 {
        let (a, b) = (self.luminance() + 0.05, other.luminance() + 0.05);
        a.max(b) / a.min(b)
    }
}

/// Every colour of a theme, by what it is for. A theme file may leave most
/// of them out; here none is missing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Colors {
    /// Dark text on a light ground. Glass and overlays go the other way
    /// round then, and so do the window's own controls.
    pub light: bool,
    /// The ground of the window, and text on it.
    pub background: Rgb,
    pub foreground: Rgb,
    /// The stain on the tab bar, at its left and right end; what is under
    /// way or has the focus is drawn in it too.
    pub accent: [Rgb; 2],
    /// The status bar, the side panel and the boxes of controls.
    pub surface: Rgb,
    /// What lies on top: questions, notices, composed text.
    pub raised: Rgb,
    /// The command palette.
    pub panel: Rgb,
    /// Hairlines between surfaces: decoration, never the edge of a control.
    pub line: Rgb,
    /// The edges of controls, and whatever is switched off.
    pub border: Rgb,
    /// Quieter text: the status bar, the notes beside settings.
    pub label: Rgb,
    /// The quietest text there is to read: placeholders and hints.
    pub hint: Rgb,
    /// Titles and button labels on the stained bar.
    pub bar_text: Rgb,
    /// Text on the accent.
    pub on_accent: Rgb,
    pub warning: Rgb,
    pub info: Rgb,
    pub error: Rgb,
    /// The ground of the password banner.
    pub alert: Rgb,
    /// Selected text, and the chosen one of several.
    pub selection: Rgb,
    pub cursor: Rgb,
    /// The mark that makes 全角スペース visible.
    pub fullwidth_space: Rgb,
    /// Laid thinly over glass and the bar where something is to stand out
    /// from them: white, or the text's own ink in a light theme.
    pub overlay: Rgb,
    /// The terminal's 16 colours.
    pub ansi: [Rgb; 16],
}

/// The theme zenteru starts with (themes/sakura-night.json has it as a file).
pub static SAKURA_NIGHT: Colors = Colors {
    light: false,
    background: Rgb(15, 14, 19),
    foreground: Rgb(224, 219, 240),
    accent: [Rgb(255, 121, 176), Rgb(130, 120, 255)],
    surface: Rgb(30, 28, 44),
    raised: Rgb(38, 35, 56),
    panel: Rgb(22, 20, 31),
    line: Rgb(46, 42, 64),
    border: Rgb(92, 87, 124),
    label: Rgb(185, 180, 212),
    hint: Rgb(156, 151, 189),
    bar_text: Rgb(236, 232, 247),
    on_accent: Rgb(22, 18, 32),
    warning: Rgb(255, 205, 125),
    info: Rgb(120, 225, 205),
    error: Rgb(255, 110, 120),
    alert: Rgb(90, 31, 42),
    selection: Rgb(86, 70, 140),
    cursor: Rgb(255, 160, 200),
    fullwidth_space: Rgb(48, 46, 60),
    overlay: Rgb(255, 255, 255),
    ansi: [
        Rgb(38, 35, 56),
        Rgb(255, 110, 120),
        Rgb(120, 225, 165),
        Rgb(255, 205, 125),
        Rgb(130, 150, 255),
        Rgb(255, 121, 176),
        Rgb(120, 225, 205),
        Rgb(224, 219, 240),
        Rgb(92, 87, 124),
        Rgb(255, 145, 155),
        Rgb(160, 240, 195),
        Rgb(255, 225, 165),
        Rgb(165, 180, 255),
        Rgb(255, 160, 200),
        Rgb(165, 240, 225),
        Rgb(255, 255, 255),
    ],
};

static CURRENT: RwLock<&Colors> = RwLock::new(&SAKURA_NIGHT);

/// The colours in use.
pub fn current() -> &'static Colors {
    *CURRENT.read().unwrap_or_else(|e| e.into_inner())
}

/// Use these from now on. (They are kept for good, some hundred bytes for
/// each change of theme: whoever asked for the ones before may still be
/// drawing with them.)
pub fn set(colors: Colors) {
    if *current() != colors {
        *CURRENT.write().unwrap_or_else(|e| e.into_inner()) = Box::leak(Box::new(colors));
    }
}

impl Colors {
    /// The accent at `t`, from its left end (0) to its right (1).
    pub fn gradient(&self, t: f32) -> Rgb {
        self.accent[0].lerp(self.accent[1], t.clamp(0.0, 1.0))
    }

    /// An entry of the 256-colour palette: the theme's 16, then xterm's
    /// cube and greys.
    pub fn ansi256(&self, i: u8) -> Rgb {
        match i {
            0..=15 => self.ansi[i as usize],
            16..=231 => {
                const STEPS: [u8; 6] = [0, 95, 135, 175, 215, 255];
                let i = i - 16;
                Rgb(STEPS[(i / 36) as usize], STEPS[(i / 6 % 6) as usize], STEPS[(i % 6) as usize])
            }
            _ => {
                let v = 8 + 10 * (i - 232);
                Rgb(v, v, v)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gradient_ends() {
        let c = current();
        assert_eq!(c.gradient(0.0), c.accent[0]);
        assert_eq!(c.gradient(1.0), c.accent[1]);
        assert_eq!(c.ansi256(9), c.ansi[9]);
        assert_eq!(c.ansi256(16), Rgb(0, 0, 0));
        assert_eq!(c.ansi256(231), Rgb(255, 255, 255));
        assert_eq!(c.ansi256(232), Rgb(8, 8, 8));
    }

    #[test]
    fn contrast_as_wcag_has_it() {
        let (black, white) = (Rgb(0, 0, 0), Rgb(255, 255, 255));
        assert!((black.contrast(white) - 21.0).abs() < 0.01);
        assert_eq!(white.contrast(white), 1.0);
        // #767676 is the lightest grey that passes 4.5 on white.
        assert!(Rgb(0x76, 0x76, 0x76).contrast(white) >= 4.5 && Rgb(0x77, 0x77, 0x77).contrast(white) < 4.5);
    }
}
