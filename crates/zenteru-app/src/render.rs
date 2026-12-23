//! Metal renderer. Everything on screen — cells, glyphs, the tab bar,
//! panels, menus — is one instanced draw of quads:
//!
//! * solid / gradient rectangles with optional rounded corners,
//! * corner pieces (the curves where the tab bar meets the active tab),
//! * gradient borders (the zencode pink → violet ring for password fields),
//! * glyphs from a BGRA atlas, tinted (optionally along a gradient) or, for
//!   colour emoji, drawn as is.

use std::collections::HashMap;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU64, Ordering};

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_foundation::NSString;
use objc2_metal::{
    MTLBlendFactor, MTLBuffer, MTLCommandBuffer, MTLCommandBufferStatus, MTLCommandEncoder, MTLCommandQueue, MTLCreateSystemDefaultDevice, MTLDevice, MTLDrawable,
    MTLLibrary, MTLLoadAction, MTLOrigin, MTLPixelFormat, MTLPrimitiveType, MTLRegion, MTLRenderCommandEncoder,
    MTLRenderPassDescriptor, MTLRenderPipelineDescriptor, MTLRenderPipelineState, MTLSize, MTLStoreAction,
    MTLTexture, MTLTextureDescriptor, MTLTextureUsage, MTLClearColor,
};
use objc2_quartz_core::{CAMetalDrawable, CAMetalLayer};

use crate::font::{Fonts, Style, UiWeight};

const SHADER: &str = r#"
#include <metal_stdlib>
using namespace metal;

struct Inst {
    float4 rect;    // x, y, w, h in pixels
    float4 uv;      // u0, v0, u1, v1
    float4 color;
    float4 color2;
    float4 extra;   // grad_x0, grad_x1, border thickness (corner: 1 = bottom), corner side
    uint kind;
    float radius;
    float2 pad;
};

struct VOut {
    float4 pos [[position]];
    float2 uv;
    float2 local;   // pixels from the rect centre
    float2 half_size;
    float4 color;
    float4 color2;
    float4 extra;
    float px_x;
    uint kind [[flat]];
    float radius;
};

vertex VOut vmain(uint vid [[vertex_id]], uint iid [[instance_id]],
                  const device Inst* insts [[buffer(0)]],
                  constant float2& viewport [[buffer(1)]]) {
    Inst i = insts[iid];
    float2 corner = float2(vid & 1, vid >> 1);
    float2 p = i.rect.xy + corner * i.rect.zw;
    VOut o;
    o.pos = float4(p.x / viewport.x * 2.0 - 1.0, 1.0 - p.y / viewport.y * 2.0, 0, 1);
    o.uv = mix(i.uv.xy, i.uv.zw, corner);
    o.half_size = i.rect.zw * 0.5;
    o.local = (corner - 0.5) * i.rect.zw;
    o.color = i.color;
    o.color2 = i.color2;
    o.extra = i.extra;
    o.px_x = p.x;
    o.kind = i.kind;
    o.radius = i.radius;
    return o;
}

float sdf_round_rect(float2 p, float2 b, float r) {
    float2 q = abs(p) - b + r;
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}

float4 grad(VOut v, float t) {
    return mix(v.color, v.color2, clamp(t, 0.0, 1.0));
}

fragment float4 fmain(VOut v [[stage_in]], texture2d<float> atlas [[texture(0)]]) {
    constexpr sampler s(filter::nearest);
    float4 c = v.color;
    if (v.extra.y > v.extra.x) {
        c = grad(v, (v.px_x - v.extra.x) / (v.extra.y - v.extra.x));
    }
    float mask = 1.0;
    if (v.kind == 6 || v.kind == 7) {
        // A corner piece: a circle centred on one of the rect's corners
        // (extra.w: -1 left, +1 right; extra.z: 0 top, 1 bottom). Kind 6
        // is the rect outside the circle, kind 7 the quarter disc inside.
        float2 centre = float2(v.extra.w * v.half_size.x, (v.extra.z > 0.5 ? 1.0 : -1.0) * v.half_size.y);
        float d = length(v.local - centre) - v.radius;
        mask = clamp((v.kind == 6 ? d : -d) + 0.5, 0.0, 1.0);
    } else if (v.radius > 0.0 || v.kind == 4) {
        float d = sdf_round_rect(v.local, v.half_size, v.radius);
        mask = clamp(0.5 - d, 0.0, 1.0);
        if (v.kind == 4) {
            float inner = clamp(0.5 - (-d - v.extra.z), 0.0, 1.0);
            mask = mask * inner;
        }
    }
    switch (v.kind) {
        case 1: { // tinted glyph
            float a = atlas.sample(s, v.uv).a;
            return float4(c.rgb * c.a, c.a) * a;
        }
        case 2: { // colour glyph, premultiplied already
            return atlas.sample(s, v.uv) * c.a;
        }
        case 3: { // horizontal gradient across the rect itself
            float t = (v.local.x + v.half_size.x) / max(v.half_size.x * 2.0, 1.0);
            float4 g = grad(v, t);
            return float4(g.rgb * g.a, g.a) * mask;
        }
        default:
            return float4(c.rgb * c.a, c.a) * mask;
    }
}
"#;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Inst {
    pub rect: [f32; 4],
    pub uv: [f32; 4],
    pub color: [f32; 4],
    pub color2: [f32; 4],
    pub extra: [f32; 4],
    pub kind: u32,
    pub radius: f32,
    pub pad: [f32; 2],
}

