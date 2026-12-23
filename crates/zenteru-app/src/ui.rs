//! Drawing: tab bar, terminal grid, IME preedit, password overlays,
//! completion menu, side panel and command palette — all through one
//! Metal frame, in the zencode palette, on the window's glass: sumi at
//! the opacity chosen in settings → window, over a blur of whatever is
//! behind the window (view.rs sets that up).

use std::sync::OnceLock;


use zenteru_term::cell::{Color, flags};
use zenteru_text::palette::{self as pal, Rgb};
use zenteru_text::text::{grapheme_width, str_width};

use crate::app::{App, BAR_GRIP_PT, Confirm, Focus, Hits, Layout, PadHit, Panel, PanelMsg, Pos, Sess, Tab, TRAFFIC_LIGHTS_PT};
use crate::font::{Style, UiWeight};
use crate::render::{Corner, Frame, Grad, Rgba, Span, rgba};

/// Decorative 1px hairlines (dividers), never control borders.
const LINE: Rgb = Rgb(46, 42, 64);
const WHITE: Rgb = Rgb(255, 255, 255);
/// A tab narrower than this (points) has no room for a title beside its ×.
const NARROW_TAB_PT: f32 = 72.0;
/// The tab bar's stain over the window's glass: sumi at this opacity, then
/// the zencode gradient at this one. Dark enough for light text whatever
/// is behind the window.
const BAR_SUMI: f32 = 0.34;
const BAR_GRADIENT: f32 = 0.36;
/// Titles and button labels on the bar.
const ON_BAR: Rgb = Rgb(236, 232, 247);
/// A floating panel (the command palette) and the quieter text on it.
const PANEL: Rgb = Rgb(22, 20, 31);
const DIM: Rgb = Rgb(156, 151, 189);
/// The password banner's ground.
const ALERT_BG: Rgb = Rgb(90, 31, 42);

/// A tab's title: its own, the program's, or the job running in it.
pub fn tab_title(tab: &Tab, sessions: &std::collections::HashMap<String, Sess>) -> String {
    if let Some(t) = tab.title.clone().filter(|t| !t.is_empty()) {
        return t;
    }
    let Some(ss) = tab.session().and_then(|sid| sessions.get(sid)) else {
        return if tab.is_settings() { "settings".into() } else { "zenteru".into() };
    };
    if !ss.title.is_empty() {
        return ss.title.clone();
    }
    ss.s.job_name().filter(|j| !j.is_empty()).unwrap_or_else(|| "zenteru".into())
}

fn c(rgb: Rgb) -> Rgba {
    rgba(rgb, 1.0)
}

fn grad_to() -> Rgba {
    c(pal::GRADIENT_TO)
}

/// The bar's stain as one colour at each end: the gradient over sumi, both
/// see-through.
fn bar_span(w: f32) -> Span {
    let stain = |g: Rgb| {
        let (ga, sa) = (BAR_GRADIENT, BAR_SUMI * (1.0 - BAR_GRADIENT));
        let a = ga + sa;
        let mix = |g: u8, sumi: u8| (g as f32 * ga + sumi as f32 * sa) / a / 255.0;
        [mix(g.0, pal::BG.0), mix(g.1, pal::BG.1), mix(g.2, pal::BG.2), a]
    };
    Span { x0: 0.0, x1: w, from: stain(pal::GRADIENT_FROM), to: stain(pal::GRADIENT_TO) }
}

/// Stain the tab bar (`w` × `h`), all but the active tab: `gap` is its
/// (x, top, width, corner radius). The gap has rounded top corners and
/// feet that curve outward, Chrome style, and shows the window's own
/// glass, the same as the terminal under it.
fn bar(f: &mut Frame, w: f32, h: f32, gap: Option<(f32, f32, f32, f32)>) {
    let span = bar_span(w);
    let Some((x0, top, tab_w, r)) = gap else {
        f.span_rect(0.0, 0.0, w, h, &span);
        return;
    };
    let x1 = x0 + tab_w;
    // Left of the tab: whole, then the strip above its foot, then the foot.
    f.span_rect(0.0, 0.0, x0 - r, h, &span);
    f.span_rect(x0 - r, 0.0, r, h - r, &span);
    f.span_corner(x0 - r, h - r, r, Corner::TopLeft, true, &span);
    // Above the tab, and outside its rounded top corners.
    f.span_rect(x0, 0.0, tab_w, top, &span);
    f.span_corner(x0, top, r, Corner::BottomRight, false, &span);
    f.span_corner(x1 - r, top, r, Corner::BottomLeft, false, &span);
    // Right of the tab, mirrored.
    f.span_rect(x1, 0.0, r, h - r, &span);
    f.span_corner(x1, h - r, r, Corner::TopRight, true, &span);
    f.span_rect(x1 + r, 0.0, w - x1 - r, h, &span);
}

/// One of the bars under the tabs that ask before closing (⌘Q, several
/// tabs from a tab's menu): the question, what it would end, and its two
/// buttons with the keeping one focused. Returns [go ahead, keep].
#[allow(clippy::too_many_arguments)]
fn question_bar(r: &mut crate::render::Renderer, f: &mut Frame, l: &Layout, question: &str, detail: &str, go: &str, keep: &str, scale: f64) -> [[f32; 4]; 2] {
    let s = scale as f32;
    let bar_h = 40.0 * s;
    let y = l.tabbar_h;
    f.rect(0.0, y, l.w, bar_h, c(pal::CUR_LINE_BG));
    f.rect(0.0, y + bar_h - (1.0 * s).max(1.0), l.w, (1.0 * s).max(1.0), c(LINE));
    let bh = 28.0 * s;
    let by = y + (bar_h - bh) / 2.0;
    let keep_w = (r.ui_width(keep, UiWeight::Regular, scale) + 20.0 * s).ceil();
    let go_w = (r.ui_width(go, UiWeight::Semibold, scale) + 20.0 * s).ceil();
    let kx = l.w - 12.0 * s - keep_w;
    let gx = kx - 8.0 * s - go_w;
    let tx = 12.0 * s;
    let used = r.ui_text(f, question, tx, y, bar_h, (gx - tx).max(0.0), c(pal::FG), UiWeight::Semibold, scale);
    r.ui_text(f, detail, tx + used + 8.0 * s, y, bar_h, (gx - 12.0 * s - tx - used - 8.0 * s).max(0.0), c(pal::LABEL), UiWeight::Regular, scale);
    let go = crate::settings_page::filled_button(r, f, go, gx, by, bh, scale, pal::GRADIENT_FROM, pal::ON_GRADIENT);
    let keep = crate::settings_page::outline_button(r, f, keep, kx, by, bh, scale, pal::FG, pal::MUTED);
    let o = 2.0 * s;
    f.gradient_border(keep[0] - o, keep[1] - o, keep[2] + 2.0 * o, keep[3] + 2.0 * o, 5.0 * s, 2.0 * s, c(pal::FG), c(pal::FG));
    [go, keep]
}



/// Touch ID already configured for sudo?
fn sudo_touch_id() -> bool {
    static V: OnceLock<bool> = OnceLock::new();
    *V.get_or_init(|| std::fs::read_to_string("/etc/pam.d/sudo_local").is_ok_and(|s| s.lines().any(|l| !l.trim_start().starts_with('#') && (l.contains("pam_tid") || l.contains("pam_u2f")))))
}

fn resolve(color: Color, default: Rgb, t_palette: &[Option<(u8, u8, u8)>; 256], bold_bright: bool) -> Rgb {
    match color {
        Color::Default => default,
        Color::Indexed(mut i) => {
            if bold_bright && i < 8 {
                i += 8;
            }
            match t_palette[i as usize] {
                Some((r, g, b)) => Rgb(r, g, b),
                None => pal::ansi256(i),
            }
        }
        Color::Rgb(r, g, b) => Rgb(r, g, b),
    }
}

/// Wrap `text` into lines of at most `width` cells (zenkaku aware),
/// preferring to break at spaces.
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(4);
    let mut out = Vec::new();
    for para in text.split('\n') {
        let gs = zenteru_text::seg::graphemes(para);
        let mut line = String::new();
        let mut col = 0;
        let mut last_space: Option<(usize, usize)> = None; // (byte idx in line, col after)
        for g in gs {
            let w = grapheme_width(g, col).max(if g == "\t" { 1 } else { 0 });
            let g = if g == "\t" { " " } else { g };
            if col + w > width && g == " " {
                // Break right here; the space itself is dropped.
                out.push(std::mem::take(&mut line));
                col = 0;
                last_space = None;
                continue;
            }
            if col + w > width {
                if let Some((bi, _)) = last_space.filter(|(bi, _)| *bi > 0) {
                    let rest = line[bi + 1..].to_string();
                    line.truncate(bi);
                    out.push(std::mem::take(&mut line));
                    line = rest;
                    col = str_width(&line);
                } else {
                    out.push(std::mem::take(&mut line));
                    col = 0;
                }
                last_space = None;
            }
            if g == " " {
                last_space = Some((line.len(), col + 1));
            }
            line.push_str(g);
            col += w;
        }
        out.push(line);
    }
    out
}

fn elide(s: &str, max: usize) -> String {
    if str_width(s) <= max {
        return s.to_string();
    }
    let (t, _) = zenteru_text::text::truncate(s, max.saturating_sub(1));
    format!("{t}…")
}

/// A row of a panel's transcript: text (styled), code, images, progress
/// bars, dividers and action buttons (blocks.rs).
pub enum PRow {
    Text(Rgba, Style, String, Option<Grad>, bool),
    Actions(u64, Vec<(String, String)>),
    Image(crate::blocks::Image, u32, u32),
    ImageCont,
    Progress(f32, String),
    Divider,
    Blank,
}

