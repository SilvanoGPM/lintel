//! Direct2D/DirectWrite/WIC desenhando em superfícies da Visual Layer.

use windows::core::{Interface, Result, HSTRING};
use windows::Foundation::Size;
use windows::Graphics::DirectX::{DirectXAlphaMode, DirectXPixelFormat};
use windows::UI::Composition::{CompositionDrawingSurface, CompositionGraphicsDevice, Compositor};
use windows::Win32::Foundation::{HMODULE, POINT};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_END_CLOSED, D2D_RECT_F, D2D_SIZE_F,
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
            Ok(Self { dwrite, wic, device, dxgi })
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

    /// A fonte está instalada no sistema?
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

    /// Largura (DIPs) que o texto ocupa numa linha.
    pub fn measure(&self, format: &IDWriteTextFormat, text: &str) -> f32 {
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let Ok(layout) = self.dwrite.CreateTextLayout(&wide, format, 10_000.0, 1_000.0) else {
                return 0.0;
            };
            let mut metrics = DWRITE_TEXT_METRICS::default();
            match layout.GetMetrics(&mut metrics) {
                Ok(()) => metrics.widthIncludingTrailingWhitespace,
                Err(_) => 0.0,
            }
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
            let frame = decoder.GetFrame(0)?;
            let (mut w, mut h) = (0u32, 0u32);
            frame.GetSize(&mut w, &mut h)?;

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
