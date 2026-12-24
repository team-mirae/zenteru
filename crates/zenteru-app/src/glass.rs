//! The tint of a see-through window, by what is behind it: how much of the
//! theme's ground lies over the blur.
//!
//! One tint can't suit every backdrop: what looks like glass over a dark
//! desktop leaves light text on pale grey over a white page. Text stays
//! readable as long as only so much light comes through, so that is what
//! stays the same (`Glass::tint_over`): over something bright a window
//! takes on more of its ground, over something dark less. In a light theme
//! it is the other way round: the text is dark, and what is dark behind it
//! is in its way.
//!
//! How bright it is behind a window is measured by the window server, for
//! each of its quarters and for its middle (`PIECES`), and told as one
//! number each (`Backdrop`). No picture of the screen is taken, and no
//! permission is needed. The brightest piece decides (the darkest, in a
//! light theme): text has to be readable there too.
//!
//! The tint gets to where it should be gradually (`Shade`). It thickens as
//! soon as it has to, and thins only once less would have done for
//! `HOLD`, so that a video behind the window doesn't make it breathe.
//! Where the server tells nothing, the tint stays the level's own.

use std::time::{Duration, Instant};

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, NSObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{NSAutoresizingMaskOptions, NSColor, NSView};
use objc2_foundation::{NSNumber, NSObjectNSKeyValueCoding, NSPoint, NSRect, NSSize, NSString};
use objc2_quartz_core::{CALayer, CALayerDelegate, CATransaction};

use crate::settings::Glass;

/// What is measured: (x, y, width, height) in parts of the window. The
/// server serves five layers of a window; more than that and some of them
/// never hear anything.
const PIECES: [(f64, f64, f64, f64); 5] = [(0.0, 0.0, 0.5, 0.5), (0.5, 0.0, 0.5, 0.5), (0.0, 0.5, 0.5, 0.5), (0.5, 0.5, 0.5, 0.5), (0.25, 0.25, 0.5, 0.5)];

/// Tints this close look the same: not worth a shift.
const SAME: f32 = 0.015;
/// How long less of a tint has to have been enough before it thins.
const HOLD: Duration = Duration::from_millis(1500);
/// How fast a shift is (a critically damped spring's, per second: it is as
/// good as there after five of these). Thickening is the quicker one: the
/// text is hard to read until it is done.
const THICKEN: f32 = 8.0;
const THIN: f32 = 4.0;
/// A shift moves this often, whatever the display could show.
const STEP: Duration = Duration::from_micros(16_667);

/// The server measures as it composes the screen, but not twice within a
/// quarter of a second, and what changes in between goes untold. So after
/// a change (and after the window moved or came back) it is asked to look
/// again, this long after it: soon, for the last of a quick series, and
/// then ever later, for what happened just after the look before.
const LOOKS: [Duration; 4] = [Duration::from_millis(300), Duration::from_millis(1200), Duration::from_millis(3500), Duration::from_secs(8)];
/// It heeds a look only this long after it last measured.
const REST: Duration = Duration::from_millis(300);
/// The answers to a look are in by then.
const ANSWER: Duration = Duration::from_millis(150);
/// A look nobody answers is repeated this often. A piece that leaves as
/// many unanswered while the others answer isn't served, for whatever
/// reason: what it said before no longer counts.
const TRIES: u8 = 3;

/// What a piece of the backdrop said last.
#[derive(Clone, Copy, Default)]
struct Piece {
    /// 0 black – 1 white.
    brightness: Option<f32>,
    heard: Option<Instant>,
    /// Looks it left unanswered since.
    missed: u8,
}

/// What is known of the backdrop, and when to look at it again.
struct Behind {
    pieces: [Piece; PIECES.len()],
    /// When it last changed, or may have, and how many of `LOOKS` have
    /// been answered since.
    changed: Instant,
    looks: usize,
    /// The last time the server measured, as far as we can tell.
    measured: Instant,
    /// A look that waits for its answers, and how many there were like it
    /// that got none.
    asked: Option<Instant>,
    tries: u8,
}

impl Behind {
    fn new(now: Instant) -> Behind {
        Behind { pieces: Default::default(), changed: now, looks: 0, measured: now, asked: None, tries: 0 }
    }