/// The rows of the end of a transcript: of as many messages, from the
/// last one back, as it takes to cover `reach` rows (of all of them, if
/// they don't). The view shows the end, a screenful and however far it is
/// scrolled back; what is above that used to be wrapped all the same, for
/// every frame: 2 ms for a hundred messages, and a panel keeps 2000.
pub fn transcript(messages: &[PanelMsg], title: &str, reach: usize, inner_cells: usize, inner_x: f32, avail_rows: usize, l: &Layout) -> Vec<PRow> {
    use crate::blocks::{Block, TextColor};
    let (cw, ch, s) = (l.cell_w, l.cell_h, l.scale as f32);
    let max_img_w = inner_cells as f32 * cw;
    let max_img_h = (avail_rows as f32 * ch * 0.85).max(ch);
    // The rows of each message, the last message first.
    let mut laid: Vec<Vec<PRow>> = Vec::new();
    let mut count = 0;
    for m in messages.iter().rev() {
        if count >= reach {
            break;
        }
        let mut rows: Vec<PRow> = Vec::new();
        let (label, color) = match m.role.as_str() {
            "user" => ("you", pal::ACCENT_MINT),
            "assistant" => (title, pal::GRADIENT_FROM),
            "tool" => ("tool", pal::ACCENT_GOLD),
            _ => ("·", pal::MUTED),
        };
        rows.push(PRow::Text(c(color), Style::Bold, label.to_string(), None, false));
        let body_color = if m.role == "tool" || m.role == "system" { c(pal::LABEL) } else { c(pal::FG) };
        if !m.text.is_empty() || m.blocks.is_empty() {
            for wl in wrap(&m.text, inner_cells) {
                rows.push(PRow::Text(body_color, Style::Regular, wl, None, false));
            }
        }
        for b in &m.blocks {
            match b {
                Block::Text { text, color, bold, italic } => {
                    let style = Style::from(*bold, *italic);
                    let (col, grad) = match color {
                        TextColor::Default => (body_color, None),
                        TextColor::Muted => (c(pal::MUTED), None),
                        TextColor::Rgb(rgb) => (c(*rgb), None),
                        TextColor::Gradient => (c(pal::GRADIENT_FROM), Some(Grad { x0: inner_x, x1: inner_x + inner_cells as f32 * cw, to: grad_to() })),
                    };
                    for wl in wrap(text, inner_cells) {
                        rows.push(PRow::Text(col, style, wl, grad, false));
                    }
                }
                Block::Code { text } => {
                    for wl in wrap(text, inner_cells.saturating_sub(2)) {
                        rows.push(PRow::Text(c(pal::FG), Style::Regular, wl, None, true));
                    }
                }
                Block::Image(img) => {
                    let mw = img.max_cells.map_or(max_img_w, |mc| (mc as f32 * cw).min(max_img_w));
                    let mh = img.max_rows.map_or(max_img_h, |mr| (mr as f32 * ch).min(max_img_h));
                    let k = (mw / img.w as f32).min(mh / img.h as f32).min(1.0);
                    let (dw, dh) = ((img.w as f32 * k).max(1.0) as u32, (img.h as f32 * k).max(1.0) as u32);
                    let n = ((dh as f32 + 4.0 * s) / ch).ceil().max(1.0) as usize;
                    rows.push(PRow::Image(img.clone(), dw, dh));
                    for _ in 1..n {
                        rows.push(PRow::ImageCont);
                    }
                }
                Block::Progress { value, label } => rows.push(PRow::Progress(*value, label.clone())),
                Block::Divider => rows.push(PRow::Divider),
            }
        }
        if !m.actions.is_empty() {
            rows.push(PRow::Actions(m.id, m.actions.clone()));
        }
        rows.push(PRow::Blank);
        count += rows.len();
        laid.push(rows);
    }
    laid.into_iter().rev().flatten().collect()
}

/// The terminal's cells in view: backgrounds, glyphs, underlines and
/// strikes. Apart from `draw` so that it runs without a window (perf.rs).
pub fn cells(renderer: &mut crate::render::Renderer, f: &mut Frame, t: &zenteru_term::term::Terminal, l: &Layout, sel: Option<(Pos, Pos)>, fg_default: Rgb, bg_default: Rgb) {
    let scale = l.scale;
    let s = scale as f32;
    let (cw, ch) = (l.cell_w, l.cell_h);
    let reverse = t.modes.reverse_video;
    let rows = l.rows.min(t.rows);
    let cols = l.cols.min(t.cols);
    let ascent = renderer.fonts(scale).ascent;
    for y in 0..rows {
        let Some(row) = t.view_row(y) else { continue };
        let abs = t.view_abs(y);
        let py = l.term_y + y as f32 * ch;
        // The selection, if it reaches this row.
        let sel = sel.filter(|(a, b)| a.line <= abs && abs <= b.line && !(a.line == b.line && a.col == b.col));
        // Cells that are nothing but a background, side by side in one
        // colour, are one rect: (first column, the column after, colour).
        let mut run: Option<(usize, usize, Rgb)> = None;
        for x in 0..cols {
            let cell = &row.cells[x];
            if cell.is_spacer() {
                continue;
            }
            // Most of a screen: an empty cell on the default background.
            let empty = cell.c == ' ' && cell.extra.is_none();
            if empty && cell.flags == 0 && cell.link == 0 && cell.bg == Color::Default && !reverse && sel.is_none() {
                continue;
            }
            let wide = cell.is_wide();
            let span = if wide { 2 } else { 1 };
            let bold = cell.flags & flags::BOLD != 0;
            let mut fg = resolve(cell.fg, fg_default, &t.palette, bold);
            let mut bg = resolve(cell.bg, bg_default, &t.palette, false);
            let mut bg_set = cell.bg != Color::Default;
            if (cell.flags & flags::INVERSE != 0) != reverse {
                std::mem::swap(&mut fg, &mut bg);
                bg_set = true;
            }
            if cell.flags & flags::DIM != 0 {
                fg = fg.lerp(bg, 0.45);
            }
            let selected = sel.is_some_and(|(a, b)| (abs, x) >= (a.line, a.col) && (abs, x) < (b.line, b.col));
            if selected {
                bg = pal::SELECT_BG;
                bg_set = true;
            }
            let glyph = cell.flags & flags::HIDDEN == 0 && !empty;
            let lines = cell.flags & (flags::ANY_UNDERLINE | flags::STRIKE) != 0 || cell.link != 0;
            if bg_set && !glyph && !lines && cell.c != '\u{3000}' {
                match &mut run {
                    Some((_, end, colour)) if *end == x && *colour == bg => *end = x + span,
                    _ => {
                        background(f, l, py, run.take());
                        run = Some((x, x + span, bg));
                    }
                }
                continue;
            }
            // Whatever else this cell draws goes on top of the run before it.
            background(f, l, py, run.take());
            let px = l.term_x + x as f32 * cw;
            if bg_set {
                f.rect(px, py, cw * span as f32, ch, c(bg));
            }
            if cell.c == '\u{3000}' {
                // Make 全角スペース visible.
                f.round_rect(px + 1.0 * s, py + 2.0 * s, cw * 2.0 - 2.0 * s, ch - 4.0 * s, 2.0 * s, c(pal::ZENKAKU_SPACE_BG));
            }
            if glyph {
                let style = Style::from(bold, cell.flags & flags::ITALIC != 0);
                renderer.push_cell(f, cell.c, cell.extra.as_deref(), style, span as u32, px, py, c(fg), scale);
            }
            if cell.flags & flags::ANY_UNDERLINE != 0 || cell.link != 0 {
                let ul = match cell.ul {
                    Color::Default => fg,
                    other => resolve(other, fg, &t.palette, false),
                };
                let uy = py + l.cell_h - (l.cell_h - ascent) * 0.55;
                let th = (1.0 * s).max(1.0);
                let a = if cell.flags & flags::ANY_UNDERLINE == 0 { 0.5 } else { 1.0 };
                f.rect(px, uy, cw * span as f32, th, rgba(ul, a));
                if cell.flags & flags::DOUBLE_UNDERLINE != 0 {
                    f.rect(px, uy + 2.0 * th, cw * span as f32, th, c(ul));
                }
            }
            if cell.flags & flags::STRIKE != 0 {
                f.rect(px, py + ch * 0.55, cw * span as f32, (1.0 * s).max(1.0), c(fg));
            }
        }
        background(f, l, py, run.take());
    }
}

/// The background of a run of cells (columns `from..to` of the row at `py`).
fn background(f: &mut Frame, l: &Layout, py: f32, run: Option<(usize, usize, Rgb)>) {
    if let Some((from, to, colour)) = run {
        f.rect(l.term_x + from as f32 * l.cell_w, py, l.cell_w * (to - from) as f32, l.cell_h, c(colour));
    }
}

pub fn draw(app: &mut App, wid: &str) {
    // When the atlas fills, its rasters are dropped and drawn again as
    // they are needed. The frame being built at that moment has already
    // queued glyphs at their old places, where others are now drawn, so
    // it is not shown: it is built once more, from rasters all made anew.
    if !frame(app, wid, true) {
        frame(app, wid, false);
    }
}