pub type Rgba = [f32; 4];

pub fn rgba(c: zenteru_text::palette::Rgb, a: f32) -> Rgba {
    [c.0 as f32 / 255.0, c.1 as f32 / 255.0, c.2 as f32 / 255.0, a]
}

#[derive(Clone, Copy, Debug)]
struct GlyphEntry {
    uv: [f32; 4],
    w: f32,
    h: f32,
    left: f32,
    top: f32,
    color: bool,
}

/// Gradient span for glyph tinting: screen x range mapped to color → color2.
#[derive(Clone, Copy, Debug)]
pub struct Grad {
    pub x0: f32,
    pub x1: f32,
    pub to: Rgba,
}

/// A horizontal gradient over a screen x range, for a shape drawn in
/// several pieces (the tab bar around the active tab): each piece takes
/// its colours from where it sits in the span.
#[derive(Clone, Copy, Debug)]
pub struct Span {
    pub x0: f32,
    pub x1: f32,
    pub from: Rgba,
    pub to: Rgba,
}

/// Which corner of its square a corner piece's circle is centred on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

pub struct Frame {
    pub insts: Vec<Inst>,
    pub clear: Rgba,
}

impl Frame {
    #[cfg(test)]
    pub fn new(clear: Rgba) -> Self {
        Frame { insts: Vec::new(), clear }
    }

    pub fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, color: Rgba) {
        if w > 0.0 && h > 0.0 && color[3] > 0.0 {
            self.insts.push(Inst { rect: [x, y, w, h], color, ..Default::default() });
        }
    }

    pub fn round_rect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, color: Rgba) {
        self.insts.push(Inst { rect: [x, y, w, h], color, radius: r, ..Default::default() });
    }

    pub fn gradient_rect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, from: Rgba, to: Rgba) {
        self.insts.push(Inst { rect: [x, y, w, h], color: from, color2: to, kind: 3, radius: r, ..Default::default() });
    }

    /// A rect coloured from `span`.
    pub fn span_rect(&mut self, x: f32, y: f32, w: f32, h: f32, span: &Span) {
        if w > 0.0 && h > 0.0 {
            self.insts.push(Inst { rect: [x, y, w, h], color: span.from, color2: span.to, extra: [span.x0, span.x1, 0.0, 0.0], ..Default::default() });
        }
    }

    /// A square of side `size` split by a circle of that radius centred on
    /// one of its corners, coloured from `span`: with `disc` the quarter
    /// disc inside the circle, else the rest of the square.
    pub fn span_corner(&mut self, x: f32, y: f32, size: f32, centre: Corner, disc: bool, span: &Span) {
        let side = if matches!(centre, Corner::TopRight | Corner::BottomRight) { 1.0 } else { -1.0 };
        let bottom = if matches!(centre, Corner::BottomLeft | Corner::BottomRight) { 1.0 } else { 0.0 };
        self.insts.push(Inst {
            rect: [x, y, size, size],
            color: span.from,
            color2: span.to,
            extra: [span.x0, span.x1, bottom, side],
            kind: if disc { 7 } else { 6 },
            radius: size,
            ..Default::default()
        });
    }

    /// Rounded border of thickness `t`, coloured along a horizontal gradient.
    pub fn gradient_border(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, t: f32, from: Rgba, to: Rgba) {
        self.insts.push(Inst {
            rect: [x, y, w, h],
            color: from,
            color2: to,
            extra: [x, x + w, t, 0.0],
            kind: 4,
            radius: r.max(0.5),
            ..Default::default()
        });
    }
}

/// Counters for `debug.state` (ZENTERU_DEBUG): how often the loop runs and
/// what a frame costs. Times are nanosecond totals since launch.
#[derive(Clone, Copy, Debug, Default)]
pub struct Stats {
    /// Passes of the main loop (`App::tick`), and the time spent in them.
    pub ticks: u64,
    pub tick_ns: u64,
    /// Frames built (`ui::draw`), and of those the ones a drawable took.
    pub frames: u64,
    pub presented: u64,
    /// Building frames, up to the renderer.
    pub build_ns: u64,
    /// `Renderer::render` in all, and its wait for a drawable.
    pub render_ns: u64,
    pub drawable_ns: u64,
    pub drawable_max_ns: u64,
    /// Instances in the last frame; instance bytes handed to Metal in all.
    pub insts: u64,
    pub bytes: u64,
    /// Instance buffers created.
    pub buffers: u64,
    /// From a program's output reaching us to the frame that shows it
    /// being committed: how many, the total wait and the longest.
    pub waits: u64,
    pub wait_ns: u64,
    pub wait_max_ns: u64,
}

/// The same wait, up to the frame being on the glass (the drawable's
/// presentedTime): count, total ns, longest ns. Presented handlers run on
/// a thread of Metal's; only ZENTERU_DEBUG asks for them.
pub static ON_GLASS: [AtomicU64; 3] = [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)];