    /// How far the backdrop is from the theme's ground where it is
    /// furthest: how bright the brightest piece is, and how dark the
    /// darkest in a light theme.
    fn worst(&self, light: bool) -> Option<f32> {
        self.pieces.iter().filter_map(|p| p.brightness).map(|b| if light { 1.0 - b } else { b }).reduce(f32::max)
    }

    fn stir(&mut self, now: Instant) {
        (self.changed, self.looks, self.asked, self.tries) = (now, 0, None, 0);
    }

    /// True when it is news.
    fn told(&mut self, piece: usize, brightness: f32, now: Instant) -> bool {
        let Some(p) = self.pieces.get_mut(piece).filter(|_| brightness.is_finite()) else { return false };
        let brightness = Some(brightness.clamp(0.0, 1.0));
        let news = p.brightness != brightness;
        *p = Piece { brightness, heard: Some(now), missed: 0 };
        self.measured = now;
        if news {
            self.stir(now);
        }
        news
    }

    /// When `step` has something to do.
    fn next(&self) -> Option<Instant> {
        match self.asked {
            Some(at) => Some(at + ANSWER),
            None => LOOKS.get(self.looks).map(|d| (self.changed + *d).max(self.measured + REST)),
        }
    }

    /// Do what is due. True: have the server look.
    fn step(&mut self, now: Instant) -> bool {
        if self.next().is_none_or(|t| now < t) {
            return false;
        }
        let Some(asked) = self.asked.take() else {
            (self.asked, self.measured) = (Some(now), now);
            return true;
        };
        let answered = self.pieces.iter().any(|p| p.heard >= Some(asked));
        if answered {
            for p in self.pieces.iter_mut().filter(|p| p.brightness.is_some() && p.heard < Some(asked)) {
                p.missed += 1;
                if p.missed >= TRIES {
                    *p = Piece::default();
                }
            }
        }
        self.tries += 1;
        if answered || self.tries >= TRIES {
            (self.looks, self.tries) = (self.looks + 1, 0);
        }
        false
    }
}

/// What a step of the shade asks for.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Step {
    /// The tint moved: draw the window.
    pub draw: bool,
    /// Have the server look at the backdrop again.
    pub look: bool,
}

/// A window's tint: where it is, and where it is going.
pub struct Shade {
    glass: Glass,
    /// The theme's ground is light.
    light: bool,
    behind: Behind,
    tint: f32,
    goal: f32,
    /// How fast the tint is moving, per second.
    speed: f32,
    /// Less would do: when that will have held for `HOLD`, and the most
    /// that was needed meanwhile.
    thin: Option<(Instant, f32)>,
    /// A shift is under way: when it last moved.
    moved: Option<Instant>,
}

impl Shade {
    pub fn new(glass: Glass, light: bool, now: Instant) -> Shade {
        Shade { glass, light, behind: Behind::new(now), tint: glass.tint(), goal: glass.tint(), speed: 0.0, thin: None, moved: None }
    }

    /// Start with another window's tint, until it is known what is behind
    /// this one.
    pub fn starting_from(mut self, other: &Shade) -> Shade {
        if (self.glass, self.light) == (other.glass, other.light) {
            (self.tint, self.goal) = (other.goal, other.goal);
        }
        self
    }

    /// Another level or theme was chosen (settings): that shows at once.
    pub fn set(&mut self, glass: Glass, light: bool, now: Instant) {
        let known = self.behind.pieces;
        *self = Shade::new(glass, light, now);
        // A solid window isn't measured, so what was known goes stale.
        if glass != Glass::Solid {
            self.behind.pieces = known;
            self.goal = self.wanted().unwrap_or(self.goal);
            self.tint = self.goal;
        }
    }

    /// The opacity of the window's ground now.
    pub fn tint(&self) -> f32 {
        self.tint
    }

    /// How bright it is behind each piece, where that is known
    /// (`debug.state`).
    pub fn behind(&self) -> impl Iterator<Item = Option<f32>> {
        self.behind.pieces.into_iter().map(|p| p.brightness)
    }

    /// The server's word on how bright it is behind one piece.
    pub fn told(&mut self, piece: usize, brightness: f32, now: Instant) {
        if self.glass != Glass::Solid && self.behind.told(piece, brightness, now) {
            self.aim(now);
        }
    }