/// Build a window's frame and present it. With `whole`, a frame that lost
/// rasters while it was built is not presented: false.
fn frame(app: &mut App, wid: &str, whole: bool) -> bool {
    let started = std::time::Instant::now();
    let Some(wi) = app.win_index(wid) else { return true };
    let items = app.windows[wi].palette.as_ref().map(|p| app.command_items(&p.text)).unwrap_or_default();
    // A right-⌘W question shows in its tab, the ⌘Q one in every window, the
    // one about several tabs in their window.
    let asking_tab = app.close_guard.tab.clone().filter(|t| app.windows[wi].tabs.iter().any(|x| x.id == *t));
    let quit_detail = app.close_guard.quit.then(|| {
        let (tabs, jobs) = app.running_jobs();
        crate::close_guard::quit_detail(tabs, &jobs)
    });
    let tabs_question = app.tabs_question(wid);
    let page_snap = app.windows[wi].on_settings().then(|| app.settings_snap());
    let active_tab = app.windows[wi].active_tab_id();
    let notices: Vec<crate::notices::Notice> = app.notices.shown(&app.windows[wi].id, active_tab.as_deref()).cloned().collect();
    // The window is sumi at this opacity over a blur of what is behind it
    // (1: solid). The clear colour is that tint; everything else is drawn
    // on it.
    let tint = app.tint();
    let App { renderer, windows, sessions, panels, settings_ui, .. } = app;
    let epoch = renderer.epoch();
    let win = &mut windows[wi];
    win.dirty = false;
    // Frames keep the display's frame time apart, counted from when one
    // is begun: a little slower than the display, never faster.
    let interval = win.handle.frame_interval();
    win.next_frame = started + interval;
    // The first frame after a rest earns a spare one; any other spends it.
    win.spare = started.saturating_duration_since(win.drawn) >= interval * 2;
    win.drawn = started;
    let l: Layout = win.layout.clone();
    if l.w < 10.0 || l.h < 10.0 {
        return true;
    }
    let scale = l.scale;
    let s = scale as f32;
    let (cw, ch) = (l.cell_w, l.cell_h);
    let mut f = renderer.frame(rgba(pal::BG, tint));
    // The status bar and the side panel are a little denser than the terminal.
    let chrome = (tint + 0.12).min(1.0);
    let mut hits = Hits::default();
    let mut animate = false;

    // ---- tab bar ------------------------------------------------------
    // The bar is the window's glass stained with the zencode gradient. The
    // active tab is a gap in the stain, so it is one sheet with the
    // terminal below it. Traffic lights sit on the bar.
    let start = (TRAFFIC_LIGHTS_PT as f32 * s).round();
    let tab_top = 7.0 * s;
    let tab_h = l.tabbar_h - tab_top;
    // Header buttons on the right: new tab, commands, settings. Always
    // visible, so nothing is reachable only by a shortcut.
    let btn_h = 26.0 * s;
    let btn_pad = 10.0 * s;
    let btn_y = ((l.tabbar_h - btn_h) / 2.0).round();
    let labels = ["new tab", "commands", "settings"];
    let widths: Vec<f32> = labels.iter().map(|t| (renderer.ui_width(t, UiWeight::Regular, scale) + 2.0 * btn_pad).ceil()).collect();
    let buttons_w: f32 = widths.iter().sum::<f32>() + 4.0 * s * (labels.len() - 1) as f32 + 8.0 * s;
    // The tabs share what is left of the bar, less the grip: a stretch
    // before the buttons that never holds a tab, however many there are,
    // so the window can always be dragged by it.
    let n = win.tabs.len().max(1);
    let grip = (BAR_GRIP_PT as f32 * s).round();
    let avail = (l.w - start - buttons_w - grip).max(0.0);
    let tab_w = (avail / n as f32).min(230.0 * s);
    let r = 4.0 * s;
    let dragging = win.drag.as_ref().filter(|d| d.moved).map(|d| (d.tab_id.clone(), d.mouse_x - d.grab_dx, d.detached));
    // A dragged tab slides along the row of tabs, not into the grip.
    let drag_max = start + (n - 1) as f32 * tab_w;
    let tab_x = |i: usize, id: &str| match &dragging {
        Some((d, dx, _)) if d == id => dx.clamp(start, drag_max),
        _ => start + i as f32 * tab_w,
    };
    let active_x = win.tabs.get(win.active).map(|t| tab_x(win.active, &t.id));
    bar(&mut f, l.w, l.tabbar_h, active_x.map(|x| (x, tab_top, tab_w, r)));
    let mut bx = l.w - buttons_w;
    for (i, label) in labels.iter().enumerate() {
        let rect = [bx, btn_y, widths[i], btn_h];
        // `commands` stays lit while its palette is open.
        let lit = i == 1 && win.palette.is_some();
        f.round_rect(rect[0], rect[1], rect[2], rect[3], 4.0 * s, rgba(WHITE, if lit { 0.2 } else { 0.1 }));
        renderer.ui_text(&mut f, label, bx + btn_pad, btn_y, btn_h, widths[i], c(ON_BAR), UiWeight::Regular, scale);
        match i {
            0 => hits.new_tab = (rect[0], rect[1], rect[2], rect[3]),
            1 => hits.commands = rect,
            _ => hits.settings = rect,
        }
        hits.tips.push((rect, ["new tab · ⌘T", "commands · ⌘⇧P", "settings · ⌘,"][i].to_string()));
        bx += widths[i] + 4.0 * s;
    }
    let tabs_end = start + win.tabs.len() as f32 * tab_w;
    hits.tips.push(([tabs_end, 0.0, (l.w - buttons_w - tabs_end).max(0.0), l.tabbar_h], "drag to move the window".into()));
    for (i, tab) in win.tabs.iter().enumerate() {
        let x = tab_x(i, &tab.id);
        let is_drag = dragging.as_ref().is_some_and(|(id, _, _)| *id == tab.id);
        hits.tabs.push((tab.id.clone(), start + i as f32 * tab_w, tab_w));
        let active = i == win.active;
        let hovered = win.hover_tab.as_deref() == Some(tab.id.as_str());
        let sess = tab.session().and_then(|sid| sessions.get(sid));
        if !active {
            if hovered {
                f.round_rect(x + 3.0 * s, tab_top + 2.0 * s, tab_w - 6.0 * s, tab_h - 7.0 * s, 4.0 * s, rgba(WHITE, 0.1));
            } else if i + 1 != win.active && i + 1 < win.tabs.len() {
                f.rect(x + tab_w - 1.0 * s, tab_top + 9.0 * s, 1.0 * s, tab_h - 18.0 * s, rgba(WHITE, 0.2));
            }
        }
        let title = tab_title(tab, sessions);
        hits.titles.push((tab.id.clone(), title.clone()));
        let pw = sess.is_some_and(|ss| ss.pwd.active);
        let bell = sess.and_then(|ss| ss.bell).is_some_and(|b| b.elapsed() < crate::app::BELL_SHOWN);
        // Every tab shows its ×, not only on hover, while there is room for
        // a title beside it. Tabs narrower than that keep the title: the
        // active one still has its ×, the others close from their menu
        // (right-click) or a middle click.
        let roomy = active || tab_w >= NARROW_TAB_PT * s;
        let pad = if roomy { 12.0 * s } else { 8.0 * s };
        let close_w = 18.0 * s;
        let mut tx = x + pad;
        let ty = tab_top + (tab_h - ch) / 2.0 - 1.0 * s;
        if active || is_drag {
            // Drawn after the loop so it sits on top.
        } else {
            let fg = if hovered { c(ON_BAR) } else { rgba(ON_BAR, 0.9) };
            if pw {
                tx += cw * renderer.text(&mut f, "🔒", tx, ty, fg, Style::Regular, 2, None, scale) as f32 + cw * 0.5;
            } else if bell {
                tx += cw * renderer.text(&mut f, "🔔", tx, ty, fg, Style::Regular, 2, None, scale) as f32 + cw * 0.5;
            }
            let room = x + tab_w - pad - tx - if roomy { close_w } else { 0.0 };
            if room >= 1.0 {
                renderer.ui_text(&mut f, &title, tx, tab_top, tab_h, room, fg, UiWeight::Regular, scale);
            }
        }
        let tip = if i < 8 { format!("{title} · ⌘{}", i + 1) } else { title.clone() };
        if !roomy {
            hits.tips.push(([x, tab_top, tab_w, tab_h], format!("{tip} · right-click to close")));
            continue;
        }
        let cx = x + tab_w - pad - close_w * 0.6;
        hits.close.push((tab.id.clone(), cx - 4.0 * s, tab_top, close_w, tab_h));
        hits.tips.push(([cx - 4.0 * s, tab_top, close_w, tab_h], "close tab · ⌘W".into()));
        hits.tips.push(([x, tab_top, (cx - 4.0 * s - x).max(0.0), tab_h], tip));
        if !(active || is_drag) {
            let fg = if hovered { c(ON_BAR) } else { rgba(ON_BAR, 0.9) };
            renderer.ui_text(&mut f, "×", cx, tab_top, tab_h, close_w, fg, UiWeight::Regular, scale);
        }
    }
    // The active (or dragged) tab, Chrome style: the gap `bar` left in the
    // stain, so only its title and × are drawn here.
    if let (Some(tab), Some(x)) = (win.tabs.get(win.active), active_x) {
        let sess = tab.session().and_then(|sid| sessions.get(sid));
        let title = tab_title(tab, sessions);
        let pad = 12.0 * s;
        let close_w = 18.0 * s;
        let ty = tab_top + (tab_h - ch) / 2.0 - 1.0 * s;
        let mut tx = x + pad;
        if sess.is_some_and(|ss| ss.pwd.active) {
            tx += cw * renderer.text(&mut f, "🔒", tx, ty, c(pal::FG), Style::Regular, 2, None, scale) as f32 + cw * 0.5;
        }
        let room = x + tab_w - pad - close_w - tx;
        if room >= 1.0 {
            renderer.ui_text(&mut f, &title, tx, tab_top, tab_h, room, c(pal::FG), UiWeight::Semibold, scale);
        }
        let cx = x + tab_w - pad - close_w * 0.6;
        renderer.ui_text(&mut f, "×", cx, tab_top, tab_h, close_w, c(pal::LABEL), UiWeight::Regular, scale);
    }
    // A detached tab being dragged out: a ghost under the pointer.
    if let Some((_, dx, true)) = &dragging {
        f.gradient_border(*dx, tab_top, tab_w, tab_h, r, 2.0 * s, c(Rgb(255, 255, 255)), c(Rgb(255, 255, 255)));
    }
    // Right ⌘W on a busy tab: the tab itself asks `close <title>?` with
    // keep focused. It grows to the right over its neighbours if needed.
    if let Some(tid) = &asking_tab {
        if let Some(i) = win.tabs.iter().position(|t| t.id == *tid) {
            let tab = &win.tabs[i];
            let title = tab_title(tab, sessions);
            let job = tab.session().and_then(|sid| sessions.get(sid)).map(|ss| ss.job_label()).unwrap_or_default();
            let bh = 24.0 * s;
            let close_w = (renderer.ui_width("close", UiWeight::Semibold, scale) + 20.0 * s).ceil();
            let keep_w = (renderer.ui_width("keep", UiWeight::Regular, scale) + 20.0 * s).ceil();
            let q = format!("close {title}?");
            let detail = if job.is_empty() { String::new() } else { format!("{job} is running") };
            let q_w = renderer.ui_width(&q, UiWeight::Semibold, scale).min(220.0 * s);
            let d_w = if detail.is_empty() { 0.0 } else { renderer.ui_width(&detail, UiWeight::Regular, scale).min(160.0 * s) + 8.0 * s };
            let want = 12.0 * s + q_w + d_w + 10.0 * s + close_w + 6.0 * s + keep_w + 8.0 * s;
            let w = want.max(tab_w).min(l.w - start - 8.0 * s);
            let x = (start + i as f32 * tab_w).min(l.w - 8.0 * s - w).max(start);
            f.round_rect(x, tab_top, w, tab_h + r, r, c(pal::BG));
            let by = tab_top + ((tab_h - bh) / 2.0).round();
            let keep = [x + w - 8.0 * s - keep_w, by, keep_w, bh];
            let close = [keep[0] - 6.0 * s - close_w, by, close_w, bh];
            let tx = x + 12.0 * s;
            let room = (close[0] - 10.0 * s - tx).max(0.0);
            let used = renderer.ui_text(&mut f, &q, tx, tab_top, tab_h, room, c(pal::FG), UiWeight::Semibold, scale);
            if !detail.is_empty() && room - used > 40.0 * s {
                renderer.ui_text(&mut f, &detail, tx + used + 8.0 * s, tab_top, tab_h, room - used - 8.0 * s, c(pal::LABEL), UiWeight::Regular, scale);
            }
            let close = crate::settings_page::filled_button(renderer, &mut f, "close", close[0], close[1], bh, scale, pal::GRADIENT_FROM, pal::ON_GRADIENT);
            let keep = crate::settings_page::outline_button(renderer, &mut f, "keep", keep[0], keep[1], bh, scale, pal::FG, pal::MUTED);
            let o = 2.0 * s;
            f.gradient_border(keep[0] - o, keep[1] - o, keep[2] + 2.0 * o, keep[3] + 2.0 * o, 5.0 * s, 2.0 * s, c(pal::FG), c(pal::FG));
            hits.confirm.push((Confirm::CloseTab(tid.clone()), close));
            hits.confirm.push((Confirm::KeepTab, keep));
            hits.tips.push((close, "close the tab and what runs in it · ⌘W".into()));
            hits.tips.push((keep, "keep the tab · esc or any other key".into()));
        }
    }

    // ---- settings page ------------------------------------------------
    if let Some(snap) = &page_snap {
        let focused = win.handle.is_key() && win.focus == Focus::Terminal && win.palette.is_none();
        let page = crate::settings_page::draw(renderer, &mut f, &l, snap, settings_ui, focused);
        hits.tips.extend(page.tips.iter().cloned());
        hits.page = page;
    }

    // ---- terminal ----------------------------------------------------
    let focus_term = win.focus == Focus::Terminal && win.palette.is_none() && win.handle.is_key();
    if let Some(sid) = win.active_session().map(String::from) {
        if let Some(sess) = sessions.get_mut(&sid) {
            // poll_sessions takes the dirty flag (and checks the screen)
            // before asking for this draw; clearing it here could lose
            // output that arrived in between.
            let t = sess.s.term.lock().unwrap();
            let bg_default = t.bg_override.map(|(r, g, b)| Rgb(r, g, b)).unwrap_or(pal::BG);
            let fg_default = t.fg_override.map(|(r, g, b)| Rgb(r, g, b)).unwrap_or(pal::FG);
            // A background the program chose (OSC 11) is as see-through as ours.
            if bg_default != pal::BG {
                f.rect(0.0, l.tabbar_h, l.panel_x, l.h - l.tabbar_h, rgba(bg_default, tint));
            }
            let sel = sess.selection.as_ref().map(|s| s.ordered());
            let rows = l.rows.min(t.rows);
            let cols = l.cols.min(t.cols);
            cells(renderer, &mut f, &t, &l, sel, fg_default, bg_default);
            // Cursor (only when the view is at the bottom).
            let cx = t.cursor.x.min(cols.saturating_sub(1));
            let cy = t.cursor.y;
            let at_bottom = t.display_offset == 0;
            let px = l.term_x + cx as f32 * cw;
            let py = l.term_y + cy as f32 * ch;
            hits_ime(&mut hits, px, py, cw, ch);
            let cur_cell = t.screen().get(cy).and_then(|r| r.cells.get(cx)).cloned();
            let cur_w = if cur_cell.as_ref().is_some_and(|c| c.is_wide()) { 2.0 } else { 1.0 };
            let preedit = sess.preedit.clone();
            let pw = sess.pwd.active;
            if at_bottom && t.modes.cursor_visible && preedit.is_empty() && !pw && cy < rows {
                let cc = t.cursor_color.map(|(r, g, b)| Rgb(r, g, b)).unwrap_or(pal::CURSOR);
                let style = t.modes.cursor_style;
                if !focus_term {
                    f.gradient_border(px, py, cw * cur_w, ch, 1.0 * s, 1.0 * s, c(cc), c(cc));
                } else if matches!(style, 3 | 4) {
                    f.rect(px, py + ch - 2.0 * s, cw * cur_w, 2.0 * s, c(cc));
                } else if matches!(style, 5 | 6) {
                    f.rect(px, py, 2.0 * s, ch, c(cc));
                } else {
                    f.round_rect(px, py, cw * cur_w, ch, 1.5 * s, c(cc));
                    if let Some(cell) = cur_cell.filter(|c| c.c != ' ') {
                        renderer.push_glyph(&mut f, &cell.text(), Style::Regular, cur_w as u32, px, py, c(pal::BG), None, scale);
                    }
                }
            }
            let echo_warning = sess.echo_warning;
            let secret_in_line = sess.secret_in_line;
            let confirm = sess.confirm_enter;
            let pw_count = sess.pwd.count;
            let job = if pw { sess.s.job_name() } else { None };
            drop(t);

            // IME preedit (marked text) at the cursor, underlined in the gradient.
            if !preedit.is_empty() && at_bottom {
                let w = str_width(&preedit) as f32 * cw;
                f.rect(px, py, w, ch, c(pal::CUR_LINE_BG));
                renderer.text(&mut f, &preedit, px, py, c(pal::FG), Style::Regular, 400, None, scale);
                f.gradient_rect(px, py + ch - 2.0 * s, w.max(cw), 2.0 * s, 0.0, c(pal::GRADIENT_FROM), grad_to());
                hits_ime(&mut hits, px + w, py, cw, ch);
            }

            // Password field: unmistakable gradient frame with ● per key.
            if pw && at_bottom {
                let label = "  password ";
                let min_cells = 26usize;
                let room = cols.saturating_sub(cx);
                let bx_col = if room < min_cells { cols.saturating_sub(min_cells) } else { cx };
                let bx = l.term_x + bx_col as f32 * cw - 3.0 * s;
                let bw = (cols - bx_col) as f32 * cw + 3.0 * s;
                let by = py - 3.0 * s;
                let bh = ch + 6.0 * s;
                f.round_rect(bx, by, bw, bh, 7.0 * s, c(Rgb(34, 27, 52)));
                f.gradient_border(bx, by, bw, bh, 7.0 * s, 2.0 * s, c(pal::GRADIENT_FROM), grad_to());
                let mut x = bx + 6.0 * s;
                x += renderer.text(&mut f, "🔒", x, py, c(pal::FG), Style::Regular, 2, None, scale) as f32 * cw + cw * 0.5;
                let label_cells = str_width(label);
                let dots_room = ((bx + bw - x) / cw) as usize;
                let dots_room = dots_room.saturating_sub(label_cells.min(dots_room / 2));
                let shown = pw_count.min(dots_room.saturating_sub(4));
                let dots: String = "●".repeat(shown) + if shown < pw_count { " …" } else { "" };
                let g = Grad { x0: x, x1: x + (dots_room as f32 * cw).max(cw), to: grad_to() };
                if pw_count == 0 {
                    renderer.text(&mut f, "hidden input", x, py, rgba(pal::LABEL, 0.7), Style::Italic, dots_room, None, scale);
                } else {
                    renderer.text(&mut f, &dots, x, py, c(pal::GRADIENT_FROM), Style::Bold, dots_room, Some(g), scale);
                }
                let lx = bx + bw - label_cells as f32 * cw - 6.0 * s;
                if lx > x + (shown as f32 + 2.0) * cw {
                    renderer.text(&mut f, label, lx, py, rgba(pal::LABEL, 0.85), Style::Regular, label_cells, None, scale);
                }
                // Touch ID / YubiKey hint for sudo.
                if job.as_deref() == Some("sudo") && !sudo_touch_id() && cy + 1 < rows {
                    let hint = "tip: use touch id or a yubikey for sudo — settings (⌘,) → touch id for sudo";
                    renderer.text(&mut f, hint, bx, py + ch + 6.0 * s, rgba(pal::ACCENT_GOLD, 0.9), Style::Italic, cols, None, scale);
                }
            }

            // Echo is on although the prompt asks for a secret.
            if echo_warning && at_bottom {
                let msg = "⚠ this prompt shows what you type — echo is on";
                banner(renderer, &mut f, &l, py, cy, msg, pal::ACCENT_GOLD, false, scale);
                let bx = l.term_x + cx as f32 * cw;
                f.gradient_border(bx - 2.0 * s, py - 2.0 * s, l.term_x + cols as f32 * cw - bx + 2.0 * s, ch + 4.0 * s, 5.0 * s, 2.0 * s, c(pal::ACCENT_GOLD), c(pal::ERROR));
            }
            // A remembered password typed into a normal field: say so, with
            // both ways out as buttons.
            if secret_in_line && at_bottom {
                let msg = if confirm {
                    "this looks like a password you used recently. enter again sends it."
                } else {
                    "this looks like a password you used recently. enter is held back."
                };
                let btns = secret_banner(renderer, &mut f, &l, py, cy, msg, scale);
                hits.tips.push((btns[0], "clear line · esc".into()));
                hits.tips.push((btns[1], "send the line once, password and all · enter again".into()));
                hits.secret.push((false, btns[0]));
                hits.secret.push((true, btns[1]));
                f.gradient_border(l.term_x - 2.0 * s, py - 2.0 * s, cols as f32 * cw + 4.0 * s, ch + 4.0 * s, 2.0 * s, 2.0 * s, c(pal::ERROR), c(pal::ERROR));
            }

            // Completion menu.
            if let Some(menu) = &sess.menu {
                let visible = menu.items.len().min(10);
                let first = menu.selected.saturating_sub(visible - 1).min(menu.items.len() - visible);
                let width_cells = menu
                    .items
                    .iter()
                    .map(|i| str_width(&i.display) + if i.annotation.is_empty() { 0 } else { str_width(&i.annotation) + 3 } + 4)
                    .max()
                    .unwrap_or(10)
                    .clamp(12, 70);
                let mw = width_cells as f32 * cw;
                let mh = visible as f32 * ch + 8.0 * s;
                let mx = (px).min(l.term_x + l.cols as f32 * cw - mw).max(l.term_x);
                let below = py + ch + 4.0 * s;
                let my = if below + mh < l.h { below } else { (py - mh - 4.0 * s).max(l.term_y) };
                f.round_rect(mx, my, mw, mh, 8.0 * s, c(Rgb(30, 26, 44)));
                f.gradient_border(mx, my, mw, mh, 8.0 * s, 1.5 * s, c(pal::GRADIENT_FROM), grad_to());
                for (k, item) in menu.items[first..first + visible].iter().enumerate() {
                    let iy = my + 4.0 * s + k as f32 * ch;
                    let sel = first + k == menu.selected;
                    if sel {
                        f.gradient_rect(mx + 4.0 * s, iy, mw - 8.0 * s, ch, 5.0 * s, rgba(pal::GRADIENT_FROM, 0.85), rgba(pal::GRADIENT_TO, 0.85));
                    }
                    let fg = if sel { c(pal::ON_GRADIENT) } else { c(pal::FG) };
                    let tag = match item.source.as_str() {
                        "ime" => "⌨",
                        "history" => "↺",
                        _ => "›",
                    };
                    let tag_color = if sel { fg } else if item.source == "ime" { c(pal::ACCENT_MINT) } else { c(pal::MUTED) };
                    renderer.text(&mut f, tag, mx + 8.0 * s, iy, tag_color, Style::Regular, 2, None, scale);
                    let label_x = mx + 8.0 * s + 2.5 * cw;
                    let ann_w = str_width(&item.annotation);
                    let max_label = width_cells.saturating_sub(ann_w + 6);
                    renderer.text(&mut f, &elide(&item.display, max_label), label_x, iy, fg, if sel { Style::Bold } else { Style::Regular }, max_label, None, scale);
                    if !item.annotation.is_empty() {
                        let ax = mx + mw - (ann_w as f32 + 1.0) * cw;
                        renderer.text(&mut f, &item.annotation, ax, iy, if sel { fg } else { c(pal::LABEL) }, Style::Italic, ann_w, None, scale);
                    }
                }
            }
            // Bell: brief gradient flash along the top of the terminal.
            if sess.bell.is_some_and(|b| b.elapsed().as_millis() < 250) {
                animate = true;
                f.gradient_rect(0.0, l.tabbar_h, l.panel_x, 3.0 * s, 0.0, c(pal::GRADIENT_FROM), grad_to());
            }
            // Scrolled back: show where we are.
            let off = sess.s.term.lock().unwrap().display_offset;
            if off > 0 {
                let label = format!(" ↑ {off} ");
                let wcells = str_width(&label);
                let bx = l.term_x + (l.cols - wcells) as f32 * cw;
                f.round_rect(bx, l.term_y, wcells as f32 * cw, ch, 6.0 * s, c(pal::CUR_LINE_BG));
                renderer.text(&mut f, &label, bx, l.term_y, c(pal::ACCENT_GOLD), Style::Regular, wcells, None, scale);
            }
        }
    }

    // ---- status bar ---------------------------------------------------
    // Under the terminal: what runs where on the left, date and time on
    // the right (yyyy-mm-dd, 24-hour, with the zone).
    {
        let top = l.h - l.status_h;
        f.rect(0.0, top, l.panel_x, l.status_h, rgba(pal::BAR_BG, chrome));
        f.rect(0.0, top, l.panel_x, (1.0 * s).max(1.0), c(LINE));
        let ty = (top + (l.status_h - ch) / 2.0).round();
        let left = if win.on_settings() {
            "settings · ~/Library/Application Support/zenteru/settings.json".to_string()
        } else {
            win.active_session().and_then(|sid| sessions.get(sid)).map(|ss| {
            let job = ss.s.job_name().unwrap_or_default();
            let job = job.rsplit('/').next().unwrap_or("").trim_start_matches('-').to_string();
            let mut cwd = ss.s.cwd().unwrap_or_default();
            if let Ok(home) = std::env::var("HOME") {
                if let Some(rest) = cwd.strip_prefix(&home) {
                    cwd = format!("~{rest}");
                }
            }
            match (job.is_empty(), cwd.is_empty()) {
                (false, false) => format!("{job} · {cwd}"),
                (false, true) => job,
                _ => cwd,
            }
            }).unwrap_or_default()
        };
        let (clock, _) = crate::clock::now();
        let clock_cells = str_width(&clock);
        let total = ((l.panel_x - 2.0 * l.term_x) / cw).max(0.0) as usize;
        let left_cells = total.saturating_sub(clock_cells + 2);
        let lw = renderer.text(&mut f, &elide(&left, left_cells), l.term_x, ty, c(pal::LABEL), Style::Regular, left_cells, None, scale);
        if lw > 0 {
            let tip = if win.on_settings() { "where settings are saved" } else { "this tab: the program in front · its folder" };
            hits.tips.push(([l.term_x, top, lw as f32 * cw, l.status_h], tip.into()));
        }
        if total >= clock_cells {
            let cx = l.panel_x - l.term_x - clock_cells as f32 * cw;
            renderer.text(&mut f, &clock, cx, ty, c(pal::LABEL), Style::Regular, clock_cells, None, scale);
            hits.tips.push(([cx, top, clock_cells as f32 * cw, l.status_h], "date and time · the time zone follows macOS (settings → date and time)".into()));
        }
    }

    // ---- notices: a row each, just above the status bar ---------------
    {
        let row_h = 32.0 * s;
        let mut y = l.h - l.status_h - 6.0 * s;
        for n in notices.iter().rev() {
            y -= row_h;
            if y < l.tabbar_h {
                break;
            }
            let x0 = l.term_x;
            let w = l.panel_x - 2.0 * l.term_x;
            notice_row(renderer, &mut f, &mut hits, n, [x0, y, w, row_h], scale);
            y -= 4.0 * s;
        }
    }

    // ---- side panel ---------------------------------------------------
    if l.panel_w > 0.0 {
        if let Some(p) = win.panel.as_ref().and_then(|id| panels.get(id)) {
            let px = l.panel_x;
            let pw = l.panel_w;
            let top = l.tabbar_h;
            let pad = 10.0 * s;
            f.rect(px, top, pw, l.h - top, rgba(pal::BAR_BG, chrome));
            f.gradient_rect(px, top, 2.0 * s, l.h - top, 0.0, c(pal::GRADIENT_FROM), grad_to());
            let inner_x = px + pad;
            let inner_cells = ((pw - 2.0 * pad) / cw).max(8.0) as usize;
            // Header: title, modes, close.
            let mut y = top + 6.0 * s;
            let gt = Grad { x0: inner_x, x1: inner_x + inner_cells as f32 * cw * 0.6, to: grad_to() };
            renderer.text(&mut f, &p.title, inner_x, y, c(pal::GRADIENT_FROM), Style::Bold, inner_cells.saturating_sub(4), Some(gt), scale);
            let cx = px + pw - pad - cw * 1.5;
            renderer.text(&mut f, "×", cx, y, c(pal::LABEL), Style::Regular, 1, None, scale);
            hits.panel_close = [cx - 4.0 * s, y, cw * 2.0, ch];
            y += ch + 4.0 * s;
            if !p.modes.is_empty() {
                let mut mx = inner_x;
                for m in &p.modes {
                    let wc = str_width(m) + 2;
                    let w = wc as f32 * cw;
                    let on = *m == p.mode;
                    if on {
                        f.gradient_rect(mx, y, w, ch + 2.0 * s, 7.0 * s, c(pal::GRADIENT_FROM), grad_to());
                    } else {
                        f.gradient_border(mx, y, w, ch + 2.0 * s, 7.0 * s, 1.0 * s, c(pal::MUTED), c(pal::MUTED));
                    }
                    renderer.text(&mut f, m, mx + cw, y + 1.0 * s, if on { c(pal::ON_GRADIENT) } else { c(pal::LABEL) }, Style::Bold, wc, None, scale);
                    hits.modes.push((p.id.clone(), m.clone(), [mx, y, w, ch + 2.0 * s]));
                    mx += w + 6.0 * s;
                }
                renderer.text(&mut f, "⇥ switch", mx + 4.0 * s, y + 1.0 * s, c(pal::MUTED), Style::Italic, 10, None, scale);
                y += ch + 8.0 * s;
            }
            if !p.status.is_empty() {
                renderer.text(&mut f, &elide(&p.status, inner_cells), inner_x, y, c(pal::ACCENT_GOLD), Style::Italic, inner_cells, None, scale);
                y += ch + 4.0 * s;
            }
            let header_bottom = y;
            if p.is_scratchpad() {
                draw_pads(renderer, &mut f, &mut hits, p, &l, header_bottom, win.focus == Focus::Panel && win.handle.is_key(), scale);
            } else {
                // Input box at the bottom: a real text field (textfield.rs).
                let shown_input = if p.input_secret { "●".repeat(p.input.chars().count()) } else { p.input.clone() };
                let field_cells = inner_cells.saturating_sub(2);
                // With IME composition in progress, show it inline at the caret.
                let display = if p.preedit.is_empty() {
                    shown_input.clone()
                } else {
                    let mut t = shown_input.clone();
                    t.insert_str(crate::app::byte_at(&t, p.cursor), &p.preedit);
                    t
                };
                let laid = crate::textfield::layout(&display, field_cells);
                let input_lines = laid.len().clamp(1, 6);
                let ih = input_lines as f32 * ch + 10.0 * s;
                let iy = l.h - ih - pad;
                let focused = win.focus == Focus::Panel && win.handle.is_key();
                f.round_rect(px + pad - 4.0 * s, iy, pw - 2.0 * pad + 8.0 * s, ih, 8.0 * s, c(pal::BG));
                if focused || p.input_secret {
                    f.gradient_border(px + pad - 4.0 * s, iy, pw - 2.0 * pad + 8.0 * s, ih, 8.0 * s, if p.input_secret { 2.0 * s } else { 1.5 * s }, c(pal::GRADIENT_FROM), grad_to());
                } else {
                    f.gradient_border(px + pad - 4.0 * s, iy, pw - 2.0 * pad + 8.0 * s, ih, 8.0 * s, 1.0 * s, c(pal::MUTED), c(pal::MUTED));
                }
                hits.panel_input = [px, iy, pw, ih];
                let text_y = iy + 5.0 * s;
                let input_x = inner_x + cw * 0.5;
                if p.input.is_empty() && p.preedit.is_empty() {
                    let ph = if p.input_secret { "hidden input — enter to submit" } else { "message · enter to send · esc → terminal" };
                    renderer.text(&mut f, ph, input_x, text_y, rgba(pal::LABEL, 0.6), Style::Italic, inner_cells - 1, None, scale);
                }
                {
                    // Keep the caret's line in view.
                    let caret_at = p.cursor + p.preedit.chars().count();
                    let (caret_line, caret_col) = crate::textfield::position_of(&laid, caret_at);
                    let first = caret_line.saturating_sub(input_lines - 1).min(laid.len().saturating_sub(input_lines));
                    let sel = if p.preedit.is_empty() { p.selection() } else { None };
                    let g = Grad { x0: input_x, x1: input_x + inner_cells as f32 * cw, to: grad_to() };
                    for (k, (lstart, line)) in laid.iter().enumerate().skip(first).take(input_lines) {
                        let ly = text_y + (k - first) as f32 * ch;
                        if let Some((a, b)) = sel {
                            let n = line.chars().count();
                            let (la, lb) = (a.max(*lstart), b.min(lstart + n));
                            if la < lb {
                                let pre: String = line.chars().take(la - lstart).collect();
                                let mid: String = line.chars().skip(la - lstart).take(lb - la).collect();
                                let sx = input_x + str_width(&pre) as f32 * cw;
                                f.rect(sx, ly, (str_width(&mid) as f32 * cw).max(cw * 0.5), ch, c(pal::SELECT_BG));
                            }
                        }
                        if p.input_secret {
                            renderer.text(&mut f, line, input_x, ly, c(pal::GRADIENT_FROM), Style::Bold, inner_cells, Some(g), scale);
                        } else {
                            renderer.text(&mut f, line, input_x, ly, c(pal::FG), Style::Regular, inner_cells, None, scale);
                        }
                    }
                    let (kx, ky) = (input_x + caret_col as f32 * cw, text_y + (caret_line - first) as f32 * ch);
                    if focused {
                        f.rect(kx, ky, 2.0 * s, ch, c(pal::CURSOR));
                        hits_ime(&mut hits, kx, ky, cw, ch);
                    }
                    if !p.preedit.is_empty() {
                        let pw_cells = str_width(&p.preedit) as f32;
                        f.gradient_rect(kx - pw_cells * cw, ky + ch - 2.0 * s, (pw_cells * cw).max(cw), 2.0 * s, 0.0, c(pal::GRADIENT_FROM), grad_to());
                    }
                    hits.panel_lines = if p.preedit.is_empty() { laid.clone() } else { crate::textfield::layout(&shown_input, field_cells) };
                    hits.panel_first_line = first;
                    hits.panel_text_origin = (input_x, text_y);
                }
                // Messages, bottom-up, as rows (see `transcript`).
                let avail_rows = ((iy - 6.0 * s - header_bottom) / ch).max(0.0) as usize;
                let rows = transcript(&p.messages, &p.title, p.scroll.saturating_add(avail_rows), inner_cells, inner_x, avail_rows, &l);
                let end = rows.len().saturating_sub(p.scroll.min(rows.len().saturating_sub(avail_rows)));
                let begin = end.saturating_sub(avail_rows);
                // An image cut off at the top: say what it is instead.
                let mut first_cut = begin < rows.len() && matches!(rows.get(begin), Some(PRow::ImageCont));
                for (k, row) in rows[begin..end].iter().enumerate() {
                    let ly = header_bottom + k as f32 * ch;
                    match row {
                        PRow::Text(color, style, text, grad, code) => {
                            if *code {
                                f.rect(inner_x - 2.0 * s, ly, inner_cells as f32 * cw + 4.0 * s, ch, c(pal::BG));
                                renderer.text(&mut f, text, inner_x + cw, ly, *color, *style, inner_cells, None, scale);
                            } else {
                                renderer.text(&mut f, text, inner_x, ly, *color, *style, inner_cells, *grad, scale);
                            }
                        }
                        PRow::Actions(mid, acts) => {
                            let mut ax = inner_x;
                            for (aid, label) in acts {
                                let wc = str_width(label) + 2;
                                let w = wc as f32 * cw;
                                f.gradient_rect(ax, ly, w, ch, 6.0 * s, rgba(pal::GRADIENT_FROM, 0.9), rgba(pal::GRADIENT_TO, 0.9));
                                renderer.text(&mut f, label, ax + cw, ly, c(pal::ON_GRADIENT), Style::Bold, wc, None, scale);
                                hits.actions.push((p.id.clone(), *mid, aid.clone(), [ax, ly, w, ch]));
                                ax += w + 6.0 * s;
                            }
                        }
                        PRow::Image(img, dw, dh) => {
                            let fits = ly + *dh as f32 <= iy - 4.0 * s;
                            if fits {
                                renderer.push_image(&mut f, img.key, &img.cg, inner_x, ly + 2.0 * s, *dw, *dh);
                            } else {
                                renderer.text(&mut f, &format!("▣ {} ↓", img.alt), inner_x, ly, c(pal::MUTED), Style::Italic, inner_cells, None, scale);
                            }
                        }
                        PRow::ImageCont => {
                            if first_cut {
                                first_cut = false;
                                renderer.text(&mut f, "▣ image ↑", inner_x, ly, c(pal::MUTED), Style::Italic, inner_cells, None, scale);
                            }
                        }
                        PRow::Progress(v, label) => {
                            let bw = inner_cells as f32 * cw * 0.6;
                            let bh = (ch * 0.45).round();
                            let by = ly + (ch - bh) / 2.0;
                            f.round_rect(inner_x, by, bw, bh, bh / 2.0, c(pal::CUR_LINE_BG));
                            if *v > 0.0 {
                                f.gradient_rect(inner_x, by, (bw * v).max(bh), bh, bh / 2.0, c(pal::GRADIENT_FROM), grad_to());
                            }
                            let text = if label.is_empty() { format!("{:.0}%", v * 100.0) } else { format!("{label} · {:.0}%", v * 100.0) };
                            renderer.text(&mut f, &text, inner_x + bw + cw, ly, c(pal::LABEL), Style::Regular, inner_cells.saturating_sub((bw / cw) as usize + 1), None, scale);
                        }
                        PRow::Divider => {
                            f.gradient_rect(inner_x, ly + ch / 2.0, inner_cells as f32 * cw, 1.0 * s, 0.0, rgba(pal::GRADIENT_FROM, 0.5), rgba(pal::GRADIENT_TO, 0.5));
                        }
                        PRow::Blank => {}
                    }
                }
            }
            // The resize handle on the panel's left edge.
            hits.panel_edge = [px - 4.0 * s, top, 8.0 * s, l.h - top];
            if win.edge_hover || win.panel_resize.is_some() {
                f.gradient_rect(px - 1.0 * s, top, 4.0 * s, l.h - top, 0.0, c(pal::GRADIENT_FROM), grad_to());
            }
        }
    }

    // ---- the command palette (⌘⇧P, the commands button) -----------------
    // A panel under the tab bar, in the middle of the terminal: a field,
    // then the commands that match, each with its shortcut.
    if let Some(ps) = &win.palette {
        let line = (1.0 * s).max(1.0);
        let pw = (520.0 * s).min(l.panel_x - 32.0 * s).max(160.0 * s);
        let px = ((l.panel_x - pw) / 2.0).round();
        let py = l.tabbar_h + 8.0 * s;
        let field_h = 38.0 * s;
        let row_h = 28.0 * s;
        let pad = 4.0 * s;
        let msg_h = 32.0 * s;
        let under_field = field_h + if ps.message.is_some() { msg_h + pad } else { 0.0 };
        let fit = ((l.h - l.status_h - 8.0 * s - py - under_field - 2.0 * pad) / row_h).floor().max(1.0) as usize;
        let shown = items.len().min(8).min(fit);
        let ph = under_field + if shown > 0 { shown as f32 * row_h + 2.0 * pad } else if ps.message.is_some() { pad } else { 0.0 };
        f.round_rect(px, py, pw, ph, 2.0 * s, rgba(PANEL, 0.97));
        f.gradient_border(px, py, pw, ph, 2.0 * s, line, rgba(WHITE, 0.14), rgba(WHITE, 0.14));
        hits.palette = [px, py, pw, ph];
        // The field: what's typed, the caret, and how to leave.
        let tx = px + 12.0 * s;
        let esc_w = renderer.ui_width("esc", UiWeight::Regular, scale).ceil();
        renderer.ui_text(&mut f, "esc", px + pw - 12.0 * s - esc_w, py, field_h, esc_w + 1.0, c(DIM), UiWeight::Regular, scale);
        let room = (pw - 36.0 * s - esc_w).max(0.0);
        let typed_w = renderer.ui_width(&ps.text, UiWeight::Regular, scale).min(room);
        renderer.ui_text(&mut f, &ps.text, tx, py, field_h, room, c(pal::FG), UiWeight::Regular, scale);
        // IME composition (한글 / かな) after it, underlined.
        let pre_w = renderer.ui_width(&ps.preedit, UiWeight::Regular, scale).min(room - typed_w);
        if !ps.preedit.is_empty() {
            renderer.ui_text(&mut f, &ps.preedit, tx + typed_w, py, field_h, room - typed_w, c(pal::FG), UiWeight::Regular, scale);
            f.rect(tx + typed_w, py + field_h - 10.0 * s, pre_w.max(4.0 * s), line, c(pal::FG));
        }
        let caret_x = tx + typed_w + pre_w;
        let caret_h = 16.0 * s;
        f.rect(caret_x, py + ((field_h - caret_h) / 2.0).round(), 2.0 * s, caret_h, c(pal::CURSOR));
        if ps.text.is_empty() && ps.preedit.is_empty() {
            renderer.ui_text(&mut f, "type a command", caret_x + 8.0 * s, py, field_h, room - 8.0 * s, c(DIM), UiWeight::Regular, scale);
        }
        hits_ime(&mut hits, caret_x, py + (field_h - ch) / 2.0, cw, ch);
        let mut y = py + field_h;
        if shown > 0 || ps.message.is_some() {
            f.rect(px + line, y - line, pw - 2.0 * line, line, rgba(WHITE, 0.09));
        }
        // What is wrong with the line, right under the field.
        if let Some(msg) = &ps.message {
            let (mx, mw) = (px + pad, pw - 2.0 * pad);
            f.round_rect(mx, y + pad, mw, msg_h, 2.0 * s, c(pal::CUR_LINE_BG));
            f.rect(mx, y + pad, 3.0 * s, msg_h, c(pal::ERROR));
            renderer.ui_text(&mut f, msg, mx + 12.0 * s, y + pad, msg_h, mw - 20.0 * s, c(pal::FG), UiWeight::Regular, scale);
            hits.tips.push(([mx, y + pad, mw, msg_h], msg.clone()));
            y += msg_h + pad;
        }
        // The commands: Enter runs the highlighted one, a click any of them.
        if shown > 0 {
            let sel = ps.selected.min(items.len() - 1);
            let first = sel.saturating_sub(shown - 1);
            for (k, cmd) in items.iter().skip(first).take(shown).enumerate() {
                let row = [px + pad, y + pad + k as f32 * row_h, pw - 2.0 * pad, row_h];
                let on = first + k == sel;
                if on {
                    f.round_rect(row[0], row[1], row[2], row[3], 2.0 * s, rgba(pal::SELECT_BG, 0.72));
                }
                let keys_w = if cmd.keys.is_empty() { 0.0 } else { renderer.ui_width(&cmd.keys, UiWeight::Regular, scale).ceil() };
                if keys_w > 0.0 {
                    renderer.ui_text(&mut f, &cmd.keys, row[0] + row[2] - 8.0 * s - keys_w, row[1], row_h, keys_w + 1.0, c(if on { pal::FG } else { pal::LABEL }), UiWeight::Regular, scale);
                }
                let title_w = row[2] - 16.0 * s - if keys_w > 0.0 { keys_w + 12.0 * s } else { 0.0 };
                renderer.ui_text(&mut f, &cmd.title, row[0] + 8.0 * s, row[1], row_h, title_w.max(0.0), c(pal::FG), UiWeight::Regular, scale);
                hits.palette_rows.push((first + k, row));
                hits.tips.push((row, if cmd.keys.is_empty() { cmd.title.clone() } else { format!("{} · {}", cmd.title, cmd.keys) }));
            }
        }
    }

    // ⌘Q: a bar under the tabs in every window. The terminal stays live
    // underneath; ⌘Q again quits, esc (or any other key) keeps it open.
    if let Some(detail) = &quit_detail {
        let [quit, keep] = question_bar(renderer, &mut f, &l, "quit zenteru?", detail, "quit", "keep open", scale);
        hits.confirm.push((Confirm::Quit, quit));
        hits.confirm.push((Confirm::KeepOpen, keep));
        hits.tips.push((quit, "quit zenteru and everything running in it · ⌘Q".into()));
        hits.tips.push((keep, "keep zenteru open · esc or any other key".into()));
    } else if let Some((question, detail)) = &tabs_question {
        // A tab's menu would close tabs that are running something: the
        // same bar, in their window.
        let [close, keep] = question_bar(renderer, &mut f, &l, question, detail, "close", "keep", scale);
        hits.confirm.push((Confirm::CloseTabs, close));
        hits.confirm.push((Confirm::KeepTabs, keep));
        hits.tips.push((close, "close these tabs and what runs in them".into()));
        hits.tips.push((keep, "keep the tabs · esc or any other key".into()));
    }

    // A see-through window has no other edge: a hairline of light.
    if tint < 1.0 {
        let t = (1.0 * s).max(1.0);
        let edge = rgba(WHITE, 0.08);
        f.rect(0.0, 0.0, l.w, t, edge);
        f.rect(0.0, l.h - t, l.w, t, edge);
        f.rect(0.0, t, t, l.h - 2.0 * t, edge);
        f.rect(l.w - t, t, t, l.h - 2.0 * t, edge);
    }

    if whole && renderer.epoch() != epoch {
        renderer.stats.build_ns += started.elapsed().as_nanos() as u64;
        renderer.recycle(f);
        return false;
    }
    win.handle.set_tooltips(&hits.tips, scale);
    win.hits = hits;
    if animate {
        win.dirty = true;
    }
    renderer.stats.frames += 1;
    renderer.stats.build_ns += started.elapsed().as_nanos() as u64;
    let waited = win.handle.present(renderer, &f, (l.w, l.h), std::mem::take(&mut win.unseen));
    // Made to wait for a drawable: the display has frames of ours queued.
    // Leave one beat out, so that it catches up and the next ones don't wait.
    if waited * 4 > interval {
        win.next_frame = std::time::Instant::now() + interval * 2;
        win.spare = false;
    }
    renderer.recycle(f);
    true
}

