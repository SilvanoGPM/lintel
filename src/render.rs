//! Direct2D/DirectWrite/WIC desenhando em superfícies da Visual Layer.

use windows::core::{Interface, Result, HSTRING};
use windows::Foundation::Size;
use windows::Graphics::DirectX::{DirectXAlphaMode, DirectXPixelFormat};
use windows::UI::Composition::{CompositionDrawingSurface, CompositionGraphicsDevice, Compositor};
use windows::Win32::Foundation::{HMODULE, POINT};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_CLOSED, D2D1_FIGURE_END_OPEN, D2D_RECT_F, D2D_SIZE_F,
};
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGIDevice3};
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::System::WinRT::Composition::{
    ICompositionDrawingSurfaceInterop, ICompositorInterop,
};
use windows_numerics::Matrix3x2;

/// Fábricas e device de desenho. Clonar só incrementa as referências COM.
#[derive(Clone)]
pub struct Graphics {
    dwrite: IDWriteFactory,
    /// Algarismos tabulares (todos com a mesma largura): "16%" e "18%" ocupam o mesmo espaço,
    /// e números que mudam (medidores, relógio, progresso) não empurram o que está ao lado.
    tabular: Option<IDWriteTypography>,
    wic: IWICImagingFactory,
    device: CompositionGraphicsDevice,
    dxgi: IDXGIDevice,
}

pub fn rgba(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a,
    }
}

pub fn rect(x: f32, y: f32, w: f32, h: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    }
}

fn create_d3d_device(driver: D3D_DRIVER_TYPE) -> Result<ID3D11Device> {
    let mut device = None;
    unsafe {
        D3D11CreateDevice(
            None,
            driver,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )?;
    }
    device.ok_or_else(windows::core::Error::empty)
}

impl Graphics {
    pub fn new(compositor: &Compositor) -> Result<Self> {
        unsafe {
            // WARP (rasterizador em CPU) por padrão: só desenhamos superfícies pequenas e
            // raramente (texto, capa), e as animações rodam no DWM de qualquer forma.
            // Um device na GPU carrega o driver de vídeo no processo (~50 MB a mais).
            let d3d = if std::env::var("ISLAND_D3D").as_deref() == Ok("hardware") {
                create_d3d_device(D3D_DRIVER_TYPE_HARDWARE)
                    .or_else(|_| create_d3d_device(D3D_DRIVER_TYPE_WARP))?
            } else {
                create_d3d_device(D3D_DRIVER_TYPE_WARP)?
            };
            let dxgi: IDXGIDevice = d3d.cast()?;
            let factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let d2d_device = factory.CreateDevice(&dxgi)?;
            let interop: ICompositorInterop = compositor.cast()?;
            let device = interop.CreateGraphicsDevice(&d2d_device)?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let wic: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let tabular = dwrite.CreateTypography().ok().filter(|t| {
                t.AddFontFeature(DWRITE_FONT_FEATURE { nameTag: DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES, parameter: 1 }).is_ok()
            });
            Ok(Self { dwrite, tabular, wic, device, dxgi })
        }
    }

    /// Superfície com alpha pré-multiplicado, em pixels.
    pub fn surface(&self, w_px: f32, h_px: f32) -> Result<CompositionDrawingSurface> {
        self.device.CreateDrawingSurface(
            Size {
                Width: w_px.ceil().max(1.0),
                Height: h_px.ceil().max(1.0),
            },
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            DirectXAlphaMode::Premultiplied,
        )
    }

    /// Desenha na superfície inteira. `f` recebe coordenadas em DIPs (já escaladas por `scale`)
    /// e o tamanho da superfície em DIPs.
    pub fn draw(
        &self,
        surface: &CompositionDrawingSurface,
        scale: f32,
        f: impl FnOnce(&ID2D1DeviceContext, f32, f32) -> Result<()>,
    ) -> Result<()> {
        let size = surface.SizeInt32()?;
        let interop: ICompositionDrawingSurfaceInterop = surface.cast()?;
        unsafe {
            let mut offset = POINT::default();
            let ctx: ID2D1DeviceContext = interop.BeginDraw(None, &mut offset)?;
            // A superfície pode morar num atlas: tudo é deslocado por `offset` e recortado.
            ctx.SetTransform(&Matrix3x2 {
                M11: scale,
                M12: 0.0,
                M21: 0.0,
                M22: scale,
                M31: offset.x as f32,
                M32: offset.y as f32,
            });
            let (w, h) = (size.Width as f32 / scale, size.Height as f32 / scale);
            ctx.PushAxisAlignedClip(&rect(0.0, 0.0, w, h), D2D1_ANTIALIAS_MODE_ALIASED);
            ctx.Clear(Some(&rgba(0, 0, 0, 0.0)));
            ctx.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let result = f(&ctx, w, h);
            ctx.PopAxisAlignedClip();
            interop.EndDraw()?;
            result
        }
    }