    /// What is behind the window may have changed without a word.
    pub fn stir(&mut self, now: Instant) {
        self.behind.stir(now);
    }

    /// The window was drawn, which has the server measure too.
    pub fn drawn(&mut self, now: Instant) {
        self.behind.measured = now;
    }

    fn wanted(&self) -> Option<f32> {
        self.behind.worst(self.light).map(|b| self.glass.tint_over(b))
    }

    /// Decide where the tint should go.
    fn aim(&mut self, now: Instant) {
        let Some(want) = self.wanted() else { return };
        if want > self.goal + SAME {
            self.goal = want;
            self.thin = None;
        } else if want < self.goal - SAME {
            let (at, most) = self.thin.unwrap_or((now + HOLD, want));
            let most = most.max(want);
            if now < at {
                self.thin = Some((at, most));
                return;
            }
            self.goal = most;
            // Darker still by now: that has to hold as well.
            self.thin = (want < most - SAME).then_some((now + HOLD, want));
        } else {
            self.thin = None;
            return;
        }
        if self.goal != self.tint {
            self.moved.get_or_insert(now);
        }
    }

    /// Do what is due by `now`.
    pub fn step(&mut self, now: Instant) -> Step {
        let mut step = Step::default();
        if self.glass == Glass::Solid {
            return step;
        }
        step.look = self.behind.step(now);
        self.aim(now);
        if let Some(last) = self.moved.filter(|t| *t + STEP <= now) {
            let dt = (now - last).as_secs_f32();
            let w = if self.goal > self.tint { THICKEN } else { THIN };
            let (off, e) = (self.tint - self.goal, (-w * dt).exp());
            let pull = (self.speed + w * off) * dt;
            self.speed = (self.speed - w * pull) * e;
            self.tint = (self.goal + (off + pull) * e).clamp(0.0, 1.0);
            self.moved = Some(now);
            if (self.goal - self.tint).abs() < 0.002 && self.speed.abs() < 0.02 {
                (self.tint, self.speed, self.moved) = (self.goal, 0.0, None);
            }
            step.draw = true;
        }
        step
    }

    /// When `step` next has something to do.
    pub fn next(&self) -> Option<Instant> {
        if self.glass == Glass::Solid {
            return None;
        }
        [self.behind.next(), self.thin.map(|t| t.0), self.moved.map(|t| t + STEP)].into_iter().flatten().min()
    }
}

// ---- measuring what is behind a window ------------------------------------

/// The pieces of a window's backdrop: layers under the terminal's that
/// draw nothing and have the window server measure what is behind them.
/// macOS makes its own glass of these (`CABackdropLayer`), but they aren't
/// public, so the class is looked up by name at run time, like the blur in
/// view.rs, and a macOS without it only leaves the tint where it is.
pub struct Backdrop {
    pub view: Retained<NSView>,
    pieces: Vec<Retained<CALayer>>,
    /// A point over them that nobody sees: see `look`.
    nudge: Retained<CALayer>,
    _ear: Retained<Ear>,
}

