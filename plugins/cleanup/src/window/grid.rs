//! Lista em colunas: um ListView virtual (`LVS_OWNERDATA`, aguenta centenas de milhares de
//! linhas) com as linhas e o cabeçalho desenhados aqui, no tema escuro.

use std::cell::Cell as StdCell;

use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{HDC, HFONT};
use windows::Win32::UI::Controls::{
    ImageList_Create, ImageList_Destroy, ImageList_Draw, CDDS_ITEMPREPAINT, CDDS_PREPAINT, CDIS_HOT, CDIS_SELECTED, CDRF_NOTIFYITEMDRAW,
    CDRF_SKIPDEFAULT, HIMAGELIST, ILC_COLOR32, ILD_TRANSPARENT, LVCFMT_LEFT, LVCFMT_RIGHT, LVCF_FMT, LVCF_TEXT, LVCF_WIDTH,
    LIST_VIEW_ITEM_STATE_FLAGS, LVCOLUMNW, LVHITTESTINFO, LVIR_BOUNDS, LVIS_FOCUSED, LVIS_SELECTED, LVITEMW, LVM_ENSUREVISIBLE, LVM_GETCOLUMNWIDTH, LVM_GETHEADER,
    LVM_GETITEMRECT, LVM_GETNEXTITEM, LVM_GETSUBITEMRECT, LVM_INSERTCOLUMNW, LVM_SETBKCOLOR, LVM_SETCOLUMNWIDTH,
    LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETIMAGELIST, LVM_SETITEMCOUNT, LVM_SETITEMSTATE, LVM_SETTEXTBKCOLOR, LVM_SETTEXTCOLOR,
    LVM_SUBITEMHITTEST, LVNI_SELECTED, LVSICF_NOINVALIDATEALL, LVSICF_NOSCROLL, LVSIL_SMALL, LVS_EX_DOUBLEBUFFER,
    LVS_EX_FULLROWSELECT, LVS_OWNERDATA, LVS_REPORT, LVS_SHOWSELALWAYS, LVS_SINGLESEL, NMCUSTOMDRAW, NMHDR, NM_CUSTOMDRAW,
    WC_LISTVIEWW,
};
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, SendMessageW, HMENU, WINDOW_EX_STYLE, WINDOW_STYLE, WM_NOTIFY, WS_CHILD, WS_CLIPSIBLINGS, WS_TABSTOP,
};

use super::theme::{self, Align, Brushes, Fonts};

#[derive(Clone, Copy)]
pub struct Col {
    pub title: &'static str,
    /// Largura em DIPs.
    pub width: i32,
    pub right: bool,
}

pub const fn col(title: &'static str, width: i32, right: bool) -> Col {
    Col { title, width, right }
}

