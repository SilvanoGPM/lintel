//! Imagens copiadas: decodifica o que veio da área de transferência (PNG ou DIB), grava PNGs
//! (original, miniatura e prévia) e monta o DIB para copiar de novo. Tudo com WIC, fora da
//! janela que escuta a área de transferência (ela nunca fica aberta enquanto isto roda).

use std::path::Path;

use windows::core::{GUID, HSTRING};
use windows::Win32::Foundation::GENERIC_WRITE;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatPng, GUID_WICPixelFormat32bppBGRA, IWICBitmapSource, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapEncoderNoCache, WICBitmapInterpolationModeHighQualityCubic,
    WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};

/// O que veio da área de transferência.
pub enum Raw {
    /// Formato registrado "PNG" (navegadores, Office, ferramenta de captura): mantém a
    /// transparência.
    Png(Vec<u8>),
    /// CF_DIB / CF_DIBV5: cabeçalho + pixels, sem o cabeçalho de arquivo.
    Dib(Vec<u8>),
}

impl Raw {
    pub fn bytes(&self) -> &[u8] {
        match self {
            Raw::Png(b) | Raw::Dib(b) => b,
        }
    }
}

/// Pixels BGRA (não pré-multiplicados), linha a linha de cima para baixo.
pub struct Pixels {
    pub w: u32,
    pub h: u32,
    pub bgra: Vec<u8>,
}

/// Arquivo .bmp a partir de um DIB: só falta o cabeçalho de arquivo (14 bytes), com o
/// deslocamento até os pixels (cabeçalho + máscaras + paleta).
pub fn dib_to_bmp(dib: &[u8]) -> Option<Vec<u8>> {
    if dib.len() < 40 {
        return None;
    }
    let u32_at = |i: usize| u32::from_le_bytes(dib[i..i + 4].try_into().unwrap());
    let u16_at = |i: usize| u16::from_le_bytes(dib[i..i + 2].try_into().unwrap());
    let header = u32_at(0) as usize;
    if header < 40 || header > dib.len() {
        return None;
    }
    let bpp = u16_at(14);
    let compression = u32_at(16);
    let used = u32_at(32) as usize;
    // BI_BITFIELDS (3) com o cabeçalho de 40 bytes: 3 máscaras logo depois dele.
    let masks = if header == 40 && compression == 3 { 12 } else { 0 };
    let palette = if used > 0 { used * 4 } else if bpp <= 8 { (1usize << bpp) * 4 } else { 0 };
    let offset = 14 + header + masks + palette;
    let total = 14 + dib.len();
    if offset > total {
        return None;
    }
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(total as u32).to_le_bytes());
    out.extend_from_slice(&[0, 0, 0, 0]);
    out.extend_from_slice(&(offset as u32).to_le_bytes());
    out.extend_from_slice(dib);
    Some(out)
}

/// DIB de 32 bits (BITMAPINFOHEADER + pixels de baixo para cima) para pôr na área de
/// transferência como CF_DIB.
pub fn dib_from(p: &Pixels) -> Vec<u8> {
    let mut out = Vec::with_capacity(40 + p.bgra.len());
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(p.w as i32).to_le_bytes());
    out.extend_from_slice(&(p.h as i32).to_le_bytes()); // positivo: de baixo para cima
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    out.extend_from_slice(&(p.bgra.len() as u32).to_le_bytes());
    out.extend_from_slice(&[0u8; 16]);
    let stride = p.w as usize * 4;
    for row in (0..p.h as usize).rev() {
        out.extend_from_slice(&p.bgra[row * stride..(row + 1) * stride]);
    }
    out
}

fn factory() -> Option<IWICImagingFactory> {
    unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok() }
}

/// Decodifica PNG, BMP (DIB convertido) etc. para BGRA.
pub fn decode(raw: &Raw) -> Option<Pixels> {
    let bmp;
    let bytes = match raw {
        Raw::Png(b) => b.as_slice(),
        Raw::Dib(d) => {
            bmp = dib_to_bmp(d)?;
            bmp.as_slice()
        }
    };
    decode_bytes(bytes)
}

pub fn decode_bytes(bytes: &[u8]) -> Option<Pixels> {
    unsafe {
        let f = factory()?;
        let stream = f.CreateStream().ok()?;
        stream.InitializeFromMemory(bytes).ok()?;
        let decoder = f.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand).ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let converter = f.CreateFormatConverter().ok()?;
        converter
            .Initialize(&frame, &GUID_WICPixelFormat32bppBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)
            .ok()?;
        let (mut w, mut h) = (0u32, 0u32);
        converter.GetSize(&mut w, &mut h).ok()?;
        if w == 0 || h == 0 || (w as u64) * (h as u64) > 100_000_000 {
            return None;
        }
        let mut bgra = vec![0u8; w as usize * h as usize * 4];
        converter.CopyPixels(std::ptr::null(), w * 4, &mut bgra).ok()?;
        let mut p = Pixels { w, h, bgra };
        fix_alpha(&mut p, matches!(raw_kind(bytes), Some(false)));
        Some(p)
    }
}