/// Nanoseconds on the clock drawables are stamped with (mach time).
pub fn media_ns() -> u64 {
    (objc2_quartz_core::CACurrentMediaTime() * 1e9) as u64
}

fn debugging() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("ZENTERU_DEBUG").is_some())
}

pub struct Renderer {
    device: Retained<ProtocolObject<dyn MTLDevice>>,
    queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
    pipeline: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    atlas: Retained<ProtocolObject<dyn MTLTexture>>,
    atlas_size: u32,
    shelf_x: u32,
    shelf_y: u32,
    shelf_h: u32,
    glyphs: HashMap<(String, Style, u32, u32), Option<GlyphEntry>>,
    /// Panel images scaled to a size: (image key, w px, h px).
    images: HashMap<(u64, u32, u32), Option<GlyphEntry>>,
    fonts: HashMap<u32, Fonts>,
    /// SF Pro UI lines: (text, weight, size, max width, colour, scale).
    ui: HashMap<(String, UiWeight, u32, u32, [u8; 4], u32), Option<(GlyphEntry, f32)>>,
    /// UI font (ascent, descent) by size in tenths of a pixel.
    ui_metrics: HashMap<u32, (f32, f32)>,
    pub font_size: f64,
    /// The Latin font by name (settings: `latin font`); None: SF Mono.
    pub latin_font: Option<String>,
    pub stats: Stats,
    /// Instance storage of the last frame, for the next one (`frame`).
    spare: Vec<Inst>,
    /// Frames in a row that left most of `spare` unused.
    spare_idle: u32,
    /// Instance buffers to use again (`instance_buffer`).
    buffers: Vec<InstBuffer>,
    /// Counts the frames encoded: a buffer's age.
    encoded: u64,
    /// The atlas filled up and was emptied (`alloc`). A frame being queued
    /// just then is spoilt: what it queued before points at glyphs that
    /// newer ones have since been written over (`ui::draw` starts again).
    pub flushed: bool,
}

/// A Metal buffer of instances, free for another frame once the GPU has
/// finished the command buffer that last read it.
struct InstBuffer {
    buf: Retained<ProtocolObject<dyn MTLBuffer>>,
    cmd: Retained<ProtocolObject<dyn MTLCommandBuffer>>,
    used: u64,
}

impl InstBuffer {
    fn free(&self) -> bool {
        self.cmd.status().0 >= MTLCommandBufferStatus::Completed.0
    }
}

/// A frame's instances are kept for the next frame, and its Metal buffer
/// for a later one, until frames have been much smaller for this many.
const KEEP_FRAMES: u32 = 600;
/// At most this many instance buffers are kept.
const KEEP_BUFFERS: usize = 6;

/// Point size of UI text (tab titles, the window header, Settings). It
/// doesn't follow the terminal's font size.
pub const UI_PT: f64 = 13.0;

impl Renderer {
    pub fn new(font_size: f64) -> Renderer {
        let device = MTLCreateSystemDefaultDevice().expect("no Metal device");
        let queue = device.newCommandQueue().expect("command queue");
        let src = NSString::from_str(SHADER);
        let lib = device.newLibraryWithSource_options_error(&src, None).expect("shader compile");
        let vf = lib.newFunctionWithName(&NSString::from_str("vmain")).unwrap();
        let ff = lib.newFunctionWithName(&NSString::from_str("fmain")).unwrap();
        let desc = MTLRenderPipelineDescriptor::new();
        desc.setVertexFunction(Some(&vf));
        desc.setFragmentFunction(Some(&ff));
        let att = unsafe { desc.colorAttachments().objectAtIndexedSubscript(0) };
        att.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
        att.setBlendingEnabled(true);
        att.setSourceRGBBlendFactor(MTLBlendFactor::One);
        att.setSourceAlphaBlendFactor(MTLBlendFactor::One);
        att.setDestinationRGBBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
        att.setDestinationAlphaBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
        let pipeline = device.newRenderPipelineStateWithDescriptor_error(&desc).expect("pipeline");
        let atlas_size = 4096;
        let atlas = Self::make_atlas(&device, atlas_size);
        Renderer {
            device,
            queue,
            pipeline,
            atlas,
            atlas_size,
            shelf_x: 0,
            shelf_y: 0,
            shelf_h: 0,
            glyphs: HashMap::new(),
            images: HashMap::new(),
            fonts: HashMap::new(),
            ui: HashMap::new(),
            ui_metrics: HashMap::new(),
            font_size,
            latin_font: None,
            stats: Stats::default(),
            spare: Vec::new(),
            spare_idle: 0,
            buffers: Vec::new(),
            encoded: 0,
            flushed: false,
        }
    }

    /// An empty frame. It takes over the storage of the last frame given to
    /// `recycle`, so that building one allocates nothing once that has
    /// grown to the size of the window.
    pub fn frame(&mut self, clear: Rgba) -> Frame {
        Frame { insts: std::mem::take(&mut self.spare), clear }
    }

    /// Take a drawn frame's storage back for the next one.
    pub fn recycle(&mut self, frame: Frame) {
        let mut insts = frame.insts;
        // Much smaller frames for a while (a window made smaller, a busy
        // screen cleared): let the room go.
        let want = insts.len().max(8192);
        self.spare_idle = if insts.capacity() > 4 * want { self.spare_idle + 1 } else { 0 };
        insts.clear();
        if self.spare_idle > KEEP_FRAMES {
            insts.shrink_to(2 * want);
            self.spare_idle = 0;
        }
        self.spare = insts;
    }

