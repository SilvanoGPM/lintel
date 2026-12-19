//! Desenho: Direct2D/DirectWrite em superfícies da Visual Layer (como a janela de
//! configurações da ilha), com D3D11 **WARP** (sem carregar o driver de vídeo no processo).
//!
//! O mesmo código de desenho também pinta num bitmap WIC (capturas em PNG para testes).

use std::cell::RefCell;
use std::collections::HashMap;

use windows::core::{Interface, Result, HSTRING};
use windows::Foundation::Size;
use windows::Graphics::DirectX::{DirectXAlphaMode, DirectXPixelFormat};
use windows::Graphics::SizeInt32;
use windows::System::DispatcherQueueController;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::{
    CompositionDrawingSurface, CompositionGraphicsDevice, CompositionStretch, Compositor, SpriteVisual,
};
use windows::Win32::Foundation::{HMODULE, HWND, POINT};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP;
use windows::Win32::Graphics::Direct3D11::{D3D11CreateDevice, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION};
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM};
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGIDevice3};
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::System::WinRT::Composition::{ICompositionDrawingSurfaceInterop, ICompositorDesktopInterop, ICompositorInterop};
use windows::Win32::System::WinRT::{CreateDispatcherQueueController, DispatcherQueueOptions, DQTAT_COM_NONE, DQTYPE_THREAD_CURRENT};
use windows_numerics::{Matrix3x2, Vector2};

pub type Color = D2D1_COLOR_F;

pub const fn rgba(r: u8, g: u8, b: u8, a: f32) -> Color {
    Color { r: r as f32 / 255.0, g: g as f32 / 255.0, b: b as f32 / 255.0, a }
}

pub const fn white(a: f32) -> Color {
    Color { r: 1.0, g: 1.0, b: 1.0, a }
}

/// "#RRGGBB" / "#RRGGBBAA".
pub fn hex(text: &str) -> Color {
    let t = text.trim().trim_start_matches('#');
    let p = |i: usize| u8::from_str_radix(t.get(i..i + 2).unwrap_or("ff"), 16).unwrap_or(255);
    let a = if t.len() >= 8 { p(6) as f32 / 255.0 } else { 1.0 };
    rgba(p(0), p(2), p(4), a)
}

pub fn alpha(c: Color, a: f32) -> Color {
    Color { a: c.a * a, ..c }
}

pub fn mix(a: Color, b: Color, t: f32) -> Color {
    let l = |x: f32, y: f32| x + (y - x) * t;
    Color { r: l(a.r, b.r), g: l(a.g, b.g), b: l(a.b, b.b), a: l(a.a, b.a) }
}

// --- Retângulos ------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct R {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

pub const fn r(x: f32, y: f32, w: f32, h: f32) -> R {
    R { x, y, w, h }
}

impl R {
    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }
    pub fn d2d(&self) -> D2D_RECT_F {
        D2D_RECT_F { left: self.x, top: self.y, right: self.x + self.w, bottom: self.y + self.h }
    }
    pub fn right(&self) -> f32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }
    pub fn inset(&self, dx: f32, dy: f32) -> R {
        r(self.x + dx, self.y + dy, (self.w - 2.0 * dx).max(0.0), (self.h - 2.0 * dy).max(0.0))
    }
    pub fn cx(&self) -> f32 {
        self.x + self.w / 2.0
    }
    pub fn cy(&self) -> f32 {
        self.y + self.h / 2.0
    }
}

// --- Fábricas e device -----------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Weight {
    Regular,
    Semibold,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Align {
    Left,
    Center,
    Right,
}

pub struct Gfx {
    pub compositor: Compositor,
    _queue: DispatcherQueueController,
    pub factory: ID2D1Factory1,
    pub dwrite: IDWriteFactory,
    pub wic: IWICImagingFactory,
    tabular: Option<IDWriteTypography>,
    device: CompositionGraphicsDevice,
    dxgi: IDXGIDevice,
    pub ui_font: String,
    pub icon_font: String,
    formats: RefCell<HashMap<(String, u32, Weight, Align, bool), IDWriteTextFormat>>,
}