/// Conteúdo de uma célula.
pub enum Cell {
    Text(String),
    /// Número (à direita).
    Num(String),
    Dim(String),
    /// Barra de percentual com o texto por cima.
    Bar { frac: f32, text: String },
    /// Nome com recuo, seta de abrir/fechar e ícone do sistema.
    Name { depth: u16, chevron: Option<bool>, icon: Option<i32>, text: String, bold: bool, dim: bool },
    /// Amostra de cor + ícone + texto (extensões).
    Swatch { color: COLORREF, icon: Option<i32>, text: String },
    /// Caixa de seleção + texto.
    Check { on: bool, text: String, warn: bool },
    /// Cabeçalho de grupo (só na 1ª coluna, em negrito, com ícone).
    Group { glyph: &'static str, text: String },
    Empty,
}

/// Estilo do cabeçalho (lido pela subclasse do ListView).
pub struct HeaderStyle {
    pub cols: Vec<Col>,
    pub font: StdCell<HFONT>,
    pub icon_font: StdCell<HFONT>,
    pub sort: StdCell<Option<(usize, bool)>>,
    pub brushes: Brushes,
}

pub fn create(parent: HWND, id: usize, cols: &[Col], scale: f32, style: &HeaderStyle) -> HWND {
    unsafe {
        let ws = WINDOW_STYLE(WS_CHILD.0 | WS_TABSTOP.0 | WS_CLIPSIBLINGS.0 | LVS_REPORT | LVS_OWNERDATA | LVS_SHOWSELALWAYS | LVS_SINGLESEL);
        let lv = CreateWindowExW(WINDOW_EX_STYLE(0), WC_LISTVIEWW, PCWSTR::null(), ws, 0, 0, 0, 0, Some(parent), Some(HMENU(id as _)), None, None)
            .unwrap_or_default();
        let ex = LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER;
        SendMessageW(lv, LVM_SETEXTENDEDLISTVIEWSTYLE, Some(WPARAM(ex as usize)), Some(LPARAM(ex as isize)));
        theme::theme(lv, w!("DarkMode_Explorer"));
        let header = HWND(SendMessageW(lv, LVM_GETHEADER, None, None).0 as _);
        theme::theme(header, w!("DarkMode_ItemsView"));
        for c in [LVM_SETBKCOLOR, LVM_SETTEXTBKCOLOR] {
            SendMessageW(lv, c, None, Some(LPARAM(theme::SURFACE.0 as isize)));
        }
        SendMessageW(lv, LVM_SETTEXTCOLOR, None, Some(LPARAM(theme::TEXT.0 as isize)));
        for (i, c) in cols.iter().enumerate() {
            let mut title: Vec<u16> = c.title.encode_utf16().chain([0]).collect();
            let column = LVCOLUMNW {
                mask: LVCF_TEXT | LVCF_WIDTH | LVCF_FMT,
                fmt: if c.right { LVCFMT_RIGHT } else { LVCFMT_LEFT },
                cx: (c.width as f32 * scale) as i32,
                pszText: PWSTR(title.as_mut_ptr()),
                ..Default::default()
            };
            SendMessageW(lv, LVM_INSERTCOLUMNW, Some(WPARAM(i)), Some(LPARAM(&column as *const _ as isize)));
        }
        let _ = SetWindowSubclass(lv, Some(subclass), 1, style as *const HeaderStyle as usize);
        lv
    }
}

/// Altura das linhas (o ListView a tira de uma lista de imagens).
pub fn set_row_height(lv: HWND, h: i32, old: Option<HIMAGELIST>) -> HIMAGELIST {
    unsafe {
        let il = ImageList_Create(1, h, ILC_COLOR32, 1, 0);
        SendMessageW(lv, LVM_SETIMAGELIST, Some(WPARAM(LVSIL_SMALL as usize)), Some(LPARAM(il.0 as isize)));
        if let Some(o) = old {
            let _ = ImageList_Destroy(Some(o));
        }
        il
    }
}

pub fn set_widths(lv: HWND, cols: &[Col], scale: f32) {
    for (i, c) in cols.iter().enumerate() {
        unsafe {
            SendMessageW(lv, LVM_SETCOLUMNWIDTH, Some(WPARAM(i)), Some(LPARAM((c.width as f32 * scale) as isize)));
        }
    }
}

/// Troca a quantidade de linhas sem rolar a lista.
pub fn set_count(lv: HWND, n: usize) {
    unsafe {
        SendMessageW(lv, LVM_SETITEMCOUNT, Some(WPARAM(n)), Some(LPARAM((LVSICF_NOSCROLL | LVSICF_NOINVALIDATEALL) as isize)));
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(lv), None, false);
    }
}

pub fn selected(lv: HWND) -> Option<usize> {
    let i = unsafe { SendMessageW(lv, LVM_GETNEXTITEM, Some(WPARAM(usize::MAX)), Some(LPARAM(LVNI_SELECTED as isize))).0 };
    (i >= 0).then_some(i as usize)
}

pub fn select(lv: HWND, i: usize) {
    unsafe {
        let both = LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0);
        let clear = LVITEMW { stateMask: both, ..Default::default() };
        SendMessageW(lv, LVM_SETITEMSTATE, Some(WPARAM(usize::MAX)), Some(LPARAM(&clear as *const _ as isize)));
        let set = LVITEMW { stateMask: both, state: both, ..Default::default() };
        SendMessageW(lv, LVM_SETITEMSTATE, Some(WPARAM(i)), Some(LPARAM(&set as *const _ as isize)));
        SendMessageW(lv, LVM_ENSUREVISIBLE, Some(WPARAM(i)), Some(LPARAM(0)));
    }
}

pub fn row_rect(lv: HWND, i: usize) -> RECT {
    let mut r = RECT { left: LVIR_BOUNDS as i32, ..Default::default() };
    unsafe {
        SendMessageW(lv, LVM_GETITEMRECT, Some(WPARAM(i)), Some(LPARAM(&mut r as *mut _ as isize)));
    }
    r
}

pub fn cell_rect(lv: HWND, i: usize, col: usize) -> RECT {
    let mut r = RECT { top: col as i32, left: LVIR_BOUNDS as i32, ..Default::default() };
    unsafe {
        SendMessageW(lv, LVM_GETSUBITEMRECT, Some(WPARAM(i)), Some(LPARAM(&mut r as *mut _ as isize)));
        if col == 0 {
            // A 1ª "subitem" devolve a linha inteira: corta na largura da coluna.
            let w = SendMessageW(lv, LVM_GETCOLUMNWIDTH, Some(WPARAM(0)), None).0 as i32;
            r.right = r.left + w;
        }
    }
    r
}

