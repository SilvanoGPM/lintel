//! Dica dos elementos da ilha que têm `tooltip`: aparece quando o mouse para sobre o elemento,
//! logo abaixo dele, numa janelinha escura de cantos arredondados (no estilo das dicas do
//! Windows 11; as dicas do sistema sairiam no estilo antigo sem o manifesto do Common
//! Controls 6). Não pega foco nem clique.

use std::cell::RefCell;

use windows::core::{w, HSTRING};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUNDSMALL};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint, FillRect, GetDC, GetMonitorInfoW,
    MonitorFromRect, ReleaseDC, SelectObject, SetBkMode, SetTextColor, CLEARTYPE_QUALITY, DEFAULT_CHARSET,
    DT_CALCRECT, DT_NOPREFIX, DT_WORDBREAK, FW_NORMAL, HFONT, MONITORINFO, MONITOR_DEFAULTTONEAREST, OUT_DEFAULT_PRECIS,
    PAINTSTRUCT, TRANSPARENT, CLIP_DEFAULT_PRECIS, DEFAULT_PITCH, FF_DONTCARE, HGDIOBJ,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Timer da janela da ilha que mostra a dica depois do atraso.
pub const TIMER_TIP: usize = 12;
const DELAY_MS: u32 = 450;

#[derive(Default)]
struct Tip {
    hwnd: Option<HWND>,
    /// Texto à vista (ou esperando o atraso, com a área do elemento em px de tela).
    shown: Option<String>,
    pending: Option<(String, RECT)>,
    font: Option<HFONT>,
    font_dpi: u32,
    font_family: String,
}

thread_local! {
    static TIP: RefCell<Tip> = RefCell::new(Tip::default());
}

/// Mouse se moveu sobre a ilha: `found` é a dica sob ele (texto e área em px da janela `owner`).
pub fn hover(owner: HWND, found: Option<(String, (f32, f32, f32, f32))>) {
    let same = TIP.with(|t| {
        let t = t.borrow();
        let text = found.as_ref().map(|(s, _)| s);
        text.is_some() && (t.shown.as_ref() == text || t.pending.as_ref().map(|(s, _)| s) == text)
    });
    if same {
        return;
    }
    hide(owner);
    let Some((text, (x, y, w, h))) = found else { return };
    let mut win = RECT::default();
    unsafe {
        let _ = GetWindowRect(owner, &mut win);
    }
    let r = RECT {
        left: win.left + x as i32,
        top: win.top + y as i32,
        right: win.left + (x + w) as i32,
        bottom: win.top + (y + h) as i32,
    };
    TIP.with(|t| t.borrow_mut().pending = Some((text, r)));
    unsafe {
        SetTimer(Some(owner), TIMER_TIP, DELAY_MS, None);
    }
}

/// O atraso passou: mostra a dica esperando.
pub fn timer(owner: HWND) {
    unsafe {
        let _ = KillTimer(Some(owner), TIMER_TIP);
    }
    let Some((text, anchor)) = TIP.with(|t| t.borrow_mut().pending.take()) else { return };
    show(owner, text, anchor);
}

/// Esconde a dica (mouse saiu, clique, a ilha mudou de estado).
pub fn hide(owner: HWND) {
    unsafe {
        let _ = KillTimer(Some(owner), TIMER_TIP);
    }
    let hwnd = TIP.with(|t| {
        let mut t = t.borrow_mut();
        t.pending = None;
        t.shown.take().and(t.hwnd)
    });
    if let Some(hwnd) = hwnd {
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
}

fn window(owner: HWND) -> Option<HWND> {
    if let Some(h) = TIP.with(|t| t.borrow().hwnd) {
        return Some(h);
    }
    unsafe {
        let instance = GetModuleHandleW(None).ok()?;
        let class = WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: instance.into(),
            lpszClassName: w!("DynamicIslandTip"),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&class);
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
            w!("DynamicIslandTip"),
            None,
            WS_POPUP,
            0,
            0,
            10,
            10,
            Some(owner),
            None,
            Some(instance.into()),
            None,
        )
        .ok()?;
        let corner = DWMWCP_ROUNDSMALL;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const _,
            std::mem::size_of_val(&corner) as u32,
        );
        TIP.with(|t| t.borrow_mut().hwnd = Some(hwnd));
        Some(hwnd)
    }
}

