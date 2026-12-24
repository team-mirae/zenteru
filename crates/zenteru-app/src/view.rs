//! AppKit plumbing: the terminal view (keyboard with full IME support via
//! NSTextInputClient, mouse, Chrome-style tab dragging, drag & drop), the
//! window and application delegates, menus and the main loop.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{AnyThread, ClassType, DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAlert, NSAppearance, NSAppearanceCustomization, NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate, NSBackingStoreType,
    NSColor, NSCursor, NSCursorFrameResizeDirections, NSCursorFrameResizePosition, NSDragOperation, NSDraggingDestination, NSDraggingInfo, NSEvent,
    NSEventMask, NSEventModifierFlags, NSEventTrackingRunLoopMode, NSEventType, NSMenu, NSMenuItem, NSModalResponse, NSModalResponseOK, NSOpenPanel,
    NSPasteboardTypeFileURL, NSPasteboardTypePNG, NSPasteboardTypeString, NSPasteboardTypeTIFF, NSResponder,
    NSTextInputClient, NSTrackingArea, NSTrackingAreaOptions, NSView, NSWindow, NSWindowDelegate, NSWindowOcclusionState, NSWindowStyleMask,
    NSWindowTabbingMode, NSWindowButton, NSWindowOrderingMode, NSWindowCollectionBehavior, NSAutoresizingMaskOptions,
};
use objc2_core_foundation::{CFAbsoluteTimeGetCurrent, CFRetained, CFRunLoop, CFRunLoopActivity, CFRunLoopObserver, CFRunLoopTimer, CGSize, kCFRunLoopCommonModes};
use objc2_foundation::{
    NSArray, NSAttributedString, NSAttributedStringKey, NSDate, NSNotification, NSPoint, NSRange, NSRect, NSSize, NSString,
    NSUInteger, NSNotFound, NSUserDefaults, NSURL,
};
use objc2_quartz_core::CAMetalLayer;

use zenteru_term::input::{Key, Mods, MouseAction, MouseButton};
use zenteru_term::json::Json;

use crate::app::{App, Due, Focus, TabDrag};
use crate::glass::Backdrop;
use crate::render::{Frame, Renderer};

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    static PLUGIN_MENU: RefCell<Option<Retained<NSMenu>>> = const { RefCell::new(None) };
    static DELEGATE: RefCell<Option<Retained<AppDelegate>>> = const { RefCell::new(None) };
    /// Files to open that arrived before launch finished (Finder / `open`
    /// send them before applicationDidFinishLaunching).
    static PENDING_OPEN: RefCell<Vec<std::path::PathBuf>> = const { RefCell::new(Vec::new()) };
    static LAUNCHED: Cell<bool> = const { Cell::new(false) };
}

/// Run `f` with the app, unless it is already borrowed (re-entrant AppKit
/// callbacks); then the event is dropped and the next tick catches up.
pub fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| {
        let mut b = a.try_borrow_mut().ok()?;
        b.as_mut().map(f)
    })
}

thread_local! {
    static DEFERRED: RefCell<Vec<Box<dyn FnOnce(&mut App)>>> = const { RefCell::new(Vec::new()) };
}

/// Like `with_app`, but if the app is busy (an AppKit callback re-entered
/// while we were handling an event, e.g. a zoom resizing the window from
/// inside a mouse handler) the work runs on the next tick instead of being
/// dropped.
pub fn with_app_or_later(f: impl FnOnce(&mut App) + 'static) {
    let mut f = Some(f);
    let ran = with_app(|a| (f.take().unwrap())(a)).is_some();
    if !ran {
        if let Some(f) = f.take() {
            DEFERRED.with(|d| d.borrow_mut().push(Box::new(f)));
        }
    }
}

fn run_deferred(a: &mut App) {
    let jobs: Vec<Box<dyn FnOnce(&mut App)>> = DEFERRED.with(|d| std::mem::take(&mut *d.borrow_mut()));
    for job in jobs {
        job(a);
    }
}

fn mtm() -> MainThreadMarker {
    MainThreadMarker::new().expect("main thread")
}

// ---------------------------------------------------------------------
// Window handle
// ---------------------------------------------------------------------

pub struct WinHandle {
    pub window: Retained<NSWindow>,
    pub view: Retained<TermView>,
    pub layer: Retained<CAMetalLayer>,
    /// The invisible band around the window that catches presses just
    /// outside its edges (see `create_ring`).
    ring: Retained<NSWindow>,
    /// Measures how bright it is behind the window, where macOS can.
    backdrop: Option<Backdrop>,
    _delegate: Retained<WinDelegate>,
}

impl WinHandle {
    /// (width pt, height pt, backing scale)
    pub fn size(&self) -> (f64, f64, f64) {
        let b = self.view.bounds();
        (b.size.width, b.size.height, self.window.backingScaleFactor())
    }

    pub fn set_drawable_size(&self, w: f32, h: f32, scale: f64) {
        self.layer.setContentsScale(scale);
        self.layer.setDrawableSize(CGSize { width: w as f64, height: h as f64 });
        if let Some(b) = &self.backdrop {
            b.layout();
        }
    }

    pub fn show(&self) {
        self.window.makeKeyAndOrderFront(None);
    }

    pub fn focus(&self) {
        self.window.makeKeyAndOrderFront(None);
        let app = NSApplication::sharedApplication(mtm());
        #[allow(deprecated)]
        app.activateIgnoringOtherApps(true);
    }

    pub fn close(&self) {
        self.window.setDelegate(None);
        self.window.removeChildWindow(&self.ring);
        self.ring.orderOut(None);
        self.ring.close();
        self.window.orderOut(None);
        self.window.close();
    }

    pub fn is_key(&self) -> bool {
        self.window.isKeyWindow()
    }

    /// Can any part of the window be seen? Not when it is minimised, on
    /// another Space, covered by opaque windows, or its display sleeps.
    pub fn is_visible(&self) -> bool {
        self.window.occlusionState().contains(NSWindowOcclusionState::Visible)
    }

    /// How long the window's display shows one frame for: drawing it more
    /// often than that only makes frames nobody sees.
    pub fn frame_interval(&self) -> Duration {
        let fps = self.window.screen().map_or(60, |s| s.maximumFramesPerSecond());
        Duration::from_secs_f64(1.0 / fps.clamp(30, 240) as f64)
    }

    /// Screen frame in points (x, y from bottom-left, w, h).
    pub fn frame(&self) -> (f64, f64, f64, f64) {
        let f = self.window.frame();
        (f.origin.x, f.origin.y, f.size.width, f.size.height)
    }

    /// Draws the frame; the time spent waiting for a drawable.
    pub fn present(&self, r: &mut Renderer, f: &Frame, size: (f32, f32), since: u64) -> Duration {
        r.render(&self.layer, f, size, since)
    }

    /// Make the window see-through, with what is behind it blurred, or
    /// solid again. Where the blur can't be had (see `blur_fns`) the
    /// window stays solid: the terminal can't be read over a sharp
    /// backdrop.
    pub fn set_glass(&self, glass: crate::settings::Glass) {
        let fns = blur_fns();
        let clear = glass.blur() > 0 && fns.is_some();
        self.window.setOpaque(!clear);
        let bg = zenteru_text::palette::current().background;
        let colour = if clear { NSColor::clearColor() } else { NSColor::colorWithSRGBRed_green_blue_alpha(bg.0 as f64 / 255.0, bg.1 as f64 / 255.0, bg.2 as f64 / 255.0, 1.0) };
        self.window.setBackgroundColor(Some(&colour));
        self.layer.setOpaque(!clear);
        if let Some((connection, set_blur)) = fns {
            unsafe { set_blur(connection(), self.window.windowNumber() as u32, if clear { glass.blur() } else { 0 }) };
        }
        if let Some(b) = &self.backdrop {
            b.watch(clear);
        }
        self.window.invalidateShadow();
    }

    /// Take on what AppKit has to know of the theme in use: the window's
    /// background, and whether what macOS draws in it is light or dark.
    pub fn set_theme(&self, glass: crate::settings::Glass) {
        let name = if zenteru_text::palette::current().light { unsafe { NSAppearanceNameAqua } } else { unsafe { NSAppearanceNameDarkAqua } };
        if let Some(a) = NSAppearance::appearanceNamed(name) {
            self.window.setAppearance(Some(&a));
        }
        self.set_glass(glass);
    }

    /// Have what is behind the window measured again.
    pub fn look_behind(&self) {
        if let Some(b) = &self.backdrop {
            b.look();
        }
    }

    /// Register tooltips for these rects (pixels). Only when they changed:
    /// re-registering restarts AppKit's hover delay.
    pub fn set_tooltips(&self, tips: &[([f32; 4], String)], scale: f64) {
        let rects: Vec<(NSRect, String)> = tips
            .iter()
            .filter(|(r, t)| r[2] > 0.0 && r[3] > 0.0 && !t.is_empty())
            .map(|(r, t)| (NSRect::new(NSPoint::new(r[0] as f64 / scale, r[1] as f64 / scale), NSSize::new(r[2] as f64 / scale, r[3] as f64 / scale)), t.clone()))
            .collect();
        let same = {
            let old = self.view.ivars().tips.borrow();
            old.len() == rects.len() && old.iter().zip(&rects).all(|(a, b)| a.1 == b.1 && a.0.origin.x == b.0.origin.x && a.0.origin.y == b.0.origin.y && a.0.size.width == b.0.size.width && a.0.size.height == b.0.size.height)
        };
        if same {
            return;
        }
        self.view.removeAllToolTips();
        for (i, (r, _)) in rects.iter().enumerate() {
            let owner: &AnyObject = &self.view;
            unsafe { self.view.addToolTipRect_owner_userData(*r, owner, i as *mut std::ffi::c_void) };
        }
        *self.view.ivars().tips.borrow_mut() = rects;
    }

    /// Only Latin letters can be typed (a password field), or whatever the
    /// input source types again. AppKit switches to a Latin input source
    /// meanwhile, if another is selected.
    pub fn set_latin_only(&self, on: bool) {
        unsafe extern "C" {
            static NSAllRomanInputSourcesLocaleIdentifier: &'static NSString;
        }
        let Some(ctx) = self.view.inputContext() else { return };
        let latin = on.then(|| NSArray::from_slice(&[unsafe { NSAllRomanInputSourcesLocaleIdentifier }]));
        ctx.setAllowedInputSourceLocales(latin.as_deref());
    }

    pub fn discard_marked_text(&self) {
        self.view.ivars().marked.borrow_mut().clear();
        if let Some(ctx) = self.view.inputContext() {
            ctx.discardMarkedText();
        }
    }

    /// Hand the last Tab key back to the IME (provider declined).
    pub fn redeliver_tab(&self) {
        let ev = self.view.ivars().last_event.borrow().clone();
        if let Some(ev) = ev {
            self.view.ivars().redelivering.set(true);
            let arr = NSArray::from_retained_slice(&[ev]);
            self.view.interpretKeyEvents(&arr);
            self.view.ivars().redelivering.set(false);
        }
    }
}