/// Linha e coluna sob um ponto (coordenadas da lista).
pub fn hit(lv: HWND, pt: POINT) -> Option<(usize, usize)> {
    let mut info = LVHITTESTINFO { pt, ..Default::default() };
    let i = unsafe { SendMessageW(lv, LVM_SUBITEMHITTEST, None, Some(LPARAM(&mut info as *mut _ as isize))).0 };
    (i >= 0 && info.iItem >= 0).then_some((info.iItem as usize, info.iSubItem.max(0) as usize))
}

/// Recuo e áreas da célula "Name" (para saber se um clique foi na seta).
pub fn name_layout(depth: u16, scale: f32) -> (i32, i32) {
    let pad = (6.0 * scale) as i32;
    let indent = (16.0 * scale) as i32;
    let chevron = (14.0 * scale) as i32;
    let x = pad + depth as i32 * indent;
    (x, x + chevron)
}

pub struct Painter<'a> {
    pub hdc: HDC,
    pub fonts: &'a Fonts,
    pub brushes: &'a Brushes,
    pub icons: HIMAGELIST,
    pub icon_px: i32,
    pub scale: f32,
}

impl Painter<'_> {
    pub fn row(&self, lv: HWND, i: usize, selected: bool, focused: bool, cells: &[Cell]) {
        let row = row_rect(lv, i);
        let bg = if selected {
            if focused {
                theme::SELECT
            } else {
                theme::SELECT_DIM
            }
        } else {
            theme::SURFACE
        };
        theme::fill(self.hdc, &row, bg, self.brushes);
        let s = self.scale;
        for (c, cell) in cells.iter().enumerate() {
            let r = cell_rect(lv, i, c);
            if r.right <= r.left {
                continue;
            }
            let pad = (6.0 * s) as i32;
            let inner = RECT { left: r.left + pad, right: r.right - pad, ..r };
            match cell {
                Cell::Empty => {}
                Cell::Text(t) => theme::text(self.hdc, t, &inner, self.fonts.normal, theme::TEXT, Align::Left),
                Cell::Dim(t) => theme::text(self.hdc, t, &inner, self.fonts.normal, theme::DIM, Align::Left),
                Cell::Num(t) => theme::text(self.hdc, t, &inner, self.fonts.normal, theme::TEXT, Align::Right),
                Cell::Bar { frac, text } => {
                    let h = (r.bottom - r.top) - (6.0 * s) as i32;
                    let bar = RECT { left: r.left + (3.0 * s) as i32, right: r.right - (3.0 * s) as i32, top: r.top + (r.bottom - r.top - h) / 2, bottom: 0 };
                    let bar = RECT { bottom: bar.top + h, ..bar };
                    theme::fill(self.hdc, &bar, theme::TRACK, self.brushes);
                    let w = ((bar.right - bar.left) as f32 * frac.clamp(0.0, 1.0)).round() as i32;
                    if w > 0 {
                        theme::fill(self.hdc, &RECT { right: bar.left + w, ..bar }, theme::FILL, self.brushes);
                    }
                    theme::text(self.hdc, text, &theme::inset(&bar, (4.0 * s) as i32, 0), self.fonts.small, theme::TEXT, Align::Right);
                }
                Cell::Name { depth, chevron, icon, text, bold, dim } => {
                    let (x0, x1) = name_layout(*depth, s);
                    if let Some(open) = chevron {
                        let cr = RECT { left: r.left + x0, right: r.left + x1, ..r };
                        theme::glyph(self.hdc, if *open { "E70D" } else { "E76C" }, &cr, self.fonts.icon_small, theme::DIM);
                    }
                    let mut x = r.left + x1 + (2.0 * s) as i32;
                    if let Some(idx) = icon {
                        let y = r.top + (r.bottom - r.top - self.icon_px) / 2;
                        unsafe {
                            let _ = ImageList_Draw(self.icons, *idx, self.hdc, x, y, ILD_TRANSPARENT);
                        }
                        x += self.icon_px + (5.0 * s) as i32;
                    }
                    let tr = RECT { left: x, right: r.right - pad, ..r };
                    let font = if *bold { self.fonts.bold } else { self.fonts.normal };
                    theme::text(self.hdc, text, &tr, font, if *dim { theme::DIM } else { theme::TEXT }, Align::Left);
                }
                Cell::Swatch { color, icon, text } => {
                    let sz = (10.0 * s) as i32;
                    let y = r.top + (r.bottom - r.top - sz) / 2;
                    let sw = RECT { left: inner.left, top: y, right: inner.left + sz, bottom: y + sz };
                    theme::round_fill(self.hdc, &sw, (3.0 * s) as i32, *color);
                    let mut x = sw.right + (6.0 * s) as i32;
                    if let Some(idx) = icon {
                        let y = r.top + (r.bottom - r.top - self.icon_px) / 2;
                        unsafe {
                            let _ = ImageList_Draw(self.icons, *idx, self.hdc, x, y, ILD_TRANSPARENT);
                        }
                        x += self.icon_px + (5.0 * s) as i32;
                    }
                    theme::text(self.hdc, text, &RECT { left: x, ..inner }, self.fonts.normal, theme::TEXT, Align::Left);
                }
                Cell::Check { on, text, warn } => {
                    let sz = (15.0 * s) as i32;
                    let y = r.top + (r.bottom - r.top - sz) / 2;
                    let bx = RECT { left: inner.left + (16.0 * s) as i32, top: y, right: inner.left + (16.0 * s) as i32 + sz, bottom: y + sz };
                    if *on {
                        theme::round_fill(self.hdc, &bx, (4.0 * s) as i32, theme::ACCENT);
                        theme::glyph(self.hdc, "E73E", &bx, self.fonts.icon_small, theme::rgb(255, 255, 255));
                    } else {
                        theme::round_frame(self.hdc, &bx, (4.0 * s) as i32, theme::DIM);
                    }
                    let tr = RECT { left: bx.right + (8.0 * s) as i32, ..inner };
                    theme::text(self.hdc, text, &tr, self.fonts.normal, if *warn { theme::WARN } else { theme::TEXT }, Align::Left);
                }
                Cell::Group { glyph, text } => {
                    let gr = RECT { left: inner.left, right: inner.left + (18.0 * s) as i32, ..inner };
                    theme::glyph(self.hdc, glyph, &gr, self.fonts.icon, theme::ACCENT);
                    // O grupo ocupa a linha toda.
                    let tr = RECT { left: gr.right + (8.0 * s) as i32, right: row.right - pad, ..inner };
                    theme::text(self.hdc, text, &tr, self.fonts.bold, theme::TEXT, Align::Left);
                }
            }
        }
    }
}