/// `Some(false)` = BMP (o alfa de DIBs de 32 bits costuma vir zerado).
fn raw_kind(bytes: &[u8]) -> Option<bool> {
    bytes.starts_with(b"BM").then_some(false)
}

/// DIB de 32 bits com alfa todo zero (o normal no Windows) ficaria invisível: vira opaco.
fn fix_alpha(p: &mut Pixels, bmp: bool) {
    if bmp && p.bgra.chunks_exact(4).all(|px| px[3] == 0) {
        for px in p.bgra.chunks_exact_mut(4) {
            px[3] = 255;
        }
    }
}

/// Grava `p` como PNG em `path`, reduzido para caber em `max_px` (0 = tamanho original).
pub fn save_png(p: &Pixels, max_px: u32, path: &Path) -> bool {
    (|| -> Option<()> {
        unsafe {
            let f = factory()?;
            let bitmap = f.CreateBitmapFromMemory(p.w, p.h, &GUID_WICPixelFormat32bppBGRA, p.w * 4, &p.bgra).ok()?;
            let source: IWICBitmapSource = if max_px > 0 && p.w.max(p.h) > max_px {
                let k = max_px as f32 / p.w.max(p.h) as f32;
                let scaler = f.CreateBitmapScaler().ok()?;
                let (w, h) = (((p.w as f32 * k).round() as u32).max(1), ((p.h as f32 * k).round() as u32).max(1));
                scaler.Initialize(&bitmap, w, h, WICBitmapInterpolationModeHighQualityCubic).ok()?;
                windows::core::Interface::cast(&scaler).ok()?
            } else {
                windows::core::Interface::cast(&bitmap).ok()?
            };
            let (mut w, mut h) = (0u32, 0u32);
            source.GetSize(&mut w, &mut h).ok()?;
            let stream = f.CreateStream().ok()?;
            stream.InitializeFromFilename(&HSTRING::from(path.as_os_str()), GENERIC_WRITE.0).ok()?;
            let encoder = f.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null()).ok()?;
            encoder.Initialize(&stream, WICBitmapEncoderNoCache).ok()?;
            let mut frame = None;
            let mut props = None;
            encoder.CreateNewFrame(&mut frame, &mut props).ok()?;
            let frame = frame?;
            frame.Initialize(props.as_ref()).ok()?;
            frame.SetSize(w, h).ok()?;
            let mut format: GUID = GUID_WICPixelFormat32bppBGRA;
            frame.SetPixelFormat(&mut format).ok()?;
            frame.WriteSource(&source, std::ptr::null()).ok()?;
            frame.Commit().ok()?;
            encoder.Commit().ok()?;
            Some(())
        }
    })()
    .is_some()
}

/// Hash estável (FNV-1a de 64 bits) dos bytes copiados: a mesma imagem copiada de novo cai
/// no mesmo arquivo.
pub fn hash(bytes: &[u8]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dib_vira_bmp_e_volta() {
        // 2×1: vermelho e azul, alfa zerado (como os DIBs do Windows).
        let p = Pixels { w: 2, h: 1, bgra: vec![0, 0, 255, 0, 255, 0, 0, 0] };
        let dib = dib_from(&p);
        let bmp = dib_to_bmp(&dib).unwrap();
        assert_eq!(&bmp[..2], b"BM");
        assert_eq!(u32::from_le_bytes(bmp[10..14].try_into().unwrap()), 54);
        unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED).ok().ok() };
        let back = decode(&Raw::Dib(dib)).unwrap();
        assert_eq!((back.w, back.h), (2, 1));
        // Vermelho continua vermelho e ficou opaco.
        assert_eq!(&back.bgra[..4], &[0, 0, 255, 255]);
        assert_eq!(&back.bgra[4..8], &[255, 0, 0, 255]);
    }

    #[test]
    fn png_grava_e_le() {
        unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED).ok().ok() };
        let p = Pixels { w: 300, h: 100, bgra: [10u8, 20, 30, 128].repeat(300 * 100) };
        let dir = std::env::temp_dir().join(format!("island-clip-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.png");
        assert!(save_png(&p, 60, &path));
        let back = decode_bytes(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!((back.w, back.h), (60, 20));
        // PNG mantém a transparência.
        assert!((back.bgra[3] as i32 - 128).abs() <= 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hash_estavel() {
        assert_eq!(hash(b"abc"), hash(b"abc"));
        assert_ne!(hash(b"abc"), hash(b"abd"));
    }
}