/// Is caps lock on?
pub fn caps_lock() -> bool {
    NSEvent::modifierFlags_class().contains(NSEventModifierFlags::CapsLock)
}

// ---------------------------------------------------------------------
// The blur behind a see-through window
// ---------------------------------------------------------------------
//
// AppKit has no call for a blur of a chosen radius behind a whole window;
// the window server's own does what Terminal's blur slider does. It is
// looked up by name at run time, so a macOS without it leaves the windows
// solid instead of failing to launch.

type ConnectionFn = unsafe extern "C" fn() -> i32;
type BlurFn = unsafe extern "C" fn(i32, u32, i32) -> i32;

fn blur_fns() -> Option<(ConnectionFn, BlurFn)> {
    use std::ffi::{c_char, c_void};
    unsafe extern "C" {
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    }
    static FNS: std::sync::OnceLock<Option<(ConnectionFn, BlurFn)>> = std::sync::OnceLock::new();
    *FNS.get_or_init(|| {
        // RTLD_DEFAULT: every image the process has loaded.
        let all = -2isize as *mut c_void;
        let (connection, blur) = unsafe { (dlsym(all, c"CGSMainConnectionID".as_ptr()), dlsym(all, c"CGSSetWindowBackgroundBlurRadius".as_ptr())) };
        if connection.is_null() || blur.is_null() {
            return None;
        }
        Some(unsafe { (std::mem::transmute::<*mut c_void, ConnectionFn>(connection), std::mem::transmute::<*mut c_void, BlurFn>(blur)) })
    })
}

/// Can windows be see-through here? (settings → window)
pub fn blur_available() -> bool {
    blur_fns().is_some()
}

/// Height of the top bar, in points (the traffic lights sit on it).
const BAR_PT: f64 = crate::app::TAB_BAR_PT;

pub fn create_window(id: &str, origin: Option<(f64, f64)>, device: &ProtocolObject<dyn objc2_metal::MTLDevice>, existing: usize, glass: crate::settings::Glass) -> WinHandle {
    let mtm = mtm();
    // Borderless, so the corners are perfectly square; the standard traffic
    // light buttons are placed on our own top bar instead.
    let style = NSWindowStyleMask::Borderless
        | NSWindowStyleMask::Closable
        | NSWindowStyleMask::Miniaturizable
        | NSWindowStyleMask::Resizable;
    let rect = NSRect::new(NSPoint::new(200.0, 200.0), NSSize::new(980.0, 620.0));
    let window: Retained<ZenteruWindow> = unsafe {
        msg_send![ZenteruWindow::alloc(mtm), initWithContentRect: rect, styleMask: style, backing: NSBackingStoreType::Buffered, defer: false]
    };
    let window: Retained<NSWindow> = Retained::into_super(window);
    unsafe { window.setReleasedWhenClosed(false) };
    window.setTitle(&NSString::from_str("zenteru"));
    window.setTabbingMode(NSWindowTabbingMode::Disallowed);
    window.setMinSize(NSSize::new(420.0, 240.0));
    window.setHasShadow(true);
    window.setMovable(true);
    window.setCollectionBehavior(NSWindowCollectionBehavior::FullScreenPrimary | NSWindowCollectionBehavior::Managed);
    match origin {
        Some((x, y)) => {
            window.setFrameTopLeftPoint(NSPoint::new(x, y));
        }
        None => {
            window.center();
            if existing > 0 {
                let f = window.frame();
                let d = 26.0 * existing as f64;
                window.setFrameOrigin(NSPoint::new(f.origin.x + d, f.origin.y - d));
            }
        }
    }

    // Container: the Metal view fills it, over the layers that measure what
    // is behind the window; traffic lights float above.
    let container = NSView::initWithFrame(NSView::alloc(mtm), rect);
    container.setWantsLayer(true);
    let backdrop = Backdrop::new(mtm, id, container.bounds());
    if let Some(b) = &backdrop {
        container.addSubview(&b.view);
    }
    let view = TermView::new(mtm, id);
    view.setFrame(container.bounds());
    view.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable);
    let layer = CAMetalLayer::new();
    layer.setDevice(Some(device));
    layer.setPixelFormat(objc2_metal::MTLPixelFormat::BGRA8Unorm);
    layer.setFramebufferOnly(true);
    layer.setPresentsWithTransaction(false);
    // Never stretch an old frame to a new size; keep it pinned until redrawn.
    layer.setContentsGravity(unsafe { objc2_quartz_core::kCAGravityTopLeft });
    layer.setNeedsDisplayOnBoundsChange(false);
    view.setLayer(Some(&layer));
    view.setWantsLayer(true);
    container.addSubview(&view);
    let titled = NSWindowStyleMask::Titled | NSWindowStyleMask::Closable | NSWindowStyleMask::Miniaturizable | NSWindowStyleMask::Resizable;
    let h = container.bounds().size.height;
    for (i, kind) in [NSWindowButton::CloseButton, NSWindowButton::MiniaturizeButton, NSWindowButton::ZoomButton].into_iter().enumerate() {
        if let Some(b) = NSWindow::standardWindowButton_forStyleMask(kind, titled, mtm) {
            let bf = b.frame();
            let x = 13.0 + i as f64 * 20.0;
            let y = h - (BAR_PT + bf.size.height) / 2.0 - bf.size.height;
            b.setFrameOrigin(NSPoint::new(x, y + bf.size.height));
            b.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMinYMargin);
            container.addSubview(&b);
            // The buttons act on their window.
            unsafe { b.setTarget(Some(&window)) };
        }
    }
    window.setContentView(Some(&container));
    let types = NSArray::from_slice(&[unsafe { NSPasteboardTypeFileURL }, unsafe { NSPasteboardTypePNG }, unsafe { NSPasteboardTypeTIFF }, unsafe { NSPasteboardTypeString }]);
    view.registerForDraggedTypes(&types);
    let opts = NSTrackingAreaOptions::MouseMoved | NSTrackingAreaOptions::MouseEnteredAndExited | NSTrackingAreaOptions::ActiveInKeyWindow | NSTrackingAreaOptions::InVisibleRect;
    let area = unsafe { NSTrackingArea::initWithRect_options_owner_userInfo(NSTrackingArea::alloc(), NSRect::ZERO, opts, Some(AsRef::<AnyObject>::as_ref(&*view)), None) };
    view.addTrackingArea(&area);
    let delegate = WinDelegate::new(mtm, id);
    window.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    window.makeFirstResponder(Some(&view));
    let ring = create_ring(&window);
    if std::env::var_os("ZENTERU_DEBUG").is_some() {
        eprintln!("zenteru: window {id} number {}", window.windowNumber());
    }
    let handle = WinHandle { window, view, layer, ring, backdrop, _delegate: delegate };
    handle.set_theme(glass);
    handle
}

define_class!(
    /// Borderless windows can't become key by default; this one can.
    #[unsafe(super(NSWindow, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "ZenteruWindow"]
    pub struct ZenteruWindow;

    impl ZenteruWindow {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key(&self) -> bool {
            true
        }

        #[unsafe(method(canBecomeMainWindow))]
        fn can_become_main(&self) -> bool {
            true
        }

        // A press on the window's edge resizes it (see `edges_at`); it
        // never reaches the views or AppKit's own, much thinner, band.
        #[unsafe(method(sendEvent:))]
        fn send_event(&self, event: &NSEvent) {
            if matches!(event.r#type(), NSEventType::LeftMouseDown | NSEventType::KeyDown) {
                MOVING.set(None);
            }
            if event.r#type() == NSEventType::LeftMouseDown {
                let edges = window_edges(self, event);
                if edges != 0 {
                    resize_drag(self, edges, event);
                    return;
                }
            }
            unsafe { msg_send![super(self), sendEvent: event] }
        }

        // When a window-server move ends on another display, AppKit
        // "adjusts" the window to the frame it last had on that display,
        // resizing it unasked. Keep the size it was dragged with instead.
        // (Edge tiling resizes by another path and is unaffected.)
        #[unsafe(method(setFrame:display:animate:))]
        fn set_frame_animate(&self, frame: NSRect, display: bool, animate: bool) {
            let mut frame = frame;
            let me = self as *const Self as usize;
            if let Some((_, size)) = MOVING.get().filter(|(w, _)| *w == me)
                && NSEvent::pressedMouseButtons() & 1 == 0
            {
                MOVING.set(None);
                if frame.size != size {
                    let cur = self.frame();
                    frame = NSRect::new(NSPoint::new(cur.origin.x, cur.origin.y + cur.size.height - size.height), size);
                }
            }
            unsafe { msg_send![super(self), setFrame: frame, display: display, animate: animate] }
        }
    }
);

thread_local! {
    /// The window being moved by the window server, and its size then.
    static MOVING: Cell<Option<(usize, NSSize)>> = const { Cell::new(None) };
}

/// Note the size of a window about to be moved by `performWindowDrag`, so
/// the adjustment at the end of the move can't change it.
fn begin_window_move(window: &NSWindow) {
    MOVING.set(Some((window as *const NSWindow as usize, window.frame().size)));
}

// ---------------------------------------------------------------------
// Resizing by the window's edges
// ---------------------------------------------------------------------
//
// The window is borderless, and AppKit gives such a window only a hairline
// to resize by, with no cursor to show where it is. So the edges are ours:
// a band inside the frame, longer at the corners, with the matching cursor.

const EDGE_L: u8 = 1;
const EDGE_R: u8 = 2;
const EDGE_B: u8 = 4;
const EDGE_T: u8 = 8;
/// Width of the resize band inside the frame, in points.
const EDGE_PT: f64 = 6.0;
/// How far along an edge its corner reaches, in points.
const CORNER_PT: f64 = 18.0;
/// Presses this far outside the frame count too (they reach the ring).
const EDGE_OUT_PT: f64 = 6.0;

thread_local! {
    /// The edges whose resize cursor is showing (0: none).
    static EDGE_CURSOR: Cell<u8> = const { Cell::new(0) };
}

/// The edges a point resizes, for a window of `w` × `h` points; `x`, `y`
/// from the bottom-left corner. 0 anywhere else.
fn edges_at(x: f64, y: f64, w: f64, h: f64) -> u8 {
    if x < -EDGE_OUT_PT || y < -EDGE_OUT_PT || x >= w + EDGE_OUT_PT || y >= h + EDGE_OUT_PT {
        return 0;
    }
    let mut e = 0;
    if x < EDGE_PT {
        e |= EDGE_L;
    } else if x >= w - EDGE_PT {
        e |= EDGE_R;
    }
    if y < EDGE_PT {
        e |= EDGE_B;
    } else if y >= h - EDGE_PT {
        e |= EDGE_T;
    }
    if e & (EDGE_B | EDGE_T) != 0 {
        if x < CORNER_PT {
            e |= EDGE_L;
        } else if x >= w - CORNER_PT {
            e |= EDGE_R;
        }
    }
    if e & (EDGE_L | EDGE_R) != 0 {
        if y < CORNER_PT {
            e |= EDGE_B;
        } else if y >= h - CORNER_PT {
            e |= EDGE_T;
        }
    }
    e
}

