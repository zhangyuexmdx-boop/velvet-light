//! Safe Direct2D/DirectWrite drawing wrapper with hardware-first / software-fallback rendering,
//! bounded bitmap & text-layout caches, and reusable UTF-16 scratch buffers.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;

use velt_core::IconPixels;
use windows::Win32::Foundation::{COLORREF, HWND, POINT, RECT, SIZE};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F,
    D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_CLOSED,
    D2D1_FIGURE_END_OPEN, D2D1_GRADIENT_STOP, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ANTIALIAS_MODE, D2D1_ANTIALIAS_MODE_ALIASED, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
    D2D1_ARC_SEGMENT, D2D1_ARC_SIZE_LARGE, D2D1_ARC_SIZE_SMALL,
    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_PROPERTIES, D2D1_CAP_STYLE_ROUND,
    D2D1_COMPATIBLE_RENDER_TARGET_OPTIONS_NONE, D2D1_DASH_STYLE_CUSTOM,
    D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE, D2D1_EXTEND_MODE_CLAMP,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_GAMMA_2_2, D2D1_HWND_RENDER_TARGET_PROPERTIES,
    D2D1_LINE_JOIN_ROUND, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES, D2D1_PRESENT_OPTIONS_IMMEDIATELY,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_HARDWARE,
    D2D1_RENDER_TARGET_TYPE_SOFTWARE, D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES,
    D2D1_SWEEP_DIRECTION_CLOCKWISE, D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE,
    D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE, D2D1CreateFactory,
    ID2D1Bitmap, ID2D1Factory, ID2D1GeometrySink, ID2D1HwndRenderTarget, ID2D1LinearGradientBrush,
    ID2D1PathGeometry, ID2D1RenderTarget, ID2D1SolidColorBrush, ID2D1StrokeStyle,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_FONT_WEIGHT_REGULAR,
    DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_HIT_TEST_METRICS, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT, DWRITE_TEXT_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TEXT_METRICS,
    DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP,
    DWRITE_WORD_WRAPPING_WRAP, DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat,
    IDWriteTextLayout,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
    CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush,
    HBITMAP, HDC, HGDIOBJ, SelectObject,
};
use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, ULW_ALPHA, UpdateLayeredWindow};
use windows_core::{BOOL, Interface, PCWSTR, w};
use windows_numerics::{Matrix3x2, Vector2};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderPreference {
    Auto,
    Hardware,
    Software,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderBackend {
    Hardware,
    Software,
}

impl RenderBackend {
    pub fn label(self) -> &'static str {
        match self {
            Self::Hardware => "硬件加速",
            Self::Software => "软件渲染",
        }
    }
}

