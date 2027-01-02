//! Direct2D scene in DIPs. COM and device objects stay on the creating thread.
use std::{cell::RefCell, collections::HashMap};
use windows::{
    Win32::{
        Foundation::HWND,
        Graphics::{
            Direct2D::{Common::*, *},
            DirectWrite::*,
            Imaging::*,
        },
        System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
    },
    core::{Interface, Result, w},
};
use windows_numerics::{Matrix3x2, Vector2};
mod previews;
#[cfg(test)]
mod tests;
mod textbox;
pub(crate) use textbox::Textbox;

/// Start WIC before Win32 creates the main window. A failed preload leaves
/// the normal synchronous path, including its error reporting, intact.
pub(crate) struct Background(std::thread::JoinHandle<Option<previews::Pixels>>);
impl Background {
    pub fn start(bytes: &'static [u8]) -> Option<Self> {
        if bytes.is_empty() {
            return None;
        }
        std::thread::Builder::new()
            .name("launcher-background".into())
            .spawn(move || previews::background(bytes))
            .ok()
            .map(Self)
    }
}

pub type Color = u32;
pub const TEXT: Color = 0xffff_ffff;
pub const MUTED: Color = 0xc5ff_ffff;
pub const DISABLED: Color = 0x5dff_ffff;
pub const SURFACE: Color = 0x3300_0000;
pub const HOVER: Color = 0x4500_0000;
pub const PRESSED: Color = 0x5900_0000;
pub const BORDER: Color = 0x12ff_ffff;
pub const PRIMARY: Color = 0xc747_b580;
pub const DARK: Color = 0xff00_0000;
pub const POPUP: Color = 0xff10_1010;
const REGULAR: &[u8] = lm_fonts::REGULAR;
const BOLD: &[u8] = lm_fonts::SEMIBOLD;

fn rgba(c: Color) -> D2D1_COLOR_F {
    let [a, r, g, b] = c.to_be_bytes().map(|v| v as f32 / 255.);
    D2D1_COLOR_F { r, g, b, a }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}