/// The edges of `window` under a mouse event (which may be the ring's);
/// none in full screen.
fn window_edges(window: &NSWindow, event: &NSEvent) -> u8 {
    let mask = window.styleMask();
    if mask.contains(NSWindowStyleMask::FullScreen) || !mask.contains(NSWindowStyleMask::Resizable) {
        return 0;
    }
    let p = screen_point(event);
    let f = window.frame();
    edges_at(p.x - f.origin.x, p.y - f.origin.y, f.size.width, f.size.height)
}

/// Where a mouse event happened, in screen points.
fn screen_point(event: &NSEvent) -> NSPoint {
    match event.window(mtm()) {
        Some(w) => w.convertPointToScreen(event.locationInWindow()),
        None => event.locationInWindow(),
    }
}

/// `f0` with `edges` moved by the pointer's travel, no smaller than `min`
/// and with the top no higher than `top_max`.
fn resized_frame(f0: NSRect, edges: u8, (dx, dy): (f64, f64), min: NSSize, top_max: Option<f64>) -> NSRect {
    let (mut x0, mut y0) = (f0.origin.x, f0.origin.y);
    let (mut x1, mut y1) = (x0 + f0.size.width, y0 + f0.size.height);
    if edges & EDGE_L != 0 {
        x0 = (x0 + dx).min(x1 - min.width);
    } else if edges & EDGE_R != 0 {
        x1 = (x1 + dx).max(x0 + min.width);
    }
    if edges & EDGE_B != 0 {
        y0 = (y0 + dy).min(y1 - min.height);
    } else if edges & EDGE_T != 0 {
        y1 = (y1 + dy).max(y0 + min.height);
        if let Some(t) = top_max {
            y1 = y1.min(t.max(y0 + min.height));
        }
    }
    NSRect::new(NSPoint::new(x0.round(), y0.round()), NSSize::new((x1 - x0).round(), (y1 - y0).round()))
}

/// Follow the pointer until the button is released, like AppKit's own live
/// resize: a nested loop, with the main loop (common modes) still drawing.
fn resize_drag(window: &NSWindow, edges: u8, down: &NSEvent) {
    let mtm = mtm();
    let app = NSApplication::sharedApplication(mtm);
    if !app.isActive() {
        #[allow(deprecated)]
        app.activateIgnoringOtherApps(true);
    }
    if !window.isKeyWindow() {
        window.makeKeyAndOrderFront(None);
    }
    edge_cursor(edges).set();
    EDGE_CURSOR.with(|c| c.set(edges));
    // Measure from the press itself: by now the pointer may have moved on
    // (activating the app takes a moment), and that travel must count.
    let start = screen_point(down);
    let f0 = window.frame();
    let min = window.minSize();
    // Keep the bar (the only handle to move the window by) below the menu bar.
    let top_max = window.screen().map(|s| {
        let v = s.visibleFrame();
        (v.origin.y + v.size.height).max(f0.origin.y + f0.size.height)
    });
    let mask = NSEventMask::LeftMouseDragged | NSEventMask::LeftMouseUp;
    loop {
        let event = app.nextEventMatchingMask_untilDate_inMode_dequeue(mask, Some(&NSDate::distantFuture()), unsafe { NSEventTrackingRunLoopMode }, true);
        let Some(event) = event else { break };
        if event.r#type() == NSEventType::LeftMouseUp {
            break;
        }
        let m = screen_point(&event);
        let f = resized_frame(f0, edges, (m.x - start.x, m.y - start.y), min, top_max);
        if f != window.frame() {
            window.setFrame_display(f, true);
        }
    }
}

// The window server sends a press to whichever window's frame it falls in,
// so a press a point outside a borderless window's square corner went to
// the window below. The ring is a transparent child window ordered just
// below ours and `EDGE_OUT_PT` larger on every side: it is the only thing
// under that margin, and turns presses there into a resize of its parent.

define_class!(
    #[unsafe(super(NSWindow, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "ZenteruEdgeWindow"]
    pub struct EdgeWindow;

    impl EdgeWindow {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key(&self) -> bool {
            false
        }

        #[unsafe(method(canBecomeMainWindow))]
        fn can_become_main(&self) -> bool {
            false
        }

        #[unsafe(method(sendEvent:))]
        fn send_event(&self, event: &NSEvent) {
            let Some(parent) = self.parentWindow() else { return };
            match event.r#type() {
                NSEventType::LeftMouseDown => {
                    MOVING.set(None);
                    let edges = window_edges(&parent, event);
                    if edges != 0 {
                        resize_drag(&parent, edges, event);
                    }
                }
                NSEventType::MouseMoved | NSEventType::MouseEntered => {
                    edge_hover(&parent, event);
                }
                NSEventType::MouseExited => edge_leave(),
                // Anything else (a right click, a scroll) in the margin
                // is not ours to handle.
                _ => {}
            }
        }
    }
);

fn create_ring(window: &NSWindow) -> Retained<NSWindow> {
    let mtm = mtm();
    let ring: Retained<EdgeWindow> = unsafe {
        msg_send![EdgeWindow::alloc(mtm), initWithContentRect: ring_frame(window.frame()), styleMask: NSWindowStyleMask::Borderless, backing: NSBackingStoreType::Buffered, defer: false]
    };
    let ring: Retained<NSWindow> = Retained::into_super(ring);
    unsafe { ring.setReleasedWhenClosed(false) };
    ring.setOpaque(false);
    ring.setHasShadow(false);
    // Invisible, yet hit by the window server: an explicit `false` makes
    // even fully transparent pixels take presses, and the faint colour
    // makes sure of it on systems that go by alpha alone.
    ring.setBackgroundColor(Some(&NSColor::colorWithSRGBRed_green_blue_alpha(0.0, 0.0, 0.0, 2.0 / 255.0)));
    ring.setIgnoresMouseEvents(false);
    ring.setExcludedFromWindowsMenu(true);
    ring.setCollectionBehavior(NSWindowCollectionBehavior::Transient | NSWindowCollectionBehavior::IgnoresCycle | NSWindowCollectionBehavior::FullScreenAuxiliary);
    if let Some(content) = ring.contentView() {
        let opts = NSTrackingAreaOptions::MouseMoved | NSTrackingAreaOptions::MouseEnteredAndExited | NSTrackingAreaOptions::ActiveInActiveApp | NSTrackingAreaOptions::InVisibleRect;
        let area = unsafe { NSTrackingArea::initWithRect_options_owner_userInfo(NSTrackingArea::alloc(), NSRect::ZERO, opts, Some(AsRef::<AnyObject>::as_ref(&*ring)), None) };
        content.addTrackingArea(&area);
    }
    unsafe { window.addChildWindow_ordered(&ring, NSWindowOrderingMode::Below) };
    ring
}

fn ring_frame(f: NSRect) -> NSRect {
    NSRect::new(
        NSPoint::new(f.origin.x - EDGE_OUT_PT, f.origin.y - EDGE_OUT_PT),
        NSSize::new(f.size.width + 2.0 * EDGE_OUT_PT, f.size.height + 2.0 * EDGE_OUT_PT),
    )
}

/// Keep a window's ring around it, and out of the way in full screen.
fn sync_ring(window: &NSWindow) {
    let Some(children) = window.childWindows() else { return };
    let full = window.styleMask().contains(NSWindowStyleMask::FullScreen);
    for ring in children.iter().filter(|c| c.isKindOfClass(EdgeWindow::class())) {
        ring.setIgnoresMouseEvents(full);
        let f = ring_frame(window.frame());
        if ring.frame() != f {
            ring.setFrame_display(f, false);
        }
    }
}

/// The resize cursor for a set of edges.
#[allow(deprecated)]
fn edge_cursor(edges: u8) -> Retained<NSCursor> {
    let horizontal = edges & (EDGE_L | EDGE_R) != 0;
    let vertical = edges & (EDGE_B | EDGE_T) != 0;
    let meta = NSCursor::class().metaclass();
    // macOS 15 has cursors for every edge and corner.
    if meta.responds_to(sel!(frameResizeCursorFromPosition:inDirections:)) {
        let l = edges & EDGE_L != 0;
        let t = edges & EDGE_T != 0;
        let position = match (horizontal, vertical) {
            (true, true) => match (l, t) {
                (true, true) => NSCursorFrameResizePosition::TopLeft,
                (false, true) => NSCursorFrameResizePosition::TopRight,
                (true, false) => NSCursorFrameResizePosition::BottomLeft,
                (false, false) => NSCursorFrameResizePosition::BottomRight,
            },
            (true, false) if l => NSCursorFrameResizePosition::Left,
            (true, false) => NSCursorFrameResizePosition::Right,
            _ if t => NSCursorFrameResizePosition::Top,
            _ => NSCursorFrameResizePosition::Bottom,
        };
        return NSCursor::frameResizeCursorFromPosition_inDirections(position, NSCursorFrameResizeDirections::All);
    }
    if horizontal && vertical {
        // Older systems only have the diagonal arrows privately.
        let falling = (edges & EDGE_L != 0) == (edges & EDGE_T != 0);
        let sel = if falling { sel!(_windowResizeNorthWestSouthEastCursor) } else { sel!(_windowResizeNorthEastSouthWestCursor) };
        if meta.responds_to(sel) {
            let c: Option<Retained<NSCursor>> = unsafe { msg_send![NSCursor::class(), performSelector: sel] };
            if let Some(c) = c {
                return c;
            }
        }
    }
    if vertical && !horizontal { NSCursor::resizeUpDownCursor() } else { NSCursor::resizeLeftRightCursor() }
}

/// Show the resize cursor while the pointer is on an edge. True when it
/// is, and the hover is not the content's business.
fn edge_hover(window: &NSWindow, event: &NSEvent) -> bool {
    let edges = window_edges(window, event);
    if edges != EDGE_CURSOR.with(Cell::get) {
        EDGE_CURSOR.with(|c| c.set(edges));
        if edges != 0 { edge_cursor(edges).set() } else { NSCursor::arrowCursor().set() }
    }
    edges != 0
}

/// The pointer left the window: no edge is hovered any more.
fn edge_leave() {
    if EDGE_CURSOR.with(|c| c.replace(0)) != 0 {
        NSCursor::arrowCursor().set();
    }
}

pub fn run_alert(title: &str, body: &str, buttons: &[String]) -> i64 {
    let alert = NSAlert::new(mtm());
    alert.setMessageText(&NSString::from_str(title));
    alert.setInformativeText(&NSString::from_str(body));
    // AppKit's own default button is "OK"; ours is lowercase like the rest.
    let default = ["ok".to_string()];
    for b in if buttons.is_empty() { &default[..] } else { buttons } {
        alert.addButtonWithTitle(&NSString::from_str(b));
    }
    let r = alert.runModal();
    (r - 1000) as i64
}