impl Backdrop {
    pub fn new(mtm: MainThreadMarker, window_id: &str, frame: NSRect) -> Option<Backdrop> {
        let class = AnyClass::get(c"CABackdropLayer")?;
        // Without `captureOnly` they would draw the backdrop, unblurred.
        let has = |s: Sel| -> bool { unsafe { msg_send![class, instancesRespondToSelector: s] } };
        if ![sel!(setCaptureOnly:), sel!(setWindowServerAware:), sel!(setTracksLuma:)].into_iter().all(has) {
            return None;
        }
        let view = NSView::initWithFrame(NSView::alloc(mtm), frame);
        view.setWantsLayer(true);
        view.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable);
        let root = view.layer()?;
        let ear = Ear::new(mtm, window_id);
        let pieces = (0..PIECES.len())
            .map(|i| {
                let piece: Retained<CALayer> = unsafe { msg_send![class, layer] };
                piece.setName(Some(&NSString::from_str(&i.to_string())));
                piece.setDelegate(Some(ProtocolObject::from_ref(&*ear)));
                set(&piece, "captureOnly", &NSNumber::new_bool(true));
                set(&piece, "windowServerAware", &NSNumber::new_bool(true));
                // An average doesn't need every pixel.
                set(&piece, "scale", &NSNumber::new_f64(0.25));
                root.addSublayer(&piece);
                piece
            })
            .collect();
        let nudge = CALayer::new();
        nudge.setBackgroundColor(Some(&NSColor::blackColor().CGColor()));
        nudge.setOpacity(0.01);
        root.addSublayer(&nudge);
        let b = Backdrop { view, pieces, nudge, _ear: ear };
        b.layout();
        Some(b)
    }

    /// Fit the pieces to the window.
    pub fn layout(&self) {
        let size = self.view.bounds().size;
        at_once(|| {
            for (layer, (x, y, w, h)) in self.pieces.iter().zip(PIECES) {
                layer.setFrame(NSRect::new(NSPoint::new(x * size.width, y * size.height), NSSize::new(w * size.width, h * size.height)));
            }
            self.nudge.setFrame(NSRect::new(NSPoint::ZERO, NSSize::new(1.0, 1.0)));
        });
    }

    /// Have the server look at the backdrop again: it does when a layer over
    /// the pieces changes, and then every piece says what it is.
    pub fn look(&self) {
        at_once(|| self.nudge.setOpacity(if self.nudge.opacity() > 0.015 { 0.01 } else { 0.02 }));
    }

    /// Have the backdrop measured, or leave it alone (a solid window).
    pub fn watch(&self, on: bool) {
        at_once(|| {
            self.view.setHidden(!on);
            self.pieces.iter().for_each(|p| set(p, "tracksLuma", &NSNumber::new_bool(on)));
        });
    }
}

fn set(layer: &CALayer, key: &str, value: &NSNumber) {
    unsafe { layer.setValue_forKey(Some(value), &NSString::from_str(key)) };
}

/// Change layers without Core Animation's own quarter-second fades.
fn at_once(f: impl FnOnce()) {
    CATransaction::begin();
    CATransaction::setDisableActions(true);
    f();
    CATransaction::commit();
}

struct EarIvars {
    window_id: String,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "ZenteruBackdropDelegate"]
    #[ivars = EarIvars]
    struct Ear;

    unsafe impl NSObjectProtocol for Ear {}

    unsafe impl CALayerDelegate for Ear {}

    impl Ear {
        /// The average brightness behind a piece (0–1) is another than it was.
        #[unsafe(method(backdropLayer:didChangeLuma:))]
        fn did_change_luma(&self, layer: &CALayer, luma: f64) {
            let Some(piece) = layer.name().and_then(|n| n.to_string().parse().ok()) else { return };
            let id = self.ivars().window_id.clone();
            crate::view::with_app_or_later(move |a| a.backdrop_told(&id, piece, luma as f32));
        }
    }
);

impl Ear {
    fn new(mtm: MainThreadMarker, window_id: &str) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(EarIvars { window_id: window_id.to_string() });
        unsafe { msg_send![super(this), init] }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zenteru_text::palette as pal;

    const SEE_THROUGH: [Glass; 3] = [Glass::Frosted, Glass::Glass, Glass::Clear];

    /// WCAG contrast of two colours (0–255 per channel).
    fn contrast(a: [f32; 3], b: [f32; 3]) -> f32 {
        let light = |c: [f32; 3]| {
            let l = c.map(|v| if v / 255.0 <= 0.04045 { v / 255.0 / 12.92 } else { ((v / 255.0 + 0.055) / 1.055).powf(2.4) });
            0.2126 * l[0] + 0.7152 * l[1] + 0.0722 * l[2]
        };
        let (a, b) = (light(a) + 0.05, light(b) + 0.05);
        a.max(b) / a.min(b)
    }

    /// The window's ground over a backdrop of this brightness.
    fn ground(glass: Glass, brightness: f32) -> [f32; 3] {
        let t = glass.tint_over(brightness);
        let bg = pal::SAKURA_NIGHT.background;
        [bg.0, bg.1, bg.2].map(|c| c as f32 * t + 255.0 * brightness * (1.0 - t))
    }

    /// Let the shade do what it has to until `end`, with every piece but
    /// `deaf` answering its looks: the tints it was drawn at.
    fn run_deaf(s: &mut Shade, end: Instant, deaf: Option<usize>) -> Vec<f32> {
        let mut drawn = Vec::new();
        for _ in 0..10_000 {
            let Some(t) = s.next().filter(|t| *t <= end) else { return drawn };
            let step = s.step(t);
            if step.draw {
                drawn.push(s.tint());
            }
            if step.look {
                for (i, p) in s.behind.pieces.into_iter().enumerate().filter(|(i, _)| Some(*i) != deaf) {
                    p.brightness.into_iter().for_each(|b| s.told(i, b, t));
                }
            }
        }
        panic!("never rests");
    }