    /// A buffer holding `frame`'s instances, for the command buffer `cmd`
    /// to read. The smallest one the GPU is done with that is large enough
    /// is used again; a new one is made with room to spare, so a screen
    /// that fills up doesn't need another at every step.
    fn instance_buffer(&mut self, frame: &Frame, cmd: &Retained<ProtocolObject<dyn MTLCommandBuffer>>) -> Option<Retained<ProtocolObject<dyn MTLBuffer>>> {
        let bytes = std::mem::size_of_val(frame.insts.as_slice());
        self.encoded += 1;
        let now = self.encoded;
        // Unused for a long time, or too many: drop the oldest. (The GPU
        // keeps a buffer it is still reading alive by itself.)
        self.buffers.retain(|b| now - b.used <= KEEP_FRAMES as u64);
        while self.buffers.len() >= KEEP_BUFFERS {
            let oldest = self.buffers.iter().enumerate().min_by_key(|(_, b)| b.used).map(|(i, _)| i).unwrap_or(0);
            self.buffers.swap_remove(oldest);
        }
        let fits = self.buffers.iter().enumerate().filter(|(_, b)| b.buf.length() >= bytes && b.free()).min_by_key(|(_, b)| b.buf.length()).map(|(i, _)| i);
        let buf = match fits {
            Some(i) => {
                let b = &mut self.buffers[i];
                b.cmd = cmd.clone();
                b.used = now;
                b.buf.clone()
            }
            None => {
                let room = (bytes + bytes / 2).max(256 << 10).next_multiple_of(64 << 10);
                let buf = self.device.newBufferWithLength_options(room, objc2_metal::MTLResourceOptions::StorageModeShared)?;
                self.stats.buffers += 1;
                self.buffers.push(InstBuffer { buf: buf.clone(), cmd: cmd.clone(), used: now });
                buf
            }
        };
        // SAFETY: `buf` is at least `bytes` long, and nothing reads it: it
        // is new, or the command buffer that read it has completed.
        unsafe { std::ptr::copy_nonoverlapping(frame.insts.as_ptr().cast::<u8>(), buf.contents().as_ptr().cast::<u8>(), bytes) };
        self.stats.bytes += bytes as u64;
        Some(buf)
    }