// ---------------------------------------------------------------------
// Terminal view
// ---------------------------------------------------------------------

pub struct ViewIvars {
    window_id: RefCell<String>,
    marked: RefCell<String>,
    last_event: RefCell<Option<Retained<NSEvent>>>,
    /// insertText / setMarkedText happened during the current keyDown.
    ime_acted: Cell<bool>,
    redelivering: Cell<bool>,
    /// The last press was on a question (close_guard.rs), and spent on it.
    taken: Cell<bool>,
    /// Tooltip rects (points) and texts, as last registered with AppKit.
    tips: RefCell<Vec<(NSRect, String)>>,
}

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "ZenteruTermView"]
    #[ivars = ViewIvars]
    pub struct TermView;

    impl TermView {
        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _e: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            self.on_key_down(event);
        }

        // ⌘ + ⌘, ⌥ + ⌘ and ⌥ + ⌥ (src/chord.rs).
        #[unsafe(method(flagsChanged:))]
        fn flags_changed(&self, event: &NSEvent) {
            let wid = self.wid();
            let flags = event.modifierFlags().bits() as u64;
            with_app(|a| a.modifier_flags(&wid, flags));
            unsafe { msg_send![super(self), flagsChanged: event] }
        }

        // ⌘ shortcuts reach the window before keyDown: (and the menus), so
        // a chord with a key in it is seen here.
        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, event: &NSEvent) -> bool {
            with_app(|a| a.chord_input());
            unsafe { msg_send![super(self), performKeyEquivalent: event] }
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            self.on_mouse(event, MouseButton::Left, MouseAction::Press);
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, event: &NSEvent) {
            self.on_mouse(event, MouseButton::Left, MouseAction::Motion);
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, event: &NSEvent) {
            self.on_mouse(event, MouseButton::Left, MouseAction::Release);
        }

        #[unsafe(method(rightMouseDown:))]
        fn right_down(&self, event: &NSEvent) {
            self.on_mouse(event, MouseButton::Right, MouseAction::Press);
        }

        #[unsafe(method(rightMouseUp:))]
        fn right_up(&self, event: &NSEvent) {
            self.on_mouse(event, MouseButton::Right, MouseAction::Release);
        }

        // Button 2 is the middle button; 3 and 4 are a mouse's back and
        // forward side buttons, which switch to the previous / next tab.
        #[unsafe(method(otherMouseDown:))]
        fn other_down(&self, event: &NSEvent) {
            match event.buttonNumber() {
                2 => self.on_mouse(event, MouseButton::Middle, MouseAction::Press),
                n @ (3 | 4) => {
                    let wid = self.wid();
                    with_app(|a| {
                        a.chord_input();
                        a.close_cancel();
                        a.builtin(&wid, if n == 3 { "prev_tab" } else { "next_tab" });
                    });
                }
                _ => {}
            }
        }

        #[unsafe(method(otherMouseUp:))]
        fn other_up(&self, event: &NSEvent) {
            if event.buttonNumber() == 2 {
                self.on_mouse(event, MouseButton::Middle, MouseAction::Release);
            }
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            if self.window().is_some_and(|w| edge_hover(&w, event)) {
                return;
            }
            self.on_mouse(event, MouseButton::None, MouseAction::Motion);
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            edge_leave();
            let wid = self.wid();
            with_app(|a| {
                if let Some(w) = a.win(&wid) {
                    if w.hover_tab.take().is_some() {
                        w.dirty = true;
                    }
                }
            });
        }

        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, event: &NSEvent) {
            let (x, y) = self.point_px(event);
            let precise = event.hasPreciseScrollingDeltas();
            let dy = event.scrollingDeltaY() * if precise { self.scale() } else { 1.0 };
            let wid = self.wid();
            with_app(|a| a.scroll(&wid, x, y, dy, precise));
        }

        // Native tooltips: AppKit asks for the text of tip number `tag`.
        #[unsafe(method_id(view:stringForToolTip:point:userData:))]
        fn tooltip_text(&self, _view: &NSView, _tag: isize, _point: NSPoint, data: *mut std::ffi::c_void) -> Retained<NSString> {
            let i = data as usize;
            let text = self.ivars().tips.borrow().get(i).map(|t| t.1.clone()).unwrap_or_default();
            NSString::from_str(&text)
        }

        #[unsafe(method(viewDidChangeBackingProperties))]
        fn backing_changed(&self) {
            let wid = self.wid();
            with_app_or_later(move |a| a.relayout(&wid));
        }
    }

    unsafe impl NSObjectProtocol for TermView {}

    unsafe impl NSTextInputClient for TermView {
        #[unsafe(method(insertText:replacementRange:))]
        fn insert_text(&self, string: &AnyObject, _range: NSRange) {
            let text = any_to_string(string);
            self.ivars().marked.borrow_mut().clear();
            self.ivars().ime_acted.set(true);
            let wid = self.wid();
            with_app(|a| {
                a.set_preedit(&wid, "");
                a.insert_text(&wid, &text);
            });
        }

        #[unsafe(method(doCommandBySelector:))]
        fn do_command(&self, _sel: Sel) {
            // The IME didn't want the key: encode it ourselves.
            let ev = self.ivars().last_event.borrow().clone();
            if let Some(ev) = ev {
                let (key, mods) = translate(&ev);
                let wid = self.wid();
                with_app(|a| a.encode_and_send(&wid, &key, mods));
            }
        }

        #[unsafe(method(setMarkedText:selectedRange:replacementRange:))]
        fn set_marked_text(&self, string: &AnyObject, _sel: NSRange, _repl: NSRange) {
            let text = any_to_string(string);
            *self.ivars().marked.borrow_mut() = text.clone();
            self.ivars().ime_acted.set(true);
            let wid = self.wid();
            with_app(|a| a.set_preedit(&wid, &text));
        }

        #[unsafe(method(unmarkText))]
        fn unmark_text(&self) {
            self.ivars().marked.borrow_mut().clear();
            let wid = self.wid();
            with_app(|a| a.set_preedit(&wid, ""));
        }

        #[unsafe(method(selectedRange))]
        fn selected_range(&self) -> NSRange {
            NSRange::new(NSNotFound as NSUInteger, 0)
        }

        #[unsafe(method(markedRange))]
        fn marked_range(&self) -> NSRange {
            let n = self.ivars().marked.borrow().encode_utf16().count();
            if n == 0 { NSRange::new(NSNotFound as NSUInteger, 0) } else { NSRange::new(0, n) }
        }

        #[unsafe(method(hasMarkedText))]
        fn has_marked_text(&self) -> bool {
            !self.ivars().marked.borrow().is_empty()
        }

        #[unsafe(method_id(attributedSubstringForProposedRange:actualRange:))]
        fn attributed_substring(&self, _range: NSRange, _actual: *mut NSRange) -> Option<Retained<NSAttributedString>> {
            None
        }

        #[unsafe(method_id(validAttributesForMarkedText))]
        fn valid_attributes(&self) -> Retained<NSArray<NSAttributedStringKey>> {
            NSArray::new()
        }

        #[unsafe(method(firstRectForCharacterRange:actualRange:))]
        fn first_rect(&self, _range: NSRange, _actual: *mut NSRange) -> NSRect {
            // The cursor cell, in screen coordinates, so candidate windows
            // (한자, 変換) open right there.
            let wid = self.wid();
            let r = with_app(|a| a.win(&wid).map(|w| w.hits.ime)).flatten().unwrap_or([0.0; 4]);
            let s = self.scale();
            let local = NSRect::new(NSPoint::new(r[0] as f64 / s, (r[1] + r[3]) as f64 / s), NSSize::new(r[2] as f64 / s, r[3] as f64 / s));
            let in_window = self.convertRect_toView(local, None);
            match self.window() {
                Some(w) => w.convertRectToScreen(in_window),
                None => in_window,
            }
        }

        #[unsafe(method(characterIndexForPoint:))]
        fn char_index(&self, _p: NSPoint) -> NSUInteger {
            0
        }
    }

    unsafe impl NSDraggingDestination for TermView {
        #[unsafe(method(draggingEntered:))]
        fn dragging_entered(&self, info: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
            let file = info.draggingPasteboard().availableTypeFromArray(&NSArray::from_slice(&[unsafe { NSPasteboardTypeFileURL }])).is_some();
            self.drag_over(file);
            NSDragOperation::Copy
        }

        #[unsafe(method(draggingExited:))]
        fn dragging_exited(&self, _info: Option<&ProtocolObject<dyn NSDraggingInfo>>) {
            self.drag_over(false);
        }

        #[unsafe(method(performDragOperation:))]
        fn perform_drag(&self, info: &ProtocolObject<dyn NSDraggingInfo>) -> bool {
            let pb = info.draggingPasteboard();
            let items = crate::platform::pasteboard_items(&pb);
            let wid = self.wid();
            let text = unsafe { pb.stringForType(NSPasteboardTypeString) }.map(|t| t.to_string());
            self.drag_over(false);
            with_app(|a| {
                let paths: Vec<PathBuf> = items.iter().filter_map(|i| i.get("path").as_str()).map(PathBuf::from).collect();
                if !paths.is_empty() && a.win(&wid).is_some_and(|w| w.on_settings()) {
                    a.drop_on_settings(&paths);
                } else if items.is_empty() {
                    if let Some(t) = &text {
                        a.drop_text(&wid, t);
                    }
                } else if let Some(sid) = a.win(&wid).and_then(|w| w.active_session()).map(String::from) {
                    a.drop_items(&sid, Json::Arr(items.clone()), "drop");
                }
            });
            !items.is_empty() || text.is_some()
        }
    }
);