impl Gfx {
    /// Na thread de UI (que já fez `RoInitialize`): DispatcherQueue, Compositor e o device.
    pub fn new() -> Result<Gfx> {
        unsafe {
            let queue = CreateDispatcherQueueController(DispatcherQueueOptions {
                dwSize: std::mem::size_of::<DispatcherQueueOptions>() as u32,
                threadType: DQTYPE_THREAD_CURRENT,
                apartmentType: DQTAT_COM_NONE,
            })?;
            let compositor = Compositor::new()?;
            let mut d3d = None;
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_WARP,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut d3d),
                None,
                None,
            )?;
            let d3d = d3d.ok_or_else(windows::core::Error::empty)?;
            let dxgi: IDXGIDevice = d3d.cast()?;
            let factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let d2d_device = factory.CreateDevice(&dxgi)?;
            let interop: ICompositorInterop = compositor.cast()?;
            let device = interop.CreateGraphicsDevice(&d2d_device)?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let tabular = dwrite.CreateTypography().ok().filter(|t| {
                t.AddFontFeature(DWRITE_FONT_FEATURE { nameTag: DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES, parameter: 1 }).is_ok()
            });
            let mut gfx = Gfx {
                compositor,
                _queue: queue,
                factory,
                dwrite,
                wic,
                tabular,
                device,
                dxgi,
                ui_font: "Segoe UI".into(),
                icon_font: "Segoe MDL2 Assets".into(),
                formats: RefCell::new(HashMap::new()),
            };
            if gfx.has_font("Segoe UI Variable Text") {
                gfx.ui_font = "Segoe UI Variable Text".into();
            }
            if gfx.has_font("Segoe Fluent Icons") {
                gfx.icon_font = "Segoe Fluent Icons".into();
            }
            Ok(gfx)
        }
    }

    fn has_font(&self, family: &str) -> bool {
        unsafe {
            let mut collection = None;
            if self.dwrite.GetSystemFontCollection(&mut collection, false).is_err() {
                return false;
            }
            let Some(collection) = collection else { return false };
            let (mut index, mut exists) = (0u32, windows::core::BOOL::from(false));
            collection.FindFamilyName(&HSTRING::from(family), &mut index, &mut exists).is_ok() && exists.as_bool()
        }
    }

    /// Formato de texto (em cache). `wrap` = quebra linhas e alinha em cima.
    pub fn format(&self, family: &str, size: f32, weight: Weight, align: Align, wrap: bool) -> Option<IDWriteTextFormat> {
        let key = (family.to_string(), (size * 10.0) as u32, weight, align, wrap);
        if let Some(f) = self.formats.borrow().get(&key) {
            return Some(f.clone());
        }
        unsafe {
            let w = match weight {
                Weight::Regular => DWRITE_FONT_WEIGHT_NORMAL,
                Weight::Semibold => DWRITE_FONT_WEIGHT_SEMI_BOLD,
            };
            let format = self
                .dwrite
                .CreateTextFormat(
                    &HSTRING::from(family),
                    None,
                    w,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    &HSTRING::from("pt-br"),
                )
                .ok()?;
            let _ = format.SetTextAlignment(match align {
                Align::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
                Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                Align::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
            });
            if wrap {
                let _ = format.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP);
                let _ = format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR);
            } else {
                let _ = format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
                let _ = format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
                if let Ok(sign) = self.dwrite.CreateEllipsisTrimmingSign(&format) {
                    let trimming = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, delimiter: 0, delimiterCount: 0 };
                    let _ = format.SetTrimming(&trimming, &sign);
                }
            }
            self.formats.borrow_mut().insert(key, format.clone());
            Some(format)
        }
    }

    pub fn layout(&self, text: &str, format: &IDWriteTextFormat, w: f32, h: f32) -> Option<IDWriteTextLayout> {
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let layout = self.dwrite.CreateTextLayout(&wide, format, w.max(1.0), h.max(1.0)).ok()?;
            if let Some(t) = &self.tabular {
                let _ = layout.SetTypography(t, DWRITE_TEXT_RANGE { startPosition: 0, length: wide.len() as u32 });
            }
            Some(layout)
        }
    }

    /// (largura, altura) do texto; com `max_w` > 0 e `wrap`, quebrado nessa largura.
    pub fn measure(&self, text: &str, size: f32, weight: Weight, max_w: f32, wrap: bool) -> (f32, f32) {
        let Some(format) = self.format(&self.ui_font, size, weight, Align::Left, wrap) else { return (0.0, 0.0) };
        let w = if max_w > 0.0 { max_w } else { 10_000.0 };
        let Some(layout) = self.layout(text, &format, w, 10_000.0) else { return (0.0, 0.0) };
        let mut m = DWRITE_TEXT_METRICS::default();
        unsafe {
            if layout.GetMetrics(&mut m).is_err() {
                return (0.0, 0.0);
            }
        }
        (m.widthIncludingTrailingWhitespace, m.height)
    }

    /// Superfície (pixels) para uma janela, ligada a ela por um `DesktopWindowTarget`.
    pub fn canvas(&self, hwnd: HWND, w_px: i32, h_px: i32) -> Result<Canvas> {
        unsafe {
            let interop: ICompositorDesktopInterop = self.compositor.cast()?;
            let target = interop.CreateDesktopWindowTarget(hwnd, true)?;
            let sprite = self.compositor.CreateSpriteVisual()?;
            let surface = self.device.CreateDrawingSurface(
                Size { Width: w_px.max(1) as f32, Height: h_px.max(1) as f32 },
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                DirectXAlphaMode::Premultiplied,
            )?;
            let brush = self.compositor.CreateSurfaceBrushWithSurface(&surface)?;
            brush.SetStretch(CompositionStretch::None)?;
            brush.SetHorizontalAlignmentRatio(0.0)?;
            brush.SetVerticalAlignmentRatio(0.0)?;
            sprite.SetBrush(&brush)?;
            sprite.SetSize(Vector2 { X: w_px as f32, Y: h_px as f32 })?;
            target.SetRoot(&sprite)?;
            Ok(Canvas { _target: target, sprite, surface, w: w_px, h: h_px })
        }
    }

    /// Devolve a memória das superfícies que não existem mais.
    pub fn trim(&self) {
        let _ = self.device.Trim();
        if let Ok(dxgi) = self.dxgi.cast::<IDXGIDevice3>() {
            unsafe { dxgi.Trim() };
        }
    }

    /// Pinta `f` num PNG de `w`×`h` DIPs com escala `scale` (capturas de teste).
    pub fn render_png(&self, path: &std::path::Path, w: f32, h: f32, scale: f32, base: Color, f: impl FnOnce(&ID2D1DeviceContext)) -> Result<()> {
        unsafe {
            let (pw, ph) = ((w * scale).ceil() as u32, (h * scale).ceil() as u32);
            let bitmap = self.wic.CreateBitmap(pw, ph, &GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnLoad)?;
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: 96.0,
                dpiY: 96.0,
                ..Default::default()
            };
            let rt = self.factory.CreateWicBitmapRenderTarget(&bitmap, &props)?;
            let dc: ID2D1DeviceContext = rt.cast()?;
            dc.BeginDraw();
            dc.SetTransform(&Matrix3x2 { M11: scale, M12: 0.0, M21: 0.0, M22: scale, M31: 0.0, M32: 0.0 });
            dc.Clear(Some(&base));
            dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            f(&dc);
            dc.EndDraw(None, None)?;

            let stream = self.wic.CreateStream()?;
            stream.InitializeFromFilename(&HSTRING::from(path.as_os_str()), windows::Win32::Foundation::GENERIC_WRITE.0)?;
            let encoder = self.wic.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
            encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
            let mut frame: Option<IWICBitmapFrameEncode> = None;
            encoder.CreateNewFrame(&mut frame, std::ptr::null_mut())?;
            let frame = frame.ok_or_else(windows::core::Error::empty)?;
            frame.Initialize(None)?;
            frame.SetSize(pw, ph)?;
            let mut format = GUID_WICPixelFormat32bppPBGRA;
            frame.SetPixelFormat(&mut format)?;
            frame.WriteSource(&bitmap, std::ptr::null())?;
            frame.Commit()?;
            encoder.Commit()?;
        }
        Ok(())
    }
}