    fn make_atlas(device: &ProtocolObject<dyn MTLDevice>, size: u32) -> Retained<ProtocolObject<dyn MTLTexture>> {
        let td = unsafe {
            MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                MTLPixelFormat::BGRA8Unorm,
                size as usize,
                size as usize,
                false,
            )
        };
        td.setUsage(MTLTextureUsage::ShaderRead);
        device.newTextureWithDescriptor(&td).expect("atlas texture")
    }

    pub fn device(&self) -> &ProtocolObject<dyn MTLDevice> {
        &self.device
    }

    fn key(scale: f64) -> u32 {
        (scale * 100.0).round() as u32
    }

    /// Fonts (and cell metrics) for a backing scale factor.
    pub fn fonts(&mut self, scale: f64) -> &Fonts {
        let size = self.font_size;
        let latin = self.latin_font.clone();
        self.fonts.entry(Self::key(scale)).or_insert_with(|| Fonts::new(size, scale, latin.as_deref()))
    }

    pub fn set_font_size(&mut self, pt: f64) {
        self.font_size = pt.clamp(6.0, 72.0);
        self.reset();
    }

    /// Forget every font, glyph and image, so all are rasterized afresh.
    pub fn reset(&mut self) {
        self.fonts.clear();
        self.glyphs.clear();
        self.images.clear();
        self.ui.clear();
        self.shelf_x = 0;
        self.shelf_y = 0;
        self.shelf_h = 0;
    }

    fn glyph(&mut self, text: &str, style: Style, cells: u32, scale: f64) -> Option<GlyphEntry> {
        let key = (text.to_string(), style, cells, Self::key(scale));
        if let Some(g) = self.glyphs.get(&key) {
            return *g;
        }
        let raster = {
            let fonts = self.fonts(scale);
            fonts.rasterize(text, style, cells)
        };
        let entry = raster.and_then(|r| {
            if r.w == 0 || r.h == 0 {
                return None;
            }
            let (x, y) = self.alloc(r.w + 1, r.h + 1)?;
            let region = MTLRegion { origin: MTLOrigin { x: x as usize, y: y as usize, z: 0 }, size: MTLSize { width: r.w as usize, height: r.h as usize, depth: 1 } };
            unsafe {
                self.atlas.replaceRegion_mipmapLevel_withBytes_bytesPerRow(
                    region,
                    0,
                    NonNull::new(r.data.as_ptr() as *mut _).unwrap(),
                    r.w as usize * 4,
                )
            };
            let s = self.atlas_size as f32;
            Some(GlyphEntry {
                uv: [x as f32 / s, y as f32 / s, (x + r.w) as f32 / s, (y + r.h) as f32 / s],
                w: r.w as f32,
                h: r.h as f32,
                left: r.left as f32,
                top: r.top as f32,
                color: r.color,
            })
        });
        self.glyphs.insert(key, entry);
        entry
    }

    /// Shelf packing; when the atlas is full it is cleared and refilled lazily.
    fn alloc(&mut self, w: u32, h: u32) -> Option<(u32, u32)> {
        if w > self.atlas_size || h > self.atlas_size {
            return None;
        }
        if self.shelf_x + w > self.atlas_size {
            self.shelf_y += self.shelf_h;
            self.shelf_x = 0;
            self.shelf_h = 0;
        }
        if self.shelf_y + h > self.atlas_size {
            self.flushed = true;
            self.glyphs.clear();
            self.images.clear();
            self.ui.clear();
            self.shelf_x = 0;
            self.shelf_y = 0;
            self.shelf_h = 0;
        }
        let pos = (self.shelf_x, self.shelf_y);
        self.shelf_x += w;
        self.shelf_h = self.shelf_h.max(h);
        Some(pos)
    }

    /// Queue a glyph whose cell's top-left is at (x, y).
    #[allow(clippy::too_many_arguments)]
    pub fn push_glyph(&mut self, f: &mut Frame, text: &str, style: Style, cells: u32, x: f32, y: f32, color: Rgba, grad: Option<Grad>, scale: f64) {
        let Some(g) = self.glyph(text, style, cells, scale) else { return };
        let (color2, extra) = match grad {
            Some(gr) => (gr.to, [gr.x0, gr.x1, 0.0, 0.0]),
            None => (color, [0.0; 4]),
        };
        f.insts.push(Inst {
            rect: [x + g.left, y + g.top, g.w, g.h],
            uv: g.uv,
            color: if g.color { [1.0, 1.0, 1.0, color[3]] } else { color },
            color2,
            extra: if g.color { [0.0; 4] } else { extra },
            kind: if g.color { 2 } else { 1 },
            ..Default::default()
        });
    }

    /// Draw an image scaled to `w` × `h` pixels at (x, y), from the atlas.
    pub fn push_image(&mut self, f: &mut Frame, key: u64, img: &objc2_core_graphics::CGImage, x: f32, y: f32, w: u32, h: u32) {
        use objc2_core_graphics::{CGBitmapContextCreate, CGContext, CGImageAlphaInfo, CGImageByteOrderInfo, CGInterpolationQuality};
        if w == 0 || h == 0 || w > self.atlas_size / 2 || h > self.atlas_size / 2 {
            return;
        }
        let ck = (key, w, h);
        let entry = match self.images.get(&ck) {
            Some(e) => *e,
            None => {
                let mut data = vec![0u8; (w * h * 4) as usize];
                let space = objc2_core_graphics::CGColorSpace::new_device_rgb();
                let info = CGImageAlphaInfo::PremultipliedFirst.0 | CGImageByteOrderInfo::Order32Little.0;
                let ctx = unsafe { CGBitmapContextCreate(data.as_mut_ptr().cast(), w as usize, h as usize, 8, w as usize * 4, space.as_deref(), info) };
                let e = ctx.and_then(|ctx| {
                    CGContext::set_interpolation_quality(Some(&ctx), CGInterpolationQuality::High);
                    let rect = objc2_core_foundation::CGRect::new(objc2_core_foundation::CGPoint::new(0.0, 0.0), objc2_core_foundation::CGSize::new(w as f64, h as f64));
                    CGContext::draw_image(Some(&ctx), rect, Some(img));
                    drop(ctx);
                    let (ax, ay) = self.alloc(w + 1, h + 1)?;
                    let region = MTLRegion { origin: MTLOrigin { x: ax as usize, y: ay as usize, z: 0 }, size: MTLSize { width: w as usize, height: h as usize, depth: 1 } };
                    unsafe { self.atlas.replaceRegion_mipmapLevel_withBytes_bytesPerRow(region, 0, NonNull::new(data.as_ptr() as *mut _).unwrap(), w as usize * 4) };
                    let sz = self.atlas_size as f32;
                    Some(GlyphEntry { uv: [ax as f32 / sz, ay as f32 / sz, (ax + w) as f32 / sz, (ay + h) as f32 / sz], w: w as f32, h: h as f32, left: 0.0, top: 0.0, color: true })
                });
                self.images.insert(ck, e);
                e
            }
        };
        if let Some(g) = entry {
            f.insts.push(Inst { rect: [x, y, g.w, g.h], uv: g.uv, color: [1.0, 1.0, 1.0, 1.0], kind: 2, ..Default::default() });
        }
    }

    /// Draw a string of UI text in cells starting at (x, y). Returns the
    /// number of cells used. Stops before `max_cells`.
    #[allow(clippy::too_many_arguments)]
    pub fn text(&mut self, f: &mut Frame, s: &str, x: f32, y: f32, color: Rgba, style: Style, max_cells: usize, grad: Option<Grad>, scale: f64) -> usize {
        use unicode_segmentation_shim::graphemes;
        let cw = self.fonts(scale).cell_w;
        let mut col = 0usize;
        for g in graphemes(s) {
            let w = zenteru_text::text::grapheme_width(g, col).max(if g == "\t" { 1 } else { 0 });
            if w == 0 {
                continue;
            }
            if col + w > max_cells {
                break;
            }
            if g != " " && g != "\t" {
                self.push_glyph(f, g, style, w as u32, x + col as f32 * cw, y, color, grad, scale);
            }
            col += w;
        }
        col
    }

    /// Width in pixels of `s` as SF Pro UI text.
    pub fn ui_width(&mut self, s: &str, weight: UiWeight, scale: f64) -> f32 {
        self.ui_width_pt(s, weight, UI_PT, scale)
    }

    /// `ui_width` at another point size (the settings page's headings).
    pub fn ui_width_pt(&mut self, s: &str, weight: UiWeight, pt: f64, scale: f64) -> f32 {
        self.fonts(scale).ui_width(s, weight, pt * scale)
    }

    /// Draw one line of SF Pro UI text, vertically centred in the band
    /// `top..top + band_h`, starting at `x` and cut with "…" at `max_w`
    /// (pixels). Returns the drawn width in pixels.
    #[allow(clippy::too_many_arguments)]
    pub fn ui_text(&mut self, f: &mut Frame, s: &str, x: f32, top: f32, band_h: f32, max_w: f32, color: Rgba, weight: UiWeight, scale: f64) -> f32 {
        self.ui_text_pt(f, s, x, top, band_h, max_w, color, weight, UI_PT, scale)
    }

    /// `ui_text` at another point size.
    #[allow(clippy::too_many_arguments)]
    pub fn ui_text_pt(&mut self, f: &mut Frame, s: &str, x: f32, top: f32, band_h: f32, max_w: f32, color: Rgba, weight: UiWeight, pt: f64, scale: f64) -> f32 {
        let size_px = pt * scale;
        let c8 = color.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8);
        let key = (s.to_string(), weight, (size_px * 10.0) as u32, max_w.max(0.0) as u32, c8, Self::key(scale));
        let entry = match self.ui.get(&key) {
            Some(e) => *e,
            None => {
                let r = self.fonts(scale).rasterize_ui(s, weight, size_px, max_w as f64, color);
                let e = r.and_then(|u| {
                    let r = u.raster;
                    if r.w == 0 || r.h == 0 {
                        return None;
                    }
                    let (ax, ay) = self.alloc(r.w + 1, r.h + 1)?;
                    let region = MTLRegion { origin: MTLOrigin { x: ax as usize, y: ay as usize, z: 0 }, size: MTLSize { width: r.w as usize, height: r.h as usize, depth: 1 } };
                    unsafe { self.atlas.replaceRegion_mipmapLevel_withBytes_bytesPerRow(region, 0, NonNull::new(r.data.as_ptr() as *mut _).unwrap(), r.w as usize * 4) };
                    let sz = self.atlas_size as f32;
                    let g = GlyphEntry { uv: [ax as f32 / sz, ay as f32 / sz, (ax + r.w) as f32 / sz, (ay + r.h) as f32 / sz], w: r.w as f32, h: r.h as f32, left: r.left as f32, top: r.top as f32, color: true };
                    Some((g, u.width))
                });
                self.ui.insert(key, e);
                e
            }
        };
        let Some((g, width)) = entry else { return 0.0 };
        let (asc, desc) = *self.ui_metrics.entry((size_px * 10.0) as u32).or_insert_with(|| Fonts::ui_metrics(size_px));
        let line_top = (top + (band_h - (asc + desc)) / 2.0).round();
        f.insts.push(Inst { rect: [x + g.left, line_top + g.top, g.w, g.h], uv: g.uv, color: [1.0, 1.0, 1.0, 1.0], kind: 2, ..Default::default() });
        width
    }

    /// `since`: when the oldest output this frame shows for the first time
    /// arrived (`media_ns`; 0: it shows nothing new from a program).
    /// Returns how long it waited for a drawable.
    pub fn render(&mut self, layer: &CAMetalLayer, frame: &Frame, size: (f32, f32), since: u64) -> std::time::Duration {
        let t0 = std::time::Instant::now();
        let drawable = layer.nextDrawable();
        let blocked = t0.elapsed();
        let waited = blocked.as_nanos() as u64;
        self.stats.drawable_ns += waited;
        self.stats.drawable_max_ns = self.stats.drawable_max_ns.max(waited);
        self.stats.insts = frame.insts.len() as u64;
        let Some(drawable) = drawable else { return blocked };
        if let Some(cmd) = self.encode(&drawable.texture(), frame, size) {
            let d: &ProtocolObject<dyn MTLDrawable> = ProtocolObject::from_ref(&*drawable);
            if since != 0 && debugging() {
                let shown = block2::RcBlock::new(move |d: NonNull<ProtocolObject<dyn MTLDrawable>>| {
                    let at = (unsafe { d.as_ref() }.presentedTime() * 1e9) as u64;
                    if at > since {
                        ON_GLASS[0].fetch_add(1, Ordering::Relaxed);
                        ON_GLASS[1].fetch_add(at - since, Ordering::Relaxed);
                        ON_GLASS[2].fetch_max(at - since, Ordering::Relaxed);
                    }
                });
                unsafe { d.addPresentedHandler(block2::RcBlock::as_ptr(&shown)) };
            }
            cmd.presentDrawable(d);
            cmd.commit();
            self.stats.presented += 1;
            if since != 0 {
                let waited = media_ns().saturating_sub(since);
                self.stats.waits += 1;
                self.stats.wait_ns += waited;
                self.stats.wait_max_ns = self.stats.wait_max_ns.max(waited);
            }
        }
        self.stats.render_ns += t0.elapsed().as_nanos() as u64;
        blocked
    }

    /// One render pass that draws `frame` into `texture`, ready to commit.
    fn encode(&mut self, texture: &ProtocolObject<dyn MTLTexture>, frame: &Frame, size: (f32, f32)) -> Option<Retained<ProtocolObject<dyn MTLCommandBuffer>>> {
        let pass = MTLRenderPassDescriptor::new();
        let ca = unsafe { pass.colorAttachments().objectAtIndexedSubscript(0) };
        ca.setTexture(Some(texture));
        ca.setLoadAction(MTLLoadAction::Clear);
        ca.setStoreAction(MTLStoreAction::Store);
        // Premultiplied, like everything drawn: with a see-through window
        // the clear colour is its tint.
        let c = frame.clear;
        let a = c[3] as f64;
        ca.setClearColor(MTLClearColor { red: c[0] as f64 * a, green: c[1] as f64 * a, blue: c[2] as f64 * a, alpha: a });
        let cmd = self.queue.commandBuffer()?;
        let enc = cmd.renderCommandEncoderWithDescriptor(&pass)?;
        if !frame.insts.is_empty() {
            enc.setRenderPipelineState(&self.pipeline);
            let Some(buf) = self.instance_buffer(frame, &cmd) else {
                enc.endEncoding();
                return None;
            };
            let vp: [f32; 2] = [size.0, size.1];
            unsafe {
                enc.setVertexBuffer_offset_atIndex(Some(&buf), 0, 0);
                enc.setVertexBytes_length_atIndex(NonNull::new(vp.as_ptr() as *mut _).unwrap(), 8, 1);
                enc.setFragmentTexture_atIndex(Some(&self.atlas), 0);
                enc.drawPrimitives_vertexStart_vertexCount_instanceCount(MTLPrimitiveType::TriangleStrip, 0, 4, frame.insts.len());
            }
        }
        enc.endEncoding();
        Some(cmd)
    }
}