/// Fonte da dica (Segoe UI 9 pt) no DPI da janela.
fn font(hwnd: HWND) -> HFONT {
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
    let family = theme::with(|t| t.font.clone());
    let family = if family.is_empty() { "Segoe UI".to_string() } else { family };
    TIP.with(|t| {
        let mut t = t.borrow_mut();
        if let (Some(f), true) = (t.font, t.font_dpi == dpi && t.font_family == family) {
            return f;
        }
        if let Some(old) = t.font.take() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(old.0));
            }
        }
        let height = -((9 * dpi as i32 + 36) / 72);
        let f = unsafe {
            CreateFontW(
                height,
                0,
                0,
                0,
                FW_NORMAL.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
                &HSTRING::from(family.as_str()),
            )
        };
        t.font = Some(f);
        t.font_dpi = dpi;
        t.font_family = family;
        f
    })
}

fn show(owner: HWND, text: String, anchor: RECT) {
    let Some(hwnd) = window(owner) else { return };
    let scale = unsafe { GetDpiForWindow(owner) }.max(96) as f32 / 96.0;
    let px = |v: f32| (v * scale).round() as i32;
    let (pad_x, pad_y, max_w, gap) = (px(8.0), px(5.0), px(300.0), px(6.0));
    // Mede o texto (com quebra de linha a partir de `max_w`).
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    let mut measure = RECT { left: 0, top: 0, right: max_w, bottom: 0 };
    unsafe {
        let dc = GetDC(Some(hwnd));
        let old = SelectObject(dc, HGDIOBJ(font(owner).0));
        DrawTextW(dc, &mut wide, &mut measure, DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX);
        SelectObject(dc, old);
        ReleaseDC(Some(hwnd), dc);
    }
    let w = measure.right + pad_x * 2;
    let h = measure.bottom + pad_y * 2;
    // Centrada embaixo do elemento; sem espaço embaixo, em cima. Sempre dentro do monitor.
    let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe {
        let _ = GetMonitorInfoW(MonitorFromRect(&anchor, MONITOR_DEFAULTTONEAREST), &mut info);
    }
    let work = info.rcWork;
    let mut x = (anchor.left + anchor.right) / 2 - w / 2;
    let mut y = anchor.bottom + gap;
    if y + h > work.bottom {
        y = anchor.top - gap - h;
    }
    x = x.clamp(work.left + 4, (work.right - w - 4).max(work.left + 4));
    TIP.with(|t| t.borrow_mut().shown = Some(text));
    // Borda fina do DWM (a dos cantos arredondados): a do tema, ou um pouco mais clara que o fundo.
    let border = colorref(theme::with(|t| {
        if t.border_width > 0.0 { t.colors.border } else { t.neutral(Rgba::rgb(0x48, 0x48, 0x48)) }
    }));
    unsafe {
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_BORDER_COLOR, &border as *const _ as *const _, 4);
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        let _ = InvalidateRect(Some(hwnd), None, true);
    }
}

use windows::Win32::Graphics::Gdi::InvalidateRect;

/// Cor opaca do tema para o GDI (a transparência é composta sobre o fundo do tema).
fn colorref(c: Rgba) -> COLORREF {
    let bg = theme::with(|t| t.colors.background);
    let a = c.alpha();
    let ch = |v: u8, b: u8| (b as f32 + (v as f32 - b as f32) * a).round() as u32;
    COLORREF(ch(c.r, bg.r) | ch(c.g, bg.g) << 8 | ch(c.b, bg.b) << 16)
}

use crate::theme::{self, Rgba};

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            let bg = CreateSolidBrush(colorref(theme::with(|t| t.neutral(Rgba::rgb(0x2B, 0x2B, 0x2B)))));
            FillRect(dc, &rc, bg);
            let _ = DeleteObject(HGDIOBJ(bg.0));
            let text = TIP.with(|t| t.borrow().shown.clone()).unwrap_or_default();
            let scale = GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
            let (pad_x, pad_y) = ((8.0 * scale).round() as i32, (5.0 * scale).round() as i32);
            let mut inner = RECT { left: rc.left + pad_x, top: rc.top + pad_y, right: rc.right - pad_x, bottom: rc.bottom - pad_y };
            let old = SelectObject(dc, HGDIOBJ(font(hwnd).0));
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, colorref(theme::with(|t| t.neutral(Rgba::rgb(0xEB, 0xEB, 0xEB)))));
            let mut wide: Vec<u16> = text.encode_utf16().collect();
            DrawTextW(dc, &mut wide, &mut inner, DT_WORDBREAK | DT_NOPREFIX);
            SelectObject(dc, old);
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