pub fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect { x, y, w, h }
}
impl Rect {
    fn bounds(self) -> D2D_RECT_F {
        D2D_RECT_F {
            left: self.x,
            top: self.y,
            right: self.right(),
            bottom: self.bottom(),
        }
    }
    pub fn inset(self, x: f32, y: f32) -> Self {
        rect(self.x + x, self.y + y, self.w - 2. * x, self.h - 2. * y)
    }
    pub fn right(self) -> f32 {
        self.x + self.w
    }
    pub fn bottom(self) -> f32 {
        self.y + self.h
    }
    pub fn contains(self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }
    pub fn clipped(self, other: Self) -> Self {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        rect(
            x,
            y,
            self.right().min(other.right()) - x,
            self.bottom().min(other.bottom()) - y,
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Font {
    Body,
    Button,
    Heading,
    Caption,
    Tag,
    Paragraph,
}
impl Font {
    fn size(self) -> f32 {
        match self {
            Self::Heading => 20.,
            Self::Caption | Self::Tag => 12.,
            _ => 14.,
        }
    }
    fn weight(self) -> DWRITE_FONT_WEIGHT {
        match self {
            Self::Button | Self::Heading | Self::Tag => DWRITE_FONT_WEIGHT_SEMI_BOLD,
            _ => DWRITE_FONT_WEIGHT_NORMAL,
        }
    }
}
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Align {
    Left,
    Center,
    Wrap,
    WrapCenter,
}
struct Fonts {
    factory: IDWriteFactory5,
    loader: IDWriteInMemoryFontFileLoader,
    collection: IDWriteFontCollection1,
    formats: RefCell<HashMap<(Font, Align), IDWriteTextFormat>>,
}
impl Fonts {
    fn new() -> Result<Self> {
        // Font file storage has static lifetime. The isolated factory cannot leak
        // private fonts to the shell, system catalog or other COM consumers.
        unsafe {
            let factory: IDWriteFactory5 = DWriteCreateFactory(DWRITE_FACTORY_TYPE_ISOLATED)?;
            let loader = factory.CreateInMemoryFontFileLoader()?;
            factory.RegisterFontFileLoader(&loader)?;
            let builder = factory.CreateFontSetBuilder()?;
            for data in [REGULAR, BOLD] {
                let file = loader.CreateInMemoryFontFileReference(
                    &factory,
                    data.as_ptr().cast(),
                    data.len() as u32,
                    None,
                )?;
                builder.AddFontFile(&file)?;
            }
            let collection = factory.CreateFontCollectionFromFontSet(&builder.CreateFontSet()?)?;
            Ok(Self {
                factory,
                loader,
                collection,
                formats: Default::default(),
            })
        }
    }
    fn layout(
        &self,
        text: &str,
        font: Font,
        align: Align,
        width: f32,
        height: f32,
    ) -> Result<IDWriteTextLayout> {
        let mut cache = self.formats.borrow_mut();
        let key = (font, align);
        unsafe {
            if let std::collections::hash_map::Entry::Vacant(slot) = cache.entry(key) {
                let fmt = self.factory.CreateTextFormat(
                    w!("Roboto"),
                    &self.collection,
                    font.weight(),
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    font.size(),
                    w!("ru-RU"),
                )?;
                if matches!(align, Align::Center | Align::WrapCenter) {
                    fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
                }
                if align != Align::Wrap {
                    fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                }
                if align == Align::WrapCenter {
                    fmt.SetLineSpacing(
                        DWRITE_LINE_SPACING_METHOD_UNIFORM,
                        20.,
                        if font == Font::Heading { 17. } else { 14. },
                    )?;
                } else if align != Align::Wrap {
                    fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                } else {
                    let (height, baseline) = match font {
                        Font::Heading => (24., 19.),
                        Font::Caption | Font::Tag => (16., 12.),
                        Font::Body => (17., 13.),
                        _ => (20., 15.),
                    };
                    fmt.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, height, baseline)?;
                }
                slot.insert(fmt);
            }
            self.factory.CreateTextLayout(
                &text.encode_utf16().collect::<Vec<_>>(),
                &cache[&key],
                width.max(1.),
                height.max(1.),
            )
        }
    }
}
impl Drop for Fonts {
    fn drop(&mut self) {
        unsafe {
            let _ = self.factory.UnregisterFontFileLoader(&self.loader);
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum BackdropState {
    Inactive,
    Opening,
    ReadyToCopy,
    Attempted,
}

pub struct Canvas {
    target: ID2D1RenderTarget,
    hwnd_target: Option<ID2D1HwndRenderTarget>,
    brush: ID2D1SolidColorBrush,
    icon_stroke: ID2D1StrokeStyle,
    fonts: Fonts,
    wic: IWICImagingFactory,
    background: Option<ID2D1Bitmap>,
    backdrop: RefCell<Option<ID2D1Bitmap>>,
    cache_background: std::cell::Cell<BackdropState>,
    previews: previews::Previews,
    measures: RefCell<Measurements>,
    pub scale: f32,
}

// Reflowing hundreds of mod names for each wheel frame is disproportionately
// expensive. Keep only scalar metrics and clear them on width or DPI changes.
#[derive(Default)]
struct Measurements {
    groups: HashMap<(Font, u32), HashMap<String, (f32, f32)>>,
    count: usize,
}
impl Canvas {
    pub fn window(hwnd: HWND, width: u32, height: u32, scale: f32, bytes: &[u8]) -> Result<Self> {
        unsafe {
            let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let target = d2d.CreateHwndRenderTarget(
                &Self::properties(scale),
                &D2D1_HWND_RENDER_TARGET_PROPERTIES {
                    hwnd,
                    pixelSize: D2D_SIZE_U { width, height },
                    ..Default::default()
                },
            )?;
            let mut canvas = Self::new(target.cast()?, scale, bytes)?;
            canvas.hwnd_target = Some(target);
            Ok(canvas)
        }
    }
    pub fn main_window(
        hwnd: HWND,
        width: u32,
        height: u32,
        scale: f32,
        bytes: &[u8],
        warm: Option<Background>,
    ) -> Result<Self> {
        let mut canvas = Self::window(hwnd, width, height, scale, &[])?;
        if !bytes.is_empty() {
            canvas.background = Some(
                match warm
                    .and_then(|job| job.0.join().ok().flatten())
                    .and_then(|pixels| pixels.upload(&canvas.target).ok())
                {
                    Some(bitmap) => bitmap,
                    None => canvas.decode(bytes)?,
                },
            );
        }
        Ok(canvas)
    }
    pub fn resize(&mut self, width: u32, height: u32, scale: f32) -> Result<()> {
        unsafe {
            if let Some(target) = &self.hwnd_target
                && target.GetPixelSize() != (D2D_SIZE_U { width, height })
            {
                self.end_cache();
                target.Resize(&D2D_SIZE_U { width, height })?;
                self.measures.get_mut().groups.clear();
                self.measures.get_mut().count = 0;
            }
            if self.scale != scale {
                self.end_cache();

                self.target.SetDpi(96. * scale, 96. * scale);
                self.scale = scale;
            }
        }
        Ok(())
    }
    fn properties(scale: f32) -> D2D1_RENDER_TARGET_PROPERTIES {
        D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            dpiX: 96. * scale,
            dpiY: 96. * scale,
            ..Default::default()
        }
    }
    #[cfg(test)]
    pub fn offscreen(
        width: u32,
        height: u32,
        scale: f32,
        bytes: &[u8],
    ) -> Result<(Self, IWICBitmap)> {
        unsafe {
            let wic: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let bitmap = wic.CreateBitmap(
                width,
                height,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapCacheOnLoad,
            )?;
            let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let target = factory.CreateWicBitmapRenderTarget(&bitmap, &Self::properties(scale))?;
            Ok((Self::new(target, scale, bytes)?, bitmap))
        }
    }
    fn new(target: ID2D1RenderTarget, scale: f32, bytes: &[u8]) -> Result<Self> {
        unsafe {
            target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let brush = target.CreateSolidColorBrush(&rgba(TEXT), None)?;
            let icon_stroke = target.GetFactory()?.CreateStrokeStyle(
                &D2D1_STROKE_STYLE_PROPERTIES {
                    startCap: D2D1_CAP_STYLE_ROUND,
                    endCap: D2D1_CAP_STYLE_ROUND,
                    lineJoin: D2D1_LINE_JOIN_ROUND,
                    miterLimit: 1.,
                    ..Default::default()
                },
                None,
            )?;
            let wic = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let mut result = Self {
                target,
                hwnd_target: None,
                brush,
                icon_stroke,
                fonts: Fonts::new()?,
                wic,
                background: None,
                backdrop: Default::default(),
                cache_background: std::cell::Cell::new(BackdropState::Inactive),
                previews: Default::default(),
                measures: Default::default(),
                scale,
            };
            if !bytes.is_empty() {
                result.background = Some(result.decode(bytes)?);
            }
            Ok(result)
        }
    }
    fn decode(&self, bytes: &[u8]) -> Result<ID2D1Bitmap> {
        unsafe {
            let stream = self.wic.CreateStream()?;
            stream.InitializeFromMemory(bytes)?;
            let decoder = self.wic.CreateDecoderFromStream(
                &stream,
                std::ptr::null(),
                WICDecodeMetadataCacheOnLoad,
            )?;
            let source = decoder.GetFrame(0)?;
            let (mut width, mut height) = (0, 0);
            source.GetSize(&mut width, &mut height)?;
            if width == 0 || height == 0 || u64::from(width) * u64::from(height) > 16_777_216 {
                return Err(windows::Win32::Foundation::E_INVALIDARG.into());
            }
            let converter = self.wic.CreateFormatConverter()?;
            converter.Initialize(
                &source,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.,
                WICBitmapPaletteTypeCustom,
            )?;
            self.target.CreateBitmapFromWicBitmap(&converter, None)
        }
    }
    fn image(&self, image: &ID2D1Bitmap, area: Rect, center: bool) {
        unsafe {
            let size = image.GetSize();
            let scale = (area.w / size.width).max(area.h / size.height);
            let w = area.w / scale;
            let h = area.h / scale;
            // The window's DrawingBrush uses centered cropping. PreparedImage
            // with default Stretch alignment starts the overflowing image at 0.
            let source = if center {
                rect((size.width - w) / 2., (size.height - h) / 2., w, h)
            } else {
                rect(0., 0., w, h)
            };
            self.target.DrawBitmap(
                image,
                Some(&area.bounds()),
                1.,
                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                Some(&source.bounds()),
            );
        }
    }
    pub fn preview(&self, id: &str, data: &std::sync::Arc<[u8]>, area: Rect, card: bool) {
        if !card {
            self.previews.request_original(id, data);
        }
        if let Some(image) = self.previews.get(id, data) {
            let image = if card {
                image
            } else {
                self.previews.original(id, data).unwrap_or(image)
            };
            unsafe {
                let size = image.GetSize();
                let scale = (area.w / size.width).max(area.h / size.height);
                let props = D2D1_BRUSH_PROPERTIES {
                    opacity: 1.,
                    transform: Matrix3x2 {
                        M11: scale,
                        M22: scale,
                        M31: area.x,
                        M32: area.y,
                        ..Default::default()
                    },
                };
                if let Ok(brush) = self.target.CreateBitmapBrush(image, None, Some(&props)) {
                    self.target.FillRoundedRectangle(
                        &D2D1_ROUNDED_RECT {
                            rect: area.bounds(),
                            radiusX: 7.5,
                            radiusY: 7.5,
                        },
                        &brush,
                    );
                    // The overview preview is the first child of a rounded
                    // card. Only its top edge intersects the card corners.
                    if card {
                        self.target.FillRectangle(
                            &rect(area.x, area.bottom() - 8., area.w, 8.).bounds(),
                            &brush,
                        );
                    }
                } else {
                    self.image(image, area, false);
                }
            }
        }
    }
    pub fn hero_shade(&self, area: Rect) {
        self.gradient(
            area,
            [(0., 0x80202020), (0.4, 0x80202020), (1., 0xff202020)],
            false,
        );
    }
    pub fn glow(&self, area: Rect) {
        self.gradient(
            area,
            [(0., SURFACE), (0.5, 0x4d97afc3), (1., SURFACE)],
            true,
        );
    }
    fn gradient(&self, area: Rect, colors: [(f32, Color); 3], horizontal: bool) {
        let stops = colors.map(|(position, color)| D2D1_GRADIENT_STOP {
            position,
            color: rgba(color),
        });
        unsafe {
            let brush = self
                .target
                .CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)
                .and_then(|stops| {
                    self.target.CreateLinearGradientBrush(
                        &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                            startPoint: Vector2 {
                                X: area.x,
                                Y: area.y,
                            },
                            endPoint: Vector2 {
                                X: if horizontal { area.right() } else { area.x },
                                Y: if horizontal { area.y } else { area.bottom() },
                            },
                        },
                        None,
                        &stops,
                    )
                });
            if let Ok(brush) = brush {
                self.target.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: area.bounds(),
                        radiusX: 8.,
                        radiusY: 8.,
                    },
                    &brush,
                );
            } else {
                self.fill(area, 8., colors[1].1);
            }
        }
    }
    fn end_cache(&self) {
        self.backdrop.borrow_mut().take();
        self.cache_background.set(BackdropState::Inactive);
    }