/// Superfície de uma janela.
pub struct Canvas {
    _target: DesktopWindowTarget,
    sprite: SpriteVisual,
    surface: CompositionDrawingSurface,
    pub w: i32,
    pub h: i32,
}

impl Canvas {
    pub fn resize(&mut self, w_px: i32, h_px: i32) {
        if (w_px, h_px) == (self.w, self.h) || w_px <= 0 || h_px <= 0 {
            return;
        }
        (self.w, self.h) = (w_px, h_px);
        let _ = self.surface.Resize(SizeInt32 { Width: w_px, Height: h_px });
        let _ = self.sprite.SetSize(Vector2 { X: w_px as f32, Y: h_px as f32 });
    }

    /// Desenha a superfície inteira; `f` recebe o contexto já escalado (DIPs).
    pub fn draw(&self, scale: f32, f: impl FnOnce(&ID2D1DeviceContext)) -> Result<()> {
        let interop: ICompositionDrawingSurfaceInterop = self.surface.cast()?;
        unsafe {
            let mut offset = POINT::default();
            let dc: ID2D1DeviceContext = interop.BeginDraw(None, &mut offset)?;
            dc.SetTransform(&Matrix3x2 { M11: scale, M12: 0.0, M21: 0.0, M22: scale, M31: offset.x as f32, M32: offset.y as f32 });
            let (w, h) = (self.w as f32 / scale, self.h as f32 / scale);
            dc.PushAxisAlignedClip(&r(0.0, 0.0, w, h).d2d(), D2D1_ANTIALIAS_MODE_ALIASED);
            dc.Clear(Some(&rgba(0, 0, 0, 0.0)));
            dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            f(&dc);
            dc.PopAxisAlignedClip();
            interop.EndDraw()?;
        }
        Ok(())
    }
}