    /// "Orelha" do notch: quadrado `r`×`r` menos um quarto de círculo. Preenche o canto
    /// superior direito do quadrado, com a curva côncava voltada para baixo/esquerda; assim
    /// ela liga a borda de cima da tela à lateral do notch (que fica à direita).
    /// `(x, y)` é o canto superior esquerdo do quadrado.
    pub fn fill_ear(dc: &ID2D1DeviceContext, x: f32, y: f32, r: f32, color: D2D1_COLOR_F) -> Result<()> {
        use windows_numerics::Vector2 as P;
        unsafe {
            let factory = dc.GetFactory()?;
            let path = factory.CreatePathGeometry()?;
            let sink = path.Open()?;
            sink.BeginFigure(P { X: x, Y: y }, D2D1_FIGURE_BEGIN_FILLED);
            sink.AddLine(P { X: x + r, Y: y });
            sink.AddLine(P { X: x + r, Y: y + r });
            // Arco de (r, r) até (0, 0), com centro em (0, r).
            sink.AddArc(&D2D1_ARC_SEGMENT {
                point: P { X: x, Y: y },
                size: D2D_SIZE_F { width: r, height: r },
                rotationAngle: 0.0,
                sweepDirection: D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE,
                arcSize: D2D1_ARC_SIZE_SMALL,
            });
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            sink.Close()?;
            let brush = dc.CreateSolidColorBrush(&color, None)?;
            dc.FillGeometry(&path, &brush, None);
        }
        Ok(())
    }

    /// Contorno da orelha de `fill_ear`: o arco por dentro da curva (do lado de fora da ilha),
    /// com `width` de espessura. Embaixo ele termina na lateral do corpo, exatamente sobre a
    /// faixa do contorno do corpo (`width` para fora dela), então a linha segue sem emenda.
    pub fn stroke_ear(dc: &ID2D1DeviceContext, x: f32, y: f32, r: f32, width: f32, color: D2D1_COLOR_F) -> Result<()> {
        use windows_numerics::Vector2 as P;
        let width = width.min(r);
        let rho = r - width / 2.0;
        unsafe {
            let factory = dc.GetFactory()?;
            let path = factory.CreatePathGeometry()?;
            let sink = path.Open()?;
            // Do topo do círculo (centro em (x, y + r)) até a ponta da direita.
            sink.BeginFigure(P { X: x, Y: y + r - rho }, D2D1_FIGURE_BEGIN_HOLLOW);
            sink.AddArc(&D2D1_ARC_SEGMENT {
                point: P { X: x + rho, Y: y + r },
                size: D2D_SIZE_F { width: rho, height: rho },
                rotationAngle: 0.0,
                sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                arcSize: D2D1_ARC_SIZE_SMALL,
            });
            // Um pouco além da junção, para cobrir o arredondamento da ponta.
            sink.AddLine(P { X: x + rho, Y: y + r + 1.0 });
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
            sink.Close()?;
            let brush = dc.CreateSolidColorBrush(&color, None)?;
            dc.DrawGeometry(&path, &brush, width, None);
        }
        Ok(())
    }

    /// A fonte está instalada no sistema?
    /// Famílias de fonte instaladas (nome em inglês quando houver), em ordem alfabética.
    pub fn font_families(&self) -> Vec<String> {
        let mut out = Vec::new();
        unsafe {
            let mut collection = None;
            if self.dwrite.GetSystemFontCollection(&mut collection, false).is_err() {
                return out;
            }
            let Some(collection) = collection else { return out };
            for i in 0..collection.GetFontFamilyCount() {
                let Ok(names) = collection.GetFontFamily(i).and_then(|f| f.GetFamilyNames()) else { continue };
                let (mut index, mut exists) = (0u32, windows::core::BOOL::from(false));
                let _ = names.FindLocaleName(windows::core::w!("en-us"), &mut index, &mut exists);
                if !exists.as_bool() {
                    index = 0;
                }
                let Ok(len) = names.GetStringLength(index) else { continue };
                let mut buf = vec![0u16; len as usize + 1];
                if names.GetString(index, &mut buf).is_ok() {
                    out.push(String::from_utf16_lossy(&buf[..len as usize]));
                }
            }
        }
        out.sort_by_key(|s| s.to_lowercase());
        out.dedup();
        out
    }