    fn run(s: &mut Shade, end: Instant) -> Vec<f32> {
        run_deaf(s, end, None)
    }

    fn all(s: &mut Shade, brightness: f32, now: Instant) {
        (0..PIECES.len()).for_each(|i| s.told(i, brightness, now));
    }

    const SEC: Duration = Duration::from_secs(1);

    #[test]
    fn text_is_readable_over_any_backdrop() {
        let pal::Colors { foreground: fg, background: bg, .. } = pal::SAKURA_NIGHT;
        let (fg, bg) = ([fg.0, fg.1, fg.2].map(|c| c as f32), [bg.0, bg.1, bg.2].map(|c| c as f32));
        for glass in SEE_THROUGH {
            for b in 0..=20 {
                let g = ground(glass, b as f32 / 20.0);
                assert!(contrast(fg, g) >= 6.5, "{glass:?} over {b}/20: {:.1}", contrast(fg, g));
            }
        }
        // Faint text (SGR 2, half way to the ground itself) too.
        let faint = [0, 1, 2].map(|i| (fg[i] + bg[i]) / 2.0);
        assert!(contrast(faint, ground(Glass::Glass, 1.0)) >= 2.5, "{:.1}", contrast(faint, ground(Glass::Glass, 1.0)));
    }

    #[test]
    fn more_ground_over_something_bright() {
        for glass in SEE_THROUGH {
            let over = |b: f32| glass.tint_over(b);
            assert!(over(0.0) < over(0.5) && over(0.5) < over(1.0), "{glass:?}");
            assert!((0..100).all(|i| over(i as f32 / 100.0) <= over((i + 1) as f32 / 100.0)));
            assert!(over(0.0) > 0.4 && over(1.0) < 0.95, "{glass:?} is still glass over anything");
            // Over a middling backdrop it is the level as named.
            assert!((over(0.5) - glass.tint()).abs() < 0.005);
        }
        assert_eq!(Glass::Solid.tint_over(1.0), 1.0);
        assert_eq!(Glass::Solid.tint_over(0.0), 1.0);
    }

    #[test]
    fn thickens_at_once_but_gradually() {
        let now = Instant::now();
        let mut s = Shade::new(Glass::Glass, false, now);
        run(&mut s, now + SEC * 20);
        assert_eq!((s.tint(), s.next()), (Glass::Glass.tint(), None), "nothing told: the level's own, and idle");
        let now = now + SEC * 20;
        // One bright piece is enough.
        all(&mut s, 0.2, now);
        s.told(4, 1.0, now);
        let drawn = run(&mut s, now + SEC * 20);
        let goal = Glass::Glass.tint_over(1.0);
        assert_eq!(s.tint(), goal);
        assert_eq!(s.next(), None, "arrived: idle again");
        assert!(drawn.windows(2).all(|d| d[0] <= d[1]), "one way: {drawn:?}");
        assert!(drawn.windows(2).all(|d| d[1] - d[0] < 0.015), "no jumps: {drawn:?}");
        assert!((20..90).contains(&drawn.len()), "{} frames", drawn.len());
        let mut s = Shade::new(Glass::Glass, false, now);
        all(&mut s, 1.0, now);
        run(&mut s, now + Duration::from_millis(700));
        assert!((goal - s.tint()).abs() < 0.02, "readable within a moment: {}", s.tint());
    }

    #[test]
    fn thins_only_after_a_rest() {
        let now = Instant::now();
        let mut s = Shade::new(Glass::Glass, false, now);
        all(&mut s, 1.0, now);
        run(&mut s, now + SEC * 20);
        let (now, bright) = (now + SEC * 20, s.tint());
        all(&mut s, 0.1, now);
        run(&mut s, now + HOLD / 2);
        assert_eq!(s.tint(), bright, "not yet");
        run(&mut s, now + SEC * 20);
        assert_eq!(s.tint(), Glass::Glass.tint_over(0.1));
        assert_eq!(s.next(), None);
    }