/// A scratchpad panel: its pads stacked top to bottom, each a label, a
/// multi-line text box and its two append buttons (app.rs `pad_append`).
#[allow(clippy::too_many_arguments)]
fn draw_pads(renderer: &mut crate::render::Renderer, f: &mut Frame, hits: &mut Hits, p: &Panel, l: &Layout, top: f32, focused: bool, scale: f64) {
    const ALL: &str = "append all to terminal";
    const SEL: &str = "append selection to terminal";
    let s = scale as f32;
    let (cw, ch) = (l.cell_w, l.cell_h);
    let pad = 10.0 * s;
    let (px, pw) = (l.panel_x, l.panel_w);
    let inner_x = px + pad;
    let inner_cells = ((pw - 2.0 * pad) / cw).max(8.0) as usize;
    let field_cells = inner_cells.saturating_sub(2).max(2);
    let n = p.pads.len();
    let gap = 10.0 * s;
    let slot = ((l.h - pad - top) - gap * (n - 1) as f32) / n as f32;
    let btn_w = |t: &str| (str_width(t) + 2) as f32 * cw;
    let btn_h = ch + 4.0 * s;
    let one_row = btn_w(ALL) + 6.0 * s + btn_w(SEL) <= inner_cells as f32 * cw;
    let btns_h = if one_row { btn_h } else { 2.0 * btn_h + 4.0 * s };
    for (i, d) in p.pads.iter().enumerate() {
        let y0 = top + i as f32 * (slot + gap);
        let active = i == p.pad;
        let has_focus = focused && active;
        let (text, cursor, anchor) = p.pad_view(i);
        // Label row.
        let label = if d.secret { format!("🔒 {}", d.label) } else { d.label.clone() };
        let (lc, ls) = if active { (c(pal::GRADIENT_FROM), Style::Bold) } else { (c(pal::LABEL), Style::Regular) };
        let lw = renderer.text(f, &label, inner_x, y0, lc, ls, inner_cells, None, scale);
        if active && n > 1 {
            renderer.text(f, "⇥ next", inner_x + (lw as f32 + 2.0) * cw, y0, c(pal::MUTED), Style::Italic, 8, None, scale);
        }
        // The box.
        let by = y0 + ch + 4.0 * s;
        let bh = (y0 + slot - btns_h - 6.0 * s - by).max(ch + 10.0 * s);
        let rows = (((bh - 10.0 * s) / ch).floor() as usize).max(1);
        let (bx, bw) = (px + pad - 4.0 * s, pw - 2.0 * pad + 8.0 * s);
        f.round_rect(bx, by, bw, bh, 8.0 * s, c(pal::BG));
        if has_focus {
            f.gradient_border(bx, by, bw, bh, 8.0 * s, if d.secret { 2.0 * s } else { 1.5 * s }, c(pal::GRADIENT_FROM), grad_to());
        } else if d.secret {
            f.gradient_border(bx, by, bw, bh, 8.0 * s, 1.0 * s, rgba(pal::GRADIENT_FROM, 0.55), rgba(pal::GRADIENT_TO, 0.55));
        } else {
            f.gradient_border(bx, by, bw, bh, 8.0 * s, 1.0 * s, c(pal::MUTED), c(pal::MUTED));
        }
        let mask = |t: &str| -> String { t.chars().map(|ch| if ch == '\n' { '\n' } else { '●' }).collect() };
        let shown = if d.secret { mask(text) } else { text.to_string() };
        let preedit = if active && !p.preedit.is_empty() { if d.secret { mask(&p.preedit) } else { p.preedit.clone() } } else { String::new() };
        let display = if preedit.is_empty() {
            shown.clone()
        } else {
            let mut t = shown.clone();
            t.insert_str(crate::app::byte_at(&t, cursor), &preedit);
            t
        };
        let laid = crate::textfield::layout(&display, field_cells);
        let caret_at = cursor + preedit.chars().count();
        let (caret_line, caret_col) = crate::textfield::position_of(&laid, caret_at);
        let mut first = d.top.get();
        if d.follow.get() {
            if caret_line < first {
                first = caret_line;
            } else if caret_line >= first + rows {
                first = caret_line + 1 - rows;
            }
        }
        first = first.min(laid.len().saturating_sub(rows));
        d.top.set(first);
        let text_y = by + 5.0 * s;
        let text_x = inner_x + cw * 0.5;
        if text.is_empty() && preedit.is_empty() {
            let ph = if d.secret { "hidden · never shown or copied" } else { "text to keep at hand" };
            renderer.text(f, ph, text_x, text_y, rgba(pal::LABEL, 0.6), Style::Italic, field_cells, None, scale);
        }
        let sel = anchor.filter(|a| *a != cursor && preedit.is_empty()).map(|a| (a.min(cursor), a.max(cursor)));
        let g = Grad { x0: text_x, x1: text_x + inner_cells as f32 * cw, to: grad_to() };
        for (k, (lstart, line)) in laid.iter().enumerate().skip(first).take(rows) {
            let ly = text_y + (k - first) as f32 * ch;
            if let Some((a, b)) = sel {
                let ln = line.chars().count();
                let end = lstart + ln;
                let (la, lb) = (a.max(*lstart), b.min(end));
                let pre: String = line.chars().take(la.saturating_sub(*lstart).min(ln)).collect();
                let sx = text_x + str_width(&pre) as f32 * cw;
                if la < lb {
                    let mid: String = line.chars().skip(la - lstart).take(lb - la).collect();
                    f.rect(sx, ly, str_width(&mid) as f32 * cw, ch, c(pal::SELECT_BG));
                }
                // The line break itself is selected.
                let ends_in_newline = laid.get(k + 1).is_some_and(|(next, _)| *next == end + 1);
                if ends_in_newline && a <= end && b > end {
                    f.rect(text_x + str_width(line) as f32 * cw, ly, cw * 0.5, ch, c(pal::SELECT_BG));
                }
            }
            if d.secret {
                renderer.text(f, line, text_x, ly, c(pal::GRADIENT_FROM), Style::Bold, field_cells + 1, Some(g), scale);
            } else {
                renderer.text(f, line, text_x, ly, c(pal::FG), Style::Regular, field_cells + 1, None, scale);
            }
        }
        if caret_line >= first && caret_line < first + rows {
            let (kx, ky) = (text_x + caret_col as f32 * cw, text_y + (caret_line - first) as f32 * ch);
            if has_focus {
                f.rect(kx, ky, 2.0 * s, ch, c(pal::CURSOR));
                hits_ime(hits, kx, ky, cw, ch);
            }
            if !preedit.is_empty() {
                let pw_cells = str_width(&preedit) as f32;
                f.gradient_rect(kx - pw_cells * cw, ky + ch - 2.0 * s, (pw_cells * cw).max(cw), 2.0 * s, 0.0, c(pal::GRADIENT_FROM), grad_to());
            }
        }
        // Scrollbar when the text is taller than the box.
        if laid.len() > rows {
            let track = bh - 10.0 * s;
            let th = (track * rows as f32 / laid.len() as f32).max(ch * 0.75);
            let ty = by + 5.0 * s + (track - th) * first as f32 / (laid.len() - rows) as f32;
            f.round_rect(bx + bw - 5.0 * s, ty, 3.0 * s, th, 1.5 * s, rgba(pal::LABEL, 0.5));
        }
        let lines = if preedit.is_empty() { laid } else { crate::textfield::layout(&shown, field_cells) };
        hits.pads.push(PadHit { rect: [bx, by, bw, bh], lines, first, origin: (text_x, text_y), rows });
        // Buttons.
        let mut x = inner_x;
        let mut y = by + bh + 6.0 * s;
        for (label, all) in [(ALL, true), (SEL, false)] {
            let w = btn_w(label);
            if !one_row && !all {
                x = inner_x;
                y += btn_h + 4.0 * s;
            }
            let enabled = if all { !text.is_empty() } else { sel.is_some() };
            if enabled {
                f.gradient_rect(x, y, w, btn_h, 7.0 * s, rgba(pal::GRADIENT_FROM, 0.9), rgba(pal::GRADIENT_TO, 0.9));
                renderer.text(f, label, x + cw, y + 2.0 * s, c(pal::ON_GRADIENT), Style::Bold, str_width(label), None, scale);
            } else {
                f.gradient_border(x, y, w, btn_h, 7.0 * s, 1.0 * s, c(pal::MUTED), c(pal::MUTED));
                renderer.text(f, label, x + cw, y + 2.0 * s, c(pal::MUTED), Style::Regular, str_width(label), None, scale);
            }
            hits.pad_buttons.push((p.id.clone(), i, all, [x, y, w, btn_h]));
            x += w + 6.0 * s;
        }
    }
}