    pub fn has_font(&self, family: &str) -> bool {
        unsafe {
            let mut collection = None;
            if self.dwrite.GetSystemFontCollection(&mut collection, false).is_err() {
                return false;
            }
            let Some(collection) = collection else { return false };
            let (mut index, mut exists) = (0u32, windows::core::BOOL::from(false));
            collection
                .FindFamilyName(&HSTRING::from(family), &mut index, &mut exists)
                .is_ok()
                && exists.as_bool()
        }
    }

    pub fn text_format(
        &self,
        family: &str,
        size: f32,
        weight: DWRITE_FONT_WEIGHT,
        align: DWRITE_TEXT_ALIGNMENT,
    ) -> Result<IDWriteTextFormat> {
        unsafe {
            let format = self.dwrite.CreateTextFormat(
                &HSTRING::from(family),
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                &HSTRING::from("pt-br"),
            )?;
            format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            format.SetTextAlignment(align)?;
            format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            let sign = self.dwrite.CreateEllipsisTrimmingSign(&format)?;
            let trimming = DWRITE_TRIMMING {
                granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                delimiter: 0,
                delimiterCount: 0,
            };
            format.SetTrimming(&trimming, &sign)?;
            Ok(format)
        }
    }

    pub fn draw_text(
        ctx: &ID2D1DeviceContext,
        format: &IDWriteTextFormat,
        text: &str,
        area: D2D_RECT_F,
        color: D2D1_COLOR_F,
    ) -> Result<()> {
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let brush = ctx.CreateSolidColorBrush(&color, None)?;
            ctx.DrawText(
                &wide,
                format,
                &area,
                &brush,
                D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT | D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
        Ok(())
    }

    /// Devolve a memória de superfícies que não existem mais (ex.: depois de fechar a
    /// janela de configurações): o atlas da composição e os buffers do device D3D.
    pub fn trim(&self) {
        let _ = self.device.Trim();
        if let Ok(dxgi) = self.dxgi.cast::<IDXGIDevice3>() {
            unsafe { dxgi.Trim() };
        }
    }

    /// Layout com algarismos tabulares (a medida e o desenho usam sempre o mesmo).
    fn layout(&self, wide: &[u16], format: &IDWriteTextFormat, w: f32, h: f32) -> Result<IDWriteTextLayout> {
        unsafe {
            let layout = self.dwrite.CreateTextLayout(wide, format, w, h)?;
            if let Some(t) = &self.tabular {
                let _ = layout.SetTypography(t, DWRITE_TEXT_RANGE { startPosition: 0, length: wide.len() as u32 });
            }
            Ok(layout)
        }
    }

    /// Largura (DIPs) que o texto ocupa numa linha.
    pub fn measure(&self, format: &IDWriteTextFormat, text: &str) -> f32 {
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let Ok(layout) = self.layout(&wide, format, 10_000.0, 1_000.0) else {
                return 0.0;
            };
            let mut metrics = DWRITE_TEXT_METRICS::default();
            match layout.GetMetrics(&mut metrics) {
                Ok(()) => metrics.widthIncludingTrailingWhitespace,
                Err(_) => 0.0,
            }
        }
    }