/// Grapheme iteration without pulling unicode-segmentation into this crate
/// directly (it comes through zenteru-text).
mod unicode_segmentation_shim {
    pub fn graphemes(s: &str) -> Vec<&str> {
        zenteru_text::seg::graphemes(s)
    }
}

pub fn _unused(_: &dyn CAMetalDrawable) {}

#[cfg(test)]
mod bench {
    //! What a frame costs the renderer, measured off screen (no window and
    //! no drawable, so it runs anywhere):
    //!
    //!     cargo test --release -p zenteru-app -- --ignored --nocapture frame_cost
    use super::*;
    use std::time::Instant;

    /// A 4K display at 1x holds about this many cells full screen.
    const COLS: usize = 480;
    const ROWS: usize = 118;

    /// A screen as `ui::draw` queues it: `fill` percent of the cells hold
    /// a glyph (ASCII, with every third row 한글 and かな), a tenth of
    /// them on a background.
    fn screen(r: &mut Renderer, fill: usize) -> (Frame, (f32, f32)) {
        let (cw, ch) = {
            let f = r.fonts(1.0);
            (f.cell_w, f.cell_h)
        };
        let ascii: Vec<String> = (33u8..127).map(|b| (b as char).to_string()).collect();
        let wide: Vec<String> = "한글텍스트를그리는데드는비용ひらがなカタカナ漢字日本語".chars().map(String::from).collect();
        let mut f = r.frame([0.07, 0.06, 0.1, 0.8]);
        for y in 0..ROWS {
            let zenkaku = y % 3 == 2;
            let mut x = 0;
            while x < COLS {
                let span = if zenkaku && x + 1 < COLS { 2 } else { 1 };
                if (x * 31 + y * 17) % 100 < fill {
                    let (px, py) = (x as f32 * cw, y as f32 * ch);
                    if (x + y) % 10 == 0 {
                        f.rect(px, py, cw * span as f32, ch, [0.2, 0.2, 0.3, 1.0]);
                    }
                    let text = if span == 2 { &wide[(x / 2 + y) % wide.len()] } else { &ascii[(x * 7 + y) % ascii.len()] };
                    r.push_glyph(&mut f, text, Style::Regular, span as u32, px, py, [0.9, 0.9, 0.95, 1.0], None, 1.0);
                }
                x += span;
            }
        }
        (f, (COLS as f32 * cw, ROWS as f32 * ch))
    }