fn hits_ime(h: &mut Hits, x: f32, y: f32, w: f32, hh: f32) {
    h.ime = [x, y, w, hh];
}

/// A warning band on the row above the cursor (or below on the first row).
#[allow(clippy::too_many_arguments)]
fn banner(r: &mut crate::render::Renderer, f: &mut Frame, l: &Layout, cursor_py: f32, cursor_row: usize, msg: &str, color: Rgb, strong: bool, scale: f64) {
    let s = scale as f32;
    let ch = l.cell_h;
    let by = if cursor_row == 0 { cursor_py + ch + 4.0 * s } else { cursor_py - ch - 6.0 * s };
    let w = l.cols as f32 * l.cell_w;
    // Opaque backing over the whole row the band sits on, so that row's text
    // neither shows through the band nor peeks out around it. The input's
    // own frame is drawn afterwards, on top.
    let (top, bottom) = if cursor_row == 0 { (cursor_py + ch, by + ch + 2.0 * s) } else { (by, cursor_py) };
    f.rect(l.term_x, top, w, bottom - top, c(pal::BG));
    if strong {
        f.round_rect(l.term_x, by, w, ch + 2.0 * s, 5.0 * s, c(color));
        r.text(f, msg, l.term_x + 6.0 * s, by + 1.0 * s, c(pal::ON_GRADIENT), Style::Bold, l.cols.saturating_sub(1), None, scale);
    } else {
        f.round_rect(l.term_x, by, w, ch + 2.0 * s, 5.0 * s, rgba(color, 0.16));
        f.gradient_border(l.term_x, by, w, ch + 2.0 * s, 5.0 * s, 1.0 * s, c(color), c(color));
        r.text(f, msg, l.term_x + 6.0 * s, by + 1.0 * s, c(color), Style::Bold, l.cols.saturating_sub(1), None, scale);
    }
}