    /// Altura (DIPs) do texto quebrado em linhas na largura `width` (com a quebra do formato).
    pub fn measure_height(&self, format: &IDWriteTextFormat, text: &str, width: f32) -> f32 {
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let Ok(layout) = self.layout(&wide, format, width.max(1.0), 10_000.0) else {
                return 0.0;
            };
            let mut metrics = DWRITE_TEXT_METRICS::default();
            match layout.GetMetrics(&mut metrics) {
                Ok(()) => metrics.height,
                Err(_) => 0.0,
            }
        }
    }

    /// Layout de texto numa caixa `max_w` × `max_h` (DIPs). Com `wrap`, quebra linhas; o
    /// que não couber termina em "…".
    pub fn text_layout(
        &self,
        format: &IDWriteTextFormat,
        text: &str,
        max_w: f32,
        max_h: f32,
        wrap: bool,
    ) -> Result<IDWriteTextLayout> {
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let layout = self.layout(&wide, format, max_w.max(1.0), max_h.max(1.0))?;
            if wrap {
                layout.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP)?;
                layout.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR)?;
            }
            Ok(layout)
        }
    }

    /// (largura, altura, linhas) que o layout ocupa.
    pub fn layout_metrics(layout: &IDWriteTextLayout) -> (f32, f32, u32) {
        let mut m = DWRITE_TEXT_METRICS::default();
        unsafe {
            if layout.GetMetrics(&mut m).is_err() {
                return (0.0, 0.0, 0);
            }
        }
        (m.widthIncludingTrailingWhitespace, m.height, m.lineCount)
    }

    pub fn draw_layout(ctx: &ID2D1DeviceContext, layout: &IDWriteTextLayout, x: f32, y: f32, color: D2D1_COLOR_F) -> Result<()> {
        unsafe {
            let brush = ctx.CreateSolidColorBrush(&color, None)?;
            ctx.DrawTextLayout(
                windows_numerics::Vector2 { X: x, Y: y },
                layout,
                &brush,
                D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT | D2D1_DRAW_TEXT_OPTIONS_CLIP,
            );
        }
        Ok(())
    }

    /// Desenha um documento SVG ocupando `w` × `h` (DIPs). Requer Windows 10 1703+.
    pub fn draw_svg(ctx: &ID2D1DeviceContext, data: &str, w: f32, h: f32) -> Result<()> {
        unsafe {
            let dc5: ID2D1DeviceContext5 = ctx.cast()?;
            let stream = windows::Win32::UI::Shell::SHCreateMemStream(Some(data.as_bytes()))
                .ok_or_else(windows::core::Error::empty)?;
            let doc = dc5.CreateSvgDocument(&stream, D2D_SIZE_F { width: w, height: h })?;
            dc5.DrawSvgDocument(&doc);
        }
        Ok(())
    }

    /// Desenha a imagem cobrindo a área (recorte central, como `object-fit: cover`).
    pub fn draw_cover(dc: &ID2D1DeviceContext, image: &IWICBitmap, w: f32, h: f32) -> Result<()> {
        unsafe {
            let bitmap = dc.CreateBitmapFromWicBitmap(image, None)?;
            let (mut iw, mut ih) = (0u32, 0u32);
            image.GetSize(&mut iw, &mut ih)?;
            let (iw, ih) = (iw as f32, ih as f32);
            let k = (w / iw).max(h / ih);
            let (sw, sh) = (w / k, h / k);
            let src = rect((iw - sw) / 2.0, (ih - sh) / 2.0, sw, sh);
            dc.DrawBitmap(
                &bitmap,
                Some(&rect(0.0, 0.0, w, h)),
                1.0,
                D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
                Some(&src),
                None,
            );
        }
        Ok(())
    }

    /// Bitmap D2D a partir de pixels BGRA pré-multiplicados (ícones de apps, por ex.).
    pub fn bitmap_from_bgra(&self, pixels: &[u8], w: u32, h: u32) -> Result<IWICBitmap> {
        unsafe {
            self.wic
                .CreateBitmapFromMemory(w, h, &GUID_WICPixelFormat32bppPBGRA, w * 4, pixels)
        }
    }

    /// Decodifica uma imagem (PNG/JPEG/...) para BGRA pré-multiplicado, limitada a `max_px`.
    pub fn decode_image(&self, bytes: &[u8], max_px: u32) -> Result<IWICBitmap> {
        unsafe {
            let stream = self.wic.CreateStream()?;
            stream.InitializeFromMemory(bytes)?;
            let decoder =
                self.wic
                    .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)?;
            // Arquivos com vários tamanhos (.ico): o maior.
            let mut frame = decoder.GetFrame(0)?;
            let (mut w, mut h) = (0u32, 0u32);
            frame.GetSize(&mut w, &mut h)?;
            for i in 1..decoder.GetFrameCount().unwrap_or(1).min(16) {
                if let Ok(f) = decoder.GetFrame(i) {
                    let (mut fw, mut fh) = (0u32, 0u32);
                    if f.GetSize(&mut fw, &mut fh).is_ok() && fw * fh > w * h {
                        (frame, w, h) = (f, fw, fh);
                    }
                }
            }

            let source: IWICBitmapSource = if w.max(h) > max_px {
                let k = max_px as f32 / w.max(h) as f32;
                let scaler = self.wic.CreateBitmapScaler()?;
                scaler.Initialize(
                    &frame,
                    ((w as f32 * k).round() as u32).max(1),
                    ((h as f32 * k).round() as u32).max(1),
                    WICBitmapInterpolationModeHighQualityCubic,
                )?;
                scaler.cast()?
            } else {
                frame.cast()?
            };

            let converter = self.wic.CreateFormatConverter()?;
            converter.Initialize(
                &source,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeMedianCut,
            )?;
            // Copia os pixels: o stream em memória pode ser liberado depois.
            self.wic.CreateBitmapFromSource(&converter, WICBitmapCacheOnLoad)
        }
    }
}