    /// `n` cell-sized instances of one kind, tiled over the target.
    fn tiles(n: usize, size: (f32, f32), make: impl Fn([f32; 4]) -> Inst) -> Frame {
        let mut f = Frame::new([0.07, 0.06, 0.1, 0.8]);
        let (w, h) = (8.0f32, 18.0f32);
        let per_row = (size.0 / w) as usize;
        for i in 0..n {
            f.insts.push(make([(i % per_row) as f32 * w, ((i / per_row) as f32 * h) % (size.1 - h), w, h]));
        }
        f
    }

    fn target(r: &Renderer, w: usize, h: usize) -> Retained<ProtocolObject<dyn MTLTexture>> {
        let td = unsafe { MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(MTLPixelFormat::BGRA8Unorm, w, h, false) };
        td.setUsage(MTLTextureUsage::RenderTarget);
        td.setStorageMode(objc2_metal::MTLStorageMode::Private);
        r.device.newTextureWithDescriptor(&td).expect("offscreen target")
    }

    /// Draw `frame` `n` times: (min, median) CPU ms to encode and commit
    /// one, and the same for the GPU's time on it.
    fn run(r: &mut Renderer, tex: &ProtocolObject<dyn MTLTexture>, frame: &Frame, size: (f32, f32), n: usize) -> [(f64, f64); 2] {
        let (mut cpu, mut gpu) = (Vec::new(), Vec::new());
        for _ in 0..n {
            let t = Instant::now();
            let cmd = r.encode(tex, frame, size).expect("command buffer");
            cmd.commit();
            cpu.push(t.elapsed().as_secs_f64() * 1e3);
            cmd.waitUntilCompleted();
            gpu.push((cmd.GPUEndTime() - cmd.GPUStartTime()) * 1e3);
        }
        [cpu, gpu].map(|mut v| {
            v.sort_by(f64::total_cmp);
            (v[0], v[v.len() / 2])
        })
    }