impl TermView {
    fn new(mtm: MainThreadMarker, id: &str) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(ViewIvars {
            window_id: RefCell::new(id.to_string()),
            marked: RefCell::new(String::new()),
            last_event: RefCell::new(None),
            ime_acted: Cell::new(false),
            taken: Cell::new(false),
            redelivering: Cell::new(false),
            tips: RefCell::new(Vec::new()),
        });
        unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] }
    }

    fn wid(&self) -> String {
        self.ivars().window_id.borrow().clone()
    }

    fn scale(&self) -> f64 {
        self.window().map(|w| w.backingScaleFactor()).unwrap_or(2.0)
    }

    fn point_px(&self, e: &NSEvent) -> (f32, f32) {
        let p = self.convertPoint_fromView(e.locationInWindow(), None);
        let s = self.scale();
        ((p.x * s) as f32, (p.y * s) as f32)
    }

    fn on_key_down(&self, event: &NSEvent) {
        // What this sends, through the input method too, it typed.
        let press = crate::keystroke::Press { code: event.keyCode(), flags: event.modifierFlags().bits() as u64 };
        with_app(|a| a.pressed = Some(press));
        self.key_pressed(event);
        with_app(|a| a.pressed = None);
    }

    fn key_pressed(&self, event: &NSEvent) {
        *self.ivars().last_event.borrow_mut() = Some(event.retain());
        let (key, mods) = translate(event);
        let has_marked = !self.ivars().marked.borrow().is_empty();
        let wid = self.wid();
        let handled = with_app(|a| a.key_down(&wid, key, mods, has_marked)).unwrap_or(true);
        self.choose_themes();
        if handled {
            return;
        }
        // Let the input method see it (한글 composition, かな漢字変換, JIS Korean…).
        self.ivars().ime_acted.set(false);
        let arr = NSArray::from_retained_slice(&[event.retain()]);
        self.interpretKeyEvents(&arr);
    }

    fn on_mouse(&self, event: &NSEvent, btn: MouseButton, action: MouseAction) {
        let (x, y) = self.point_px(event);
        let wid = self.wid();
        let mods = mods_of(event.modifierFlags());
        let clicks = if action == MouseAction::Press { event.clickCount() } else { 0 };
        if action == MouseAction::Press {
            // A question that is up takes the click if it is on it; one
            // anywhere else answers it with keep and goes on as usual.
            let taken = with_app(|a| {
                a.chord_input();
                a.confirm_click(&wid, x, y, btn == MouseButton::Left, clicks)
            });
            self.ivars().taken.set(taken == Some(true));
            if taken == Some(true) {
                quit_if_requested();
                return;
            }
        } else if btn != MouseButton::None && self.ivars().taken.get() {
            // The rest of a click the question took: not for what is under it.
            return;
        }
        let screen = NSEvent::mouseLocation();
        let view = self.retain();
        with_app(|a| mouse(a, &wid, x, y, btn, action, clicks, mods, (screen.x, screen.y), event, &view));
        // A right-clicked tab's menu runs its own event loop, and its items
        // need the app: it opens only now that the app is not borrowed.
        let asked = with_app(|a| a.tab_menu.take().and_then(|tid| a.tab_place(&tid).map(|(index, count)| (tid, index, count)))).flatten();
        if let Some((tid, index, count)) = asked {
            if let Some(menu) = tab_menu(&tid, index, count) {
                // Positioned by hand: a context menu on a view that takes
                // text gets the system's own items (AutoFill) appended. It
                // opens just below the pointer, so letting go of the button
                // right away doesn't land on `close`.
                let at = self.convertPoint_fromView(event.locationInWindow(), None);
                menu.popUpMenuPositioningItem_atLocation_inView(None, NSPoint::new(at.x + 2.0, at.y + 8.0), Some(self));
            }
        }
        self.choose_themes();
    }

    /// A file is over the window (or no longer): the settings page shows
    /// where it would go.
    fn drag_over(&self, file: bool) {
        let wid = self.wid();
        with_app(|a| {
            a.settings_ui.drag = file;
            if let Some(w) = a.win(&wid).filter(|w| w.on_settings()) {
                w.dirty = true;
            }
        });
    }

    /// `import a file…` was asked for on the settings page: macOS's own
    /// panel, on this window. Like a tab's menu it comes up only now that
    /// the app is not borrowed.
    fn choose_themes(&self) {
        if with_app(|a| std::mem::take(&mut a.import_asked)) != Some(true) {
            return;
        }
        let Some(window) = self.window() else { return };
        let panel = NSOpenPanel::openPanel(mtm());
        panel.setAllowsMultipleSelection(true);
        panel.setMessage(Some(&NSString::from_str("Choose zenteru themes (.json)")));
        panel.setPrompt(Some(&NSString::from_str("Import")));
        #[allow(deprecated)]
        panel.setAllowedFileTypes(Some(&NSArray::from_retained_slice(&[NSString::from_str("json")])));
        let chosen = panel.clone();
        let done = RcBlock::new(move |answer: NSModalResponse| {
            if answer == NSModalResponseOK {
                let paths: Vec<PathBuf> = chosen.URLs().iter().filter_map(|u| u.path()).map(|p| PathBuf::from(p.to_string())).collect();
                with_app_or_later(move |a| a.import_themes(&paths));
            }
        });
        panel.beginSheetModalForWindow_completionHandler(&window, &done);
    }
}

fn any_to_string(obj: &AnyObject) -> String {
    if let Some(s) = obj.downcast_ref::<NSString>() {
        return s.to_string();
    }
    if let Some(a) = obj.downcast_ref::<NSAttributedString>() {
        return a.string().to_string();
    }
    String::new()
}

fn mods_of(f: NSEventModifierFlags) -> Mods {
    Mods {
        shift: f.contains(NSEventModifierFlags::Shift),
        ctrl: f.contains(NSEventModifierFlags::Control),
        alt: f.contains(NSEventModifierFlags::Option),
        cmd: f.contains(NSEventModifierFlags::Command),
    }
}

/// The key of a shortcut: what it types without its modifiers, ⇧ excepted.
/// Under a layout that isn't Latin (2-Set Korean types ㅂ for ⌘Q) it is what
/// the key types with ⌘ held, which is how menus read it.
fn shortcut_text(e: &NSEvent) -> String {
    let s = e.charactersIgnoringModifiers().map(|s| s.to_string()).unwrap_or_default();
    if s.is_ascii() {
        return s;
    }
    let latin = e.charactersByApplyingModifiers(NSEventModifierFlags::Command).map(|s| s.to_string()).filter(|l| !l.is_empty() && l.is_ascii());
    match latin {
        Some(l) if e.modifierFlags().contains(NSEventModifierFlags::Shift) => l.to_uppercase(),
        Some(l) => l,
        None => s,
    }
}

/// NSEvent → (Key, Mods).
pub fn translate(e: &NSEvent) -> (Key, Mods) {
    let mods = mods_of(e.modifierFlags());
    let key = match e.keyCode() {
        36 | 76 => Key::Enter,
        48 => Key::Tab,
        51 => Key::Backspace,
        53 => Key::Escape,
        117 => Key::Delete,
        123 => Key::Left,
        124 => Key::Right,
        125 => Key::Down,
        126 => Key::Up,
        115 => Key::Home,
        119 => Key::End,
        116 => Key::PageUp,
        121 => Key::PageDown,
        114 => Key::Insert,
        122 => Key::F(1),
        120 => Key::F(2),
        99 => Key::F(3),
        118 => Key::F(4),
        96 => Key::F(5),
        97 => Key::F(6),
        98 => Key::F(7),
        100 => Key::F(8),
        101 => Key::F(9),
        109 => Key::F(10),
        103 => Key::F(11),
        111 => Key::F(12),
        105 => Key::F(13),
        107 => Key::F(14),
        113 => Key::F(15),
        106 => Key::F(16),
        64 => Key::F(17),
        79 => Key::F(18),
        80 => Key::F(19),
        90 => Key::F(20),
        _ if mods.ctrl || mods.cmd => Key::Text(shortcut_text(e)),
        _ => Key::Text(e.characters().map(|s| s.to_string()).unwrap_or_default()),
    };
    (key, mods)
}

// ---------------------------------------------------------------------
// Mouse: tab bar, panel and terminal
// ---------------------------------------------------------------------

fn inside(r: [f32; 4], x: f32, y: f32) -> bool {
    x >= r[0] && x < r[0] + r[2] && y >= r[1] && y < r[1] + r[3]
}

