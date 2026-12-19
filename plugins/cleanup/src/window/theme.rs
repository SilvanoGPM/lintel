//! Tema escuro (barra de título, menus, controles comuns), cores, fontes e desenho GDI.

use windows::core::{w, PCSTR, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, RECT};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
use windows::Win32::Graphics::Gdi::{
    CreateFontW, CreatePen, CreateSolidBrush, DeleteObject, DrawTextW, FillRect, GetStockObject, GetTextExtentPoint32W, GetTextFaceW,
    RoundRect, SelectObject, SetBkMode, SetTextColor, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DRAW_TEXT_FORMAT,
    DT_CENTER, DT_END_ELLIPSIS, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, FW_NORMAL, FW_SEMIBOLD, HBRUSH, HDC, HFONT,
    HGDIOBJ, NULL_BRUSH, OUT_DEFAULT_PRECIS, PS_SOLID, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows::Win32::UI::Controls::SetWindowTheme;

pub const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | (g as u32) << 8 | (b as u32) << 16)
}

pub const BG: COLORREF = rgb(0x1C, 0x1C, 0x1E);
pub const SURFACE: COLORREF = rgb(0x20, 0x20, 0x22);
pub const BAR_BG: COLORREF = rgb(0x26, 0x26, 0x29);
pub const HEADER: COLORREF = rgb(0x2A, 0x2A, 0x2D);
pub const HEADER_HOT: COLORREF = rgb(0x34, 0x34, 0x38);
pub const LINE: COLORREF = rgb(0x3A, 0x3A, 0x3E);
pub const TEXT: COLORREF = rgb(0xE8, 0xE8, 0xEA);
pub const DIM: COLORREF = rgb(0x9A, 0x9A, 0xA0);
pub const FAINT: COLORREF = rgb(0x6A, 0x6A, 0x70);
pub const SELECT: COLORREF = rgb(0x26, 0x4F, 0x78);
pub const SELECT_DIM: COLORREF = rgb(0x33, 0x3A, 0x45);
pub const ACCENT: COLORREF = rgb(0x4C, 0x8D, 0xF6);
pub const TRACK: COLORREF = rgb(0x34, 0x34, 0x38);
pub const FILL: COLORREF = rgb(0x3E, 0x6F, 0xBF);
pub const BUTTON: COLORREF = rgb(0x3A, 0x3A, 0x3E);
pub const BUTTON_HOT: COLORREF = rgb(0x48, 0x48, 0x4D);
pub const WARN: COLORREF = rgb(0xFF, 0xB0, 0x20);
pub const DANGER: COLORREF = rgb(0xFF, 0x45, 0x3A);
pub const GREEN: COLORREF = rgb(0x30, 0xD1, 0x58);