    #[test]
    #[ignore = "a benchmark: run it alone, in release"]
    fn frame_cost() {
        let mut r = Renderer::new(13.0);
        let (w, h) = (3840usize, 2160usize);
        let tex = target(&r, w, h);
        println!("instance: {} bytes; target {w}x{h}", std::mem::size_of::<Inst>());
        for fill in [100, 40, 10] {
            let (frame, size) = screen(&mut r, fill);
            let build = (0..20)
                .map(|_| {
                    let t = Instant::now();
                    let (f, _) = screen(&mut r, fill);
                    let ms = t.elapsed().as_secs_f64() * 1e3;
                    r.recycle(f);
                    ms
                })
                .fold(f64::MAX, f64::min);
            let (bytes0, buffers0) = (r.stats.bytes, r.stats.buffers);
            let [cpu, gpu] = run(&mut r, &tex, &frame, size, 200);
            let mb = (r.stats.bytes - bytes0) as f64 / 200.0 / (1 << 20) as f64;
            println!(
                "screen {COLS}x{ROWS}, {fill:3}% full: {:6} instances, {mb:5.2} MiB/frame, {} new buffers in 200 frames | queue {build:6.3} ms | encode+commit min {:6.3} median {:6.3} ms | gpu min {:6.3} median {:6.3} ms",
                frame.insts.len(),
                r.stats.buffers - buffers0,
                cpu.0,
                cpu.1,
                gpu.0,
                gpu.1
            );
        }
        // What the fragment shader costs per kind of instance: 50,000 cell-sized
        // quads of each, and the clear alone.
        let size = (w as f32, h as f32);
        let uv = [0.0, 0.0, 8.0 / 4096.0, 18.0 / 4096.0];
        let (c1, c2) = ([0.9, 0.5, 0.7, 0.8], [0.5, 0.4, 0.9, 0.8]);
        let kinds: [(&str, Box<dyn Fn([f32; 4]) -> Inst>); 7] = [
            ("rect", Box::new(|rect| Inst { rect, color: c1, ..Default::default() })),
            ("round rect", Box::new(|rect| Inst { rect, color: c1, radius: 3.0, ..Default::default() })),
            ("span rect", Box::new(|rect| Inst { rect, color: c1, color2: c2, extra: [0.0, 3840.0, 0.0, 0.0], ..Default::default() })),
            ("glyph", Box::new(|rect| Inst { rect, uv, color: c1, color2: c1, kind: 1, ..Default::default() })),
            ("colour glyph", Box::new(|rect| Inst { rect, uv, color: [1.0; 4], kind: 2, ..Default::default() })),
            ("gradient rect", Box::new(|rect| Inst { rect, color: c1, color2: c2, kind: 3, radius: 3.0, ..Default::default() })),
            ("gradient border", Box::new(|rect| Inst { rect, color: c1, color2: c2, extra: [rect[0], rect[0] + rect[2], 1.0, 0.0], kind: 4, radius: 3.0, ..Default::default() })),
        ];
        let [_, clear] = run(&mut r, &tex, &Frame::new([0.07, 0.06, 0.1, 0.8]), size, 100);
        println!("clear only: gpu min {:.3} median {:.3} ms", clear.0, clear.1);
        for (name, make) in kinds {
            let [_, gpu] = run(&mut r, &tex, &tiles(50_000, size, make), size, 100);
            println!("50,000 x {name:15}: gpu min {:.3} median {:.3} ms", gpu.0, gpu.1);
        }
        // Overdraw: whole-target translucent rects on top of each other.
        for layers in [1, 4] {
            let mut f = Frame::new([0.07, 0.06, 0.1, 0.8]);
            for _ in 0..layers {
                f.rect(0.0, 0.0, size.0, size.1, [0.2, 0.2, 0.3, 0.5]);
            }
            let [_, gpu] = run(&mut r, &tex, &f, size, 100);
            println!("{layers} full-target rect(s): gpu min {:.3} median {:.3} ms", gpu.0, gpu.1);
        }
    }
}