#[allow(clippy::too_many_arguments)]
fn mouse(a: &mut App, wid: &str, x: f32, y: f32, btn: MouseButton, action: MouseAction, clicks: isize, mods: Mods, screen: (f64, f64), event: &NSEvent, view: &TermView) {
    let Some(wi) = a.win_index(wid) else { return };
    let l = a.windows[wi].layout.clone();
    let s = l.scale as f32;

    // An in-progress tab drag owns the mouse.
    if a.windows[wi].drag.is_some() && btn != MouseButton::None {
        tab_drag(a, wid, x, y, action, screen);
        return;
    }

    if action == MouseAction::Motion && btn == MouseButton::None {
        // Hover state for the tab bar.
        let hover = if y < l.tabbar_h { a.windows[wi].hits.tabs.iter().find(|(_, tx, tw)| x >= *tx && x < tx + tw).map(|t| t.0.clone()) } else { None };
        if hover != a.windows[wi].hover_tab {
            a.windows[wi].hover_tab = hover;
            a.windows[wi].dirty = true;
        }
        if y >= l.tabbar_h && x < l.panel_x {
            a.terminal_mouse(wid, x, y, btn, action, clicks, mods);
        }
        return;
    }

    if y < l.tabbar_h && action == MouseAction::Press {
        let hits = a.windows[wi].hits.clone();
        let on_tab = hits.tabs.iter().find(|(_, tx, tw)| x >= *tx && x < tx + tw);
        // Right-click (or ⌃-click) a tab, its × included: the tab's menu.
        // The view pops it up once this borrow of the app ends.
        if let Some((tid, ..)) = on_tab.filter(|_| btn == MouseButton::Right || (btn == MouseButton::Left && mods.ctrl)) {
            a.tab_menu = Some(tid.clone());
            return;
        }
        if let Some((tid, ..)) = hits.close.iter().find(|(_, cx, cy, cw, chh)| inside([*cx, *cy, *cw, *chh], x, y)) {
            if btn == MouseButton::Left {
                a.close_tab_or_ask(tid);
            }
            return;
        }
        if let Some((tid, tx, _)) = on_tab {
            if btn == MouseButton::Middle {
                a.close_tab_or_ask(tid);
                return;
            }
            a.activate_tab(tid);
            a.windows[wi].drag = Some(TabDrag {
                tab_id: tid.clone(),
                grab_dx: x - tx,
                start_x: x,
                mouse_x: x,
                moved: false,
                detached: false,
                last_screen: screen,
            });
            return;
        }
        let (nx, ny, nw, nh) = hits.new_tab;
        if inside([nx, ny, nw, nh], x, y) {
            a.new_tab(wid, None, None, None);
            return;
        }
        if inside(hits.commands, x, y) {
            a.toggle_commands(wid);
            return;
        }
        if inside(hits.settings, x, y) {
            a.open_settings(wid);
            return;
        }
        // Empty bar: move the window; double click zooms.
        if clicks == 2 {
            // System Settings → Desktop & Dock → "Double-click a window's title bar to".
            let pref = NSUserDefaults::standardUserDefaults().stringForKey(&NSString::from_str("AppleActionOnDoubleClick")).map(|s| s.to_string());
            match pref.as_deref() {
                Some("Minimize") => a.windows[wi].handle.window.miniaturize(None),
                Some("None") => {}
                _ => a.windows[wi].handle.window.zoom(None),
            }
        } else {
            begin_window_move(&a.windows[wi].handle.window);
            a.windows[wi].handle.window.performWindowDragWithEvent(event);
        }
        return;
    }

    // The command palette takes presses while it is open: a row runs, the
    // rest of the panel does nothing, anywhere else closes it.
    if a.windows[wi].palette.is_some() && action == MouseAction::Press {
        let row = a.windows[wi].hits.palette_rows.iter().find(|(_, r)| inside(*r, x, y)).map(|(i, _)| *i);
        match row {
            Some(i) if btn == MouseButton::Left => a.commands_click(wid, i),
            _ if inside(a.windows[wi].hits.palette, x, y) => {}
            _ => {
                a.windows[wi].palette = None;
                a.windows[wi].dirty = true;
            }
        }
        return;
    }

    // Resizing the side panel by its left edge.
    if let Some((x0, w0)) = a.windows[wi].panel_resize {
        match action {
            MouseAction::Motion => {
                let w = w0 + ((x0 - x) / s) as f64;
                a.panel_width_pt = w.max(crate::app::PANEL_MIN_PT);
                a.relayout(wid);
            }
            MouseAction::Release => {
                a.windows[wi].panel_resize = None;
                let w = a.panel_width_pt;
                a.set_panel_width(w);
            }
            MouseAction::Press => {}
        }
        return;
    }
    if l.panel_w > 0.0 && btn == MouseButton::Left && action == MouseAction::Press && inside(a.windows[wi].hits.panel_edge, x, y) {
        a.windows[wi].panel_resize = Some((x, a.panel_width_pt));
        a.windows[wi].dirty = true;
        return;
    }
    if btn == MouseButton::None && action == MouseAction::Motion {
        let over = l.panel_w > 0.0 && inside(a.windows[wi].hits.panel_edge, x, y);
        if over != a.windows[wi].edge_hover {
            a.windows[wi].edge_hover = over;
            a.windows[wi].dirty = true;
            if over {
                #[allow(deprecated)]
                NSCursor::resizeLeftRightCursor().set();
            } else {
                NSCursor::arrowCursor().set();
            }
        }
    }
    // A selection drag that started in the panel input keeps going even if
    // the pointer leaves the box.
    if a.windows[wi].panel_drag && btn == MouseButton::Left {
        a.panel_input_mouse(wid, x, y, action, clicks, mods.shift);
        return;
    }
    // Side panel.
    if l.panel_w > 0.0 && x >= l.panel_x {
        if action != MouseAction::Press {
            return;
        }
        let hits = a.windows[wi].hits.clone();
        if let Some((pid, pad, all, _)) = hits.pad_buttons.iter().find(|(_, _, _, r)| inside(*r, x, y)) {
            let (pid, pad, all) = (pid.clone(), *pad, *all);
            a.pad_append(wid, &pid, pad, all);
            return;
        }
        if btn == MouseButton::Left && (inside(hits.panel_input, x, y) || hits.pads.iter().any(|h| inside(h.rect, x, y))) {
            a.panel_input_mouse(wid, x, y, action, clicks, mods.shift);
            return;
        }
        if inside(hits.panel_close, x, y) {
            a.close_panel_ui(wid);
            return;
        }
        if let Some((pid, mid, aid, _)) = hits.actions.iter().find(|(_, _, _, r)| inside(*r, x, y)) {
            let (pid, mid, aid) = (pid.clone(), *mid, aid.clone());
            a.panel_action(&pid, mid, &aid);
            return;
        }
        if let Some((pid, mode, _)) = hits.modes.iter().find(|(_, _, r)| inside(*r, x, y)) {
            let (pid, mode) = (pid.clone(), mode.clone());
            a.panel_mode(&pid, &mode);
        }
        a.windows[wi].focus = Focus::Panel;
        a.windows[wi].dirty = true;
        let _ = (s, view);
        return;
    }

    // Completion menu clicks are handled as accept on the selected item.
    a.terminal_mouse(wid, x, y, btn, action, clicks, mods);
}

fn tab_drag(a: &mut App, wid: &str, x: f32, y: f32, action: MouseAction, screen: (f64, f64)) {
    let Some(wi) = a.win_index(wid) else { return };
    let l = a.windows[wi].layout.clone();
    let s = l.scale as f32;
    let n_tabs = a.windows[wi].tabs.len();
    let Some(mut d) = a.windows[wi].drag.clone() else { return };
    match action {
        MouseAction::Motion => {
            if (x - d.start_x).abs() > 4.0 * s || (y - l.tabbar_h / 2.0).abs() > l.tabbar_h {
                d.moved = true;
            }
            d.mouse_x = x;
            let out = y < -24.0 * s || y > l.tabbar_h + 36.0 * s;
            if n_tabs == 1 && d.moved {
                // The only tab: drag the whole window, like Chrome.
                let f = a.windows[wi].handle.window.frame();
                let (dx, dy) = (screen.0 - d.last_screen.0, screen.1 - d.last_screen.1);
                a.windows[wi].handle.window.setFrameOrigin(NSPoint::new(f.origin.x + dx, f.origin.y + dy));
                d.detached = true;
            } else {
                d.detached = out;
                if !out && d.moved {
                    // Live reorder.
                    let tab_w = a.windows[wi].hits.tabs.first().map(|t| t.2).unwrap_or(100.0);
                    let start = a.windows[wi].hits.tabs.first().map(|t| t.1).unwrap_or(0.0);
                    let idx = (((x - d.grab_dx + tab_w / 2.0) - start) / tab_w).floor().clamp(0.0, (n_tabs - 1) as f32) as usize;
                    let cur = a.windows[wi].tabs.iter().position(|t| t.id == d.tab_id);
                    if cur.is_some_and(|c| c != idx) {
                        a.move_tab(&d.tab_id, Some(wid), idx, None);
                    }
                }
            }
            d.last_screen = screen;
            if let Some(wi) = a.win_index(wid) {
                a.windows[wi].drag = Some(d);
                a.windows[wi].dirty = true;
            }
        }
        MouseAction::Release => {
            a.windows[wi].drag = None;
            a.windows[wi].dirty = true;
            if !d.detached {
                return;
            }
            // Over another window's tab bar? Merge into it.
            let target = a.windows.iter().filter(|w| w.id != wid).find_map(|w| {
                let (fx, fy, fw, fh) = w.handle.frame();
                let bar = w.layout.tabbar_h as f64 / w.layout.scale.max(1.0);
                let in_bar = screen.0 >= fx && screen.0 <= fx + fw && screen.1 <= fy + fh && screen.1 >= fy + fh - bar - 12.0;
                in_bar.then(|| {
                    let local_x = ((screen.0 - fx) * w.layout.scale) as f32;
                    let idx = w.hits.tabs.iter().position(|(_, tx, tw)| local_x < tx + tw / 2.0).unwrap_or(w.tabs.len());
                    (w.id.clone(), idx)
                })
            });
            match target {
                Some((tw, idx)) => a.move_tab(&d.tab_id, Some(&tw), idx, None),
                None if n_tabs > 1 => {
                    let gx = d.grab_dx as f64 / l.scale;
                    a.move_tab(&d.tab_id, None, 0, Some((screen.0 - gx - crate::app::TRAFFIC_LIGHTS_PT, screen.1 + 16.0)))
                }
                None => {}
            }
        }
        MouseAction::Press => {}
    }
}

// ---------------------------------------------------------------------
// Window delegate
// ---------------------------------------------------------------------

pub struct WinIvars {
    window_id: String,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "ZenteruWinDelegate"]
    #[ivars = WinIvars]
    pub struct WinDelegate;

    unsafe impl NSObjectProtocol for WinDelegate {}

    unsafe impl NSWindowDelegate for WinDelegate {
        #[unsafe(method(windowDidResize:))]
        fn did_resize(&self, n: &NSNotification) {
            ring_of(n);
            let id = self.ivars().window_id.clone();
            with_app_or_later(move |a| {
                a.relayout(&id);
                crate::ui::draw(a, &id);
            });
        }

        #[unsafe(method(windowDidMove:))]
        fn did_move(&self, n: &NSNotification) {
            ring_of(n);
            self.stirred();
        }

        // Shown again (another Space, unminimised, uncovered) or hidden.
        #[unsafe(method(windowDidChangeOcclusionState:))]
        fn did_change_occlusion(&self, _n: &NSNotification) {
            self.stirred();
        }

        #[unsafe(method(windowDidEnterFullScreen:))]
        fn did_enter_full_screen(&self, n: &NSNotification) {
            ring_of(n);
        }

        #[unsafe(method(windowDidExitFullScreen:))]
        fn did_exit_full_screen(&self, n: &NSNotification) {
            ring_of(n);
        }

        #[unsafe(method(windowDidBecomeKey:))]
        fn did_become_key(&self, _n: &NSNotification) {
            let id = self.ivars().window_id.clone();
            with_app_or_later(move |a| {
                a.key_window = Some(id.clone());
                if let Some(w) = a.win(&id) {
                    w.dirty = true;
                }
                a.themes_stirred(&id);
                a.focus_event(&id, true);
            });
        }

        #[unsafe(method(windowDidResignKey:))]
        fn did_resign_key(&self, _n: &NSNotification) {
            let id = self.ivars().window_id.clone();
            with_app_or_later(move |a| {
                a.chord_reset();
                if let Some(w) = a.win(&id) {
                    w.dirty = true;
                }
                a.focus_event(&id, false);
            });
        }

        #[unsafe(method(windowDidChangeBackingProperties:))]
        fn did_change_backing(&self, _n: &NSNotification) {
            let id = self.ivars().window_id.clone();
            with_app_or_later(move |a| a.relayout(&id));
        }

        #[unsafe(method(windowShouldClose:))]
        fn should_close(&self, _sender: &NSWindow) -> bool {
            let id = self.ivars().window_id.clone();
            with_app(|a| a.close_window_or_ask(&id));
            false
        }
    }
);

/// Sync the ring of the window a notification is about.
fn ring_of(n: &NSNotification) {
    if let Some(w) = n.object().and_then(|o| o.downcast::<NSWindow>().ok()) {
        sync_ring(&w);
    }
}

impl WinDelegate {
    /// What is behind the window may be something else now.
    fn stirred(&self) {
        let id = self.ivars().window_id.clone();
        with_app_or_later(move |a| a.backdrop_stirred(&id));
    }

    fn new(mtm: MainThreadMarker, id: &str) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(WinIvars { window_id: id.to_string() });
        unsafe { msg_send![super(this), init] }
    }
}