/// The password banner on the row above the cursor (below it on the first
/// row): the message and its two ways out. Returns the buttons' rects:
/// [clear line, send anyway].
#[allow(clippy::too_many_arguments)]
fn secret_banner(r: &mut crate::render::Renderer, f: &mut Frame, l: &Layout, cursor_py: f32, cursor_row: usize, msg: &str, scale: f64) -> [[f32; 4]; 2] {
    let s = scale as f32;
    let ch = l.cell_h;
    let bh = (ch + 4.0 * s).max(26.0 * s);
    // Above the line when it fits under the tab bar, else below it.
    let below = cursor_row == 0 || cursor_py - bh - 4.0 * s < l.term_y - 2.0 * s;
    let by = if below { cursor_py + ch + 4.0 * s } else { cursor_py - bh - 4.0 * s };
    let w = l.cols as f32 * l.cell_w;
    let (top, bottom) = if below { (cursor_py + ch, by + bh + 2.0 * s) } else { (by, cursor_py) };
    f.rect(l.term_x, top, w, bottom - top, c(pal::BG));
    f.round_rect(l.term_x, by, w, bh, 2.0 * s, c(ALERT_BG));
    let btn_h = bh - 4.0 * s;
    let send_w = (r.ui_width("send anyway", UiWeight::Regular, scale) + 20.0 * s).ceil();
    let clear_w = (r.ui_width("clear line", UiWeight::Semibold, scale) + 20.0 * s).ceil();
    let sx = l.term_x + w - 4.0 * s - send_w;
    let cx = sx - 8.0 * s - clear_w;
    r.ui_text(f, msg, l.term_x + 8.0 * s, by, bh, (cx - l.term_x - 16.0 * s).max(0.0), c(pal::FG), UiWeight::Regular, scale);
    let clear = crate::settings_page::filled_button(r, f, "clear line", cx, by + 2.0 * s, btn_h, scale, pal::FG, pal::ON_GRADIENT);
    let send = crate::settings_page::outline_button(r, f, "send anyway", sx, by + 2.0 * s, btn_h, scale, pal::FG, pal::FG);
    [clear, send]
}