/// Desenha o cabeçalho (fundo escuro, texto claro, seta de ordenação).
unsafe extern "system" fn subclass(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _id: usize, data: usize) -> LRESULT {
    if msg == WM_NOTIFY && data != 0 {
        let hdr = &*(lp.0 as *const NMHDR);
        let header = HWND(SendMessageW(hwnd, LVM_GETHEADER, None, None).0 as _);
        if hdr.hwndFrom == header && hdr.code == NM_CUSTOMDRAW {
            let cd = &*(lp.0 as *const NMCUSTOMDRAW);
            let style = &*(data as *const HeaderStyle);
            if cd.dwDrawStage == CDDS_PREPAINT {
                return LRESULT(CDRF_NOTIFYITEMDRAW as isize);
            }
            if cd.dwDrawStage == CDDS_ITEMPREPAINT {
                let i = cd.dwItemSpec;
                let hot = cd.uItemState.0 & (CDIS_HOT.0 | CDIS_SELECTED.0) != 0;
                let r = cd.rc;
                theme::fill(cd.hdc, &r, if hot { theme::HEADER_HOT } else { theme::HEADER }, &style.brushes);
                let line = RECT { left: r.right - 1, right: r.right, top: r.top + 4, bottom: r.bottom - 4 };
                theme::fill(cd.hdc, &line, theme::LINE, &style.brushes);
                let bottom = RECT { top: r.bottom - 1, ..r };
                theme::fill(cd.hdc, &bottom, theme::LINE, &style.brushes);
                if let Some(c) = style.cols.get(i) {
                    let mut tr = theme::inset(&r, 8, 0);
                    if let Some((sc, desc)) = style.sort.get() {
                        if sc == i {
                            let ar = RECT { left: if c.right { tr.left } else { tr.right - 12 }, right: if c.right { tr.left + 12 } else { tr.right }, ..tr };
                            theme::glyph(cd.hdc, if desc { "E70D" } else { "E70E" }, &ar, style.icon_font.get(), theme::DIM);
                            if c.right {
                                tr.left += 14;
                            } else {
                                tr.right -= 14;
                            }
                        }
                    }
                    theme::text(cd.hdc, c.title, &tr, style.font.get(), theme::TEXT, if c.right { Align::Right } else { Align::Left });
                }
                return LRESULT(CDRF_SKIPDEFAULT as isize);
            }
        }
    }
    DefSubclassProc(hwnd, msg, wp, lp)
}