// ---------------------------------------------------------------------
// Application delegate, menus
// ---------------------------------------------------------------------

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "ZenteruAppDelegate"]
    pub struct AppDelegate;

    unsafe impl NSObjectProtocol for AppDelegate {}

    unsafe impl NSApplicationDelegate for AppDelegate {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn did_finish(&self, _n: &NSNotification) {
            build_menu(self);
            let pending = PENDING_OPEN.with(|p| std::mem::take(&mut *p.borrow_mut()));
            with_app(|a| {
                a.start_plugins();
                if pending.is_empty() {
                    a.new_window(None, None, None);
                } else {
                    // Opened with files: those are the first window.
                    a.open_paths(None, &pending);
                }
            });
            LAUNCHED.with(|l| l.set(true));
            install_close_monitor();
            start_loop();
            let app = NSApplication::sharedApplication(mtm());
            #[allow(deprecated)]
            app.activateIgnoringOtherApps(true);
        }

        /// Finder, `open FILE` and `zenteru FILE`: scripts run in a new tab,
        /// folders open a shell there.
        #[unsafe(method(application:openURLs:))]
        fn open_urls(&self, _app: &NSApplication, urls: &NSArray<NSURL>) {
            let paths: Vec<std::path::PathBuf> = urls.iter().filter_map(|u| u.path()).map(|p| std::path::PathBuf::from(p.to_string())).collect();
            if !LAUNCHED.with(Cell::get) {
                PENDING_OPEN.with(|p| p.borrow_mut().extend(paths));
                return;
            }
            let wid = key_window_id();
            with_app_or_later(move |a| a.open_paths(wid.as_deref(), &paths));
        }

        #[unsafe(method(applicationShouldTerminateAfterLastWindowClosed:))]
        fn last_window(&self, _app: &NSApplication) -> bool {
            true
        }

        #[unsafe(method(applicationWillTerminate:))]
        fn will_terminate(&self, _n: &NSNotification) {
            with_app(|a| a.shutdown());
        }

        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn reopen(&self, _app: &NSApplication, visible: bool) -> bool {
            if !visible {
                with_app(|a| {
                    a.new_window(None, None, None);
                });
            }
            true
        }
    }

    impl AppDelegate {
        #[unsafe(method(builtin:))]
        fn builtin(&self, sender: &NSMenuItem) {
            let name = sender.representedObject().and_then(|o| o.downcast::<NSString>().ok()).map(|s| s.to_string()).unwrap_or_default();
            let wid = key_window_id();
            with_app(|a| match wid {
                Some(w) => a.builtin(&w, &name),
                None if name == "new_window" || name == "new_tab" => {
                    a.new_window(None, None, None);
                }
                None => {}
            });
        }

        #[unsafe(method(pluginCommand:))]
        fn plugin_command(&self, sender: &NSMenuItem) {
            let handler = sender.representedObject().and_then(|o| o.downcast::<NSString>().ok()).map(|s| s.to_string()).unwrap_or_default();
            if let Some(w) = key_window_id() {
                with_app(|a| a.invoke_command(&w, &handler));
            }
        }

        // An item of a tab's menu: "<what to close> <tab id>" (see `tab_menu`).
        #[unsafe(method(tabMenu:))]
        fn tab_menu_item(&self, sender: &NSMenuItem) {
            let what = sender.representedObject().and_then(|o| o.downcast::<NSString>().ok()).map(|s| s.to_string()).unwrap_or_default();
            if let Some((op, tid)) = what.split_once(' ') {
                with_app_or_later({
                    let (op, tid) = (op.to_string(), tid.to_string());
                    move |a| a.tab_menu_action(&op, &tid)
                });
            }
        }
    }
);

// ---------------------------------------------------------------------
// The main loop
// ---------------------------------------------------------------------
//
// Nothing runs on a clock while nothing happens. `App::tick` runs when
// there is work for it (`App::due`), and that is looked for whenever
// something could have made some: each time the run loop comes round (an
// observer: every event handled on this thread), when a reader thread or
// an API connection wakes the run loop (`wake`, `wake_service`), and when
// the one timer fires, which is always set to the next thing due by the
// clock. Ticks keep a frame's time apart and each window is drawn no more
// often than its display shows frames, so a flood costs one tick and one
// frame per refresh and nothing waits in nextDrawable. Work that has only
// just turned up waits `COALESCE` before its tick, for the rest of it: a
// key's echo, the other chunks of a repaint.

/// How long newly found work waits for the tick that does it.
const COALESCE: Duration = Duration::from_millis(2);

/// A connection or a job's thread left something for `App::service`.
static SERVICE: AtomicBool = AtomicBool::new(false);

thread_local! {
    static TIMER: RefCell<Option<CFRetained<CFRunLoopTimer>>> = const { RefCell::new(None) };
    /// What the timer is set to (it isn't set again to the same).
    static ARMED: Cell<Option<Instant>> = const { Cell::new(None) };
    /// Since when work has been waiting for its tick.
    static WAITING: Cell<Option<Instant>> = const { Cell::new(None) };
    /// `pump` is running: a tick's alert spins the run loop inside it.
    static PUMPING: Cell<bool> = const { Cell::new(false) };
}

/// Have the main loop look for work. Callable from any thread.
pub fn wake() {
    if let Some(rl) = CFRunLoop::main() {
        rl.wake_up();
    }
}

/// The same, for what `App::service` handles at once: an API request, a
/// finished background job.
pub fn wake_service() {
    SERVICE.store(true, Ordering::Release);
    wake();
}

fn start_loop() {
    unsafe extern "C-unwind" fn observed(_: *mut CFRunLoopObserver, _: CFRunLoopActivity, _: *mut std::ffi::c_void) {
        pump();
    }
    unsafe extern "C-unwind" fn fired(_: *mut CFRunLoopTimer, _: *mut std::ffi::c_void) {
        ARMED.set(None);
        pump();
    }
    let Some(rl) = CFRunLoop::main() else { return };
    let modes = unsafe { kCFRunLoopCommonModes };
    // Before sources as well as before waiting: a stream of events can
    // keep the run loop from ever getting as far as waiting.
    let when = CFRunLoopActivity::BeforeSources.0 | CFRunLoopActivity::BeforeWaiting.0;
    let observer = unsafe { CFRunLoopObserver::new(None, when, true, 0, Some(observed), std::ptr::null_mut()) };
    rl.add_observer(observer.as_deref(), modes);
    // One timer, moved from deadline to deadline; left alone it never fires.
    let never = 1e10;
    let timer = unsafe { CFRunLoopTimer::new(None, CFAbsoluteTimeGetCurrent() + never, never, 0, 0, Some(fired), std::ptr::null_mut()) };
    rl.add_timer(timer.as_deref(), modes);
    TIMER.with(|t| *t.borrow_mut() = timer);
    // The observer lives as long as the app.
    std::mem::forget(observer);
}

/// Set the timer to fire at `at`.
fn arm(at: Instant) {
    if ARMED.replace(Some(at)) == Some(at) {
        return;
    }
    let wait = at.saturating_duration_since(Instant::now()).as_secs_f64();
    TIMER.with(|t| {
        if let Some(t) = t.borrow().as_ref() {
            t.set_next_fire_date(CFAbsoluteTimeGetCurrent() + wait);
        }
    });
}

/// Look for work: do what is due, and set the timer for what comes next.
fn pump() {
    if PUMPING.replace(true) {
        return;
    }
    pump_once();
    PUMPING.set(false);
}

fn pump_once() {
    if SERVICE.swap(false, Ordering::AcqRel) && with_app(|a| a.service()).is_none() {
        // The app is busy (re-entered from one of its own calls): later.
        SERVICE.store(true, Ordering::Release);
        return;
    }
    let mut ticked = false;
    loop {
        let now = Instant::now();
        let deferred = DEFERRED.with(|d| !d.borrow().is_empty());
        let Some(due) = with_app(|a| a.due(now)) else { return };
        let ready = match due {
            Due::Work(at) => at,
            Due::Later(_) if deferred => now,
            Due::Later(at) => {
                WAITING.set(None);
                arm(at);
                return;
            }
        };
        let since = WAITING.get().unwrap_or(now);
        WAITING.set(Some(since));
        let at = ready.max(since + COALESCE);
        if ticked || now < at {
            arm(at);
            return;
        }
        WAITING.set(None);
        tick();
        ticked = true;
    }
}

fn tick() {
    with_app(|a| {
        run_deferred(a);
        a.tick();
        if a.windows.is_empty() && a.quit_when_empty() {
            NSApplication::sharedApplication(mtm()).terminate(None);
        }
    });
    quit_if_requested();
}

/// Plain ⌘W / ⌘Q (no ⇧, ⌃ or ⌥): which close it is.
fn close_kind(e: &NSEvent) -> Option<crate::close_guard::Kind> {
    use crate::close_guard::Kind;
    let f = e.modifierFlags();
    let others = NSEventModifierFlags::Shift | NSEventModifierFlags::Control | NSEventModifierFlags::Option;
    if !f.contains(NSEventModifierFlags::Command) || f.intersects(others) {
        return None;
    }
    match shortcut_text(e).to_lowercase().as_str() {
        "w" => Some(Kind::Tab),
        "q" => Some(Kind::Quit),
        _ => None,
    }
}

/// ⌘W / ⌘Q on a timer (src/close_guard.rs). A local monitor sees every key
/// press before any window, view or menu does, so the menu's ⌘W / ⌘Q never
/// get them. Any other key while a countdown runs calls it off and is spent.
fn install_close_monitor() {
    let block = block2::RcBlock::new(|event: std::ptr::NonNull<NSEvent>| -> *mut NSEvent {
        let e = unsafe { event.as_ref() };
        if let Some(kind) = close_kind(e) {
            let wid = e.window(mtm()).and_then(|w| window_id_of(&w)).or_else(key_window_id);
            if let Some(wid) = wid {
                let flags = e.modifierFlags().bits() as u64;
                let repeat = e.isARepeat();
                with_app(|a| a.close_key(&wid, kind, flags, repeat));
                quit_if_requested();
                return std::ptr::null_mut();
            }
        } else if with_app(|a| a.close_cancel()) == Some(true) {
            return std::ptr::null_mut();
        }
        event.as_ptr()
    });
    let monitor = unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(objc2_app_kit::NSEventMask::KeyDown, &block) };
    // Lives as long as the app.
    std::mem::forget(monitor);
}

fn window_id_of(win: &NSWindow) -> Option<String> {
    with_app(|a| a.windows.iter().find(|w| std::ptr::eq(Retained::as_ptr(&w.handle.window), win)).map(|w| w.id.clone())).flatten()
}

/// ⌘Q decided to quit: terminate outside the app borrow, so
/// applicationWillTerminate: can still shut the app down.
fn quit_if_requested() {
    if with_app(|a| std::mem::take(&mut a.quit_requested)) == Some(true) {
        NSApplication::sharedApplication(mtm()).terminate(None);
    }
}

fn key_window_id() -> Option<String> {
    let app = NSApplication::sharedApplication(mtm());
    let key = app.keyWindow()?;
    with_app(|a| a.windows.iter().find(|w| Retained::as_ptr(&w.handle.window) == Retained::as_ptr(&key)).map(|w| w.id.clone())).flatten()
}