/// One notice: its text, an action button if it has one, and ×.
fn notice_row(r: &mut crate::render::Renderer, f: &mut Frame, hits: &mut Hits, n: &crate::notices::Notice, rect: [f32; 4], scale: f64) {
    let s = scale as f32;
    let [x, y, w, h] = rect;
    f.round_rect(x, y, w, h, 2.0 * s, c(pal::CUR_LINE_BG));
    f.gradient_border(x, y, w, h, 2.0 * s, (1.0 * s).max(1.0), c(LINE), c(LINE));
    if n.error {
        f.rect(x, y, 3.0 * s, h, c(pal::ERROR));
    }
    let bh = 24.0 * s;
    let by = y + (h - bh) / 2.0;
    let close = [x + w - 4.0 * s - bh, by, bh, bh];
    let xw = r.ui_width("×", UiWeight::Regular, scale);
    r.ui_text(f, "×", close[0] + (bh - xw) / 2.0, by, bh, bh, c(pal::LABEL), UiWeight::Regular, scale);
    hits.notices.push((n.id, false, close));
    hits.tips.push((close, "dismiss".into()));
    let mut right = close[0] - 6.0 * s;
    if let Some(a) = &n.action {
        let bw = (r.ui_width(a.label(), UiWeight::Regular, scale) + 20.0 * s).ceil();
        let b = crate::settings_page::outline_button(r, f, a.label(), right - bw, by, bh, scale, pal::FG, pal::MUTED);
        hits.notices.push((n.id, true, b));
        hits.tips.push((b, a.tooltip()));
        right = b[0] - 8.0 * s;
    }
    r.ui_text(f, &n.text, x + 12.0 * s, y, h, (right - x - 16.0 * s).max(0.0), c(pal::FG), UiWeight::Regular, scale);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blocks::Block;

    /// Laying out only the messages the view reaches shows the same rows
    /// as laying out the whole transcript, wherever it is scrolled to.
    #[test]
    fn transcript_reaches_as_far_as_the_view() {
        let l = Layout { scale: 1.0, w: 1000.0, h: 800.0, tabbar_h: 38.0, status_h: 28.0, term_x: 6.0, term_y: 44.0, cols: 70, rows: 38, cell_w: 8.0, cell_h: 18.0, panel_x: 600.0, panel_w: 400.0 };
        let messages: Vec<PanelMsg> = (0..60u64)
            .map(|i| PanelMsg {
                id: i,
                role: ["user", "assistant", "tool", "system"][i as usize % 4].into(),
                text: if i % 7 == 3 { String::new() } else { format!("{} 한글 텍스트 {i}\nline two", "word ".repeat(i as usize * 3 % 40)) },
                actions: if i % 5 == 0 { vec![("run".into(), "run it".into())] } else { Vec::new() },
                blocks: match i % 6 {
                    0 => vec![Block::Code { text: "let x = 1;\nlet y = 2;".into() }],
                    1 => vec![Block::Progress { value: 0.4, label: "building".into() }, Block::Divider],
                    2 => vec![Block::Text { text: "styled ".repeat(12), color: crate::blocks::TextColor::Gradient, bold: true, italic: false }],
                    _ => Vec::new(),
                },
            })
            .collect();
        let show = |r: &PRow| match r {
            PRow::Text(color, style, text, grad, code) => format!("text {color:?} {style:?} {text:?} {grad:?} {code}"),
            PRow::Actions(id, actions) => format!("actions {id} {actions:?}"),
            PRow::Image(img, w, h) => format!("image {} {w} {h}", img.key),
            PRow::ImageCont => "image, continued".into(),
            PRow::Progress(v, label) => format!("progress {v} {label}"),
            PRow::Divider => "divider".into(),
            PRow::Blank => "blank".into(),
        };
        // What draw shows of the rows it was given.
        let view = |rows: &[PRow], scroll: usize, avail: usize| -> Vec<String> {
            let end = rows.len().saturating_sub(scroll.min(rows.len().saturating_sub(avail)));
            rows[end.saturating_sub(avail)..end].iter().map(show).collect()
        };
        for avail in [0, 1, 7, 30, 1000] {
            let all = transcript(&messages, "claude", usize::MAX, 44, 610.0, avail, &l);
            assert!(all.len() > 300, "{} rows", all.len());
            for scroll in [0, 1, 6, 29, 30, 31, 150, all.len() - 1, all.len(), all.len() + 40, usize::MAX] {
                let reached = transcript(&messages, "claude", scroll.saturating_add(avail), 44, 610.0, avail, &l);
                assert_eq!(view(&reached, scroll, avail), view(&all, scroll, avail), "scrolled back {scroll}, {avail} rows in view");
                assert!(reached.len() <= all.len());
            }
        }
        // At the end of a long transcript, most of it is left alone.
        assert!(transcript(&messages, "claude", 30, 44, 610.0, 30, &l).len() < 60);
    }

    #[test]
    fn wrap_keeps_spaces_between_words() {
        assert_eq!(wrap("store it in the keychain", 8), ["store it", "in the", "keychain"]);
        assert_eq!(wrap("한글 텍스트를 감싸기", 8), ["한글", "텍스트를", "감싸기"]);
        assert_eq!(wrap("aaaaaaaaaaaa", 5), ["aaaaa", "aaaaa", "aa"]);
        assert_eq!(wrap("a\nb", 5), ["a", "b"]);
    }
}