    pub fn library_frames(&mut self, visible: bool) {
        if !visible {
            self.end_cache();
        } else if self.cache_background.get() == BackdropState::Inactive {
            self.cache_background.set(BackdropState::Opening);
        }
    }

    // Only cache the opaque background, before any controls are drawn. A
    // failed copy falls back to normal painting. Bound even ultrawide windows.
    fn remember_background(&self) {
        unsafe {
            let size = self.target.GetPixelSize();
            if u64::from(size.width) * u64::from(size.height) > 4_194_304 {
                return;
            }
            let props = D2D1_BITMAP_PROPERTIES {
                pixelFormat: self.target.GetPixelFormat(),
                dpiX: 96. * self.scale,
                dpiY: 96. * self.scale,
            };
            if let Ok(bitmap) = self.target.CreateBitmap(size, None, 0, &props)
                && bitmap
                    .CopyFromRenderTarget(None, &self.target, None)
                    .is_ok()
            {
                self.backdrop.replace(Some(bitmap));
            }
        }
    }

    pub fn begin(&self, screen: Rect) {
        unsafe {
            self.target.BeginDraw();
            if let Some(bitmap) = self.backdrop.borrow().as_ref() {
                self.target.DrawBitmap(
                    bitmap,
                    None,
                    1.,
                    D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                    None,
                );
                return;
            }
            self.target.Clear(Some(&rgba(0xff202020)));
            if let Some(background) = &self.background {
                self.image(background, screen, true);
                self.fill(screen, 0., 0x42000000);
                // Present the opening frame before spending time on a copy.
                match self.cache_background.get() {
                    BackdropState::Opening => self.cache_background.set(BackdropState::ReadyToCopy),
                    BackdropState::ReadyToCopy => {
                        self.cache_background.set(BackdropState::Attempted);
                        self.remember_background();
                    }
                    _ => {}
                }
            }
        }
    }
    pub fn end(&self) -> Result<()> {
        unsafe { self.target.EndDraw(None, None) }
    }
    pub fn fill(&self, r: Rect, radius: f32, color: Color) {
        if r.w <= 0. || r.h <= 0. {
            return;
        }
        unsafe {
            self.brush.SetColor(&rgba(color));
            self.target.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: r.bounds(),
                    radiusX: radius,
                    radiusY: radius,
                },
                &self.brush,
            );
        }
    }
    pub fn outline(&self, r: Rect, radius: f32, color: Color) {
        unsafe {
            self.brush.SetColor(&rgba(color));
            self.target.DrawRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: r.inset(0.5, 0.5).bounds(),
                    radiusX: radius - 0.5,
                    radiusY: radius - 0.5,
                },
                &self.brush,
                1.,
                None,
            );
        }
    }
    pub fn framed(&self, area: Rect, fill: Color, border: Color) {
        // WPF Border paints its content inside the stroke. In particular a
        // translucent stroke must not darken the backdrop twice underneath.
        self.fill(area.inset(1., 1.), 7.5, fill);
        self.outline(area, 8.5, border);
    }
    pub fn line(&self, a: (f32, f32), b: (f32, f32), color: Color) {
        unsafe {
            self.brush.SetColor(&rgba(color));
            self.target.DrawLine(
                Vector2 { X: a.0, Y: a.1 },
                Vector2 { X: b.0, Y: b.1 },
                &self.brush,
                1.25,
                &self.icon_stroke,
            );
        }
    }
    pub fn push(&self, r: Rect) {
        unsafe {
            self.target
                .PushAxisAlignedClip(&r.bounds(), D2D1_ANTIALIAS_MODE_ALIASED);
        }
    }
    pub fn pop(&self) {
        unsafe {
            self.target.PopAxisAlignedClip();
        }
    }
    pub fn progress_clip(&self, track: Rect, radius: f32, fill: Rect, draw: impl FnOnce()) {
        let visible = fill.clipped(track);
        if visible.w <= 0. || visible.h <= 0. {
            return;
        }
        // A full-width cap already fits the track. Direct2D shrinks its
        // horizontal radius on very narrow fills, so those need a mask too.
        if fill.x >= track.x && fill.right() <= track.right() && fill.w >= 2. * radius {
            draw();
            return;
        }
        let shape = D2D1_ROUNDED_RECT {
            rect: track.bounds(),
            radiusX: radius,
            radiusY: radius,
        };
        let Ok(mask) = (unsafe {
            self.target
                .GetFactory()
                .and_then(|factory| factory.CreateRoundedRectangleGeometry(&shape))
        }) else {
            return;
        };
        self.layer(visible, 1., Some(mask.into()), draw);
    }
    pub fn fade(&self, area: Rect, opacity: f32, draw: impl FnOnce()) {
        if opacity >= 1. || area.w <= 0. || area.h <= 0. {
            draw();
            return;
        }
        self.layer(area, opacity, None, draw);
    }
    fn layer(&self, area: Rect, opacity: f32, mask: Option<ID2D1Geometry>, draw: impl FnOnce()) {
        unsafe {
            let Ok(layer) = self.target.CreateLayer(None) else {
                if mask.is_none() {
                    draw();
                }
                return;
            };
            let mut params = D2D1_LAYER_PARAMETERS {
                contentBounds: area.bounds(),
                geometricMask: std::mem::ManuallyDrop::new(mask),
                maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                maskTransform: Matrix3x2 {
                    M11: 1.,
                    M22: 1.,
                    ..Default::default()
                },
                opacity: opacity.clamp(0., 1.),
                ..Default::default()
            };
            self.target.PushLayer(&params, &layer);
            draw();
            self.target.PopLayer();
            // The generated COM parameter struct does not release its mask.
            std::mem::ManuallyDrop::drop(&mut params.geometricMask);
        }
    }
    pub fn metrics(&self, text: &str, font: Font, width: f32) -> (f32, f32) {
        let mut cache = self.measures.borrow_mut();
        let key = (font, width.to_bits());
        if let Some(size) = cache.groups.get(&key).and_then(|group| group.get(text)) {
            return *size;
        }
        let Ok(layout) = self.fonts.layout(text, font, Align::Wrap, width, 100000.) else {
            return (0., 0.);
        };
        let mut metrics = DWRITE_TEXT_METRICS::default();
        unsafe {
            let _ = layout.GetMetrics(&mut metrics);
        }
        let size = (metrics.width, metrics.height);
        if text.len() <= 512 {
            if cache.count == 4096 {
                *cache = Measurements::default();
            }
            cache
                .groups
                .entry(key)
                .or_default()
                .insert(text.to_owned(), size);
            cache.count += 1;
        }
        size
    }
    pub fn text(&self, r: Rect, text: &str, font: Font, color: Color, align: Align) {
        if text.is_empty() || r.w <= 0. || r.h <= 0. {
            return;
        }
        if let Ok(layout) = self.fonts.layout(text, font, align, r.w, r.h) {
            unsafe {
                self.brush.SetColor(&rgba(color));
                // TextBlock fixes the baseline inside a 20/28-DIP line. The
                // TextBox and Button presenters use the font's natural line.
                let pixel = 1. / self.scale;
                let baseline = if self.scale > 1. { pixel } else { 0. };
                let adjust = match (font, align) {
                    (Font::Tag, _) => -pixel,
                    (Font::Paragraph, Align::Wrap) => -pixel,
                    (Font::Body, Align::Left) if r.h <= 22. => -2. + baseline,
                    (Font::Body, Align::Center) => baseline,
                    (Font::Heading, Align::Left) if r.h >= 28. => -2.,
                    (Font::Button, Align::Left) => -2. + baseline,
                    _ => 0.,
                };
                self.target.DrawTextLayout(
                    Vector2 {
                        X: r.x,
                        Y: r.y + adjust,
                    },
                    &layout,
                    &self.brush,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                );
            }
        }
    }
}