#[derive(Clone, Copy)]
pub struct ChartColors {
    pub stroke: D2D1_COLOR_F,
    pub fill: D2D1_COLOR_F,
    pub grid: D2D1_COLOR_F,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SidebarIcon {
    Processes,
    Performance,
    Models,
    Startup,
    Settings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UiGlyph {
    Eye,
    Warning,
    Leaf,
    ShieldCheck,
    Stop,
    Play,
    Restart,
    Folder,
    Pause,
    Copy,
    ZoomIn,
    ZoomOut,
    Scissors,
    Activity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TextAlign {
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FontStyle {
    Body,
    BodyMedium,
    Small,
    SmallMono,
    SmallMonoWrap,
    KpiValue,
    Brand,
    Mono,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn contains(self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.x + self.w && py >= self.y && py <= self.y + self.h
    }

    pub fn intersect(self, other: Self) -> Option<Self> {
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = (self.x + self.w).min(other.x + other.w);
        let y1 = (self.y + self.h).min(other.y + other.h);
        if x1 > x0 && y1 > y0 {
            Some(Self::new(x0, y0, x1 - x0, y1 - y0))
        } else {
            None
        }
    }

    fn to_d2d(self) -> D2D_RECT_F {
        D2D_RECT_F {
            left: self.x.round(),
            top: self.y.round(),
            right: (self.x + self.w).round(),
            bottom: (self.y + self.h).round(),
        }
    }
}

struct ChartGeometry {
    key: (u64, [u32; 5]),
    area: ID2D1PathGeometry,
    line: ID2D1PathGeometry,
}

const TEXT_LAYOUT_CAPACITY: usize = 2048;

#[derive(Clone, PartialEq, Eq, Hash)]
struct TextLayoutKey {
    text: String,
    style: FontStyle,
    width: u32,
    height: u32,
    align: TextAlign,
    font_scale_pct: u8,
}

const LRU_NONE: usize = usize::MAX;

struct TextLayoutNode {
    key: TextLayoutKey,
    layout: IDWriteTextLayout,
    prev: usize,
    next: usize,
}

struct TextLayoutCache {
    index: HashMap<TextLayoutKey, usize>,
    nodes: Vec<TextLayoutNode>,
    head: usize,
    tail: usize,
    lookup: TextLayoutKey,
}

impl TextLayoutCache {
    fn new() -> Self {
        Self {
            index: HashMap::with_capacity(TEXT_LAYOUT_CAPACITY),
            nodes: Vec::with_capacity(TEXT_LAYOUT_CAPACITY),
            head: LRU_NONE,
            tail: LRU_NONE,
            lookup: TextLayoutKey {
                text: String::with_capacity(512),
                style: FontStyle::Body,
                width: 0,
                height: 0,
                align: TextAlign::Left,
                font_scale_pct: 100,
            },
        }
    }

    fn clear(&mut self) {
        self.index.clear();
        self.nodes.clear();
        self.head = LRU_NONE;
        self.tail = LRU_NONE;
        self.lookup.text.clear();
    }

    fn clear_and_shrink(&mut self) {
        self.clear();
        self.index.shrink_to_fit();
        self.nodes.shrink_to_fit();
        self.lookup.text.shrink_to(512);
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.nodes.len()
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    #[cfg(test)]
    fn contains_key(&self, key: &TextLayoutKey) -> bool {
        self.index.contains_key(key)
    }

    fn touch(&mut self, idx: usize) {
        if idx == self.tail || self.nodes.len() <= 1 {
            return;
        }
        let prev = self.nodes[idx].prev;
        let next = self.nodes[idx].next;
        if prev != LRU_NONE {
            self.nodes[prev].next = next;
        } else {
            self.head = next;
        }
        if next != LRU_NONE {
            self.nodes[next].prev = prev;
        }
        self.nodes[idx].prev = self.tail;
        self.nodes[idx].next = LRU_NONE;
        if self.tail != LRU_NONE {
            self.nodes[self.tail].next = idx;
        }
        self.tail = idx;
        if self.head == LRU_NONE {
            self.head = idx;
        }
    }

    fn get_and_touch(&mut self) -> Option<IDWriteTextLayout> {
        let idx = *self.index.get(&self.lookup)?;
        self.touch(idx);
        Some(self.nodes[idx].layout.clone())
    }

    fn insert(&mut self, layout: IDWriteTextLayout) {
        let key = self.lookup.clone();
        if self.nodes.len() < TEXT_LAYOUT_CAPACITY {
            let idx = self.nodes.len();
            let prev = self.tail;
            self.nodes.push(TextLayoutNode {
                key: key.clone(),
                layout,
                prev,
                next: LRU_NONE,
            });
            if prev != LRU_NONE {
                self.nodes[prev].next = idx;
            } else {
                self.head = idx;
            }
            self.tail = idx;
            self.index.insert(key, idx);
        } else if self.head != LRU_NONE {
            let idx = self.head;
            self.index.remove(&self.nodes[idx].key);
            self.nodes[idx].key = key.clone();
            self.nodes[idx].layout = layout;
            self.index.insert(key, idx);
            self.touch(idx);
        }
    }
}

const VECTOR_ICON_CAPACITY: usize = 128;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum VectorIcon {
    Sidebar(SidebarIcon),
    Glyph(UiGlyph),
    Placeholder,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct VectorIconKey {
    icon: VectorIcon,
    rect: [u32; 4],
    colors: [[u32; 4]; 3],
    dpi: u32,
}

struct IconBitmap {
    bitmap: ID2D1Bitmap,
    bounds: Rect,
}

#[must_use = "ClipGuard pops the clip when dropped"]
pub struct ClipGuard {
    target: Option<ID2D1RenderTarget>,
    clip_depth: Rc<Cell<u32>>,
}

impl Drop for ClipGuard {
    fn drop(&mut self) {
        if let Some(target) = &self.target {
            let depth = self.clip_depth.get();
            debug_assert!(depth > 0, "D2D clip stack underflow");
            self.clip_depth.set(depth.saturating_sub(1));
            // SAFETY: Paired with push_clip() on the active render target.
            unsafe {
                target.PopAxisAlignedClip();
            }
        }
    }
}

struct VectorCanvas<'a> {
    factory: &'a ID2D1Factory,
    target: &'a ID2D1RenderTarget,
    brush: &'a ID2D1SolidColorBrush,
    round_style: Option<&'a ID2D1StrokeStyle>,
}

struct LayeredSurface {
    hwnd: HWND,
    hdc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    width: u32,
    height: u32,
}

pub struct Painter {
    charts: RefCell<Vec<Option<ChartGeometry>>>,
    pixel_size: (u32, u32),
    factory: ID2D1Factory,
    dwrite: IDWriteFactory,
    target: Option<ID2D1RenderTarget>,
    hwnd_target: Option<ID2D1HwndRenderTarget>,
    layered: Option<LayeredSurface>,
    brush: Option<ID2D1SolidColorBrush>,
    gradients: RefCell<[Option<(u64, ID2D1LinearGradientBrush)>; 8]>,
    gradient_rr: Cell<usize>,
    dashed_style: Option<ID2D1StrokeStyle>,
    round_style: Option<ID2D1StrokeStyle>,
    bitmap_cache: HashMap<String, Option<ID2D1Bitmap>>,
    bitmap_order: VecDeque<String>,
    text_width_cache: RefCell<[HashMap<String, f32>; 8]>,
    text_width_order: RefCell<[VecDeque<String>; 8]>,
    text_layout_cache: RefCell<TextLayoutCache>,
    vector_icons: RefCell<HashMap<VectorIconKey, IconBitmap>>,
    vector_icon_order: RefCell<VecDeque<VectorIconKey>>,
    utf16_buf: RefCell<Vec<u16>>,
    bgra_buf: RefCell<Vec<u8>>,
    aa_mode: Cell<Option<D2D1_ANTIALIAS_MODE>>,
    clip_depth: Rc<Cell<u32>>,
    backend: RenderBackend,
    render_pref: RenderPreference,
    dpi: u32,
    font_scale_pct: u8,
    fmt_body: IDWriteTextFormat,
    fmt_body_med: IDWriteTextFormat,
    fmt_small: IDWriteTextFormat,
    fmt_small_mono: IDWriteTextFormat,
    fmt_small_mono_wrap: IDWriteTextFormat,
    fmt_kpi: IDWriteTextFormat,
    fmt_brand: IDWriteTextFormat,
    fmt_mono: IDWriteTextFormat,
}

fn make_format(
    dwrite: &IDWriteFactory,
    family: PCWSTR,
    weight: DWRITE_FONT_WEIGHT,
    size: f32,
    wrap: bool,
) -> windows_core::Result<IDWriteTextFormat> {
    // SAFETY: DirectWrite factory creates immutable-layout text format with static font name.
    unsafe {
        let fmt = dwrite.CreateTextFormat(
            family,
            None,
            weight,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size,
            w!("zh-CN"),
        )?;
        if wrap {
            fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR)?;
            fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP)?;
        } else {
            fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        }
        let trimming_sign = dwrite.CreateEllipsisTrimmingSign(&fmt)?;
        let trimming = DWRITE_TRIMMING {
            granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
            delimiter: 0,
            delimiterCount: 0,
        };
        fmt.SetTrimming(&trimming, Some(&trimming_sign))?;
        Ok(fmt)
    }
}

#[allow(clippy::type_complexity)]
fn build_formats(
    dwrite: &IDWriteFactory,
    ui_font: PCWSTR,
    mono_font: PCWSTR,
    scale_pct: u8,
) -> windows_core::Result<(
    IDWriteTextFormat,
    IDWriteTextFormat,
    IDWriteTextFormat,
    IDWriteTextFormat,
    IDWriteTextFormat,
    IDWriteTextFormat,
    IDWriteTextFormat,
    IDWriteTextFormat,
)> {
    let s = (scale_pct as f32) / 100.0;
    Ok((
        make_format(dwrite, ui_font, DWRITE_FONT_WEIGHT_REGULAR, 13.0 * s, false)?,
        make_format(dwrite, ui_font, DWRITE_FONT_WEIGHT_MEDIUM, 13.0 * s, false)?,
        make_format(dwrite, ui_font, DWRITE_FONT_WEIGHT_REGULAR, 11.0 * s, false)?,
        make_format(
            dwrite,
            mono_font,
            DWRITE_FONT_WEIGHT_REGULAR,
            11.0 * s,
            false,
        )?,
        make_format(
            dwrite,
            mono_font,
            DWRITE_FONT_WEIGHT_REGULAR,
            11.0 * s,
            true,
        )?,
        make_format(
            dwrite,
            ui_font,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            19.0 * s,
            false,
        )?,
        make_format(
            dwrite,
            ui_font,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            14.0 * s,
            false,
        )?,
        make_format(
            dwrite,
            mono_font,
            DWRITE_FONT_WEIGHT_REGULAR,
            12.0 * s,
            false,
        )?,
    ))
}

/// Split before constructing any Direct2D geometry. Missing seconds are
/// represented by NaN, never by an invented measured value or coordinate.
fn measured_segments(values: &[f32]) -> impl Iterator<Item = std::ops::Range<usize>> + '_ {
    let mut start = 0;
    std::iter::from_fn(move || {
        while start < values.len() && !values[start].is_finite() {
            start += 1;
        }
        let first = start;
        while start < values.len() && values[start].is_finite() {
            start += 1;
        }
        (first != start).then_some(first..start)
    })
}

fn pack_color(color: &D2D1_COLOR_F) -> u64 {
    let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u64;
    (q(color.a) << 24) | (q(color.r) << 16) | (q(color.g) << 8) | q(color.b)
}

impl Painter {
    pub fn new(dpi: u32, font_scale_pct: u8) -> windows_core::Result<Self> {
        let clamped_scale = match font_scale_pct {
            95 | 100 | 110 => font_scale_pct,
            _ => 100,
        };
        // SAFETY: Standard D2D1 & DirectWrite factory initialization.
        unsafe {
            let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;

            let ui_font = w!("Microsoft YaHei UI");
            let mono_font = w!("Cascadia Mono");
            let (
                fmt_body,
                fmt_body_med,
                fmt_small,
                fmt_small_mono,
                fmt_small_mono_wrap,
                fmt_kpi,
                fmt_brand,
                fmt_mono,
            ) = build_formats(&dwrite, ui_font, mono_font, clamped_scale)?;

            let dashed_props = D2D1_STROKE_STYLE_PROPERTIES {
                dashStyle: D2D1_DASH_STYLE_CUSTOM,
                ..Default::default()
            };
            let dashed_style = factory
                .CreateStrokeStyle(&dashed_props, Some(&[5.0, 4.0]))
                .ok();
            let round_props = D2D1_STROKE_STYLE_PROPERTIES {
                startCap: D2D1_CAP_STYLE_ROUND,
                endCap: D2D1_CAP_STYLE_ROUND,
                dashCap: D2D1_CAP_STYLE_ROUND,
                lineJoin: D2D1_LINE_JOIN_ROUND,
                miterLimit: 10.0,
                ..Default::default()
            };
            let round_style = factory.CreateStrokeStyle(&round_props, None).ok();
            Ok(Self {
                charts: RefCell::new(vec![None, None, None]),
                pixel_size: (0, 0),
                factory,
                dwrite,
                target: None,
                hwnd_target: None,
                layered: None,
                brush: None,
                gradients: RefCell::new(std::array::from_fn(|_| None)),
                gradient_rr: Cell::new(0),
                dashed_style,
                round_style,
                bitmap_cache: HashMap::new(),
                bitmap_order: VecDeque::new(),
                text_width_cache: RefCell::new(std::array::from_fn(|_| HashMap::new())),
                text_width_order: RefCell::new(std::array::from_fn(|_| VecDeque::new())),
                text_layout_cache: RefCell::new(TextLayoutCache::new()),
                vector_icons: RefCell::new(HashMap::with_capacity(VECTOR_ICON_CAPACITY)),
                vector_icon_order: RefCell::new(VecDeque::with_capacity(VECTOR_ICON_CAPACITY)),
                utf16_buf: RefCell::new(Vec::with_capacity(512)),
                bgra_buf: RefCell::new(Vec::with_capacity(4096)),
                aa_mode: Cell::new(None),
                clip_depth: Rc::new(Cell::new(0)),
                backend: RenderBackend::Hardware,
                render_pref: RenderPreference::Auto,
                dpi: dpi.max(96),
                font_scale_pct: clamped_scale,
                fmt_body,
                fmt_body_med,
                fmt_small,
                fmt_small_mono,
                fmt_small_mono_wrap,
                fmt_kpi,
                fmt_brand,
                fmt_mono,
            })
        }
    }

    pub fn font_scale(&self) -> f32 {
        self.font_scale_pct as f32 / 100.0
    }

    pub fn set_font_scale(&mut self, scale_pct: u8) {
        let clamped = match scale_pct {
            95 | 100 | 110 => scale_pct,
            _ => 100,
        };
        if self.font_scale_pct == clamped {
            return;
        }
        let ui_font = w!("Microsoft YaHei UI");
        let mono_font = w!("Cascadia Mono");
        if let Ok((b, bm, s, sm, smw, kpi, br, m)) =
            build_formats(&self.dwrite, ui_font, mono_font, clamped)
        {
            self.font_scale_pct = clamped;
            self.fmt_body = b;
            self.fmt_body_med = bm;
            self.fmt_small = s;
            self.fmt_small_mono = sm;
            self.fmt_small_mono_wrap = smw;
            self.fmt_kpi = kpi;
            self.fmt_brand = br;
            self.fmt_mono = m;
            self.text_layout_cache.get_mut().clear();
            self.vector_icons.get_mut().clear();
            self.vector_icon_order.get_mut().clear();
            for map in self.text_width_cache.borrow_mut().iter_mut() {
                map.clear();
            }
            for order in self.text_width_order.borrow_mut().iter_mut() {
                order.clear();
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn chart_revision(&self, slot: usize) -> Option<u64> {
        self.charts
            .borrow()
            .get(slot)?
            .as_ref()
            .map(|chart| chart.key.0)
    }

    pub(crate) fn viewport_dip(&self) -> (f32, f32) {
        let scale = 96.0 / self.dpi as f32;
        (
            self.pixel_size.0 as f32 * scale,
            self.pixel_size.1 as f32 * scale,
        )
    }

    pub fn dpi(&self) -> u32 {
        self.dpi
    }

    pub fn backend(&self) -> RenderBackend {
        self.backend
    }

    pub fn render_preference(&self) -> RenderPreference {
        self.render_pref
    }

    pub fn set_render_preference(&mut self, pref: RenderPreference) {
        if self.render_pref != pref {
            self.render_pref = pref;
            self.discard_resources();
        }
    }

    pub fn toggle_software(&mut self) {
        let next = match self.render_pref {
            RenderPreference::Software => RenderPreference::Auto,
            _ => RenderPreference::Software,
        };
        self.set_render_preference(next);
    }

    pub fn release_gpu_resources(&mut self) {
        self.discard_resources();
    }

    /// Cold-path cache trim invoked when the main window hides to the system tray.
    pub fn trim_caches(&mut self) {
        self.discard_resources();
        self.vector_icons.get_mut().shrink_to_fit();
        self.vector_icon_order.get_mut().shrink_to_fit();
        self.text_layout_cache.get_mut().clear_and_shrink();
    }

    pub fn discard_resources(&mut self) {
        self.vector_icons.get_mut().clear();
        self.vector_icon_order.get_mut().clear();
        self.text_layout_cache.get_mut().clear();
        self.bitmap_cache.clear();
        self.bitmap_cache.shrink_to_fit();
        self.bitmap_order.clear();
        self.bitmap_order.shrink_to_fit();
        for cache in self.text_width_cache.get_mut() {
            cache.clear();
            cache.shrink_to_fit();
        }
        for order in self.text_width_order.get_mut() {
            order.clear();
            order.shrink_to_fit();
        }
        let wide = self.utf16_buf.get_mut();
        wide.clear();
        wide.shrink_to(512);
        let bgra = self.bgra_buf.get_mut();
        bgra.clear();
        bgra.shrink_to(4096);
        self.charts
            .get_mut()
            .iter_mut()
            .for_each(|chart| *chart = None);
        self.pixel_size = (0, 0);
        self.aa_mode.set(None);
        self.clip_depth.set(0);
        self.brush = None;
        for slot in self.gradients.get_mut() {
            *slot = None;
        }
        self.gradient_rr.set(0);
        self.target = None;
        self.hwnd_target = None;
        if let Some(surface) = self.layered.take() {
            // SAFETY: The bitmap is selected into our private memory DC and both objects
            // are owned by this painter; deselect before deleting.
            unsafe {
                let _ = SelectObject(surface.hdc, surface.old);
                let _ = DeleteObject(surface.bitmap.into());
                let _ = DeleteDC(surface.hdc);
            }
        }
    }

    pub fn set_dpi(&mut self, dpi: u32) {
        self.vector_icons.get_mut().clear();
        self.vector_icon_order.get_mut().clear();
        self.dpi = dpi.max(96);
        if self.layered.is_some() {
            self.discard_resources();
            return;
        }
        if let Some(target) = &self.hwnd_target {
            // SAFETY: target is a live ID2D1HwndRenderTarget owned by self; dpi >= 96.
            unsafe {
                target.SetDpi(self.dpi as f32, self.dpi as f32);
            }
        }
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 || self.pixel_size == (width, height) {
            return;
        }
        if let Some(target) = &self.hwnd_target {
            self.pixel_size = (width, height);
            let size = D2D_SIZE_U { width, height };
            // SAFETY: target is a live ID2D1HwndRenderTarget and size is non-zero.
            unsafe {
                if target.Resize(&size).is_err() {
                    self.discard_resources();
                }
            }
        }
    }

    pub fn ensure_target(&mut self, hwnd: HWND) -> windows_core::Result<()> {
        if self.hwnd_target.is_some() {
            return Ok(());
        }
        if self.layered.is_some() {
            self.discard_resources();
        }

        let mut rc = RECT::default();
        // SAFETY: hwnd is a valid window handle and rc is a stack-allocated RECT.
        unsafe {
            let _ = GetClientRect(hwnd, &mut rc);
        }
        let width = (rc.right - rc.left).max(1) as u32;
        let height = (rc.bottom - rc.top).max(1) as u32;

        let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
            hwnd,
            pixelSize: D2D_SIZE_U { width, height },
            presentOptions: D2D1_PRESENT_OPTIONS_IMMEDIATELY,
        };

        let make_props = |rt_type| D2D1_RENDER_TARGET_PROPERTIES {
            r#type: rt_type,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: self.dpi as f32,
            dpiY: self.dpi as f32,
            ..Default::default()
        };

        // Hardware first; automatically fall back to Direct2D software rasterization (headless Server / RDP).
        let (target, backend) = match self.render_pref {
            RenderPreference::Software => {
                // SAFETY: self.factory is a live ID2D1Factory; props and hwnd_props are valid stack structs.
                let sw = unsafe {
                    self.factory.CreateHwndRenderTarget(
                        &make_props(D2D1_RENDER_TARGET_TYPE_SOFTWARE),
                        &hwnd_props,
                    )?
                };
                (sw, RenderBackend::Software)
            }
            RenderPreference::Hardware | RenderPreference::Auto => {
                // SAFETY: self.factory is a live ID2D1Factory; props and hwnd_props are valid stack structs.
                let hw = unsafe {
                    self.factory.CreateHwndRenderTarget(
                        &make_props(D2D1_RENDER_TARGET_TYPE_HARDWARE),
                        &hwnd_props,
                    )
                };
                match hw {
                    Ok(t) => (t, RenderBackend::Hardware),
                    Err(_) => {
                        // SAFETY: self.factory is a live ID2D1Factory; software fallback uses valid stack structs.
                        let sw = unsafe {
                            self.factory.CreateHwndRenderTarget(
                                &make_props(D2D1_RENDER_TARGET_TYPE_SOFTWARE),
                                &hwnd_props,
                            )?
                        };
                        (sw, RenderBackend::Software)
                    }
                }
            }
        };

        // SAFETY: target was just created above and is valid on the UI thread.
        unsafe {
            target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE);
        }
        // SAFETY: target is valid and the brush color struct lives for the duration of the call.
        let brush = unsafe {
            target.CreateSolidColorBrush(
                &D2D1_COLOR_F {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 1.0,
                },
                None,
            )?
        };

        self.pixel_size = (width, height);
        self.target = Some(target.cast()?);
        self.hwnd_target = Some(target);
        self.brush = Some(brush);
        self.backend = backend;
        Ok(())
    }

    pub fn begin(&mut self, hwnd: HWND, clear_color: D2D1_COLOR_F) -> windows_core::Result<()> {
        self.ensure_target(hwnd)?;
        let mut rc = RECT::default();
        // SAFETY: hwnd is a valid window handle and rc is stack-allocated.
        if unsafe { GetClientRect(hwnd, &mut rc).is_ok() } {
            let cw = (rc.right - rc.left).max(0) as u32;
            let ch = (rc.bottom - rc.top).max(0) as u32;
            if cw > 0 && ch > 0 && self.pixel_size != (cw, ch) {
                self.resize(cw, ch);
                self.ensure_target(hwnd)?;
            }
        }
        self.aa_mode.set(None);
        self.clip_depth.set(0);
        if let Some(target) = &self.target {
            let (mut dx, mut dy) = (0.0f32, 0.0f32);
            // SAFETY: target is a live ID2D1HwndRenderTarget; BeginDraw/Clear are paired with end().
            unsafe {
                target.GetDpi(&mut dx, &mut dy);
                let target_dpi = self.dpi.max(96) as f32;
                if (dx - target_dpi).abs() > 0.01 || (dy - target_dpi).abs() > 0.01 {
                    target.SetDpi(target_dpi, target_dpi);
                }
                target.BeginDraw();
                target.Clear(Some(&clear_color));
            }
        }
        Ok(())
    }

    /// Begins a premultiplied-alpha frame rendered into a DIB and presented with
    /// `UpdateLayeredWindow`. Used by the floating pill so rounded edges stay smooth.
    pub fn begin_layered(
        &mut self,
        hwnd: HWND,
        clear_color: D2D1_COLOR_F,
    ) -> windows_core::Result<()> {
        let mut rc = RECT::default();
        // SAFETY: hwnd is a live pill window; rc is stack allocated.
        let ok = unsafe { GetClientRect(hwnd, &mut rc).is_ok() };
        let width = if ok {
            (rc.right - rc.left).max(1) as u32
        } else {
            1
        };
        let height = if ok {
            (rc.bottom - rc.top).max(1) as u32
        } else {
            1
        };
        if self
            .layered
            .as_ref()
            .is_none_or(|s| s.hwnd != hwnd || s.width != width || s.height != height)
        {
            self.discard_resources();
            // SAFETY: Creates an owned memory DC and 32-bit top-down DIB used only by this painter.
            let surface = unsafe {
                let hdc = CreateCompatibleDC(None);
                if hdc.is_invalid() {
                    return Err(windows_core::Error::from(
                        windows::Win32::Foundation::E_FAIL,
                    ));
                }
                let info = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: width as i32,
                        biHeight: -(height as i32),
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB.0,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let mut bits = std::ptr::null_mut();
                let bitmap =
                    CreateDIBSection(Some(hdc), &info, DIB_RGB_COLORS, &mut bits, None, 0)?;
                if bitmap.is_invalid() {
                    let _ = DeleteDC(hdc);
                    return Err(windows_core::Error::from(
                        windows::Win32::Foundation::E_FAIL,
                    ));
                }
                let old = SelectObject(hdc, bitmap.into());
                LayeredSurface {
                    hwnd,
                    hdc,
                    bitmap,
                    old,
                    width,
                    height,
                }
            };
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: self.dpi as f32,
                dpiY: self.dpi as f32,
                ..Default::default()
            };
            // SAFETY: factory and surface HDC are live; BindDC rect matches the DIB size.
            let dc_target = unsafe {
                let target = self.factory.CreateDCRenderTarget(&props)?;
                let bind = RECT {
                    left: 0,
                    top: 0,
                    right: width as i32,
                    bottom: height as i32,
                };
                target.BindDC(surface.hdc, &bind)?;
                target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
                target
            };
            // SAFETY: dc_target is live and owned by self through the generic target.
            let brush = unsafe {
                dc_target.CreateSolidColorBrush(
                    &D2D1_COLOR_F {
                        r: 0.0,
                        g: 0.0,
                        b: 0.0,
                        a: 1.0,
                    },
                    None,
                )?
            };
            self.pixel_size = (width, height);
            self.target = Some(dc_target.cast()?);
            self.brush = Some(brush);
            self.layered = Some(surface);
            self.backend = RenderBackend::Software;
        }
        self.aa_mode.set(None);
        self.clip_depth.set(0);
        if let Some(target) = &self.target {
            // SAFETY: target is the live DC render target; BeginDraw pairs with end_layered().
            unsafe {
                target.SetDpi(self.dpi as f32, self.dpi as f32);
                target.BeginDraw();
                target.Clear(Some(&clear_color));
            }
        }
        Ok(())
    }

    /// Ends a layered frame and presents it with per-pixel alpha. `opacity_pct`
    /// scales the whole window without disabling the smooth alpha edges.
    pub fn end_layered(&mut self, opacity_pct: u8) {
        debug_assert_eq!(
            self.clip_depth.get(),
            0,
            "unbalanced D2D clip stack at end_layered()"
        );
        let Some(surface) = &self.layered else {
            return;
        };
        let mut failed = false;
        if let Some(target) = &self.target {
            // SAFETY: Paired BeginDraw from begin_layered(); errors discard the target.
            let res = unsafe { target.EndDraw(None, None) };
            failed = res.is_err();
        }
        if failed {
            self.discard_resources();
            return;
        }
        let alpha = ((u32::from(opacity_pct.clamp(0, 100)) * 255) / 100) as u8;
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: alpha,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let size = SIZE {
            cx: surface.width as i32,
            cy: surface.height as i32,
        };
        let src = POINT { x: 0, y: 0 };
        // SAFETY: surface owns a live DIB HDC matching the window size; UpdateLayeredWindow
        // consumes the premultiplied pixels for the lifetime of this call.
        unsafe {
            let _ = GdiFlush();
            let _ = UpdateLayeredWindow(
                surface.hwnd,
                None,
                None,
                Some(&size),
                Some(surface.hdc),
                Some(&src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
        }
    }

    pub fn end(&mut self) {
        debug_assert_eq!(
            self.clip_depth.get(),
            0,
            "unbalanced D2D clip stack at end()"
        );
        if let Some(target) = &self.target {
            // SAFETY: target is a live ID2D1HwndRenderTarget with an active BeginDraw frame.
            let res = unsafe { target.EndDraw(None, None) };
            if res.is_err() {
                self.discard_resources();
            }
        }
    }

    fn active_target(&self) -> Option<&ID2D1RenderTarget> {
        self.target.as_ref()
    }

    fn set_color(
        &self,
        color: &D2D1_COLOR_F,
    ) -> Option<(&ID2D1RenderTarget, &ID2D1SolidColorBrush)> {
        let target = self.active_target()?;
        let brush = self.brush.as_ref()?;
        // SAFETY: brush is a live ID2D1SolidColorBrush owned by self.
        unsafe {
            brush.SetColor(color);
        }
        Some((target, brush))
    }

    fn set_aa_mode(&self, target: &ID2D1RenderTarget, mode: D2D1_ANTIALIAS_MODE) {
        if self.aa_mode.get() != Some(mode) {
            self.aa_mode.set(Some(mode));
            // SAFETY: target is a live ID2D1RenderTarget owned by self.
            unsafe {
                target.SetAntialiasMode(mode);
            }
        }
    }

    #[inline(never)]
    pub fn fill_rect(&self, rect: Rect, color: &D2D1_COLOR_F) {
        if let Some((target, brush)) = self.set_color(color) {
            self.set_aa_mode(target, D2D1_ANTIALIAS_MODE_ALIASED);
            // SAFETY: target and brush are live resources from the same render target.
            unsafe {
                target.FillRectangle(&rect.to_d2d(), brush);
            }
        }
    }

    #[inline(never)]
    pub fn fill_rounded_rect(&self, rect: Rect, radius: f32, color: &D2D1_COLOR_F) {
        if let Some(canvas) = self.vector_canvas() {
            canvas.fill_rounded_rect(rect, radius, color);
        }
    }

    /// Two-stop gradient fill. Brushes are cached per color pair and axis, so
    /// steady-state frames issue no resource creation or heap allocation.
    #[inline(never)]
    pub fn fill_rounded_rect_gradient(
        &self,
        rect: Rect,
        radius: f32,
        a: &D2D1_COLOR_F,
        b: &D2D1_COLOR_F,
    ) {
        self.fill_gradient(rect, radius, a, b, false);
    }

    /// Axis-aware gradient fill (`vertical` runs top to bottom).
    #[inline(never)]
    pub fn fill_rect_gradient(
        &self,
        rect: Rect,
        a: &D2D1_COLOR_F,
        b: &D2D1_COLOR_F,
        vertical: bool,
    ) {
        self.fill_gradient(rect, 0.0, a, b, vertical);
    }

    /// Soft amethyst halo used to lift porcelain cards off the mist canvas.
    #[inline(never)]
    pub fn draw_mist_shadow(&self, rect: Rect, radius: f32, alpha_scale: f32) {
        for (expand, alpha) in [(7.0, 0.035), (4.0, 0.05), (1.5, 0.07)] {
            self.fill_rounded_rect(
                Rect::new(
                    rect.x - expand,
                    rect.y - expand + 2.0,
                    rect.w + expand * 2.0,
                    rect.h + expand * 2.0,
                ),
                radius + expand * 0.5,
                &D2D1_COLOR_F {
                    r: 0.37,
                    g: 0.28,
                    b: 0.56,
                    a: alpha * alpha_scale,
                },
            );
        }
    }

    fn fill_gradient(
        &self,
        rect: Rect,
        radius: f32,
        a: &D2D1_COLOR_F,
        b: &D2D1_COLOR_F,
        vertical: bool,
    ) {
        if rect.w <= 0.0 || rect.h <= 0.0 {
            return;
        }
        let Some(target) = self.active_target() else {
            return;
        };
        let key = ((pack_color(a) << 32) | pack_color(b)) << 1 | u64::from(vertical);
        let mut cache = self.gradients.borrow_mut();
        let mut idx = None;
        for (i, slot) in cache.iter().enumerate() {
            if slot.as_ref().is_some_and(|(k, _)| *k == key) {
                idx = Some(i);
                break;
            }
        }
        let idx = match idx {
            Some(i) => i,
            None => {
                let stops = [
                    D2D1_GRADIENT_STOP {
                        position: 0.0,
                        color: *a,
                    },
                    D2D1_GRADIENT_STOP {
                        position: 1.0,
                        color: *b,
                    },
                ];
                // SAFETY: stops are two valid entries; the collection and brush belong to target.
                let brush = unsafe {
                    target
                        .CreateGradientStopCollection(
                            &stops,
                            D2D1_GAMMA_2_2,
                            D2D1_EXTEND_MODE_CLAMP,
                        )
                        .and_then(|collection| {
                            target.CreateLinearGradientBrush(
                                &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                                    startPoint: Vector2 { X: 0.0, Y: 0.0 },
                                    endPoint: Vector2 { X: 1.0, Y: 0.0 },
                                },
                                None,
                                &collection,
                            )
                        })
                };
                let Ok(brush) = brush else {
                    return;
                };
                let i = cache
                    .iter()
                    .position(|slot| slot.is_none())
                    .unwrap_or_else(|| {
                        let next = self.gradient_rr.get();
                        self.gradient_rr.set((next + 1) % cache.len());
                        next
                    });
                cache[i] = Some((key, brush));
                i
            }
        };
        let Some((_, brush)) = cache[idx].as_ref() else {
            return;
        };
        let rect_d2d = rect.to_d2d();
        // SAFETY: brush belongs to target; endpoints are finite UI coordinates.
        unsafe {
            let (start, end) = if vertical {
                (
                    Vector2 {
                        X: rect_d2d.left,
                        Y: rect_d2d.top,
                    },
                    Vector2 {
                        X: rect_d2d.left,
                        Y: rect_d2d.bottom,
                    },
                )
            } else {
                (
                    Vector2 {
                        X: rect_d2d.left,
                        Y: rect_d2d.top,
                    },
                    Vector2 {
                        X: rect_d2d.right,
                        Y: rect_d2d.top,
                    },
                )
            };
            brush.SetStartPoint(start);
            brush.SetEndPoint(end);
            target.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: rect_d2d,
                    radiusX: radius,
                    radiusY: radius,
                },
                brush,
            );
        }
    }

    #[inline(never)]
    pub fn stroke_rounded_rect(&self, rect: Rect, radius: f32, width: f32, color: &D2D1_COLOR_F) {
        if let Some(canvas) = self.vector_canvas() {
            canvas.stroke_rounded_rect(rect, radius, width, color);
        }
    }

    #[inline(never)]
    pub fn draw_shadow_rounded_rect(&self, rect: Rect, radius: f32, alpha_scale: f32) {
        for (expand, alpha) in [(6.0, 0.035), (3.0, 0.06), (1.0, 0.09)] {
            let sr = Rect::new(
                rect.x - expand,
                rect.y - expand + 2.0,
                rect.w + expand * 2.0,
                rect.h + expand * 2.0,
            );
            self.fill_rounded_rect(
                sr,
                radius + expand * 0.5,
                &D2D1_COLOR_F {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: alpha * alpha_scale,
                },
            );
        }
    }

    #[inline(never)]
    pub fn draw_line(&self, x0: f32, y0: f32, x1: f32, y1: f32, width: f32, color: &D2D1_COLOR_F) {
        if let Some((target, brush)) = self.set_color(color) {
            self.set_aa_mode(
                target,
                if x0 == x1 || y0 == y1 {
                    D2D1_ANTIALIAS_MODE_ALIASED
                } else {
                    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE
                },
            );
            // SAFETY: target and brush are live resources from the same render target.
            unsafe {
                target.DrawLine(
                    Vector2 { X: x0, Y: y0 },
                    Vector2 { X: x1, Y: y1 },
                    brush,
                    width,
                    None,
                );
            }
        }
    }

    #[inline(never)]
    pub fn draw_chevron(&self, rect: Rect, expanded: bool, color: &D2D1_COLOR_F) {
        if let Some((target, brush)) = self.set_color(color) {
            self.set_aa_mode(target, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            let cx = (rect.x + rect.w * 0.5).round();
            let cy = (rect.y + rect.h * 0.5).round();
            let stroke_style = self.round_style.as_ref();
            let (p0, p1, p2) = if expanded {
                (
                    Vector2 {
                        X: cx - 4.2,
                        Y: cy - 2.0,
                    },
                    Vector2 { X: cx, Y: cy + 2.4 },
                    Vector2 {
                        X: cx + 4.2,
                        Y: cy - 2.0,
                    },
                )
            } else {
                (
                    Vector2 {
                        X: cx - 2.0,
                        Y: cy - 4.2,
                    },
                    Vector2 { X: cx + 2.4, Y: cy },
                    Vector2 {
                        X: cx - 2.0,
                        Y: cy + 4.2,
                    },
                )
            };
            // SAFETY: target, brush, and optional round_style are live resources from the same factory/target.
            unsafe {
                target.DrawLine(p0, p1, brush, 1.75, stroke_style);
                target.DrawLine(p1, p2, brush, 1.75, stroke_style);
            }
        }
    }

    #[inline(never)]
    pub fn draw_sparkline(
        &self,
        rect: Rect,
        values: &[f32],
        max_val: f32,
        width: f32,
        color: D2D1_COLOR_F,
    ) {
        if values.len() < 2 || max_val <= 0.0 || rect.w <= 2.0 || rect.h <= 2.0 {
            return;
        }
        let step_x = rect.w / (values.len() - 1) as f32;
        if let Some((target, brush)) = self.set_color(&color) {
            self.set_aa_mode(target, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            // SAFETY: target and brush are active render resources from the same target.
            unsafe {
                for segment in measured_segments(values) {
                    let mut previous = None;
                    for i in segment {
                        let cur = Vector2 {
                            X: rect.x + i as f32 * step_x,
                            Y: rect.y + rect.h - (values[i].clamp(0.0, max_val) / max_val) * rect.h,
                        };
                        if let Some(prev) = previous {
                            target.DrawLine(prev, cur, brush, width, None);
                        }
                        previous = Some(cur);
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    pub fn draw_ring_progress(
        &self,
        cx: f32,
        cy: f32,
        radius: f32,
        thickness: f32,
        pct: f32,
        track: D2D1_COLOR_F,
        fill: D2D1_COLOR_F,
    ) {
        const SEGS: usize = 24;
        let step = std::f32::consts::TAU / SEGS as f32;
        let start = -std::f32::consts::FRAC_PI_2;
        let draw_arc = |segs: usize, color: D2D1_COLOR_F| {
            if segs == 0 {
                return;
            }
            if let Some((target, brush)) = self.set_color(&color) {
                self.set_aa_mode(target, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                // SAFETY: target and brush are active render resources from the same target.
                unsafe {
                    let mut a = start;
                    let mut prev = Vector2 {
                        X: cx + radius * a.cos(),
                        Y: cy + radius * a.sin(),
                    };
                    for _ in 0..segs {
                        a += step;
                        let cur = Vector2 {
                            X: cx + radius * a.cos(),
                            Y: cy + radius * a.sin(),
                        };
                        target.DrawLine(prev, cur, brush, thickness, None);
                        prev = cur;
                    }
                }
            }
        };
        draw_arc(SEGS, track);
        let active_segs = ((pct.clamp(0.0, 100.0) / 100.0) * SEGS as f32).round() as usize;
        draw_arc(active_segs.min(SEGS), fill);
    }

    /// Draws an open 240-degree dial gauge arc (150° clockwise to 390°).
    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    pub fn draw_arc_gauge(
        &self,
        cx: f32,
        cy: f32,
        radius: f32,
        thickness: f32,
        pct: f32,
        track: D2D1_COLOR_F,
        fill: D2D1_COLOR_F,
    ) {
        const SEGS: usize = 24;
        let start = 150.0_f32.to_radians();
        let sweep = 240.0_f32.to_radians();
        let step = sweep / SEGS as f32;
        let draw_arc = |segs: usize, color: D2D1_COLOR_F| {
            if segs == 0 {
                return;
            }
            if let Some((target, brush)) = self.set_color(&color) {
                self.set_aa_mode(target, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                // SAFETY: target and brush are active render resources from the same target.
                unsafe {
                    let mut a = start;
                    let mut prev = Vector2 {
                        X: cx + radius * a.cos(),
                        Y: cy + radius * a.sin(),
                    };
                    for _ in 0..segs {
                        a += step;
                        let cur = Vector2 {
                            X: cx + radius * a.cos(),
                            Y: cy + radius * a.sin(),
                        };
                        target.DrawLine(prev, cur, brush, thickness, None);
                        prev = cur;
                    }
                }
            }
        };
        draw_arc(SEGS, track);
        let active_segs = ((pct.clamp(0.0, 100.0) / 100.0) * SEGS as f32).round() as usize;
        draw_arc(active_segs.min(SEGS), fill);
    }

    #[inline(never)]
    pub fn draw_dashed_rect(
        &self,
        rect: Rect,
        _dash: f32,
        _gap: f32,
        width: f32,
        color: D2D1_COLOR_F,
    ) {
        if let Some((target, brush)) = self.set_color(&color) {
            let rr = D2D1_ROUNDED_RECT {
                rect: Rect::new(
                    rect.x + 0.5,
                    rect.y + 0.5,
                    (rect.w - 1.0).max(1.0),
                    (rect.h - 1.0).max(1.0),
                )
                .to_d2d(),
                radiusX: 7.0,
                radiusY: 7.0,
            };
            self.set_aa_mode(target, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            // SAFETY: target and brush are active; dashed_style is an immutable factory resource.
            unsafe {
                target.DrawRoundedRectangle(&rr, brush, width, self.dashed_style.as_ref());
            }
        }
    }

    #[inline(never)]
    pub fn push_clip(&self, rect: Rect) -> ClipGuard {
        let target = if let Some(target) = self.active_target() {
            self.clip_depth.set(self.clip_depth.get() + 1);
            // SAFETY: target is active between begin() and end(); popped by ClipGuard::drop().
            unsafe {
                target.PushAxisAlignedClip(
                    &D2D_RECT_F {
                        left: rect.x,
                        top: rect.y,
                        right: rect.x + rect.w,
                        bottom: rect.y + rect.h,
                    },
                    D2D1_ANTIALIAS_MODE_ALIASED,
                );
            }
            Some(target.clone())
        } else {
            None
        };
        ClipGuard {
            target,
            clip_depth: Rc::clone(&self.clip_depth),
        }
    }

    pub fn clip_depth(&self) -> u32 {
        self.clip_depth.get()
    }

    #[inline(never)]
    pub fn fill_circle(&self, cx: f32, cy: f32, r: f32, color: &D2D1_COLOR_F) {
        if let Some(canvas) = self.vector_canvas() {
            canvas.fill_circle(cx, cy, r, color);
        }
    }

    #[inline(never)]
    pub fn stroke_circle(&self, cx: f32, cy: f32, r: f32, width: f32, color: &D2D1_COLOR_F) {
        if let Some(canvas) = self.vector_canvas() {
            canvas.stroke_circle(cx, cy, r, width, color);
        }
    }

    fn vector_canvas(&self) -> Option<VectorCanvas<'_>> {
        let target = self.active_target()?;
        let brush = self.brush.as_ref()?;
        self.set_aa_mode(target, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        Some(VectorCanvas {
            factory: &self.factory,
            target,
            brush,
            round_style: self.round_style.as_ref(),
        })
    }

    #[inline(never)]
    pub fn draw_sidebar_icon(&self, icon: SidebarIcon, rect: Rect, color: D2D1_COLOR_F) {
        self.draw_vector_icon(VectorIcon::Sidebar(icon), rect, [color; 3]);
    }

    #[inline(never)]
    pub fn draw_ui_glyph(&self, glyph: UiGlyph, rect: Rect, color: D2D1_COLOR_F) {
        self.draw_vector_icon(VectorIcon::Glyph(glyph), rect, [color; 3]);
    }

    fn draw_vector_icon(&self, icon: VectorIcon, rect: Rect, colors: [D2D1_COLOR_F; 3]) {
        let Some(target) = self.active_target() else {
            return;
        };
        // Integer DIP translations must also land on integer device pixels.
        let mut a = self.dpi;
        let mut b = 96;
        while b != 0 {
            (a, b) = (b, a % b);
        }
        let period = (96 / a) as f32;
        let local = Rect::new(
            rect.x.rem_euclid(period),
            rect.y.rem_euclid(period),
            rect.w,
            rect.h,
        );
        let key = VectorIconKey {
            icon,
            rect: [
                local.x.to_bits(),
                local.y.to_bits(),
                rect.w.to_bits(),
                rect.h.to_bits(),
            ],
            colors: colors.map(|c| [c.r.to_bits(), c.g.to_bits(), c.b.to_bits(), c.a.to_bits()]),
            dpi: self.dpi,
        };
        let mut cache = self.vector_icons.borrow_mut();
        if !cache.contains_key(&key) {
            let Ok(bitmap) = self.rasterize_icon(icon, local, colors) else {
                if let Some(canvas) = self.vector_canvas() {
                    canvas.draw_icon(icon, rect, colors);
                }
                return;
            };
            let mut order = self.vector_icon_order.borrow_mut();
            if cache.len() == VECTOR_ICON_CAPACITY
                && let Some(oldest) = order.pop_front()
            {
                cache.remove(&oldest);
            }
            order.push_back(key);
            cache.insert(key, bitmap);
        }
        if let Some(cached) = cache.get(&key) {
            let left = rect.x - local.x + cached.bounds.x;
            let top = rect.y - local.y + cached.bounds.y;
            let dest = D2D_RECT_F {
                left,
                top,
                right: left + cached.bounds.w,
                bottom: top + cached.bounds.h,
            };
            // SAFETY: bitmap belongs to a compatible target and dest preserves its pixel grid.
            unsafe {
                target.DrawBitmap(
                    &cached.bitmap,
                    Some(&dest),
                    1.0,
                    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                    None,
                );
            }
        }
    }

    fn rasterize_icon(
        &self,
        icon: VectorIcon,
        rect: Rect,
        colors: [D2D1_COLOR_F; 3],
    ) -> windows_core::Result<IconBitmap> {
        let Some(target) = self.active_target() else {
            return Err(windows_core::Error::from_hresult(
                windows::Win32::Foundation::E_FAIL,
            ));
        };
        let scale = self.dpi as f32 / 96.0;
        let left = ((rect.x - 2.0) * scale).floor();
        let top = ((rect.y - 2.0) * scale).floor();
        let size = D2D_SIZE_U {
            width: (((rect.x + rect.w + 2.0) * scale).ceil() - left) as u32,
            height: (((rect.y + rect.h + 2.0) * scale).ceil() - top) as u32,
        };
        let bounds = Rect::new(
            left / scale,
            top / scale,
            size.width as f32 / scale,
            size.height as f32 / scale,
        );
        // SAFETY: target is live; compatible target owns its bitmap and brush on this UI thread.
        unsafe {
            let offscreen = target.CreateCompatibleRenderTarget(
                None,
                Some(&size),
                None,
                D2D1_COMPATIBLE_RENDER_TARGET_OPTIONS_NONE,
            )?;
            let brush = offscreen.CreateSolidColorBrush(&colors[0], None)?;
            offscreen.SetTransform(&Matrix3x2 {
                M11: 1.0,
                M12: 0.0,
                M21: 0.0,
                M22: 1.0,
                M31: -bounds.x,
                M32: -bounds.y,
            });
            offscreen.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            offscreen.BeginDraw();
            offscreen.Clear(Some(&D2D1_COLOR_F::default()));
            VectorCanvas {
                factory: &self.factory,
                target: &offscreen,
                brush: &brush,
                round_style: self.round_style.as_ref(),
            }
            .draw_icon(icon, rect, colors);
            offscreen.EndDraw(None, None)?;
            Ok(IconBitmap {
                bitmap: offscreen.GetBitmap()?,
                bounds,
            })
        }
    }

    #[inline(never)]
    pub fn draw_text(
        &self,
        text: &str,
        rect: Rect,
        style: FontStyle,
        align: TextAlign,
        color: &D2D1_COLOR_F,
    ) {
        let text = crate::i18n::tr(text);
        let Some((target, brush)) = self.set_color(color) else {
            return;
        };
        let bounds = rect.to_d2d();
        let Ok(layout) = self.text_layout(text, style, rect.w.round(), rect.h.round(), align)
        else {
            return;
        };
        // SAFETY: layout, target and brush are live on the UI thread.
        unsafe {
            target.DrawTextLayout(
                Vector2 {
                    X: bounds.left,
                    Y: bounds.top,
                },
                &layout,
                brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
            );
        }
    }

    #[inline(never)]
    pub(crate) fn draw_fitted_text(&self, text: &str, rect: Rect, color: D2D1_COLOR_F) {
        let width = (self.measure_text_width(text, FontStyle::SmallMono) + 2.0).max(1.0);
        let height = 18.0;
        let scale = (rect.w / width).min(rect.h / height).min(1.0);
        if scale <= 0.0 {
            return;
        }
        let Some(target) = self.active_target() else {
            return;
        };
        let mut original = Matrix3x2::default();
        // SAFETY: target is live; the temporary text transform is restored before returning.
        unsafe {
            target.GetTransform(&mut original);
            target.SetTransform(&Matrix3x2 {
                M11: scale,
                M12: 0.0,
                M21: 0.0,
                M22: scale,
                M31: rect.x + (rect.w - width * scale) * 0.5,
                M32: rect.y + (rect.h - height * scale) * 0.5,
            });
        }
        self.draw_text(
            text,
            Rect::new(0.0, 0.0, width, height),
            FontStyle::SmallMono,
            TextAlign::Center,
            &color,
        );
        // SAFETY: restores the live target's transform saved above.
        unsafe {
            target.SetTransform(&original);
        }
    }

    pub fn draw_area_chart(
        &self,
        slot: usize,
        revision: u64,
        rect: Rect,
        values: &[f32],
        max_val: f32,
        colors: ChartColors,
    ) {
        self.draw_area_chart_x(slot, revision, rect, (values, &[]), max_val, colors);
    }

    /// Draws a dashed curve overlay without gridlines or area fill.
    pub fn draw_dashed_line_chart(
        &self,
        slot: usize,
        revision: u64,
        rect: Rect,
        values: &[f32],
        max_val: f32,
        color: D2D1_COLOR_F,
    ) {
        let transparent = D2D1_COLOR_F {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        };
        self.draw_chart_inner(
            slot,
            revision,
            rect,
            (values, &[]),
            max_val,
            ChartColors {
                stroke: color,
                fill: transparent,
                grid: transparent,
            },
            true,
        );
    }

    /// Explicit normalized X positions share the same revision contract as sample values.
    pub(crate) fn draw_area_chart_x(
        &self,
        slot: usize,
        revision: u64,
        rect: Rect,
        series: (&[f32], &[f32]),
        max_val: f32,
        colors: ChartColors,
    ) {
        self.draw_chart_inner(slot, revision, rect, series, max_val, colors, false);
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn draw_chart_inner(
        &self,
        slot: usize,
        revision: u64,
        rect: Rect,
        series: (&[f32], &[f32]),
        max_val: f32,
        colors: ChartColors,
        dashed_only: bool,
    ) {
        let (values, x_positions) = series;
        let ChartColors { stroke, fill, grid } = colors;
        if !dashed_only
            && grid.a > 0.0
            && let (Some(target), Some(brush)) = (self.active_target(), self.brush.as_ref())
        {
            self.set_aa_mode(target, D2D1_ANTIALIAS_MODE_ALIASED);
            // SAFETY: target, brush, and dashed_style belong to this painter.
            unsafe {
                brush.SetColor(&grid);
                for i in 1..=3 {
                    let y = (rect.y + (rect.h / 4.0) * i as f32).round() + 0.5;
                    target.DrawLine(
                        Vector2 { X: rect.x, Y: y },
                        Vector2 {
                            X: rect.x + rect.w,
                            Y: y,
                        },
                        brush,
                        1.0,
                        self.dashed_style.as_ref(),
                    );
                }
                if rect.w >= 180.0 {
                    let v_grid = D2D1_COLOR_F {
                        a: grid.a * 0.65,
                        ..grid
                    };
                    brush.SetColor(&v_grid);
                    for i in 1..=4 {
                        let x = (rect.x + (rect.w / 5.0) * i as f32).round() + 0.5;
                        target.DrawLine(
                            Vector2 { X: x, Y: rect.y },
                            Vector2 {
                                X: x,
                                Y: rect.y + rect.h,
                            },
                            brush,
                            1.0,
                            self.dashed_style.as_ref(),
                        );
                    }
                }
            }
        }
        if values.len() < 2 || max_val <= 0.0 || rect.w <= 1.0 || rect.h <= 1.0 {
            return;
        }
        let Some(target) = self.active_target() else {
            return;
        };
        let Some(brush) = self.brush.as_ref() else {
            return;
        };

        let pad_y = (rect.h * 0.1).min(10.0);
        let usable_h = (rect.h - pad_y * 2.0).max(1.0);
        let slots = (values.len() - 1).max(1) as f32;
        let step_x = rect.w / slots;

        let point_at = |idx: usize, val: f32| -> Vector2 {
            let norm = (val / max_val).clamp(0.0, 1.0);
            Vector2 {
                X: rect.x
                    + x_positions
                        .get(idx)
                        .map_or(idx as f32 * step_x, |x| x * rect.w),
                Y: rect.y + rect.h - pad_y - norm * usable_h,
            }
        };

        let key = (
            revision,
            [
                rect.x.to_bits(),
                rect.y.to_bits(),
                rect.w.to_bits(),
                rect.h.to_bits(),
                max_val.to_bits(),
            ],
        );
        let mut charts = self.charts.borrow_mut();
        if slot >= charts.len() {
            charts.resize_with(slot + 1, || None);
        }
        let cached = &mut charts[slot];
        if cached.as_ref().is_none_or(|chart| chart.key != key) {
            // SAFETY: factory owns both paths; sinks close before rendering.
            let geometry = unsafe {
                (|| -> windows_core::Result<ChartGeometry> {
                    let area = self.factory.CreatePathGeometry()?;
                    if !dashed_only {
                        let sink = area.Open()?;
                        for run in measured_segments(values).filter(|r| r.len() >= 2) {
                            let start = point_at(run.start, 0.0).X;
                            let end = point_at(run.end - 1, 0.0).X;
                            sink.BeginFigure(
                                Vector2 {
                                    X: start,
                                    Y: rect.y + rect.h,
                                },
                                D2D1_FIGURE_BEGIN_FILLED,
                            );
                            for idx in run {
                                sink.AddLine(point_at(idx, values[idx]));
                            }
                            sink.AddLine(Vector2 {
                                X: end,
                                Y: rect.y + rect.h,
                            });
                            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                        }
                        sink.Close()?;
                    }
                    let line = self.factory.CreatePathGeometry()?;
                    let sink = line.Open()?;
                    for run in measured_segments(values).filter(|r| r.len() >= 2) {
                        sink.BeginFigure(
                            point_at(run.start, values[run.start]),
                            D2D1_FIGURE_BEGIN_HOLLOW,
                        );
                        for idx in run.skip(1) {
                            sink.AddLine(point_at(idx, values[idx]));
                        }
                        sink.EndFigure(D2D1_FIGURE_END_OPEN);
                    }
                    sink.Close()?;
                    Ok(ChartGeometry { key, area, line })
                })()
            };
            *cached = geometry.ok();
        }
        if let Some(chart) = cached {
            self.set_aa_mode(target, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            // SAFETY: paths are closed and target/brush belong to this painter.
            unsafe {
                if !dashed_only && fill.a > 0.0 {
                    brush.SetColor(&fill);
                    target.FillGeometry(&chart.area, brush, None);
                }
                brush.SetColor(&stroke);
                if dashed_only {
                    target.DrawGeometry(&chart.line, brush, 1.4, self.dashed_style.as_ref());
                } else {
                    target.DrawGeometry(&chart.line, brush, 1.6, None);
                }
            }
        }
    }

    pub fn dwrite(&self) -> &IDWriteFactory {
        &self.dwrite
    }

    fn text_layout(
        &self,
        text: &str,
        style: FontStyle,
        width: f32,
        height: f32,
        align: TextAlign,
    ) -> windows_core::Result<IDWriteTextLayout> {
        let mut cache = self.text_layout_cache.borrow_mut();
        cache.lookup.text.clear();
        cache.lookup.text.push_str(text);
        cache.lookup.style = style;
        cache.lookup.width = width.to_bits();
        cache.lookup.height = height.to_bits();
        cache.lookup.align = align;
        cache.lookup.font_scale_pct = self.font_scale_pct;
        if let Some(layout) = cache.get_and_touch() {
            return Ok(layout);
        }
        let fmt = match style {
            FontStyle::Body => &self.fmt_body,
            FontStyle::BodyMedium => &self.fmt_body_med,
            FontStyle::Small => &self.fmt_small,
            FontStyle::SmallMono => &self.fmt_small_mono,
            FontStyle::SmallMonoWrap => &self.fmt_small_mono_wrap,
            FontStyle::KpiValue => &self.fmt_kpi,
            FontStyle::Brand => &self.fmt_brand,
            FontStyle::Mono => &self.fmt_mono,
        };
        let dwrite_align: DWRITE_TEXT_ALIGNMENT = match align {
            TextAlign::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
            TextAlign::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
            TextAlign::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
        };
        let mut wide = self.utf16_buf.borrow_mut();
        wide.clear();
        wide.extend(text.encode_utf16());
        // SAFETY: wide and fmt outlive creation; alignment belongs to this new layout only.
        let layout = unsafe {
            let layout = self.dwrite.CreateTextLayout(&wide, fmt, width, height)?;
            layout.SetTextAlignment(dwrite_align)?;
            layout
        };
        cache.insert(layout.clone());
        Ok(layout)
    }

    #[inline(never)]
    pub fn measure_text_width(&self, text: &str, style: FontStyle) -> f32 {
        let text = crate::i18n::tr(text);
        if text.is_empty() {
            return 0.0;
        }
        let style_id = style as usize;
        if let Some(&w) = self.text_width_cache.borrow()[style_id].get(text) {
            return w;
        }
        let Ok(layout) = self.text_layout(text, style, 4096.0, 64.0, TextAlign::Left) else {
            return 0.0;
        };
        let mut metrics = DWRITE_TEXT_METRICS::default();
        // SAFETY: layout is live and metrics is a writable stack value.
        if unsafe { layout.GetMetrics(&mut metrics) }.is_err() {
            return 0.0;
        }
        let width = metrics.widthIncludingTrailingWhitespace;
        let mut cache = self.text_width_cache.borrow_mut();
        let mut order = self.text_width_order.borrow_mut();
        let total_len: usize = cache.iter().map(HashMap::len).sum();
        if (cache[style_id].len() >= 1024 || total_len >= 4096)
            && let Some(oldest) = order[style_id].pop_front()
        {
            cache[style_id].remove(&oldest);
        }
        let key = text.to_owned();
        if !cache[style_id].contains_key(&key) {
            order[style_id].push_back(key.clone());
        }
        cache[style_id].insert(key, width);
        width
    }

    pub fn hit_test_text_offset(&self, text: &str, style: FontStyle, rel_x: f32) -> usize {
        if text.is_empty() || rel_x <= 0.0 {
            return 0;
        }
        let Ok(layout) = self.text_layout(text, style, 4096.0, 64.0, TextAlign::Left) else {
            return text.len();
        };
        // SAFETY: cached layout is left-aligned; output structs are writable stack values.
        let u16_pos = unsafe {
            let mut is_trailing = BOOL(0);
            let mut is_inside = BOOL(0);
            let mut hit = DWRITE_HIT_TEST_METRICS::default();
            if layout
                .HitTestPoint(rel_x, 8.0, &mut is_trailing, &mut is_inside, &mut hit)
                .is_ok()
            {
                hit.textPosition as usize
                    + if is_trailing.as_bool() {
                        hit.length as usize
                    } else {
                        0
                    }
            } else {
                return text.len();
            }
        };
        let mut seen_u16 = 0usize;
        for (byte_idx, ch) in text.char_indices() {
            if seen_u16 >= u16_pos {
                return byte_idx;
            }
            seen_u16 += ch.len_utf16();
        }
        text.len()
    }

    #[inline(never)]
    pub fn draw_icon(
        &mut self,
        cache_key: &str,
        pixels: Option<&IconPixels>,
        rect: Rect,
        box_bg: D2D1_COLOR_F,
        box_border: D2D1_COLOR_F,
        fallback_fg: D2D1_COLOR_F,
    ) {
        if !cache_key.is_empty() && !self.bitmap_cache.contains_key(cache_key) {
            let bmp = pixels.and_then(|px| self.upload_rgba_bitmap(px));
            if self.bitmap_cache.len() == 512
                && let Some(oldest) = self.bitmap_order.pop_front()
            {
                self.bitmap_cache.remove(&oldest);
            }
            self.bitmap_order.push_back(cache_key.to_owned());
            self.bitmap_cache.insert(cache_key.to_owned(), bmp);
        }

        if let (Some(target), Some(Some(bmp))) =
            (self.active_target(), self.bitmap_cache.get(cache_key))
        {
            let dest = Rect::new(rect.x + 1.0, rect.y + 1.0, rect.w - 2.0, rect.h - 2.0).to_d2d();
            // SAFETY: bmp was created by this render target; dest is a valid D2D rect.
            unsafe {
                target.DrawBitmap(
                    bmp,
                    Some(&dest),
                    1.0,
                    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                    None,
                );
            }
            return;
        }

        self.draw_vector_icon(
            VectorIcon::Placeholder,
            rect,
            [box_bg, box_border, fallback_fg],
        );
    }

    fn upload_rgba_bitmap(&self, px: &IconPixels) -> Option<ID2D1Bitmap> {
        let target = self.active_target()?;
        let expected = px.width.checked_mul(px.height)?.checked_mul(4)? as usize;
        if px.width == 0 || px.height == 0 || px.rgba.len() < expected {
            return None;
        }
        let mut bgra = self.bgra_buf.borrow_mut();
        bgra.clear();
        bgra.reserve(expected);
        for chunk in px.rgba[..expected].as_chunks::<4>().0 {
            let a = chunk[3] as u16;
            let r = ((chunk[0] as u16 * a + 127) / 255) as u8;
            let g = ((chunk[1] as u16 * a + 127) / 255) as u8;
            let b = ((chunk[2] as u16 * a + 127) / 255) as u8;
            bgra.extend_from_slice(&[b, g, r, chunk[3]]);
        }
        let props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        let size = D2D_SIZE_U {
            width: px.width,
            height: px.height,
        };
        // SAFETY: bgra has exact size width*height*4 matching pitch width*4.
        unsafe { target.CreateBitmap(size, Some(bgra.as_ptr().cast()), px.width * 4, &props) }.ok()
    }
}

impl VectorCanvas<'_> {
    fn draw_icon(&self, icon: VectorIcon, rect: Rect, colors: [D2D1_COLOR_F; 3]) {
        match icon {
            VectorIcon::Sidebar(icon) => self.draw_sidebar_icon(icon, rect, colors[0]),
            VectorIcon::Glyph(glyph) => self.draw_ui_glyph(glyph, rect, colors[0]),
            VectorIcon::Placeholder => self.draw_placeholder(rect, colors),
        }
    }

    fn draw_placeholder(&self, rect: Rect, colors: [D2D1_COLOR_F; 3]) {
        let [box_bg, box_border, fallback_fg] = colors;
        self.fill_rounded_rect(rect, 5.0, &box_bg);
        self.stroke_rounded_rect(rect, 5.0, 1.0, &box_border);
        let inner = Rect::new(rect.x + 4.5, rect.y + 4.5, rect.w - 9.0, rect.h - 9.0);
        self.stroke_rounded_rect(inner, 2.0, 1.2, &fallback_fg);
        self.fill_circle(
            rect.x + rect.w * 0.5,
            rect.y + rect.h * 0.5,
            1.5,
            &fallback_fg,
        );
    }
    fn fill_rounded_rect(&self, rect: Rect, radius: f32, color: &D2D1_COLOR_F) {
        let target = self.target;
        let brush = self.brush;
        let rr = D2D1_ROUNDED_RECT {
            rect: rect.to_d2d(),
            radiusX: radius,
            radiusY: radius,
        };
        // SAFETY: target and brush are live; rr contains finite UI coordinates.
        unsafe {
            brush.SetColor(color);
            target.FillRoundedRectangle(&rr, brush);
        }
    }

    fn stroke_rounded_rect(&self, rect: Rect, radius: f32, width: f32, color: &D2D1_COLOR_F) {
        let target = self.target;
        let brush = self.brush;
        let rr = D2D1_ROUNDED_RECT {
            rect: rect.to_d2d(),
            radiusX: radius,
            radiusY: radius,
        };
        // SAFETY: target and brush are live; rr contains finite UI coordinates.
        unsafe {
            brush.SetColor(color);
            target.DrawRoundedRectangle(&rr, brush, width, None);
        }
    }

    fn fill_circle(&self, cx: f32, cy: f32, r: f32, color: &D2D1_COLOR_F) {
        let target = self.target;
        let brush = self.brush;
        let ellipse = D2D1_ELLIPSE {
            point: Vector2 { X: cx, Y: cy },
            radiusX: r,
            radiusY: r,
        };
        // SAFETY: target and brush are live; ellipse contains UI coordinates.
        unsafe {
            brush.SetColor(color);
            target.FillEllipse(&ellipse, brush);
        }
    }

    fn stroke_circle(&self, cx: f32, cy: f32, r: f32, width: f32, color: &D2D1_COLOR_F) {
        let target = self.target;
        let brush = self.brush;
        let ellipse = D2D1_ELLIPSE {
            point: Vector2 { X: cx, Y: cy },
            radiusX: r,
            radiusY: r,
        };
        // SAFETY: target and brush are live; ellipse contains UI coordinates.
        unsafe {
            brush.SetColor(color);
            target.DrawEllipse(&ellipse, brush, width, self.round_style);
        }
    }

    fn draw_round_line(&self, x0: f32, y0: f32, x1: f32, y1: f32, width: f32, color: D2D1_COLOR_F) {
        let target = self.target;
        let brush = self.brush;
        // SAFETY: target, brush, and optional round_style are live resources from the same factory.
        unsafe {
            brush.SetColor(&color);
            target.DrawLine(
                Vector2 { X: x0, Y: y0 },
                Vector2 { X: x1, Y: y1 },
                brush,
                width,
                self.round_style,
            );
        }
    }

    fn draw_round_polyline(&self, pts: &[(f32, f32)], width: f32, color: D2D1_COLOR_F) {
        if pts.len() < 2 {
            return;
        }
        let target = self.target;
        let brush = self.brush;
        // SAFETY: target, brush, and optional round_style are live resources from the same factory.
        unsafe {
            brush.SetColor(&color);
            for win in pts.windows(2) {
                target.DrawLine(
                    Vector2 {
                        X: win[0].0,
                        Y: win[0].1,
                    },
                    Vector2 {
                        X: win[1].0,
                        Y: win[1].1,
                    },
                    brush,
                    width,
                    self.round_style,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_arc(
        &self,
        ox: f32,
        oy: f32,
        s: f32,
        cx: f32,
        cy: f32,
        r: f32,
        start: f32,
        end: f32,
        steps: usize,
        stroke: f32,
        color: D2D1_COLOR_F,
    ) {
        let mut pts = [(0.0_f32, 0.0_f32); 17];
        let count = (steps + 1).min(pts.len());
        let denom = (count - 1).max(1) as f32;
        for (i, pt) in pts.iter_mut().take(count).enumerate() {
            let a = start + (end - start) * (i as f32 / denom);
            let (sa, ca) = a.sin_cos();
            *pt = (ox + (cx + ca * r) * s, oy + (cy + sa * r) * s);
        }
        self.draw_round_polyline(&pts[..count], stroke, color);
    }

    /// Compact bytecode interpreter for 16x16 vector icons (coords in tenths, radii in twentieths).
    #[inline(never)]
    fn draw_icon_ops(&self, rect: Rect, color: D2D1_COLOR_F, stroke_cfg: (f32, f32), ops: &[u8]) {
        const OP_LINE: u8 = 1;
        const OP_POLY: u8 = 2;
        const OP_RRECT: u8 = 3;
        const OP_SCIRCLE: u8 = 4;
        const OP_FCIRCLE: u8 = 5;

        let side = rect.w.min(rect.h).max(1.0);
        let s = side / 16.0;
        let ox = rect.x + (rect.w - side) * 0.5;
        let oy = rect.y + (rect.h - side) * 0.5;
        let stroke = (stroke_cfg.0 * s).max(stroke_cfg.1);
        let px = |v: u8| ox + (v as f32 * 0.1) * s;
        let py = |v: u8| oy + (v as f32 * 0.1) * s;
        let sw = |pct: u8| stroke * (pct as f32 * 0.01);

        let mut i = 0;
        let mut pts = [(0.0_f32, 0.0_f32); 16];
        while i < ops.len() {
            match ops[i] {
                OP_LINE => {
                    self.draw_round_line(
                        px(ops[i + 2]),
                        py(ops[i + 3]),
                        px(ops[i + 4]),
                        py(ops[i + 5]),
                        sw(ops[i + 1]),
                        color,
                    );
                    i += 6;
                }
                OP_POLY => {
                    let w = sw(ops[i + 1]);
                    let n = (ops[i + 2] as usize).min(pts.len());
                    for (k, pt) in pts.iter_mut().take(n).enumerate() {
                        *pt = (px(ops[i + 3 + k * 2]), py(ops[i + 4 + k * 2]));
                    }
                    self.draw_round_polyline(&pts[..n], w, color);
                    i += 3 + n * 2;
                }
                OP_RRECT => {
                    self.stroke_rounded_rect(
                        Rect::new(
                            px(ops[i + 2]),
                            py(ops[i + 3]),
                            (ops[i + 4] as f32 * 0.1) * s,
                            (ops[i + 5] as f32 * 0.1) * s,
                        ),
                        (ops[i + 6] as f32 * 0.1) * s,
                        sw(ops[i + 1]),
                        &color,
                    );
                    i += 7;
                }
                OP_SCIRCLE => {
                    self.stroke_circle(
                        px(ops[i + 2]),
                        py(ops[i + 3]),
                        (ops[i + 4] as f32 * 0.05) * s,
                        sw(ops[i + 1]),
                        &color,
                    );
                    i += 5;
                }
                OP_FCIRCLE => {
                    self.fill_circle(
                        px(ops[i + 1]),
                        py(ops[i + 2]),
                        (ops[i + 3] as f32 * 0.05) * s,
                        &color,
                    );
                    i += 4;
                }
                _ => break,
            }
        }
    }

    fn stroke_d2d_path(
        &self,
        stroke: f32,
        color: D2D1_COLOR_F,
        build: impl FnOnce(&ID2D1GeometrySink),
    ) {
        // SAFETY: factory, target, brush, and round_style are live Direct2D resources on the UI thread.
        unsafe {
            let Ok(path) = self.factory.CreatePathGeometry() else {
                return;
            };
            let Ok(sink) = path.Open() else {
                return;
            };
            build(&sink);
            if sink.Close().is_err() {
                return;
            }
            self.brush.SetColor(&color);
            self.target
                .DrawGeometry(&path, self.brush, stroke, self.round_style);
        }
    }

    fn draw_sidebar_icon(&self, icon: SidebarIcon, rect: Rect, color: D2D1_COLOR_F) {
        // Exact Lucide 24x24 viewBox scaled to 15x15 DIP at 100% scale (stroke 1.25 DIP).
        let side = (rect.w.min(rect.h).max(1.0)) * (15.0 / 16.0);
        let s = side / 24.0;
        let ox = rect.x + (rect.w - side) * 0.5;
        let oy = rect.y + (rect.h - side) * 0.5;
        let stroke = (2.0 * s).max(1.0);
        let pt = |x: f32, y: f32| Vector2 {
            X: ox + x * s,
            Y: oy + y * s,
        };
        let arc_seg = |x: f32, y: f32, r: f32, large: bool, cw: bool| D2D1_ARC_SEGMENT {
            point: pt(x, y),
            size: D2D_SIZE_F {
                width: r * s,
                height: r * s,
            },
            rotationAngle: 0.0,
            sweepDirection: if cw {
                D2D1_SWEEP_DIRECTION_CLOCKWISE
            } else {
                D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE
            },
            arcSize: if large {
                D2D1_ARC_SIZE_LARGE
            } else {
                D2D1_ARC_SIZE_SMALL
            },
        };

        match icon {
            SidebarIcon::Processes => {
                // Lucide LayoutGrid: 4 hollow rounded squares (3,3), (14,3), (14,14), (3,14), 7x7, rx=1
                for (rx, ry) in [(3.0, 3.0), (14.0, 3.0), (14.0, 14.0), (3.0, 14.0)] {
                    self.stroke_rounded_rect(
                        Rect::new(ox + rx * s, oy + ry * s, 7.0 * s, 7.0 * s),
                        1.0 * s,
                        stroke,
                        &color,
                    );
                }
            }
            SidebarIcon::Performance => {
                // Lucide Activity: M22 12h-2.48a2 2 0 0 0-1.93 1.46l-2.35 8.36a.25.25 0 0 1-.48 0L9.24 2.18a.25.25 0 0 0-.48 0l-2.35 8.36A2 2 0 0 1 4.49 12H2
                self.stroke_d2d_path(stroke, color, |sink| {
                    // SAFETY: `sink` is a valid open `ID2D1GeometrySink` provided by `stroke_d2d_path`.
                    unsafe {
                        sink.BeginFigure(pt(22.0, 12.0), D2D1_FIGURE_BEGIN_HOLLOW);
                        sink.AddLine(pt(19.52, 12.0));
                        sink.AddArc(&arc_seg(17.59, 13.46, 2.0, false, false));
                        sink.AddLine(pt(15.24, 21.82));
                        sink.AddArc(&arc_seg(14.76, 21.82, 0.25, false, true));
                        sink.AddLine(pt(9.24, 2.18));
                        sink.AddArc(&arc_seg(8.76, 2.18, 0.25, false, false));
                        sink.AddLine(pt(6.41, 10.54));
                        sink.AddArc(&arc_seg(4.49, 12.0, 2.0, false, true));
                        sink.AddLine(pt(2.0, 12.0));
                        sink.EndFigure(D2D1_FIGURE_END_OPEN);
                    }
                });
            }
            SidebarIcon::Models => {
                // A small graph: one service feeding three model nodes.
                self.stroke_rounded_rect(
                    Rect::new(ox + 4.0 * s, oy + 4.0 * s, 16.0 * s, 16.0 * s),
                    4.0 * s,
                    stroke,
                    &color,
                );
                self.stroke_circle(ox + 8.5 * s, oy + 9.0 * s, 1.6 * s, stroke, &color);
                self.stroke_circle(ox + 15.5 * s, oy + 9.0 * s, 1.6 * s, stroke, &color);
                self.stroke_circle(ox + 12.0 * s, oy + 15.0 * s, 1.6 * s, stroke, &color);
                self.stroke_d2d_path(stroke, color, |sink| {
                    // SAFETY: `sink` is a valid open `ID2D1GeometrySink` provided by `stroke_d2d_path`.
                    unsafe {
                        sink.BeginFigure(pt(8.5, 9.0), D2D1_FIGURE_BEGIN_HOLLOW);
                        sink.AddLine(pt(15.5, 9.0));
                        sink.EndFigure(D2D1_FIGURE_END_OPEN);
                        sink.BeginFigure(pt(12.0, 10.6), D2D1_FIGURE_BEGIN_HOLLOW);
                        sink.AddLine(pt(12.0, 13.4));
                        sink.EndFigure(D2D1_FIGURE_END_OPEN);
                    }
                });
            }
            SidebarIcon::Startup => {
                // Lucide Power: M12 2v10 + M18.4 6.6a9 9 0 1 1-12.77.04
                self.stroke_d2d_path(stroke, color, |sink| {
                    // SAFETY: `sink` is a valid open `ID2D1GeometrySink` provided by `stroke_d2d_path`.
                    unsafe {
                        sink.BeginFigure(pt(12.0, 2.0), D2D1_FIGURE_BEGIN_HOLLOW);
                        sink.AddLine(pt(12.0, 12.0));
                        sink.EndFigure(D2D1_FIGURE_END_OPEN);

                        sink.BeginFigure(pt(18.4, 6.6), D2D1_FIGURE_BEGIN_HOLLOW);
                        sink.AddArc(&arc_seg(5.63, 6.64, 9.0, true, true));
                        sink.EndFigure(D2D1_FIGURE_END_OPEN);
                    }
                });
            }
            SidebarIcon::Settings => {
                // Lucide Settings: smooth 6-tooth hollow gear + center hollow circle(12,12,r=3)
                self.stroke_circle(ox + 12.0 * s, oy + 12.0 * s, 3.0 * s, stroke, &color);
                self.stroke_d2d_path(stroke, color, |sink| {
                    // SAFETY: `sink` is a valid open `ID2D1GeometrySink` provided by `stroke_d2d_path`.
                    unsafe {
                        sink.BeginFigure(pt(12.22, 2.00), D2D1_FIGURE_BEGIN_HOLLOW);
                        sink.AddLine(pt(11.78, 2.00));
                        sink.AddArc(&arc_seg(9.78, 4.00, 2.0, false, false));
                        sink.AddLine(pt(9.78, 4.18));
                        sink.AddArc(&arc_seg(8.78, 5.91, 2.0, false, true));
                        sink.AddLine(pt(8.35, 6.16));
                        sink.AddArc(&arc_seg(6.35, 6.16, 2.0, false, true));
                        sink.AddLine(pt(6.20, 6.08));
                        sink.AddArc(&arc_seg(3.47, 6.81, 2.0, false, false));
                        sink.AddLine(pt(3.25, 7.19));
                        sink.AddArc(&arc_seg(3.98, 9.92, 2.0, false, false));
                        sink.AddLine(pt(4.13, 10.02));
                        sink.AddArc(&arc_seg(5.13, 11.74, 2.0, false, true));
                        sink.AddLine(pt(5.13, 12.25));
                        sink.AddArc(&arc_seg(4.13, 13.99, 2.0, false, true));
                        sink.AddLine(pt(3.98, 14.08));
                        sink.AddArc(&arc_seg(3.25, 16.81, 2.0, false, false));
                        sink.AddLine(pt(3.47, 17.19));
                        sink.AddArc(&arc_seg(6.20, 17.92, 2.0, false, false));
                        sink.AddLine(pt(6.35, 17.84));
                        sink.AddArc(&arc_seg(8.35, 17.84, 2.0, false, true));
                        sink.AddLine(pt(8.78, 18.09));
                        sink.AddArc(&arc_seg(9.78, 19.82, 2.0, false, true));
                        sink.AddLine(pt(9.78, 20.00));
                        sink.AddArc(&arc_seg(11.78, 22.00, 2.0, false, false));
                        sink.AddLine(pt(12.22, 22.00));
                        sink.AddArc(&arc_seg(14.22, 20.00, 2.0, false, false));
                        sink.AddLine(pt(14.22, 19.82));
                        sink.AddArc(&arc_seg(15.22, 18.09, 2.0, false, true));
                        sink.AddLine(pt(15.65, 17.84));
                        sink.AddArc(&arc_seg(17.65, 17.84, 2.0, false, true));
                        sink.AddLine(pt(17.80, 17.92));
                        sink.AddArc(&arc_seg(20.53, 17.19, 2.0, false, false));
                        sink.AddLine(pt(20.75, 16.80));
                        sink.AddArc(&arc_seg(20.02, 14.07, 2.0, false, false));
                        sink.AddLine(pt(19.87, 13.99));
                        sink.AddArc(&arc_seg(18.87, 12.25, 2.0, false, true));
                        sink.AddLine(pt(18.87, 11.75));
                        sink.AddArc(&arc_seg(19.87, 10.01, 2.0, false, true));
                        sink.AddLine(pt(20.02, 9.92));
                        sink.AddArc(&arc_seg(20.75, 7.19, 2.0, false, false));
                        sink.AddLine(pt(20.53, 6.81));
                        sink.AddArc(&arc_seg(17.80, 6.08, 2.0, false, false));
                        sink.AddLine(pt(17.65, 6.16));
                        sink.AddArc(&arc_seg(15.65, 6.16, 2.0, false, true));
                        sink.AddLine(pt(15.22, 5.91));
                        sink.AddArc(&arc_seg(14.22, 4.18, 2.0, false, true));
                        sink.AddLine(pt(14.22, 4.00));
                        sink.AddArc(&arc_seg(12.22, 2.00, 2.0, false, false));
                        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                    }
                });
            }
        }
    }

    fn draw_ui_glyph(&self, glyph: UiGlyph, rect: Rect, color: D2D1_COLOR_F) {
        const L: u8 = 1;
        const P: u8 = 2;
        const R: u8 = 3;
        const C: u8 = 4;
        const F: u8 = 5;

        const OPS_EYE: &[u8] = &[
            P, 100, 5, 16, 80, 42, 48, 80, 38, 118, 48, 144, 80, P, 100, 5, 16, 80, 42, 112, 80,
            122, 118, 112, 144, 80, C, 100, 80, 80, 42,
        ];
        const OPS_WARNING: &[u8] = &[
            P, 100, 4, 80, 22, 142, 132, 18, 132, 80, 22, L, 100, 80, 62, 80, 96, F, 80, 115, 17,
        ];
        const OPS_LEAF: &[u8] = &[
            P, 100, 7, 30, 130, 36, 76, 68, 42, 132, 28, 120, 92, 86, 122, 30, 130, L, 90, 30, 130,
            96, 64,
        ];
        const OPS_SHIELD_CHECK: &[u8] = &[
            P, 100, 7, 80, 18, 132, 40, 126, 94, 80, 140, 34, 94, 28, 40, 80, 18, P, 100, 3, 54,
            80, 73, 99, 108, 60,
        ];
        const OPS_STOP: &[u8] = &[R, 100, 32, 32, 96, 96, 16];
        const OPS_PLAY: &[u8] = &[P, 100, 4, 45, 30, 128, 80, 45, 130, 45, 30];
        const OPS_RESTART: &[u8] = &[P, 100, 3, 104, 24, 128, 48, 96, 58];
        const OPS_FOLDER: &[u8] = &[
            P, 100, 7, 20, 42, 62, 42, 76, 58, 140, 58, 140, 126, 20, 126, 20, 42,
        ];
        const OPS_PAUSE: &[u8] = &[R, 100, 40, 30, 28, 100, 8, R, 100, 92, 30, 28, 100, 8];
        const OPS_COPY: &[u8] = &[
            R, 100, 54, 54, 82, 82, 14, P, 100, 5, 48, 104, 26, 104, 26, 26, 104, 26, 104, 48,
        ];
        const OPS_ZOOM_OUT: &[u8] = &[
            C, 100, 72, 72, 88, L, 110, 105, 105, 138, 138, L, 95, 52, 72, 92, 72,
        ];
        const OPS_ZOOM_IN: &[u8] = &[
            C, 100, 72, 72, 88, L, 110, 105, 105, 138, 138, L, 95, 52, 72, 92, 72, L, 95, 72, 52,
            72, 92,
        ];
        const OPS_SCISSORS: &[u8] = &[
            C, 95, 42, 46, 36, C, 95, 42, 114, 36, L, 95, 56, 56, 134, 122, L, 95, 56, 104, 134, 38,
        ];
        const OPS_ACTIVITY: &[u8] = &[P, 100, 6, 18, 82, 46, 82, 64, 34, 92, 126, 112, 82, 142, 82];

        let ops = match glyph {
            UiGlyph::Eye => OPS_EYE,
            UiGlyph::Warning => OPS_WARNING,
            UiGlyph::Leaf => OPS_LEAF,
            UiGlyph::ShieldCheck => OPS_SHIELD_CHECK,
            UiGlyph::Stop => OPS_STOP,
            UiGlyph::Play => OPS_PLAY,
            UiGlyph::Restart => OPS_RESTART,
            UiGlyph::Folder => OPS_FOLDER,
            UiGlyph::Pause => OPS_PAUSE,
            UiGlyph::Copy => OPS_COPY,
            UiGlyph::ZoomIn => OPS_ZOOM_IN,
            UiGlyph::ZoomOut => OPS_ZOOM_OUT,
            UiGlyph::Scissors => OPS_SCISSORS,
            UiGlyph::Activity => OPS_ACTIVITY,
        };
        self.draw_icon_ops(rect, color, (1.35, 1.05), ops);

        if matches!(glyph, UiGlyph::Restart) {
            let side = rect.w.min(rect.h).max(1.0);
            let s = side / 16.0;
            let ox = rect.x + (rect.w - side) * 0.5;
            let oy = rect.y + (rect.h - side) * 0.5;
            let stroke = (1.35 * s).max(1.05);
            self.draw_arc(
                ox,
                oy,
                s,
                8.0,
                8.0,
                4.8,
                -0.35,
                std::f32::consts::TAU - 1.15,
                12,
                stroke,
                color,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP};

    #[test]
    fn telemetry_review_gaps_split_both_line_and_area() {
        let samples = [f32::NAN, 0.0, 1.0, f32::NAN, 4.0, 3.0, f32::NAN];
        assert_eq!(
            measured_segments(&samples).collect::<Vec<_>>(),
            [1..3, 4..6]
        );
        assert!(measured_segments(&[f32::NAN; 60]).next().is_none());
    }

    #[test]
    fn text_layouts_reuse_keys_evict_fifo_and_reset_with_fonts() -> windows_core::Result<()> {
        let mut painter = Painter::new(96, 100)?;
        let first = painter.text_layout("cached", FontStyle::Body, 100.0, 24.0, TextAlign::Left)?;
        assert_eq!(
            first,
            painter.text_layout("cached", FontStyle::Body, 100.0, 24.0, TextAlign::Left)?
        );
        for (style, w, h, align) in [
            (FontStyle::Small, 100.0, 24.0, TextAlign::Left),
            (FontStyle::Body, 99.0, 24.0, TextAlign::Left),
            (FontStyle::Body, 100.0, 23.0, TextAlign::Left),
            (FontStyle::Body, 100.0, 24.0, TextAlign::Center),
            (FontStyle::Body, 100.0, 24.0, TextAlign::Right),
        ] {
            assert_ne!(first, painter.text_layout("cached", style, w, h, align)?);
        }
        let lru_cold = painter
            .text_layout_cache
            .borrow()
            .head
            .ne(&usize::MAX)
            .then(|| {
                let cache = painter.text_layout_cache.borrow();
                cache.nodes[cache.nodes[cache.head].next].key.clone()
            });
        for i in 0..TEXT_LAYOUT_CAPACITY - 6 {
            painter.text_layout(
                &i.to_string(),
                FontStyle::Small,
                100.0,
                24.0,
                TextAlign::Left,
            )?;
        }
        // Accessing `first` renews it in LRU so subsequent numeric churn does not evict it.
        assert_eq!(
            first,
            painter.text_layout("cached", FontStyle::Body, 100.0, 24.0, TextAlign::Left)?
        );
        painter.text_layout("overflow", FontStyle::Small, 100.0, 24.0, TextAlign::Left)?;
        {
            let cache = painter.text_layout_cache.borrow();
            assert_eq!(cache.len(), TEXT_LAYOUT_CAPACITY);
            let hot_key = TextLayoutKey {
                text: "cached".to_string(),
                style: FontStyle::Body,
                width: 100.0f32.to_bits(),
                height: 24.0f32.to_bits(),
                align: TextAlign::Left,
                font_scale_pct: 100,
            };
            assert!(cache.contains_key(&hot_key));
            assert!(lru_cold.is_some_and(|key| !cache.contains_key(&key)));
        }
        let old_width = painter.measure_text_width("cached", FontStyle::Body);
        painter.set_font_scale(110);
        assert!(painter.text_layout_cache.borrow().is_empty());
        assert!(
            painter
                .text_width_order
                .borrow()
                .iter()
                .all(VecDeque::is_empty)
        );
        assert!(painter.measure_text_width("cached", FontStyle::Body) > old_width);
        assert_ne!(
            first,
            painter.text_layout("cached", FontStyle::Body, 100.0, 24.0, TextAlign::Left)?
        );
        painter.discard_resources();
        assert!(painter.text_layout_cache.borrow().is_empty());
        Ok(())
    }

    #[test]
    fn hit_testing_stays_left_aligned_after_center_and_right_layouts() -> windows_core::Result<()> {
        let painter = Painter::new(96, 100)?;
        let text = "A???e\u{301}Z";
        let left = painter.text_layout(text, FontStyle::Small, 4096.0, 64.0, TextAlign::Left)?;
        let width = painter.measure_text_width(text, FontStyle::Small);
        assert!(width > 0.0);
        for align in [TextAlign::Center, TextAlign::Right] {
            let aligned = painter.text_layout(text, FontStyle::Small, 4096.0, 64.0, align)?;
            assert_ne!(left, aligned);
            assert_eq!(
                painter.hit_test_text_offset(text, FontStyle::Small, width + 1.0),
                text.len()
            );
            assert_eq!(painter.hit_test_text_offset(text, FontStyle::Small, 0.1), 0);
            let mut position = 0;
            for ch in text.chars() {
                for trailing in [false, true] {
                    let mut x = 0.0;
                    let mut y = 0.0;
                    let mut hit = DWRITE_HIT_TEST_METRICS::default();
                    // SAFETY: position is within text; layout and all output pointers are live.
                    unsafe {
                        left.HitTestTextPosition(position, trailing, &mut x, &mut y, &mut hit)?;
                    }
                    let offset = painter.hit_test_text_offset(text, FontStyle::Small, x);
                    assert!(text.is_char_boundary(offset));
                }
                position += ch.len_utf16() as u32;
            }
        }
        assert_eq!(painter.text_layout_cache.borrow().len(), 3);
        Ok(())
    }

    fn render_pixels(
        painter: &Painter,
        draw: impl FnOnce(&ID2D1RenderTarget, &ID2D1SolidColorBrush),
    ) -> windows_core::Result<Vec<u8>> {
        use windows::Win32::Graphics::Direct2D::{
            D2D1_COMPATIBLE_RENDER_TARGET_OPTIONS_GDI_COMPATIBLE, D2D1_DC_INITIALIZE_MODE_COPY,
            ID2D1GdiInteropRenderTarget,
        };
        use windows::Win32::Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection,
            DIB_RGB_COLORS, DeleteDC, DeleteObject, SRCCOPY, SelectObject,
        };
        use windows_core::Interface;
        let Some(target) = painter.target.as_ref() else {
            return Err(windows_core::Error::from_hresult(
                windows::Win32::Foundation::E_FAIL,
            ));
        };
        let size = D2D_SIZE_U {
            width: 640,
            height: 240,
        };
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size.width as i32,
                biHeight: -(size.height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: all COM resources are live; each acquired DC/bitmap is released after copying.
        unsafe {
            let rt = target.CreateCompatibleRenderTarget(
                None,
                Some(&size),
                None,
                D2D1_COMPATIBLE_RENDER_TARGET_OPTIONS_GDI_COMPATIBLE,
            )?;
            let brush = rt.CreateSolidColorBrush(&D2D1_COLOR_F::default(), None)?;
            rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE);
            rt.BeginDraw();
            rt.Clear(Some(&D2D1_COLOR_F {
                r: 0.94,
                g: 0.94,
                b: 0.94,
                a: 1.0,
            }));
            draw(&rt, &brush);
            let interop: ID2D1GdiInteropRenderTarget = rt.cast()?;
            let dc = interop.GetDC(D2D1_DC_INITIALIZE_MODE_COPY)?;
            let result = (|| -> windows_core::Result<Vec<u8>> {
                let mut bits = std::ptr::null_mut();
                let bitmap = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0)?;
                let copy_dc = CreateCompatibleDC(Some(dc));
                if copy_dc.is_invalid() {
                    let _ = DeleteObject(bitmap.into());
                    return Err(windows_core::Error::from_thread());
                }
                let old = SelectObject(copy_dc, bitmap.into());
                let copied = BitBlt(
                    copy_dc,
                    0,
                    0,
                    size.width as i32,
                    size.height as i32,
                    Some(dc),
                    0,
                    0,
                    SRCCOPY,
                );
                let pixels = copied.map(|()| {
                    // SAFETY: the 32-bit DIB has width*height*4 initialized bytes after BitBlt.
                    std::slice::from_raw_parts(
                        bits.cast::<u8>(),
                        (size.width * size.height * 4) as usize,
                    )
                    .to_vec()
                });
                SelectObject(copy_dc, old);
                let _ = DeleteObject(bitmap.into());
                let _ = DeleteDC(copy_dc);
                pixels
            })();
            interop.ReleaseDC(None)?;
            rt.EndDraw(None, None)?;
            result
        }
    }

    #[test]
    fn network_charts_render_below_one_megabyte_per_second() -> windows_core::Result<()> {
        // SAFETY: STATIC is built in; this test owns the hidden window.
        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                w!("Velt network chart scale test"),
                WS_POPUP,
                0,
                0,
                640,
                240,
                None,
                None,
                None,
                None,
            )?
        };
        let result = (|| -> windows_core::Result<()> {
            let mut painter = Painter::new(96, 100)?;
            painter.set_render_preference(RenderPreference::Software);
            let black = D2D1_COLOR_F {
                a: 1.0,
                ..Default::default()
            };
            let white = D2D1_COLOR_F {
                r: 1.0,
                g: 1.0,
                b: 1.0,
                a: 1.0,
            };
            painter.begin(hwnd, black)?;
            painter.draw_sparkline(
                Rect::new(20.0, 20.0, 100.0, 100.0),
                &[0.125; 2],
                0.5,
                2.0,
                white,
            );
            painter.draw_area_chart(
                0,
                1,
                Rect::new(160.0, 20.0, 100.0, 100.0),
                &[0.125; 2],
                0.5,
                ChartColors {
                    stroke: white,
                    fill: black,
                    grid: black,
                },
            );
            let target = painter.target.as_ref().unwrap();
            // SAFETY: the bitmap matches the live target's dimensions and pixel format.
            let bitmap = unsafe {
                target.Flush(None, None)?;
                let bitmap = target.CreateBitmap(
                    target.GetPixelSize(),
                    None,
                    0,
                    &D2D1_BITMAP_PROPERTIES {
                        pixelFormat: target.GetPixelFormat(),
                        dpiX: 96.0,
                        dpiY: 96.0,
                    },
                )?;
                bitmap.CopyFromRenderTarget(None, target, None)?;
                target.EndDraw(None, None)?;
                bitmap
            };
            let pixels = render_pixels(&painter, |target, _| {
                // SAFETY: bitmap and target share the same Direct2D resource domain.
                unsafe {
                    target.DrawBitmap(
                        &bitmap,
                        None,
                        1.0,
                        D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                        None,
                    );
                }
            })?;
            let brightness = |x: usize, y: usize| pixels[(y * 640 + x) * 4];
            assert!(brightness(70, 94) > 200, "sparkline must use the 0.5 scale");
            assert!(brightness(70, 107) < 10, "sparkline must not clamp to 1.0");
            assert!(
                brightness(210, 89) > 150,
                "area chart must use the 0.5 scale"
            );
            Ok(())
        })();
        // SAFETY: rendering has finished and this test owns hwnd.
        unsafe { DestroyWindow(hwnd)? };
        result
    }

    #[test]
    fn cached_icons_and_text_match_direct_rendering() -> Result<(), Box<dyn std::error::Error>> {
        // SAFETY: STATIC is built in; the hidden window belongs to this test.
        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                w!("Velt render comparison"),
                WS_POPUP,
                0,
                0,
                640,
                240,
                None,
                None,
                None,
                None,
            )?
        };
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            let mut painter = Painter::new(96, 100)?;
            painter.set_render_preference(RenderPreference::Software);
            painter.ensure_target(hwnd)?;
            let icons = [
                SidebarIcon::Processes,
                SidebarIcon::Performance,
                SidebarIcon::Models,
                SidebarIcon::Startup,
                SidebarIcon::Settings,
            ];
            for dpi in [96, 120, 144] {
                painter.set_dpi(dpi);
                for scale in [95, 100, 110] {
                    painter.set_font_scale(scale);
                    for intensity in [0.15, 0.75] {
                        let color = D2D1_COLOR_F {
                            r: intensity,
                            g: intensity,
                            b: intensity,
                            a: 1.0,
                        };
                        let side = 16.0 * painter.font_scale();
                        let rects = icons.map(|icon| {
                            Rect::new(10.0 + icon as u8 as f32 * 36.0, 12.5, side, side)
                        });
                        for (&icon, &rect) in icons.iter().zip(&rects) {
                            painter.draw_sidebar_icon(icon, rect, color);
                        }
                        painter.draw_vector_icon(
                            VectorIcon::Placeholder,
                            Rect::new(10.0, 48.5, 24.0, 24.0),
                            [color; 3],
                        );
                        let direct = render_pixels(&painter, |target, brush| {
                            let canvas = VectorCanvas {
                                factory: &painter.factory,
                                target,
                                brush,
                                round_style: painter.round_style.as_ref(),
                            };
                            for (&icon, &rect) in icons.iter().zip(&rects) {
                                canvas.draw_sidebar_icon(icon, rect, color);
                            }
                            canvas.draw_placeholder(Rect::new(10.0, 48.5, 24.0, 24.0), [color; 3]);
                        })?;
                        let cached = render_pixels(&painter, |target, _| {
                            for (key, cached) in painter.vector_icons.borrow().iter() {
                                let rect = match key.icon {
                                    VectorIcon::Sidebar(icon) => rects[icon as usize],
                                    VectorIcon::Placeholder | VectorIcon::Glyph(_) => {
                                        Rect::new(10.0, 48.5, 24.0, 24.0)
                                    }
                                };
                                let left = rect.x - f32::from_bits(key.rect[0]) + cached.bounds.x;
                                let top = rect.y - f32::from_bits(key.rect[1]) + cached.bounds.y;
                                let dest = D2D_RECT_F {
                                    left,
                                    top,
                                    right: left + cached.bounds.w,
                                    bottom: top + cached.bounds.h,
                                };
                                // SAFETY: cached bitmap and target share the same resource domain.
                                unsafe {
                                    target.DrawBitmap(
                                        &cached.bitmap,
                                        Some(&dest),
                                        1.0,
                                        D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                                        None,
                                    );
                                }
                            }
                        })?;
                        let max_delta = direct
                            .iter()
                            .zip(&cached)
                            .enumerate()
                            .filter(|(i, _)| i % 4 != 3)
                            .map(|(_, (a, b))| a.abs_diff(*b))
                            .max()
                            .unwrap_or(0);
                        assert!(
                            max_delta <= 40,
                            "icon raster delta {max_delta}, dpi {dpi}, scale {scale}, color {intensity}"
                        );
                        painter.vector_icons.borrow_mut().clear();
                        painter.vector_icon_order.borrow_mut().clear();
                    }
                }
            }
            painter.set_dpi(96);
            let text = "Process ?? ?? ellipsis long label";
            let color = D2D1_COLOR_F {
                r: 0.1,
                g: 0.1,
                b: 0.1,
                a: 1.0,
            };
            for align in [TextAlign::Left, TextAlign::Center, TextAlign::Right] {
                let layout = painter.text_layout(text, FontStyle::Small, 130.0, 24.0, align)?;
                let direct = render_pixels(&painter, |target, brush| {
                    let wide: Vec<_> = text.encode_utf16().collect();
                    // SAFETY: format and buffer outlive the draw; rect and brush are live.
                    unsafe {
                        let alignment = match align {
                            TextAlign::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
                            TextAlign::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                            TextAlign::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
                        };
                        let _ = painter.fmt_small.SetTextAlignment(alignment);
                        brush.SetColor(&color);
                        target.DrawText(
                            &wide,
                            &painter.fmt_small,
                            &Rect::new(10.0, 10.0, 130.0, 24.0).to_d2d(),
                            brush,
                            D2D1_DRAW_TEXT_OPTIONS_CLIP,
                            windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
                        );
                        let _ = painter
                            .fmt_small
                            .SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
                    }
                })?;
                let cached = render_pixels(&painter, |target, brush| {
                    // SAFETY: layout and brush are live resources on the test thread.
                    unsafe {
                        brush.SetColor(&color);
                        target.DrawTextLayout(
                            Vector2 { X: 10.0, Y: 10.0 },
                            &layout,
                            brush,
                            D2D1_DRAW_TEXT_OPTIONS_CLIP,
                        );
                    }
                })?;
                assert_eq!(direct, cached, "text rendering {align:?}");
            }
            Ok(())
        })();
        // SAFETY: all rendering has finished; the test owns hwnd.
        unsafe {
            DestroyWindow(hwnd)?;
        }
        result
    }

    #[test]
    fn software_resources_are_bounded_reused_and_recreated() -> windows_core::Result<()> {
        // SAFETY: STATIC is a built-in class; this test owns the hidden window.
        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                w!("Velt painter test"),
                WS_POPUP,
                0,
                0,
                320,
                200,
                None,
                None,
                None,
                None,
            )?
        };
        let result = (|| -> windows_core::Result<()> {
            let mut painter = Painter::new(96, 100)?;
            painter.set_render_preference(RenderPreference::Software);
            let color = D2D1_COLOR_F {
                r: 0.3,
                g: 0.4,
                b: 0.5,
                a: 1.0,
            };
            let rect = Rect::new(1.0, 1.0, 100.0, 24.0);
            painter.begin(hwnd, color)?;
            painter.fill_rect(rect, &color);
            // SAFETY: begin created a live render target; reads only inspect its draw state.
            unsafe {
                assert_eq!(
                    painter.target.as_ref().map(|t| t.GetAntialiasMode()),
                    Some(D2D1_ANTIALIAS_MODE_ALIASED)
                );
            }
            painter.fill_rounded_rect(rect, 4.0, &color);
            // SAFETY: target remains live between begin and end.
            unsafe {
                assert_eq!(
                    painter.target.as_ref().map(|t| t.GetAntialiasMode()),
                    Some(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE)
                );
            }
            painter.draw_line(0.0, 0.0, 100.0, 0.0, 1.0, &color);
            // SAFETY: target remains live between begin and end.
            unsafe {
                assert_eq!(
                    painter.target.as_ref().map(|t| t.GetAntialiasMode()),
                    Some(D2D1_ANTIALIAS_MODE_ALIASED)
                );
            }
            painter.draw_line(0.0, 0.0, 100.0, 100.0, 1.0, &color);
            // SAFETY: target remains live between begin and end.
            unsafe {
                assert_eq!(
                    painter.target.as_ref().map(|t| t.GetAntialiasMode()),
                    Some(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE)
                );
            }
            let label = "进程 😀 e\u{301}";
            let values = [0.0, 50.0, 20.0, 100.0];
            let colors = ChartColors {
                stroke: color,
                fill: color,
                grid: color,
            };
            painter.draw_area_chart(0, 1, rect, &values, 100.0, colors);
            let first = painter.charts.borrow()[0].as_ref().map(|c| c.line.clone());
            painter.draw_area_chart(0, 1, rect, &values, 100.0, colors);
            assert_eq!(
                first,
                painter.charts.borrow()[0].as_ref().map(|c| c.line.clone())
            );
            painter.draw_area_chart(0, 2, rect, &values, 100.0, colors);
            assert_ne!(
                first,
                painter.charts.borrow()[0].as_ref().map(|c| c.line.clone())
            );
            painter.draw_area_chart_x(0, 3, rect, (&values, &[0.1, 0.2, 0.5, 0.9]), 100.0, colors);
            let charts = painter.charts.borrow();
            let chart = charts[0].as_ref().expect("chart geometry");
            // SAFETY: the closed paths belong to this painter; no transform is supplied.
            let bounds = unsafe { chart.area.GetBounds(None)? };
            assert!(
                (bounds.left - (rect.x + rect.w * 0.1)).abs() < 0.01,
                "bounds={bounds:?}, key={:?}",
                chart.key
            );
            assert!((bounds.right - (rect.x + rect.w * 0.9)).abs() < 0.01);
            drop(charts);
            painter.draw_fitted_text(label, Rect::new(2.0, 2.0, 20.0, 12.0), color);
            let mut transform = Matrix3x2::default();
            // SAFETY: begin created the live target and transform is writable stack storage.
            unsafe {
                painter
                    .target
                    .as_ref()
                    .unwrap()
                    .GetTransform(&mut transform);
            }
            assert_eq!(transform, Matrix3x2::identity());
            painter.draw_text(label, rect, FontStyle::Body, TextAlign::Left, &color);
            let layout_count = painter.text_layout_cache.borrow().len();
            for y in [2.0, 80.25, 3.75, -10.5] {
                painter.draw_text(
                    label,
                    Rect { y, ..rect },
                    FontStyle::Body,
                    TextAlign::Left,
                    &color,
                );
            }
            assert_eq!(painter.text_layout_cache.borrow().len(), layout_count);
            let width = painter.measure_text_width(label, FontStyle::Body);
            assert!(width > 0.0);
            let buffer_ptr = painter.utf16_buf.borrow().as_ptr();
            for _ in 0..60 {
                assert_eq!(painter.measure_text_width(label, FontStyle::Body), width);
                painter.draw_text(label, rect, FontStyle::Body, TextAlign::Left, &color);
                assert_eq!(painter.utf16_buf.borrow().as_ptr(), buffer_ptr);
            }
            for idx in 0..1026 {
                painter.measure_text_width(&idx.to_string(), FontStyle::Small);
            }
            assert_eq!(
                painter.text_width_cache.borrow()[FontStyle::Small as usize].len(),
                1024
            );
            assert!(
                !painter.text_width_cache.borrow()[FontStyle::Small as usize].contains_key("0")
            );
            assert!(
                painter.text_width_cache.borrow()[FontStyle::Small as usize].contains_key("1025")
            );
            let pixels = IconPixels {
                width: 1,
                height: 1,
                rgba: vec![255; 4],
            };
            for idx in 0..513 {
                painter.draw_icon(&idx.to_string(), Some(&pixels), rect, color, color, color);
            }
            assert_eq!(painter.bitmap_cache.len(), 512);
            assert!(!painter.bitmap_cache.contains_key("0"));
            assert!(painter.bitmap_cache.get("512").is_some_and(Option::is_some));
            painter.end();
            painter.discard_resources();
            assert!(painter.target.is_none());
            assert!(painter.charts.borrow().iter().all(Option::is_none));
            assert!(painter.brush.is_none());
            assert!(painter.bitmap_cache.is_empty());
            assert!(painter.bitmap_order.is_empty());
            assert!(painter.vector_icons.borrow().is_empty());
            assert!(painter.vector_icon_order.borrow().is_empty());
            assert!(painter.text_layout_cache.borrow().is_empty());
            assert!(
                painter
                    .text_width_cache
                    .borrow()
                    .iter()
                    .all(HashMap::is_empty)
            );
            assert!(painter.utf16_buf.borrow().capacity() <= 512);
            painter.begin(hwnd, color)?;
            painter.draw_icon("0", Some(&pixels), rect, color, color, color);
            painter.draw_text(label, rect, FontStyle::Body, TextAlign::Left, &color);
            assert!(painter.bitmap_cache.get("0").is_some_and(Option::is_some));
            painter.end();

            Ok(())
        })();
        // SAFETY: hwnd was created above and is no longer used by the painter.
        unsafe {
            DestroyWindow(hwnd)?;
        }
        result
    }
}