    #[test]
    fn a_piece_that_stops_answering_no_longer_counts() {
        let now = Instant::now();
        let mut s = Shade::new(Glass::Glass, false, now);
        all(&mut s, 0.1, now);
        s.told(3, 1.0, now);
        // It answered every look: bright it stays.
        run(&mut s, now + SEC * 20);
        assert_eq!(s.tint(), Glass::Glass.tint_over(1.0));
        // The window moved; the others answer, that one no longer does.
        let now = now + SEC * 20;
        s.stir(now);
        run_deaf(&mut s, now + SEC * 20, Some(3));
        assert_eq!(s.tint(), Glass::Glass.tint_over(0.1));
        // Nobody answers: that says nothing about any of them.
        let now = now + SEC * 20;
        all(&mut s, 1.0, now);
        while let Some(t) = s.next() {
            s.step(t);
        }
        assert_eq!(s.tint(), Glass::Glass.tint_over(1.0));
        assert_eq!(s.behind().flatten().count(), PIECES.len());
    }

    #[test]
    fn looks_wait_until_the_server_would_heed_them() {
        let now = Instant::now();
        let ms = Duration::from_millis;
        let mut b = Behind::new(now);
        // Drawing the window keeps it measuring; the look waits for a rest.
        for i in 1..20 {
            b.measured = now + ms(100) * i;
            assert!(b.next() >= Some(b.measured + REST), "{i}");
        }
        let at = b.next().unwrap();
        assert!(!b.step(at - ms(1)) && b.step(at));
        // Unanswered: again, then on to the next one.
        let mut looks = vec![at];
        while let Some(t) = b.next() {
            if b.step(t) {
                looks.push(t);
            }
        }
        assert_eq!(looks.len(), LOOKS.len() * TRIES as usize);
        assert!(looks.windows(2).all(|w| w[1] - w[0] >= REST));
        // Answered, there is one of each, and then nothing until news.
        b.stir(now + SEC * 60);
        let mut n = 0;
        while let Some(t) = b.next() {
            if b.step(t) {
                n += 1;
                assert_eq!(b.told(0, 0.5, t + ms(5)), n == 1);
            }
        }
        // (The first answer was news, so the looks began again.)
        assert_eq!(n, LOOKS.len() + 1);
    }

    #[test]
    fn a_flickering_backdrop_does_not_make_it_breathe() {
        let start = Instant::now();
        let mut s = Shade::new(Glass::Glass, false, start);
        // A video: a bright moment every second, for ten seconds.
        let mut frames = [0, 0];
        for i in 0..80u32 {
            let now = start + Duration::from_millis(125) * i;
            all(&mut s, if i % 8 < 2 { 0.8 } else { 0.1 }, now);
            frames[i as usize / 40] += run(&mut s, now + Duration::from_millis(124)).len();
        }
        // It goes to where the bright moments are readable, and stays there.
        assert_eq!(s.tint(), Glass::Glass.tint_over(0.8));
        assert!(frames[0] > 20 && frames[1] == 0, "{frames:?} frames in five seconds each");
    }

    #[test]
    fn a_solid_window_never_moves() {
        let now = Instant::now();
        let mut s = Shade::new(Glass::Solid, false, now);
        all(&mut s, 1.0, now);
        assert_eq!((s.next(), s.step(now + SEC), s.tint()), (None, Step::default(), 1.0));
        // Made glass, it starts from the level's own tint until told.
        s.set(Glass::Clear, false, now);
        assert_eq!(s.tint(), Glass::Clear.tint());
        all(&mut s, 1.0, now);
        run(&mut s, now + SEC * 20);
        // Another level: at once, for the backdrop that is known.
        s.set(Glass::Frosted, false, now + SEC * 20);
        assert_eq!(s.tint(), Glass::Frosted.tint_over(1.0));
    }

    #[test]
    fn a_new_window_starts_like_the_one_before_it() {
        let now = Instant::now();
        let mut a = Shade::new(Glass::Glass, false, now);
        all(&mut a, 1.0, now);
        run(&mut a, now + SEC * 20);
        assert_eq!(Shade::new(Glass::Glass, false, now).starting_from(&a).tint(), a.tint());
        assert_eq!(Shade::new(Glass::Clear, false, now).starting_from(&a).tint(), Glass::Clear.tint());
    }
}