/// Cor de uma extensão (matiz pelo ângulo de ouro, como o WizTree pinta cada tipo).
pub fn ext_color(i: usize) -> COLORREF {
    let h = (i as f32 * 137.508) % 360.0;
    let (s, v) = (0.62f32, 0.86f32);
    let c = v * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = v - c;
    let (r, g, b) = match (h / 60.0) as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let to = |f: f32| ((f + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    rgb(to(r), to(g), to(b))
}

/// Liga o modo escuro do processo nos menus e nos controles comuns (APIs por ordinal do
/// uxtheme, as mesmas que o Explorer usa; sem elas, nada quebra: só fica claro).
pub fn init_dark_app() {
    unsafe {
        let Ok(lib) = LoadLibraryExW(w!("uxtheme.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) else { return };
        if let Some(f) = GetProcAddress(lib, PCSTR(135usize as *const u8)) {
            // SetPreferredAppMode(ForceDark)
            let f: extern "system" fn(i32) -> i32 = std::mem::transmute(f);
            f(2);
        }
        if let Some(f) = GetProcAddress(lib, PCSTR(136usize as *const u8)) {
            // FlushMenuThemes
            let f: extern "system" fn() = std::mem::transmute(f);
            f();
        }
    }
}

pub fn dark_window(hwnd: HWND) {
    unsafe {
        let on: i32 = 1;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &on as *const _ as _, 4);
        if let Ok(lib) = LoadLibraryExW(w!("uxtheme.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) {
            if let Some(f) = GetProcAddress(lib, PCSTR(133usize as *const u8)) {
                // AllowDarkModeForWindow
                let f: extern "system" fn(HWND, i32) -> i32 = std::mem::transmute(f);
                f(hwnd, 1);
            }
        }
    }
}

pub fn theme(hwnd: HWND, name: PCWSTR) {
    unsafe {
        let _ = SetWindowTheme(hwnd, name, PCWSTR::null());
    }
}

/// Fontes na escala da janela.
pub struct Fonts {
    pub normal: HFONT,
    pub bold: HFONT,
    pub small: HFONT,
    pub big: HFONT,
    pub icon: HFONT,
    pub icon_small: HFONT,
}

fn font(px: i32, weight: i32, face: PCWSTR) -> HFONT {
    unsafe {
        CreateFontW(
            -px,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            0,
            face,
        )
    }
}

impl Fonts {
    pub fn new(scale: f32, hdc: HDC) -> Fonts {
        let px = |v: f32| (v * scale).round() as i32;
        let ui = w!("Segoe UI");
        let mut icon = font(px(12.0), FW_NORMAL.0 as i32, w!("Segoe Fluent Icons"));
        let mut icon_small = font(px(9.0), FW_NORMAL.0 as i32, w!("Segoe Fluent Icons"));
        // Windows 10 não tem a Segoe Fluent Icons: usa a MDL2 (mesmos códigos).
        unsafe {
            let old = SelectObject(hdc, HGDIOBJ(icon.0));
            let mut face = [0u16; 64];
            let n = GetTextFaceW(hdc, Some(&mut face)) as usize;
            SelectObject(hdc, old);
            if !String::from_utf16_lossy(&face[..n.saturating_sub(1).min(64)]).contains("Fluent") {
                let _ = DeleteObject(HGDIOBJ(icon.0));
                let _ = DeleteObject(HGDIOBJ(icon_small.0));
                icon = font(px(12.0), FW_NORMAL.0 as i32, w!("Segoe MDL2 Assets"));
                icon_small = font(px(9.0), FW_NORMAL.0 as i32, w!("Segoe MDL2 Assets"));
            }
        }
        Fonts {
            normal: font(px(13.0), FW_NORMAL.0 as i32, ui),
            bold: font(px(13.0), FW_SEMIBOLD.0 as i32, ui),
            small: font(px(12.0), FW_NORMAL.0 as i32, ui),
            big: font(px(17.0), FW_SEMIBOLD.0 as i32, ui),
            icon,
            icon_small,
        }
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        unsafe {
            for f in [self.normal, self.bold, self.small, self.big, self.icon, self.icon_small] {
                let _ = DeleteObject(HGDIOBJ(f.0));
            }
        }
    }
}

/// Pincéis criados uma vez (as cores fixas do tema).
pub struct Brushes {
    cache: std::cell::RefCell<Vec<(u32, HBRUSH)>>,
}

impl Brushes {
    pub fn new() -> Brushes {
        Brushes { cache: std::cell::RefCell::new(Vec::new()) }
    }
    pub fn get(&self, c: COLORREF) -> HBRUSH {
        let mut cache = self.cache.borrow_mut();
        if let Some((_, b)) = cache.iter().find(|(k, _)| *k == c.0) {
            return *b;
        }
        let b = unsafe { CreateSolidBrush(c) };
        cache.push((c.0, b));
        b
    }
}

impl Drop for Brushes {
    fn drop(&mut self) {
        for (_, b) in self.cache.borrow().iter() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(b.0));
            }
        }
    }
}

pub fn fill(hdc: HDC, r: &RECT, c: COLORREF, brushes: &Brushes) {
    unsafe {
        FillRect(hdc, r, brushes.get(c));
    }
}

pub fn round_fill(hdc: HDC, r: &RECT, radius: i32, c: COLORREF) {
    unsafe {
        let pen = CreatePen(PS_SOLID, 1, c);
        let brush = CreateSolidBrush(c);
        let op = SelectObject(hdc, HGDIOBJ(pen.0));
        let ob = SelectObject(hdc, HGDIOBJ(brush.0));
        let _ = RoundRect(hdc, r.left, r.top, r.right, r.bottom, radius, radius);
        SelectObject(hdc, op);
        SelectObject(hdc, ob);
        let _ = DeleteObject(HGDIOBJ(pen.0));
        let _ = DeleteObject(HGDIOBJ(brush.0));
    }
}

pub fn round_frame(hdc: HDC, r: &RECT, radius: i32, c: COLORREF) {
    unsafe {
        let pen = CreatePen(PS_SOLID, 1, c);
        let op = SelectObject(hdc, HGDIOBJ(pen.0));
        let ob = SelectObject(hdc, GetStockObject(NULL_BRUSH));
        let _ = RoundRect(hdc, r.left, r.top, r.right, r.bottom, radius, radius);
        SelectObject(hdc, op);
        SelectObject(hdc, ob);
        let _ = DeleteObject(HGDIOBJ(pen.0));
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Right,
    Center,
}

/// Texto numa linha, cortado com "…".
pub fn text(hdc: HDC, s: &str, r: &RECT, font: HFONT, color: COLORREF, align: Align) {
    let mut w: Vec<u16> = s.encode_utf16().collect();
    if w.is_empty() {
        return;
    }
    let mut rc = *r;
    let fmt = DT_SINGLELINE
        | DT_VCENTER
        | DT_NOPREFIX
        | DT_END_ELLIPSIS
        | match align {
            Align::Left => DRAW_TEXT_FORMAT(0),
            Align::Right => DT_RIGHT,
            Align::Center => DT_CENTER,
        };
    unsafe {
        let old = SelectObject(hdc, HGDIOBJ(font.0));
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, color);
        DrawTextW(hdc, &mut w, &mut rc, fmt);
        SelectObject(hdc, old);
    }
}

/// Glifo da fonte de ícones ("E76C").
pub fn glyph(hdc: HDC, code: &str, r: &RECT, font: HFONT, color: COLORREF) {
    let ch = u32::from_str_radix(code, 16).ok().and_then(char::from_u32).map(String::from).unwrap_or_default();
    text(hdc, &ch, r, font, color, Align::Center);
}

pub fn text_width(hdc: HDC, s: &str, font: HFONT) -> i32 {
    let w: Vec<u16> = s.encode_utf16().collect();
    let mut size = windows::Win32::Foundation::SIZE::default();
    unsafe {
        let old = SelectObject(hdc, HGDIOBJ(font.0));
        let _ = GetTextExtentPoint32W(hdc, &w, &mut size);
        SelectObject(hdc, old);
    }
    size.cx
}

pub fn inset(r: &RECT, dx: i32, dy: i32) -> RECT {
    RECT { left: r.left + dx, top: r.top + dy, right: r.right - dx, bottom: r.bottom - dy }
}