// --- Pintor ----------------------------------------------------------------------------------

/// Desenho com as primitivas que as telas usam.
pub struct Paint<'a> {
    pub dc: &'a ID2D1DeviceContext,
    pub gfx: &'a Gfx,
    brush: ID2D1SolidColorBrush,
}

/// Glifo da fonte de ícones ("E73E") ou `None` (emoji/texto).
pub fn glyph_char(icon: &str) -> Option<char> {
    let t = icon.trim();
    if (4..=5).contains(&t.len()) && t.chars().all(|c| c.is_ascii_hexdigit()) {
        return u32::from_str_radix(t, 16).ok().and_then(char::from_u32);
    }
    let mut chars = t.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if ('\u{E000}'..='\u{F8FF}').contains(&c) => Some(c),
        _ => None,
    }
}

impl<'a> Paint<'a> {
    pub fn new(dc: &'a ID2D1DeviceContext, gfx: &'a Gfx) -> Option<Paint<'a>> {
        let brush = unsafe { dc.CreateSolidColorBrush(&white(1.0), None).ok()? };
        Some(Paint { dc, gfx, brush })
    }

    fn set(&self, c: Color) -> &ID2D1SolidColorBrush {
        unsafe { self.brush.SetColor(&c) };
        &self.brush
    }

    pub fn fill(&self, rc: R, radius: f32, c: Color) {
        unsafe {
            if radius <= 0.0 {
                self.dc.FillRectangle(&rc.d2d(), self.set(c));
            } else {
                self.dc.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: rc.d2d(), radiusX: radius, radiusY: radius }, self.set(c));
            }
        }
    }

    pub fn stroke(&self, rc: R, radius: f32, c: Color, width: f32) {
        let rc = rc.inset(width / 2.0, width / 2.0);
        unsafe {
            self.dc.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: rc.d2d(), radiusX: radius, radiusY: radius }, self.set(c), width, None);
        }
    }

    pub fn circle(&self, cx: f32, cy: f32, radius: f32, c: Color) {
        unsafe {
            self.dc.FillEllipse(&D2D1_ELLIPSE { point: Vector2 { X: cx, Y: cy }, radiusX: radius, radiusY: radius }, self.set(c));
        }
    }

    pub fn ring_stroke(&self, cx: f32, cy: f32, radius: f32, c: Color, width: f32) {
        unsafe {
            self.dc.DrawEllipse(&D2D1_ELLIPSE { point: Vector2 { X: cx, Y: cy }, radiusX: radius, radiusY: radius }, self.set(c), width, None);
        }
    }

    pub fn line(&self, x1: f32, y1: f32, x2: f32, y2: f32, c: Color, width: f32) {
        unsafe {
            self.dc.DrawLine(Vector2 { X: x1, Y: y1 }, Vector2 { X: x2, Y: y2 }, self.set(c), width, None);
        }
    }

    fn round_style(&self) -> Option<ID2D1StrokeStyle> {
        unsafe {
            let props = D2D1_STROKE_STYLE_PROPERTIES1 {
                startCap: D2D1_CAP_STYLE_ROUND,
                endCap: D2D1_CAP_STYLE_ROUND,
                dashCap: D2D1_CAP_STYLE_ROUND,
                lineJoin: D2D1_LINE_JOIN_ROUND,
                miterLimit: 10.0,
                dashStyle: D2D1_DASH_STYLE_SOLID,
                dashOffset: 0.0,
                transformType: D2D1_STROKE_TRANSFORM_TYPE_NORMAL,
            };
            self.gfx.factory.CreateStrokeStyle(&props, None).ok().map(|s| s.into())
        }
    }

    /// Arco de anel (0..1 a partir do topo, no sentido horário), com pontas redondas.
    pub fn arc(&self, cx: f32, cy: f32, radius: f32, frac: f32, c: Color, width: f32) {
        let frac = frac.clamp(0.0, 1.0);
        if frac <= 0.0 {
            return;
        }
        if frac >= 0.9999 {
            self.ring_stroke(cx, cy, radius, c, width);
            return;
        }
        let point = |t: f32| {
            let a = t * std::f32::consts::TAU - std::f32::consts::FRAC_PI_2;
            Vector2 { X: cx + radius * a.cos(), Y: cy + radius * a.sin() }
        };
        unsafe {
            let Ok(path) = self.gfx.factory.CreatePathGeometry() else { return };
            let Ok(sink) = path.Open() else { return };
            sink.BeginFigure(point(0.0), D2D1_FIGURE_BEGIN_HOLLOW);
            sink.AddArc(&D2D1_ARC_SEGMENT {
                point: point(frac),
                size: D2D_SIZE_F { width: radius, height: radius },
                rotationAngle: 0.0,
                sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                arcSize: if frac > 0.5 { D2D1_ARC_SIZE_LARGE } else { D2D1_ARC_SIZE_SMALL },
            });
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
            let _ = sink.Close();
            let style = self.round_style();
            self.dc.DrawGeometry(&path, self.set(c), width, style.as_ref());
        }
    }

    /// Linha poligonal (gráfico de linha), com cantos redondos.
    pub fn polyline(&self, points: &[(f32, f32)], c: Color, width: f32) {
        if points.len() < 2 {
            return;
        }
        unsafe {
            let Ok(path) = self.gfx.factory.CreatePathGeometry() else { return };
            let Ok(sink) = path.Open() else { return };
            sink.BeginFigure(Vector2 { X: points[0].0, Y: points[0].1 }, D2D1_FIGURE_BEGIN_HOLLOW);
            for p in &points[1..] {
                sink.AddLine(Vector2 { X: p.0, Y: p.1 });
            }
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
            let _ = sink.Close();
            let style = self.round_style();
            self.dc.DrawGeometry(&path, self.set(c), width, style.as_ref());
        }
    }

    /// Área sob uma linha até `base_y`, com degradê vertical (cor → transparente).
    pub fn area(&self, points: &[(f32, f32)], base_y: f32, c: Color) {
        if points.len() < 2 {
            return;
        }
        unsafe {
            let Ok(path) = self.gfx.factory.CreatePathGeometry() else { return };
            let Ok(sink) = path.Open() else { return };
            sink.BeginFigure(Vector2 { X: points[0].0, Y: base_y }, D2D1_FIGURE_BEGIN_FILLED);
            for p in points {
                sink.AddLine(Vector2 { X: p.0, Y: p.1 });
            }
            sink.AddLine(Vector2 { X: points[points.len() - 1].0, Y: base_y });
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            let _ = sink.Close();
            let top = points.iter().map(|p| p.1).fold(f32::MAX, f32::min);
            let stops = [D2D1_GRADIENT_STOP { position: 0.0, color: c }, D2D1_GRADIENT_STOP { position: 1.0, color: alpha(c, 0.0) }];
            let Ok(collection) = self.dc.CreateGradientStopCollection(
                &stops,
                D2D1_COLOR_SPACE_SRGB,
                D2D1_COLOR_SPACE_SRGB,
                D2D1_BUFFER_PRECISION_8BPC_UNORM,
                D2D1_EXTEND_MODE_CLAMP,
                D2D1_COLOR_INTERPOLATION_MODE_STRAIGHT,
            ) else { return };
            let Ok(brush) = self.dc.CreateLinearGradientBrush(
                &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: Vector2 { X: 0.0, Y: top }, endPoint: Vector2 { X: 0.0, Y: base_y } },
                None,
                &collection,
            ) else {
                return;
            };
            self.dc.FillGeometry(&path, &brush, None);
        }
    }

    /// Texto numa linha (com "…" se não couber), centralizado na vertical de `rc`.
    pub fn text(&self, text: &str, rc: R, size: f32, weight: Weight, c: Color, align: Align) {
        let Some(format) = self.gfx.format(&self.gfx.ui_font, size, weight, align, false) else { return };
        self.draw_text(text, &format, rc, c);
    }

    /// Texto quebrado em linhas a partir do topo de `rc`.
    pub fn text_wrap(&self, text: &str, rc: R, size: f32, weight: Weight, c: Color) {
        let Some(format) = self.gfx.format(&self.gfx.ui_font, size, weight, Align::Left, true) else { return };
        self.draw_text(text, &format, rc, c);
    }

    fn draw_text(&self, text: &str, format: &IDWriteTextFormat, rc: R, c: Color) {
        let Some(layout) = self.gfx.layout(text, format, rc.w, rc.h) else { return };
        unsafe {
            self.dc.DrawTextLayout(
                Vector2 { X: rc.x, Y: rc.y },
                &layout,
                self.set(c),
                D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT | D2D1_DRAW_TEXT_OPTIONS_CLIP,
            );
        }
    }

    /// Ícone de um hábito ou de um botão: glifo da Segoe Fluent Icons ou emoji, centrado.
    pub fn icon(&self, icon: &str, cx: f32, cy: f32, size: f32, c: Color) {
        let box_ = r(cx - size, cy - size, size * 2.0, size * 2.0);
        match glyph_char(icon) {
            Some(ch) => {
                let Some(format) = self.gfx.format(&self.gfx.icon_font, size, Weight::Regular, Align::Center, false) else { return };
                self.draw_text(&ch.to_string(), &format, box_, c);
            }
            None => {
                let Some(format) = self.gfx.format("Segoe UI Emoji", size * 0.92, Weight::Regular, Align::Center, false) else { return };
                self.draw_text(icon.trim(), &format, box_, white(1.0));
            }
        }
    }

    pub fn measure(&self, text: &str, size: f32, weight: Weight) -> f32 {
        self.gfx.measure(text, size, weight, 0.0, false).0
    }

    /// Recorta o desenho a `rc` até o `pop_clip`.
    pub fn clip(&self, rc: R) {
        unsafe { self.dc.PushAxisAlignedClip(&rc.d2d(), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE) };
    }

    pub fn pop_clip(&self) {
        unsafe { self.dc.PopAxisAlignedClip() };
    }

    /// Desloca o desenho (rolagem) até o `pop_translate`.
    pub fn translate(&self, dx: f32, dy: f32) -> Matrix3x2 {
        unsafe {
            let mut saved = Matrix3x2::default();
            self.dc.GetTransform(&mut saved);
            self.dc.SetTransform(&(Matrix3x2::translation(dx, dy) * saved));
            saved
        }
    }

    pub fn restore(&self, saved: Matrix3x2) {
        unsafe { self.dc.SetTransform(&saved) };
    }
}