fn item(title: &str, action: Option<Sel>, key: &str, mods: NSEventModifierFlags, target: &AppDelegate, repr: Option<&str>) -> Retained<NSMenuItem> {
    let mtm = mtm();
    let it = unsafe { NSMenuItem::initWithTitle_action_keyEquivalent(NSMenuItem::alloc(mtm), &NSString::from_str(title), action, &NSString::from_str(key)) };
    it.setKeyEquivalentModifierMask(mods);
    if action.is_some_and(|a| a == sel!(builtin:) || a == sel!(pluginCommand:) || a == sel!(tabMenu:)) {
        unsafe { it.setTarget(Some(target)) };
    }
    if let Some(r) = repr {
        unsafe { it.setRepresentedObject(Some(&NSString::from_str(r))) };
    }
    it
}

/// A tab's menu (right-click): close it, the tabs to its right or to its
/// left, or all the others. What there is nothing to close for is greyed.
fn tab_menu(tid: &str, index: usize, count: usize) -> Option<Retained<NSMenu>> {
    let d = DELEGATE.with(|d| d.borrow().clone())?;
    let mtm = mtm();
    let menu = NSMenu::new(mtm);
    menu.setAutoenablesItems(false);
    for (title, op, enabled) in crate::app::tab_menu_items(index, count) {
        let it = item(title, Some(sel!(tabMenu:)), "", NSEventModifierFlags::empty(), &d, Some(&format!("{op} {tid}")));
        it.setEnabled(enabled);
        menu.addItem(&it);
        if op == "close" {
            menu.addItem(&NSMenuItem::separatorItem(mtm));
        }
    }
    Some(menu)
}

fn submenu(title: &str, items: Vec<Retained<NSMenuItem>>) -> (Retained<NSMenuItem>, Retained<NSMenu>) {
    let mtm = mtm();
    let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(title));
    for i in items {
        menu.addItem(&i);
    }
    let holder = NSMenuItem::new(mtm);
    holder.setSubmenu(Some(&menu));
    (holder, menu)
}

fn build_menu(d: &AppDelegate) {
    let mtm = mtm();
    let cmd = NSEventModifierFlags::Command;
    let cs = NSEventModifierFlags::Command | NSEventModifierFlags::Shift;
    let b = |t: &str, k: &str, m: NSEventModifierFlags, name: &str| item(t, Some(sel!(builtin:)), k, m, d, Some(name));
    let sep = || NSMenuItem::separatorItem(mtm);
    let main = NSMenu::new(mtm);
    let names = zenteru_text::brand::full_name();
    let (app_item, _) = submenu(
        "zenteru",
        vec![
            item(&format!("about {names}"), Some(sel!(orderFrontStandardAboutPanel:)), "", cmd, d, None),
            sep(),
            b("settings…", ",", cmd, "settings"),
            sep(),
            item("hide zenteru", Some(sel!(hide:)), "h", cmd, d, None),
            item("hide others", Some(sel!(hideOtherApplications:)), "h", NSEventModifierFlags::Command | NSEventModifierFlags::Option, d, None),
            sep(),
            item("quit zenteru", Some(sel!(terminate:)), "q", cmd, d, None),
        ],
    );
    main.addItem(&app_item);
    let (shell, _) = submenu(
        "shell",
        vec![
            b("new tab", "t", cmd, "new_tab"),
            b("new window", "n", cmd, "new_window"),
            sep(),
            b("close tab", "w", cmd, "close_tab"),
        ],
    );
    main.addItem(&shell);
    let (edit, _) = submenu(
        "edit",
        vec![
            b("cut", "x", cmd, "cut"),
            b("copy", "c", cmd, "copy"),
            b("paste", "v", cmd, "paste"),
            b("select all", "a", cmd, "select_all"),
            sep(),
            b("clear scrollback", "k", cmd, "clear"),
        ],
    );
    main.addItem(&edit);
    let (view, _) = submenu(
        "view",
        vec![
            b("bigger", "+", cmd, "bigger"),
            b("bigger", "=", cmd, "bigger"),
            b("smaller", "-", cmd, "smaller"),
            b("actual size", "0", cmd, "reset_font"),
            sep(),
            b("re-render window", "r", cmd, "rerender"),
            sep(),
            b("focus side panel", "`", NSEventModifierFlags::Control, "focus_panel"),
            item("enter full screen", Some(sel!(toggleFullScreen:)), "f", NSEventModifierFlags::Command | NSEventModifierFlags::Control, d, None),
        ],
    );
    main.addItem(&view);
    let mut win_items = vec![
        item("minimize", Some(sel!(performMiniaturize:)), "m", cmd, d, None),
        sep(),
        b("next tab", "]", cs, "next_tab"),
        b("previous tab", "[", cs, "prev_tab"),
        b("next tab", "]", cmd, "next_tab"),
        b("previous tab", "[", cmd, "prev_tab"),
        b("next tab", "\t", NSEventModifierFlags::Control, "next_tab"),
        b("previous tab", "\t", NSEventModifierFlags::Control | NSEventModifierFlags::Shift, "prev_tab"),
        sep(),
    ];
    for i in 1..=9 {
        win_items.push(b(&format!("tab {i}"), &i.to_string(), cmd, &format!("tab_{i}")));
    }
    let (window, wmenu) = submenu("window", win_items);
    main.addItem(&window);
    let (plugins, pmenu) = submenu("plugins", vec![b("commands…", "p", cs, "palette"), sep()]);
    main.addItem(&plugins);
    PLUGIN_MENU.with(|m| *m.borrow_mut() = Some(pmenu));
    let app = NSApplication::sharedApplication(mtm);
    app.setMainMenu(Some(&main));
    app.setWindowsMenu(Some(&wmenu));
}

/// Rebuild the Plugins menu from registered palette commands.
pub fn refresh_plugin_menu() {
    let cmds: Vec<(String, String, Option<String>)> = with_app(|a| {
        a.api
            .as_ref()
            .map(|api| {
                api.registrations("command")
                    .into_iter()
                    .map(|r| (r.handler.clone(), r.params.get("title").as_str().unwrap_or(&r.handler).to_string(), r.params.get("keybinding").as_str().map(String::from)))
                    .collect()
            })
            .unwrap_or_default()
    })
    .unwrap_or_default();
    let Some(d) = DELEGATE.with(|d| d.borrow().clone()) else { return };
    PLUGIN_MENU.with(|m| {
        let Some(menu) = m.borrow().clone() else { return };
        while menu.numberOfItems() > 2 {
            menu.removeItemAtIndex(2);
        }
        for (h, t, kb) in cmds {
            let (key, mods) = kb.as_deref().map(parse_keybinding).unwrap_or((String::new(), NSEventModifierFlags::empty()));
            menu.addItem(&item(&t, Some(sel!(pluginCommand:)), &key, mods, &d, Some(&h)));
        }
    });
}

fn parse_keybinding(kb: &str) -> (String, NSEventModifierFlags) {
    let mut m = NSEventModifierFlags::empty();
    let mut key = String::new();
    for p in kb.to_lowercase().split('+') {
        match p {
            "cmd" | "command" => m |= NSEventModifierFlags::Command,
            "shift" => m |= NSEventModifierFlags::Shift,
            "ctrl" | "control" => m |= NSEventModifierFlags::Control,
            "alt" | "opt" | "option" => m |= NSEventModifierFlags::Option,
            k => key = k.to_string(),
        }
    }
    (key, m)
}

pub fn run(open: Vec<std::path::PathBuf>) {
    let mtm = mtm();
    PENDING_OPEN.with(|p| p.borrow_mut().extend(open));
    APP.with(|a| *a.borrow_mut() = Some(App::new()));
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    // Unbundled (`cargo run`): show the logo in the Dock anyway.
    if crate::platform::app_bundle().is_none() {
        let icns = crate::platform::resources_dir().join("resources/zenteru.icns");
        if let Some(img) = objc2_app_kit::NSImage::initWithContentsOfFile(objc2_app_kit::NSImage::alloc(), &NSString::from_str(&icns.to_string_lossy())) {
            unsafe { app.setApplicationIconImage(Some(&img)) };
        }
    }
    let delegate: Retained<AppDelegate> = unsafe { msg_send![AppDelegate::alloc(mtm), init] };
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    DELEGATE.with(|d| *d.borrow_mut() = Some(delegate));
    app.run();
}

#[cfg(test)]
mod edge_tests {
    use super::*;

    #[test]
    fn edges_cover_the_band_and_corners() {
        let (w, h) = (980.0, 620.0);
        assert_eq!(edges_at(490.0, 310.0, w, h), 0);
        assert_eq!(edges_at(EDGE_PT, 310.0, w, h), 0);
        assert_eq!(edges_at(2.0, 310.0, w, h), EDGE_L);
        assert_eq!(edges_at(w - 1.0, 310.0, w, h), EDGE_R);
        assert_eq!(edges_at(490.0, 0.0, w, h), EDGE_B);
        assert_eq!(edges_at(490.0, h - 3.0, w, h), EDGE_T);
        // A corner reaches along both of its edges.
        assert_eq!(edges_at(2.0, 12.0, w, h), EDGE_L | EDGE_B);
        assert_eq!(edges_at(12.0, 2.0, w, h), EDGE_L | EDGE_B);
        assert_eq!(edges_at(w - 12.0, h - 2.0, w, h), EDGE_R | EDGE_T);
        assert_eq!(edges_at(12.0, 12.0, w, h), 0);
        // Just outside still counts; far outside does not.
        assert_eq!(edges_at(-3.0, 310.0, w, h), EDGE_L);
        assert_eq!(edges_at(-30.0, 310.0, w, h), 0);
        // The traffic lights are clear of the band.
        assert_eq!(edges_at(13.0, h - 12.0, w, h), 0);
    }

    #[test]
    fn frames_follow_the_pointer_within_limits() {
        let f0 = NSRect::new(NSPoint::new(100.0, 100.0), NSSize::new(800.0, 600.0));
        let min = NSSize::new(420.0, 240.0);
        let r = |e, d| resized_frame(f0, e, d, min, Some(900.0));
        let rect = |x, y, w, h| NSRect::new(NSPoint::new(x, y), NSSize::new(w, h));
        assert_eq!(r(EDGE_R, (50.0, 99.0)), rect(100.0, 100.0, 850.0, 600.0));
        assert_eq!(r(EDGE_L, (50.0, 99.0)), rect(150.0, 100.0, 750.0, 600.0));
        assert_eq!(r(EDGE_L | EDGE_B, (-10.0, -20.0)), rect(90.0, 80.0, 810.0, 620.0));
        // The opposite edge stays put at the minimum size.
        assert_eq!(r(EDGE_L, (9999.0, 0.0)), rect(480.0, 100.0, 420.0, 600.0));
        assert_eq!(r(EDGE_T, (0.0, -9999.0)), rect(100.0, 100.0, 800.0, 240.0));
        // The top stops under the menu bar.
        assert_eq!(r(EDGE_T, (0.0, 9999.0)), rect(100.0, 100.0, 800.0, 800.0));
    }
}
