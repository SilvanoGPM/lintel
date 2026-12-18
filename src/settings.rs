//! Janela de configurações.
//!
//! Desenhada com a mesma Visual Layer (e o mesmo device Direct2D) da ilha: uma superfície do
//! tamanho da área cliente, redesenhada por inteiro a cada mudança, sobre o Mica do
//! Windows 11. Os controles (chave, slider, segmentos, seletor, gravador de atalho) são
//! próprios, no estilo do Windows 11 escuro.
//!
//! Cada mudança vale na hora, na ilha de verdade; não existe "Salvar" (o arquivo é gravado
//! logo em seguida). Nas páginas de posição e aparência a ilha fica visível e pode ser
//! arrastada no topo da tela. Ao fechar, a janela é destruída e a memória volta.

use std::cell::{Cell, RefCell};
use std::time::Instant;

use windows::core::{w, Result, HSTRING};
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::{
    CompositionDrawingSurface, CompositionStretch, CompositionSurfaceBrush, SpriteVisual,
};
use windows::UI::ViewManagement::{UIColorType, UISettings};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_RECT_F};
use windows::Win32::Graphics::Direct2D::{
    ID2D1DeviceContext, ID2D1SolidColorBrush, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE,
    D2D1_ROUNDED_RECT,
};
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dwm::{
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMSBT_MAINWINDOW,
    DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE, DWM_SYSTEMBACKDROP_TYPE,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{MARGINS, WM_MOUSELEAVE};
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_numerics::Vector2;

use crate::compositor::{animation_factor, create_window_target};
use crate::config::{
    AnimationSpeed, CompactClick, Config, Hotkey, HotkeyAction, MonitorChoice, OpenTarget,
    TriggerZone, AUTO_CLOSE_MAX, EXPAND_DELAY_MAX, HIDE_DELAY_MAX, OPACITY_RANGE,
    REVEAL_DELAY_MAX, SIZE_RANGE,
};
use crate::render::{rect, rgba, Graphics};
use crate::tray;
use crate::window::{self, MonitorDesc};

// --- Medidas (DIPs) -------------------------------------------------------------------------

const CLIENT_W: f32 = 920.0;
const CLIENT_H: f32 = 600.0;
const SIDEBAR_W: f32 = 236.0;
const NAV_Y: f32 = 96.0;
const NAV_H: f32 = 40.0;
const NAV_GAP: f32 = 4.0;
const CONTENT_X: f32 = 252.0;
const CONTENT_W: f32 = CLIENT_W - CONTENT_X - 28.0;
const ROWS_Y: f32 = 112.0;
const ROW_H: f32 = 70.0;
const ROW_GAP: f32 = 6.0;
const ROW_PAD: f32 = 20.0;
const CONTROL_H: f32 = 32.0;
const SLIDER_W: f32 = 210.0;
/// Largura do rótulo de valor à esquerda dos sliders.
const VALUE_W: f32 = 92.0;
const TOGGLE_W: f32 = 40.0;
const TOGGLE_H: f32 = 20.0;

const WM_SETTINGS_REFRESH: u32 = WM_APP + 20;
/// O gancho de teclado gravou uma combinação: wParam = modificadores, lParam = tecla.
const WM_RECORDED: u32 = WM_APP + 21;

const TIMER_FRAME: usize = 1;
const TIMER_RESET_CONFIRM: usize = 2;

// Glifos da Segoe Fluent Icons / Segoe MDL2 Assets.
const GLYPH_CHEVRON_LEFT: &str = "\u{E76B}";
const GLYPH_CHEVRON_RIGHT: &str = "\u{E76C}";

// --- Páginas e campos -----------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Page {
    General,
    Reveal,
    Behavior,
    Shortcut,
    Position,
    Appearance,
}

impl Page {
    const ALL: [Page; 6] = [
        Page::General,
        Page::Reveal,
        Page::Behavior,
        Page::Shortcut,
        Page::Position,
        Page::Appearance,
    ];

    fn index(self) -> usize {
        Self::ALL.iter().position(|p| *p == self).unwrap_or(0)
    }

    fn nav(self) -> &'static str {
        match self {
            Page::General => "Geral",
            Page::Reveal => "Aparecer",
            Page::Behavior => "Comportamento",
            Page::Shortcut => "Atalho",
            Page::Position => "Posição",
            Page::Appearance => "Aparência",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Page::General => "Geral",
            Page::Reveal => "Aparecer e esconder",
            Page::Behavior => "Comportamento",
            Page::Shortcut => "Atalho de teclado",
            Page::Position => "Posição",
            Page::Appearance => "Aparência",
        }
    }

    fn glyph(self) -> &'static str {
        match self {
            Page::General => "\u{E713}",    // Setting
            Page::Reveal => "\u{E962}",     // Mouse
            Page::Behavior => "\u{E7C4}",   // TaskView
            Page::Shortcut => "\u{E765}",   // KeyboardClassic
            Page::Position => "\u{E7F4}",   // TVMonitor
            Page::Appearance => "\u{E790}", // Color
        }
    }

    fn hint(self) -> Option<&'static str> {
        match self {
            Page::Position => Some("Com esta página aberta, a ilha fica à vista: arraste-a no topo da tela."),
            Page::Appearance => Some("A ilha fica à vista enquanto você ajusta."),
            _ => None,
        }
    }

    /// A ilha fica visível (e arrastável) enquanto esta página está aberta.
    fn previews(self) -> bool {
        matches!(self, Page::Position | Page::Appearance)
    }

    fn from_name(name: &str) -> Option<Page> {
        let name = name.to_ascii_lowercase();
        Self::ALL.iter().copied().find(|p| {
            let nav = p.nav().to_lowercase().replace('ç', "c").replace('ã', "a").replace('ê', "e");
            nav == name
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Field {
    Autostart,
    HideFullscreen,
    OpenFolder,
    Reset,
    RevealOnHover,
    RevealDelay,
    TriggerZone,
    TriggerWidth,
    HideDelay,
    ExpandOnHover,
    ExpandDelay,
    CompactClick,
    AlwaysVisible,
    VisibleWhilePlaying,
    Hotkey,
    HotkeyAction,
    HotkeyOpens,
    AutoClose,
    Monitor,
    Position,
    Center,
    Size,
    Opacity,
    Blur,
    Animation,
}

#[derive(Clone, Copy, Debug)]
struct SliderSpec {
    value: f32,
    min: f32,
    max: f32,
    step: f32,
}

enum Control {
    Toggle(bool),
    Slider(SliderSpec),
    Segments(Vec<&'static str>, usize),
    Cycle(String),
    Button(&'static str),
    Hotkey,
}

struct Row {
    field: Field,
    title: &'static str,
    desc: String,
    /// Descrição em destaque de erro (ex.: atalho em uso).
    warn: bool,
    control: Control,
    enabled: bool,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Hit {
    Nav(Page),
    /// Linha inteira de uma chave liga/desliga.
    Toggle(Field),
    Slider(Field),
    Segment(Field, usize),
    Cycle(Field, i32),
    Button(Field),
    HotkeyChange,
    HotkeyClear,
}

struct Fonts {
    brand: IDWriteTextFormat,
    caption: IDWriteTextFormat,
    nav: IDWriteTextFormat,
    icon: IDWriteTextFormat,
    small_icon: IDWriteTextFormat,
    title: IDWriteTextFormat,
    hint: IDWriteTextFormat,
    row_title: IDWriteTextFormat,
    row_desc: IDWriteTextFormat,
    control: IDWriteTextFormat,
    value: IDWriteTextFormat,
    key: IDWriteTextFormat,
}

impl Fonts {
    fn new(g: &Graphics) -> Result<Self> {
        let text = if g.has_font("Segoe UI Variable Text") { "Segoe UI Variable Text" } else { "Segoe UI" };
        let display = if g.has_font("Segoe UI Variable Display") { "Segoe UI Variable Display" } else { "Segoe UI" };
        let icons = if g.has_font("Segoe Fluent Icons") { "Segoe Fluent Icons" } else { "Segoe MDL2 Assets" };
        let (n, sb) = (DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD);
        let (lead, center, trail) =
            (DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_TRAILING);
        Ok(Self {
            brand: g.text_format(display, 15.0, sb, lead)?,
            caption: g.text_format(text, 12.0, n, lead)?,
            nav: g.text_format(text, 14.0, n, lead)?,
            icon: g.text_format(icons, 16.0, n, center)?,
            small_icon: g.text_format(icons, 12.0, n, center)?,
            title: g.text_format(display, 28.0, sb, lead)?,
            hint: g.text_format(text, 13.0, n, lead)?,
            row_title: g.text_format(text, 14.0, n, lead)?,
            row_desc: {
                // Até duas linhas, com quebra por palavra.
                let f = g.text_format(text, 12.0, n, lead)?;
                unsafe {
                    f.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP)?;
                    f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR)?;
                }
                f
            },
            control: g.text_format(text, 13.0, n, center)?,
            value: g.text_format(text, 13.0, n, trail)?,
            key: g.text_format(text, 13.0, sb, center)?,
        })
    }
}

// --- Estado ---------------------------------------------------------------------------------

struct Settings {
    hwnd: HWND,
    graphics: Graphics,
    _target: DesktopWindowTarget,
    sprite: SpriteVisual,
    brush: CompositionSurfaceBrush,
    surface: CompositionDrawingSurface,
    scale: f32,
    fonts: Fonts,
    accent: D2D1_COLOR_F,
    icon: Option<HICON>,
    page: Page,
    hover: Option<Hit>,
    pressed: Option<Hit>,
    /// Slider sendo arrastado.
    dragging: Option<Field>,
    /// Último slider usado: as setas do teclado o ajustam.
    focus: Option<Field>,
    hits: Vec<(D2D_RECT_F, Hit)>,
    /// Geometria dos sliders desenhados: (campo, x da trilha, largura, especificação).
    sliders: Vec<(Field, f32, f32, SliderSpec)>,
    /// Valores animados (chave → valor atual).
    anims: Vec<(u32, f32)>,
    last_frame: Instant,
    animating: bool,
    tracking_mouse: bool,
    recording: bool,
    hotkey_error: Option<String>,
    monitors: Vec<MonitorDesc>,
    autostart: bool,
    /// "Restaurar padrões" pede um segundo clique para confirmar.
    confirm_reset: bool,
}

thread_local! {
    static SETTINGS: RefCell<Option<Settings>> = const { RefCell::new(None) };
    static SETTINGS_HWND: Cell<Option<HWND>> = const { Cell::new(None) };
    static CLASS_REGISTERED: Cell<bool> = const { Cell::new(false) };
    // Gravação do atalho (gancho de teclado de baixo nível).
    static HOOK: Cell<Option<HHOOK>> = const { Cell::new(None) };
    static REC_MODS: Cell<u32> = const { Cell::new(0) };
    static REC_DONE: Cell<bool> = const { Cell::new(false) };
}

fn with_settings<R>(f: impl FnOnce(&mut Settings) -> R) -> Option<R> {
    SETTINGS.with(|cell| cell.try_borrow_mut().ok()?.as_mut().map(f))
}

// --- API ------------------------------------------------------------------------------------

/// Abre a janela (ou traz para a frente, se já estiver aberta).
pub fn open() {
    open_page(None);
}

/// Abre direto numa página (`--settings=posicao`, para testes e atalhos).
pub fn open_page(page: Option<&str>) {
    let page = page.and_then(Page::from_name);
    if let Some(hwnd) = SETTINGS_HWND.with(Cell::get) {
        unsafe {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(hwnd);
        }
        if let Some(page) = page {
            with_settings(|s| s.go_to(page));
        }
        return;
    }
    if let Err(e) = create(page.unwrap_or(Page::General)) {
        eprintln!("não foi possível abrir as configurações: {e:?}");
    }
}

pub fn close() {
    if let Some(hwnd) = SETTINGS_HWND.with(Cell::get) {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
}

/// A configuração mudou por fora (ex.: arrasto da ilha): redesenha.
pub fn refresh() {
    if let Some(hwnd) = SETTINGS_HWND.with(Cell::get) {
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_SETTINGS_REFRESH, WPARAM(0), LPARAM(0));
        }
    }
}

// --- Janela ---------------------------------------------------------------------------------

fn accent_color() -> D2D1_COLOR_F {
    // No tema escuro o Windows usa o tom claro 2 do destaque nos controles.
    UISettings::new()
        .and_then(|ui| ui.GetColorValue(UIColorType::AccentLight2))
        .map(|c| rgba(c.R, c.G, c.B, 1.0))
        .unwrap_or(rgba(0x99, 0xEB, 0xFF, 1.0))
}

fn create(page: Page) -> Result<()> {
    let (compositor, graphics) = window::graphics().ok_or_else(windows::core::Error::empty)?;
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class_name = w!("DynamicIslandSettings");
        if !CLASS_REGISTERED.with(Cell::get) {
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(wndproc),
                hInstance: instance.into(),
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                lpszClassName: class_name,
                ..Default::default()
            };
            if RegisterClassExW(&wc) == 0 {
                return Err(windows::core::Error::from_win32());
            }
            CLASS_REGISTERED.with(|c| c.set(true));
        }

        // No monitor da ilha, centralizada na área útil.
        let monitor = window::current_monitor()
            .unwrap_or_else(|| MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY));
        let (mut dpi, mut dpi_y) = (96u32, 96u32);
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y);
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
        let ex_style = WS_EX_NOREDIRECTIONBITMAP;
        let frame_size = |dpi: u32| {
            let scale = dpi.max(48) as f32 / 96.0;
            let mut frame = RECT {
                left: 0,
                top: 0,
                right: (CLIENT_W * scale).round() as i32,
                bottom: (CLIENT_H * scale).round() as i32,
            };
            let _ = AdjustWindowRectExForDpi(&mut frame, style, false, ex_style, dpi);
            (frame.right - frame.left, frame.bottom - frame.top)
        };
        let (w, h) = frame_size(dpi);
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(monitor, &mut info);
        let work = info.rcWork;
        let mut x = work.left + (work.right - work.left - w) / 2;
        let mut y = work.top + (work.bottom - work.top - h) / 2;
        // Para capturas de teste fora da tela: ISLAND_SETTINGS_AT="x,y".
        if let Some((ax, ay)) = std::env::var("ISLAND_SETTINGS_AT")
            .ok()
            .and_then(|v| v.split_once(',').map(|(a, b)| (a.trim().parse().ok(), b.trim().parse().ok())))
            .and_then(|(a, b)| Some((a?, b?)))
        {
            (x, y) = (ax, ay);
        }

        let hwnd = CreateWindowExW(
            ex_style,
            class_name,
            w!("Configurações · Dynamic Island"),
            style,
            x,
            y,
            w,
            h,
            None,
            None,
            Some(instance.into()),
            None,
        )?;
        // Nasceu num monitor com outra escala (posição forçada): usa o DPI real da janela.
        let actual = GetDpiForWindow(hwnd);
        if actual != 0 && actual != dpi {
            dpi = actual;
            let (w, h) = frame_size(dpi);
            let _ = SetWindowPos(hwnd, None, 0, 0, w, h, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
        let scale = dpi.max(48) as f32 / 96.0;

        // Barra de título escura + Mica atrás da área cliente (transparente).
        let dark = windows::core::BOOL::from(true);
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const _ as _,
            std::mem::size_of::<windows::core::BOOL>() as u32,
        );
        let backdrop = DWMSBT_MAINWINDOW;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            &backdrop as *const _ as _,
            std::mem::size_of::<DWM_SYSTEMBACKDROP_TYPE>() as u32,
        );
        let margins = MARGINS { cxLeftWidth: -1, cxRightWidth: -1, cyTopHeight: -1, cyBottomHeight: -1 };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);

        let icon = tray::create_icon(false).ok();
        if let Some(icon) = icon {
            for kind in [ICON_SMALL, ICON_BIG] {
                SendMessageW(hwnd, WM_SETICON, Some(WPARAM(kind as usize)), Some(LPARAM(icon.0 as isize)));
            }
        }

        let target = create_window_target(&compositor, hwnd)?;
        let sprite = compositor.CreateSpriteVisual()?;
        let (pw, ph) = (CLIENT_W * scale, CLIENT_H * scale);
        let surface = graphics.surface(pw, ph)?;
        let brush = compositor.CreateSurfaceBrushWithSurface(&surface)?;
        brush.SetStretch(CompositionStretch::Fill)?;
        sprite.SetBrush(&brush)?;
        sprite.SetSize(Vector2 { X: pw.round(), Y: ph.round() })?;
        target.SetRoot(&sprite)?;

        let fonts = Fonts::new(&graphics)?;
        SETTINGS.with(|cell| {
            *cell.borrow_mut() = Some(Settings {
                hwnd,
                graphics,
                _target: target,
                sprite,
                brush,
                surface,
                scale,
                fonts,
                accent: accent_color(),
                icon,
                page,
                hover: None,
                pressed: None,
                dragging: None,
                focus: None,
                hits: Vec::new(),
                sliders: Vec::new(),
                anims: Vec::new(),
                last_frame: Instant::now(),
                animating: false,
                tracking_mouse: false,
                recording: false,
                hotkey_error: None,
                monitors: window::monitors(),
                autostart: tray::autostart_enabled(),
                confirm_reset: false,
            })
        });
        SETTINGS_HWND.with(|c| c.set(Some(hwnd)));
        with_settings(|s| s.redraw());
        // Testes automatizados: mostra sem ativar (não rouba o foco de quem usa o PC).
        if std::env::var_os("ISLAND_TEST_NOACTIVATE").is_some() {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        } else {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
        }
        window::set_preview(page.previews());
    }
    Ok(())
}

/// Fim da janela: solta o gancho de teclado, devolve o atalho e libera tudo.
fn teardown() {
    let state = SETTINGS.with(|cell| cell.try_borrow_mut().ok().and_then(|mut s| s.take()));
    SETTINGS_HWND.with(|c| c.set(None));
    unhook_keyboard();
    window::set_preview(false);
    if let Some(state) = state {
        if state.recording {
            window::suspend_hotkey(false);
        }
        if let Some(icon) = state.icon {
            unsafe {
                let _ = DestroyIcon(icon);
            }
        }
        // Solta superfície e visuals primeiro; depois o device devolve a memória.
        let graphics = state.graphics.clone();
        drop(state);
        graphics.trim();
    }
}

// --- Desenho --------------------------------------------------------------------------------

fn white(a: f32) -> D2D1_COLOR_F {
    rgba(255, 255, 255, a)
}

fn with_alpha(c: D2D1_COLOR_F, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { a: c.a * a, ..c }
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn lerp_color(a: D2D1_COLOR_F, b: D2D1_COLOR_F, t: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r: lerp(a.r, b.r, t), g: lerp(a.g, b.g, t), b: lerp(a.b, b.b, t), a: lerp(a.a, b.a, t) }
}

fn contains(r: &D2D_RECT_F, x: f32, y: f32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

/// Primitivas com um pincel reaproveitado.
struct Painter<'a> {
    dc: &'a ID2D1DeviceContext,
    brush: ID2D1SolidColorBrush,
}

impl Painter<'_> {
    fn fill(&self, r: D2D_RECT_F, radius: f32, color: D2D1_COLOR_F) {
        unsafe {
            self.brush.SetColor(&color);
            self.dc.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: radius, radiusY: radius }, &self.brush);
        }
    }

    fn stroke(&self, r: D2D_RECT_F, radius: f32, color: D2D1_COLOR_F, width: f32) {
        let half = width / 2.0;
        let r = D2D_RECT_F { left: r.left + half, top: r.top + half, right: r.right - half, bottom: r.bottom - half };
        unsafe {
            self.brush.SetColor(&color);
            self.dc.DrawRoundedRectangle(
                &D2D1_ROUNDED_RECT { rect: r, radiusX: radius, radiusY: radius },
                &self.brush,
                width,
                None,
            );
        }
    }

    fn circle(&self, cx: f32, cy: f32, radius: f32, color: D2D1_COLOR_F) {
        unsafe {
            self.brush.SetColor(&color);
            self.dc.FillEllipse(
                &D2D1_ELLIPSE { point: Vector2 { X: cx, Y: cy }, radiusX: radius, radiusY: radius },
                &self.brush,
            );
        }
    }

    fn text(&self, format: &IDWriteTextFormat, text: &str, r: D2D_RECT_F, color: D2D1_COLOR_F) {
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            self.brush.SetColor(&color);
            self.dc.DrawText(&wide, format, &r, &self.brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
        }
    }
}

// Chaves das animações.
const KEY_NAV: u32 = 1;
const KEY_NAV_HOVER: u32 = 100;
const KEY_TOGGLE: u32 = 200;
const KEY_SEGMENT: u32 = 300;
const KEY_THUMB: u32 = 400;
const KEY_HOVER: u32 = 500;
const KEY_RECORD: u32 = 600;

fn ms_label(ms: f32, zero: &str) -> String {
    if ms < 1.0 {
        zero.to_string()
    } else if ms >= 1000.0 {
        format!("{:.2} s", ms / 1000.0).replace('.', ",")
    } else {
        format!("{} ms", ms.round())
    }
}

impl Settings {
    fn go_to(&mut self, page: Page) {
        if self.page == page {
            return;
        }
        if self.recording {
            self.stop_recording(true);
        }
        self.page = page;
        self.focus = None;
        self.confirm_reset = false;
        window::set_preview(page.previews());
        self.redraw();
    }

    fn redraw(&mut self) {
        let (graphics, surface, scale) = (self.graphics.clone(), self.surface.clone(), self.scale);
        self.animating = false;
        let result = graphics.draw(&surface, scale, |dc, _, _| self.paint(dc));
        if let Err(e) = result {
            eprintln!("erro ao desenhar as configurações: {e:?}");
        }
        unsafe {
            if self.animating {
                SetTimer(Some(self.hwnd), TIMER_FRAME, 16, None);
            } else {
                let _ = KillTimer(Some(self.hwnd), TIMER_FRAME);
            }
        }
    }

    /// Valor animado que persegue `target` (suavização exponencial, quadro a quadro).
    fn anim(&mut self, key: u32, target: f32, dt: f32) -> f32 {
        let Some(slot) = self.anims.iter_mut().find(|(k, _)| *k == key) else {
            self.anims.push((key, target));
            return target;
        };
        let Some(factor) = animation_factor() else {
            slot.1 = target;
            return target;
        };
        let tau = 0.06 * factor;
        slot.1 += (target - slot.1) * (1.0 - (-dt / tau).exp());
        if (target - slot.1).abs() < 0.002 {
            slot.1 = target;
        } else {
            self.animating = true;
        }
        slot.1
    }

    fn hovered(&self, hit: Hit) -> bool {
        self.hover == Some(hit)
    }

    fn paint(&mut self, dc: &ID2D1DeviceContext) -> Result<()> {
        let config = window::config().unwrap_or_default();
        let now = Instant::now();
        // Limita o passo: depois de um tempo parado, a animação começa do valor anterior.
        let dt = (now - self.last_frame).as_secs_f32().min(1.0 / 30.0);
        self.last_frame = now;
        self.hits.clear();
        self.sliders.clear();

        let brush = unsafe { dc.CreateSolidColorBrush(&white(0.0), None)? };
        let p = Painter { dc, brush };

        // Barra lateral: um pouco mais escura que o conteúdo.
        p.fill(rect(0.0, 0.0, SIDEBAR_W, CLIENT_H), 0.0, rgba(0, 0, 0, 0.12));
        p.text(&self.fonts.brand, "Dynamic Island", rect(26.0, 26.0, 190.0, 22.0), white(1.0));
        p.text(&self.fonts.caption, "Configurações", rect(26.0, 48.0, 190.0, 18.0), white(0.6));

        let selected = self.anim(KEY_NAV, self.page.index() as f32, dt);
        for (i, page) in Page::ALL.iter().copied().enumerate() {
            let r = rect(12.0, NAV_Y + i as f32 * (NAV_H + NAV_GAP), SIDEBAR_W - 24.0, NAV_H);
            let hover = self.anim(KEY_NAV_HOVER + i as u32, self.hovered(Hit::Nav(page)) as u8 as f32, dt);
            let active = page == self.page;
            let bg = if active { 0.075 } else { 0.045 * hover };
            if bg > 0.0 {
                p.fill(r, 6.0, white(bg));
            }
            let fg = if active { 1.0 } else { 0.82 };
            p.text(&self.fonts.icon, page.glyph(), rect(r.left + 10.0, r.top, 26.0, NAV_H), white(fg));
            p.text(&self.fonts.nav, page.nav(), rect(r.left + 46.0, r.top, 160.0, NAV_H), white(fg));
            self.hits.push((r, Hit::Nav(page)));
        }
        // Indicador do item ativo (desliza entre os itens).
        let bar_y = NAV_Y + selected * (NAV_H + NAV_GAP) + (NAV_H - 16.0) / 2.0;
        p.fill(rect(12.0, bar_y, 3.0, 16.0), 1.5, self.accent);

        // Conteúdo.
        p.text(&self.fonts.title, self.page.title(), rect(CONTENT_X, 26.0, CONTENT_W, 42.0), white(1.0));
        if let Some(hint) = self.page.hint() {
            p.text(&self.fonts.hint, hint, rect(CONTENT_X + 2.0, 70.0, CONTENT_W, 20.0), white(0.62));
        }
        let rows = self.rows(&config);
        let mut y = if self.page.hint().is_some() { ROWS_Y } else { ROWS_Y - 14.0 };
        for row in &rows {
            self.paint_row(&p, row, y, dt);
            y += ROW_H + ROW_GAP;
        }
        Ok(())
    }

    fn paint_row(&mut self, p: &Painter, row: &Row, y: f32, dt: f32) {
        let card = rect(CONTENT_X, y, CONTENT_W, ROW_H);
        let enabled = row.enabled;
        let dim = if enabled { 1.0 } else { 0.38 };
        let row_hover = enabled
            && matches!(row.control, Control::Toggle(_))
            && self.hovered(Hit::Toggle(row.field));
        let hover = self.anim(KEY_HOVER + row.field as u32, row_hover as u8 as f32, dt);
        p.fill(card, 7.0, white(0.05 + 0.025 * hover));
        p.stroke(card, 7.0, white(0.055), 1.0);

        // O texto usa o espaço que o controle deixa livre à direita.
        let text_w = (CONTENT_W - ROW_PAD * 2.0 - self.control_width(row) - 24.0).max(180.0);
        p.text(&self.fonts.row_title, row.title, rect(CONTENT_X + ROW_PAD, y + 12.0, text_w, 22.0), white(dim));
        let desc_color = if row.warn { rgba(0xFF, 0x99, 0xA4, 1.0) } else { white(0.62 * dim) };
        p.text(&self.fonts.row_desc, &row.desc, rect(CONTENT_X + ROW_PAD, y + 35.0, text_w, 32.0), desc_color);

        let x1 = CONTENT_X + CONTENT_W - ROW_PAD;
        let cy = y + ROW_H / 2.0;
        match &row.control {
            Control::Toggle(on) => {
                self.paint_toggle(p, row.field, *on, x1, cy, dim, dt);
                if enabled {
                    self.hits.push((card, Hit::Toggle(row.field)));
                }
            }
            Control::Slider(spec) => self.paint_slider(p, row.field, *spec, x1, cy, dim, enabled, dt),
            Control::Segments(options, selected) => {
                self.paint_segments(p, row.field, options, *selected, x1, cy, dim, enabled, dt)
            }
            Control::Cycle(text) => self.paint_cycle(p, row.field, text, x1, cy, dim, enabled),
            Control::Button(label) => {
                let label = if row.field == Field::Reset && self.confirm_reset { "Confirmar?" } else { label };
                self.paint_button(p, Hit::Button(row.field), label, x1, cy, enabled);
            }
            Control::Hotkey => self.paint_hotkey(p, x1, cy, dt),
        }
    }

    /// Largura (DIPs) que o controle da linha ocupa à direita.
    fn control_width(&self, row: &Row) -> f32 {
        let measure = |text: &str| self.graphics.measure(&self.fonts.control, text);
        match &row.control {
            Control::Toggle(_) => TOGGLE_W + 12.0 + measure("Desligado"),
            Control::Slider(_) => SLIDER_W + VALUE_W + 16.0,
            Control::Segments(options, _) => options.iter().map(|o| (measure(o) + 28.0).ceil()).sum::<f32>() + 6.0,
            Control::Cycle(_) => 280.0,
            Control::Button(label) => (measure(label) + 32.0).max(88.0),
            Control::Hotkey => 300.0,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_toggle(&mut self, p: &Painter, field: Field, on: bool, x1: f32, cy: f32, dim: f32, dt: f32) {
        let t = self.anim(KEY_TOGGLE + field as u32, on as u8 as f32, dt);
        let r = rect(x1 - TOGGLE_W, cy - TOGGLE_H / 2.0, TOGGLE_W, TOGGLE_H);
        p.fill(r, TOGGLE_H / 2.0, with_alpha(self.accent, t * dim));
        if t < 1.0 {
            p.stroke(r, TOGGLE_H / 2.0, white(0.62 * (1.0 - t) * dim), 1.0);
        }
        let hover = self.hovered(Hit::Toggle(field));
        let knob = lerp(6.0, 7.0, t) + if hover { 1.0 } else { 0.0 };
        let kx = r.left + 10.0 + t * (TOGGLE_W - 20.0);
        let knob_color = lerp_color(white(0.8), rgba(0, 0, 0, 0.86), t);
        p.circle(kx, cy, knob, with_alpha(knob_color, dim));
        let label = if on { "Ligado" } else { "Desligado" };
        p.text(&self.fonts.value, label, rect(r.left - 112.0, cy - 10.0, 100.0, 20.0), white(0.82 * dim));
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_slider(&mut self, p: &Painter, field: Field, spec: SliderSpec, x1: f32, cy: f32, dim: f32, enabled: bool, dt: f32) {
        let tx = x1 - SLIDER_W;
        let frac = ((spec.value - spec.min) / (spec.max - spec.min)).clamp(0.0, 1.0);
        let label = slider_label(field, spec.value);
        p.text(&self.fonts.value, &label, rect(tx - VALUE_W - 16.0, cy - 10.0, VALUE_W, 20.0), white(0.82 * dim));
        p.fill(rect(tx, cy - 2.0, SLIDER_W, 4.0), 2.0, white(0.33 * dim));
        p.fill(rect(tx, cy - 2.0, SLIDER_W * frac, 4.0), 2.0, with_alpha(self.accent, dim));
        let thumb_x = tx + SLIDER_W * frac;
        let target = if self.dragging == Some(field) {
            0.8
        } else if self.hovered(Hit::Slider(field)) {
            1.25
        } else {
            1.0
        };
        let grow = self.anim(KEY_THUMB + field as u32, target, dt);
        p.circle(thumb_x, cy, 10.0, with_alpha(rgba(0x45, 0x45, 0x45, 1.0), dim.max(0.6)));
        p.circle(thumb_x, cy, 10.0 - 0.5, with_alpha(rgba(0x45, 0x45, 0x45, 1.0), dim.max(0.6)));
        p.circle(thumb_x, cy, 5.0 * grow, with_alpha(self.accent, dim));
        if self.focus == Some(field) && enabled {
            p.stroke(rect(tx - 16.0, cy - 16.0, SLIDER_W + 32.0, 32.0), 6.0, white(0.14), 1.0);
        }
        if enabled {
            self.hits.push((rect(tx - 12.0, cy - 16.0, SLIDER_W + 24.0, 32.0), Hit::Slider(field)));
            self.sliders.push((field, tx, SLIDER_W, spec));
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_segments(
        &mut self,
        p: &Painter,
        field: Field,
        options: &[&'static str],
        selected: usize,
        x1: f32,
        cy: f32,
        dim: f32,
        enabled: bool,
        dt: f32,
    ) {
        let widths: Vec<f32> =
            options.iter().map(|o| (self.graphics.measure(&self.fonts.control, o) + 28.0).ceil()).collect();
        let total: f32 = widths.iter().sum::<f32>() + 6.0;
        let r = rect(x1 - total, cy - CONTROL_H / 2.0, total, CONTROL_H);
        p.fill(r, 7.0, white(0.055 * dim));
        p.stroke(r, 7.0, white(0.07 * dim), 1.0);
        let lefts: Vec<f32> = widths
            .iter()
            .scan(r.left + 3.0, |x, w| {
                let left = *x;
                *x += w;
                Some(left)
            })
            .collect();
        // Destaque deslizante entre o segmento anterior e o novo.
        let pos = self.anim(KEY_SEGMENT + field as u32, selected as f32, dt).clamp(0.0, (options.len() - 1) as f32);
        let i0 = pos.floor() as usize;
        let i1 = (i0 + 1).min(options.len() - 1);
        let f = pos - i0 as f32;
        let hx = lerp(lefts[i0], lefts[i1], f);
        let hw = lerp(widths[i0], widths[i1], f);
        for i in 0..options.len() {
            let seg = rect(lefts[i], r.top + 3.0, widths[i], CONTROL_H - 6.0);
            let hit = Hit::Segment(field, i);
            if enabled && i != selected && self.hovered(hit) {
                p.fill(seg, 5.0, white(0.05));
            }
            if enabled {
                self.hits.push((seg, hit));
            }
        }
        p.fill(rect(hx, r.top + 3.0, hw, CONTROL_H - 6.0), 5.0, white(0.13 * dim));
        p.fill(rect(hx + hw / 2.0 - 8.0, r.bottom - 5.0, 16.0, 2.5), 1.25, with_alpha(self.accent, dim));
        for (i, option) in options.iter().enumerate() {
            let seg = rect(lefts[i], r.top + 3.0, widths[i], CONTROL_H - 6.0);
            let color = if i == selected { white(dim) } else { white(0.7 * dim) };
            p.text(&self.fonts.control, option, seg, color);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_cycle(&mut self, p: &Painter, field: Field, text: &str, x1: f32, cy: f32, dim: f32, enabled: bool) {
        let width = 280.0;
        let r = rect(x1 - width, cy - CONTROL_H / 2.0, width, CONTROL_H);
        p.fill(r, 7.0, white(0.055 * dim));
        p.stroke(r, 7.0, white(0.07 * dim), 1.0);
        let left = rect(r.left, r.top, 40.0, CONTROL_H);
        let right = rect(r.right - 40.0, r.top, 40.0, CONTROL_H);
        for (area, dir, glyph) in [(left, -1, GLYPH_CHEVRON_LEFT), (right, 1, GLYPH_CHEVRON_RIGHT)] {
            let hit = Hit::Cycle(field, dir);
            if enabled && self.hovered(hit) {
                p.fill(rect(area.left + 3.0, area.top + 3.0, 34.0, CONTROL_H - 6.0), 5.0, white(0.07));
            }
            p.text(&self.fonts.small_icon, glyph, area, white(0.85 * dim));
            if enabled {
                self.hits.push((area, hit));
            }
        }
        p.text(&self.fonts.control, text, rect(r.left + 40.0, r.top, width - 80.0, CONTROL_H), white(dim));
        // O centro também avança (área grande de clique).
        if enabled {
            self.hits.push((rect(r.left + 40.0, r.top, width - 80.0, CONTROL_H), Hit::Cycle(field, 1)));
        }
    }

    /// Botão alinhado à direita em `x1`. Retorna a borda esquerda.
    fn paint_button(&mut self, p: &Painter, hit: Hit, label: &str, x1: f32, cy: f32, enabled: bool) -> f32 {
        let width = (self.graphics.measure(&self.fonts.control, label) + 32.0).ceil().max(88.0);
        let r = rect(x1 - width, cy - CONTROL_H / 2.0, width, CONTROL_H);
        let pressed = self.pressed == Some(hit) && self.hovered(hit);
        let bg = if !enabled {
            0.03
        } else if pressed {
            0.045
        } else if self.hovered(hit) {
            0.1
        } else {
            0.075
        };
        p.fill(r, 6.0, white(bg));
        p.stroke(r, 6.0, white(0.08), 1.0);
        p.text(&self.fonts.control, label, r, white(if enabled { 1.0 } else { 0.4 }));
        if enabled {
            self.hits.push((r, hit));
        }
        r.left
    }

    fn paint_hotkey(&mut self, p: &Painter, x1: f32, cy: f32, dt: f32) {
        let current = window::config().and_then(|c| c.toggle_hotkey);
        let mut left = if self.recording {
            self.paint_button(p, Hit::HotkeyChange, "Cancelar", x1, cy, true)
        } else {
            let change = self.paint_button(p, Hit::HotkeyChange, "Alterar", x1, cy, true);
            if current.is_some() {
                self.paint_button(p, Hit::HotkeyClear, "Remover", change - 8.0, cy, true)
            } else {
                change
            }
        };
        left -= 16.0;
        if self.recording {
            // Caixa pulsando enquanto espera as teclas.
            let phase = self.anim(KEY_RECORD, 1.0, dt);
            let text = "Pressione as teclas…";
            let width = self.graphics.measure(&self.fonts.control, text) + 32.0;
            let r = rect(left - width, cy - 15.0, width, 30.0);
            p.fill(r, 6.0, with_alpha(self.accent, 0.12 * phase));
            p.stroke(r, 6.0, with_alpha(self.accent, phase), 1.5);
            p.text(&self.fonts.control, text, r, white(1.0));
            return;
        }
        self.anims.retain(|(k, _)| *k != KEY_RECORD);
        match current {
            Some(hotkey) => {
                // Teclas como "keycaps", da direita para a esquerda.
                for part in hotkey.parts().iter().rev() {
                    let width = (self.graphics.measure(&self.fonts.key, part) + 22.0).ceil().max(34.0);
                    let r = rect(left - width, cy - 15.0, width, 30.0);
                    p.fill(r, 6.0, self.accent);
                    p.text(&self.fonts.key, part, r, rgba(0, 0, 0, 0.9));
                    left = r.left - 6.0;
                }
            }
            None => {
                p.text(&self.fonts.value, "Nenhum", rect(left - 120.0, cy - 10.0, 120.0, 20.0), white(0.62));
            }
        }
    }

    // --- Linhas de cada página --------------------------------------------------------------

    fn rows(&self, c: &Config) -> Vec<Row> {
        let row = |field, title, desc: &str, control| Row {
            field,
            title,
            desc: desc.to_string(),
            warn: false,
            control,
            enabled: true,
        };
        let slider = |value: f32, min: f32, max: f32, step: f32| Control::Slider(SliderSpec { value, min, max, step });
        let segments = |labels: Vec<&'static str>, selected: usize| Control::Segments(labels, selected);
        match self.page {
            Page::General => vec![
                row(Field::Autostart, "Iniciar com o Windows", "Abre a ilha automaticamente quando você entra no Windows.", Control::Toggle(self.autostart)),
                row(Field::HideFullscreen, "Esconder em tela cheia", "Some durante vídeos, jogos e apresentações em tela cheia.", Control::Toggle(c.hide_in_fullscreen)),
                row(Field::OpenFolder, "Arquivo de configurações", "%APPDATA%\\dynamic-island\\config.toml — dá para editar à mão.", Control::Button("Abrir pasta")),
                row(Field::Reset, "Restaurar padrões", "Volta todas as opções ao padrão (exceto iniciar com o Windows).", Control::Button("Restaurar")),
            ],
            Page::Reveal => {
                let reveal = c.reveal_on_hover;
                vec![
                    row(Field::RevealOnHover, "Aparecer ao encostar o mouse no topo", "Leve o mouse até a borda de cima da tela.", Control::Toggle(reveal)),
                    Row {
                        enabled: reveal,
                        ..row(Field::RevealDelay, "Atraso para aparecer", "Quanto tempo o mouse precisa ficar no topo.", slider(c.reveal_delay_ms as f32, 0.0, REVEAL_DELAY_MAX as f32, 50.0))
                    },
                    Row {
                        enabled: reveal,
                        ..row(Field::TriggerZone, "Área de ativação", "Onde, no topo, encostar o mouse faz a ilha aparecer.", segments(TriggerZone::ALL.iter().map(|z| z.label()).collect(), c.trigger_zone.index()))
                    },
                    Row {
                        enabled: reveal && c.trigger_zone == TriggerZone::Custom,
                        ..row(Field::TriggerWidth, "Largura da área", "Largura da área personalizada, centrada na ilha.", slider(c.trigger_width as f32, 200.0, 2400.0, 20.0))
                    },
                    row(Field::HideDelay, "Atraso para esconder", "Quanto tempo depois de o mouse sair da ilha.", slider(c.hide_delay_ms as f32, 0.0, HIDE_DELAY_MAX as f32, 50.0)),
                ]
            }
            Page::Behavior => vec![
                row(Field::ExpandOnHover, "Expandir ao parar o mouse em cima", "Desligado, a ilha expande com um clique ou pelo atalho.", Control::Toggle(c.expand_on_hover)),
                Row {
                    enabled: c.expand_on_hover,
                    ..row(Field::ExpandDelay, "Atraso para expandir", "Tempo com o mouse parado sobre a ilha.", slider(c.expand_delay_ms as f32, 0.0, EXPAND_DELAY_MAX as f32, 50.0))
                },
                row(Field::CompactClick, "Clique na ilha compacta", "O que um clique faz com a ilha fechada.", segments(CompactClick::ALL.iter().map(|o| o.label()).collect(), c.compact_click.index())),
                row(Field::AlwaysVisible, "Sempre visível", "A ilha compacta fica sempre à vista, sem precisar do mouse.", Control::Toggle(c.always_visible)),
                row(Field::VisibleWhilePlaying, "Visível enquanto toca mídia", "Fica à vista enquanto uma música ou um vídeo estiver tocando.", Control::Toggle(c.visible_while_playing)),
            ],
            Page::Shortcut => {
                let (desc, warn) = if self.recording {
                    ("Pressione a combinação. Esc cancela.".to_string(), false)
                } else if let Some(error) = &self.hotkey_error {
                    (error.clone(), true)
                } else if !window::hotkey_registered() {
                    ("Outro programa já usa esta combinação: escolha outra.".to_string(), true)
                } else {
                    ("Abre e fecha a ilha de qualquer lugar.".to_string(), false)
                };
                let has_hotkey = c.toggle_hotkey.is_some();
                vec![
                    Row { field: Field::Hotkey, title: "Atalho", desc, warn, control: Control::Hotkey, enabled: true },
                    Row {
                        enabled: has_hotkey,
                        ..row(Field::HotkeyAction, "Com a ilha aberta, o atalho", "Alternar: abre e fecha. Só abrir: nunca fecha a ilha.", segments(HotkeyAction::ALL.iter().map(|a| a.label()).collect(), c.hotkey_action.index()))
                    },
                    Row {
                        enabled: has_hotkey,
                        ..row(Field::HotkeyOpens, "Abrir a ilha", "Como a ilha aparece pelo atalho.", segments(OpenTarget::ALL.iter().map(|o| o.label()).collect(), c.hotkey_opens.index()))
                    },
                    Row {
                        enabled: has_hotkey,
                        ..row(Field::AutoClose, "Fechar sozinha", "Se o mouse não passar por ela (também fecha ao trocar de app).", slider(c.hotkey_auto_close_s as f32, 0.0, AUTO_CLOSE_MAX as f32, 1.0))
                    },
                ]
            }
            Page::Position => vec![
                row(Field::Monitor, "Monitor", "Em qual tela a ilha fica.", Control::Cycle(self.monitor_label(&c.monitor))),
                row(Field::Position, "Posição horizontal", "0% = esquerda, 100% = direita. Use as setas para ajuste fino.", slider(c.position * 100.0, 0.0, 100.0, 0.5)),
                row(Field::Center, "Centralizar", "Volta a ilha para o meio da tela.", Control::Button("Centralizar")),
            ],
            Page::Appearance => vec![
                row(Field::Size, "Tamanho", "Escala da ilha, além da escala do Windows.", slider(c.size * 100.0, SIZE_RANGE.0 * 100.0, SIZE_RANGE.1 * 100.0, 5.0)),
                row(Field::Opacity, "Opacidade", "Quanto o preto da ilha cobre o que está atrás.", slider(c.opacity * 100.0, OPACITY_RANGE.0 * 100.0, OPACITY_RANGE.1 * 100.0, 1.0)),
                row(Field::Blur, "Desfocar o fundo", "Blur do que está atrás. Combine com uma opacidade menor.", Control::Toggle(c.blur)),
                row(Field::Animation, "Animações", "Velocidade das transições da ilha.", segments(AnimationSpeed::ALL.iter().map(|a| a.label()).collect(), c.animation.index())),
            ],
        }
    }

    // --- Monitores --------------------------------------------------------------------------

    fn monitor_options(&self) -> Vec<MonitorChoice> {
        let mut options = vec![MonitorChoice::Primary, MonitorChoice::Mouse];
        options.extend(self.monitors.iter().map(|m| MonitorChoice::Device(m.device.clone())));
        options
    }

    fn monitor_label(&self, choice: &MonitorChoice) -> String {
        match choice {
            MonitorChoice::Primary => "Principal".to_string(),
            MonitorChoice::Mouse => "Seguir o mouse".to_string(),
            MonitorChoice::Device(name) => match self.monitors.iter().position(|m| m.device.eq_ignore_ascii_case(name)) {
                Some(i) => {
                    let m = &self.monitors[i];
                    let (w, h) = (m.rect.right - m.rect.left, m.rect.bottom - m.rect.top);
                    let primary = if m.primary { " · principal" } else { "" };
                    format!("Tela {} · {w}×{h}{primary}", i + 1)
                }
                None => "Desconectada (usando a principal)".to_string(),
            },
        }
    }

    // --- Ações ------------------------------------------------------------------------------

    fn activate(&mut self, hit: Hit) {
        match hit {
            Hit::Nav(page) => self.go_to(page),
            Hit::Toggle(field) => self.toggle(field),
            Hit::Segment(field, index) => self.choose(field, index),
            Hit::Cycle(Field::Monitor, dir) => {
                self.monitors = window::monitors();
                let options = self.monitor_options();
                let current = window::config().map(|c| c.monitor).unwrap_or(MonitorChoice::Primary);
                let i = options.iter().position(|o| *o == current).unwrap_or(0) as i32;
                let next = options[(i + dir).rem_euclid(options.len() as i32) as usize].clone();
                window::update_config(|c| c.monitor = next);
            }
            Hit::Cycle(..) => {}
            Hit::Button(Field::OpenFolder) => open_config_folder(),
            Hit::Button(Field::Reset) => {
                if self.confirm_reset {
                    self.confirm_reset = false;
                    self.hotkey_error = None;
                    let defaults = Config::default();
                    window::try_set_hotkey(defaults.toggle_hotkey);
                    window::update_config(|c| *c = Config { toggle_hotkey: c.toggle_hotkey, ..defaults });
                } else {
                    self.confirm_reset = true;
                    unsafe {
                        SetTimer(Some(self.hwnd), TIMER_RESET_CONFIRM, 3000, None);
                    }
                }
            }
            Hit::Button(Field::Center) => window::update_config(|c| c.position = 0.5),
            Hit::Button(_) => {}
            Hit::HotkeyChange => {
                if self.recording {
                    self.stop_recording(true);
                } else {
                    self.start_recording();
                }
            }
            Hit::HotkeyClear => {
                self.hotkey_error = None;
                window::try_set_hotkey(None);
            }
            Hit::Slider(_) => {}
        }
        self.redraw();
    }

    fn toggle(&mut self, field: Field) {
        match field {
            Field::Autostart => {
                tray::set_autostart(!self.autostart);
                self.autostart = tray::autostart_enabled();
            }
            Field::HideFullscreen => window::update_config(|c| c.hide_in_fullscreen = !c.hide_in_fullscreen),
            Field::RevealOnHover => window::update_config(|c| c.reveal_on_hover = !c.reveal_on_hover),
            Field::ExpandOnHover => window::update_config(|c| c.expand_on_hover = !c.expand_on_hover),
            Field::AlwaysVisible => window::update_config(|c| c.always_visible = !c.always_visible),
            Field::VisibleWhilePlaying => window::update_config(|c| c.visible_while_playing = !c.visible_while_playing),
            Field::Blur => window::update_config(|c| {
                c.blur = !c.blur;
                // Com o preto opaco o blur não apareceria.
                if c.blur && c.opacity > 0.95 {
                    c.opacity = 0.85;
                }
            }),
            _ => {}
        }
    }

    fn choose(&mut self, field: Field, index: usize) {
        match field {
            Field::TriggerZone => {
                let zone = TriggerZone::ALL[index.min(TriggerZone::ALL.len() - 1)];
                window::update_config(|c| c.trigger_zone = zone);
            }
            Field::CompactClick => {
                let click = CompactClick::ALL[index.min(CompactClick::ALL.len() - 1)];
                window::update_config(|c| c.compact_click = click);
            }
            Field::HotkeyAction => {
                let action = HotkeyAction::ALL[index.min(HotkeyAction::ALL.len() - 1)];
                window::update_config(|c| c.hotkey_action = action);
            }
            Field::HotkeyOpens => {
                let target = OpenTarget::ALL[index.min(OpenTarget::ALL.len() - 1)];
                window::update_config(|c| c.hotkey_opens = target);
            }
            Field::Animation => {
                let speed = AnimationSpeed::ALL[index.min(AnimationSpeed::ALL.len() - 1)];
                window::update_config(|c| c.animation = speed);
            }
            _ => {}
        }
    }

    fn set_slider(&mut self, field: Field, value: f32) {
        let ms = value.round().max(0.0) as u32;
        match field {
            Field::RevealDelay => window::update_config(|c| c.reveal_delay_ms = ms),
            Field::HideDelay => window::update_config(|c| c.hide_delay_ms = ms),
            Field::ExpandDelay => window::update_config(|c| c.expand_delay_ms = ms),
            Field::TriggerWidth => window::update_config(|c| c.trigger_width = ms),
            Field::AutoClose => window::update_config(|c| c.hotkey_auto_close_s = ms),
            Field::Position => window::update_config(|c| c.position = value / 100.0),
            Field::Size => window::update_config(|c| c.size = value / 100.0),
            Field::Opacity => window::update_config(|c| c.opacity = value / 100.0),
            _ => {}
        }
    }

    fn slider_from_x(&mut self, field: Field, x: f32) {
        let Some(&(_, tx, width, spec)) = self.sliders.iter().find(|(f, ..)| *f == field) else { return };
        let frac = ((x - tx) / width).clamp(0.0, 1.0);
        let raw = spec.min + frac * (spec.max - spec.min);
        let value = ((raw - spec.min) / spec.step).round() * spec.step + spec.min;
        self.set_slider(field, value.clamp(spec.min, spec.max));
        self.redraw();
    }

    /// Setas do teclado no último slider usado.
    fn nudge(&mut self, steps: f32) {
        let Some(field) = self.focus else { return };
        let Some(&(_, _, _, spec)) = self.sliders.iter().find(|(f, ..)| *f == field) else { return };
        let value = (spec.value + steps * spec.step).clamp(spec.min, spec.max);
        self.set_slider(field, value);
        self.redraw();
    }

    // --- Gravação do atalho -----------------------------------------------------------------

    fn start_recording(&mut self) {
        // Sem isto, pressionar o atalho atual o dispararia em vez de gravá-lo.
        window::suspend_hotkey(true);
        REC_MODS.with(|m| m.set(0));
        REC_DONE.with(|d| d.set(false));
        let hook = unsafe {
            SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook), GetModuleHandleW(None).ok().map(|m| m.into()), 0)
        };
        match hook {
            Ok(hook) => {
                HOOK.with(|h| h.set(Some(hook)));
                self.recording = true;
                self.hotkey_error = None;
            }
            Err(_) => {
                window::suspend_hotkey(false);
                self.hotkey_error = Some("Não foi possível gravar o teclado agora.".to_string());
            }
        }
    }

    /// Para de gravar. `cancel`: devolve o atalho anterior.
    fn stop_recording(&mut self, cancel: bool) {
        if !self.recording {
            return;
        }
        self.recording = false;
        // Com teclas ainda pressionadas, o gancho continua engolindo as soltas (senão o Win
        // solto sozinho abriria o menu Iniciar) e se desliga sozinho depois.
        if REC_MODS.with(Cell::get) == 0 {
            unhook_keyboard();
        } else {
            REC_DONE.with(|d| d.set(true));
        }
        if cancel {
            window::suspend_hotkey(false);
        }
    }

    fn on_recorded(&mut self, mods: u32, vk: u16) {
        if !self.recording {
            return;
        }
        let key = VIRTUAL_KEY(vk);
        if key == VK_ESCAPE && mods == 0 {
            self.stop_recording(true);
            return;
        }
        if mods & (REC_CTRL | REC_ALT | REC_WIN) == 0 {
            // Sem modificador (ou só Shift) atrapalharia a digitação: continua gravando.
            self.hotkey_error = Some("Inclua Ctrl, Alt ou Win na combinação.".to_string());
            REC_DONE.with(|d| d.set(false));
            return;
        }
        let mut modifiers = HOT_KEY_MODIFIERS(0);
        for (bit, flag) in [(REC_CTRL, MOD_CONTROL), (REC_ALT, MOD_ALT), (REC_SHIFT, MOD_SHIFT), (REC_WIN, MOD_WIN)] {
            if mods & bit != 0 {
                modifiers |= flag;
            }
        }
        let hotkey = Hotkey { modifiers, key };
        self.stop_recording(false);
        self.hotkey_error = if window::try_set_hotkey(Some(hotkey)) {
            None
        } else {
            Some(format!("{hotkey} já é usado pelo Windows ou por outro programa. Tente outra."))
        };
    }

    fn set_scale(&mut self, scale: f32) {
        self.scale = scale;
        let (pw, ph) = (CLIENT_W * scale, CLIENT_H * scale);
        if let Ok(surface) = self.graphics.surface(pw, ph) {
            let _ = self.brush.SetSurface(&surface);
            self.surface = surface;
        }
        let _ = self.sprite.SetSize(Vector2 { X: pw.round(), Y: ph.round() });
        self.redraw();
    }
}

fn slider_label(field: Field, value: f32) -> String {
    match field {
        Field::RevealDelay => ms_label(value, "Imediato"),
        Field::HideDelay | Field::ExpandDelay => ms_label(value, "Imediato"),
        Field::TriggerWidth => format!("{} px", value.round()),
        Field::AutoClose if value < 0.5 => "Nunca".to_string(),
        Field::AutoClose => format!("{} s", value.round()),
        Field::Position => format!("{value:.1}%").replace('.', ","),
        _ => format!("{}%", value.round()),
    }
}

fn open_config_folder() {
    let Some(path) = Config::path() else { return };
    let Some(dir) = path.parent() else { return };
    let _ = std::fs::create_dir_all(dir);
    if !path.exists() {
        if let Some(config) = window::config() {
            let _ = config.save();
        }
    }
    unsafe {
        ShellExecuteW(None, w!("open"), &HSTRING::from(dir.as_os_str()), None, None, SW_SHOWNORMAL);
    }
}

// --- Gancho de teclado (só enquanto grava o atalho) -----------------------------------------

const REC_CTRL: u32 = 1;
const REC_ALT: u32 = 2;
const REC_SHIFT: u32 = 4;
const REC_WIN: u32 = 8;

fn unhook_keyboard() {
    if let Some(hook) = HOOK.with(|h| h.take()) {
        unsafe {
            let _ = UnhookWindowsHookEx(hook);
        }
    }
    REC_MODS.with(|m| m.set(0));
}

/// Engole todas as teclas enquanto grava: assim o Win não abre o menu Iniciar e a
/// combinação não chega a outros apps. A primeira tecla que não é modificadora fecha a
/// combinação e é postada para a janela.
unsafe extern "system" fn keyboard_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code != HC_ACTION as i32 {
        return unsafe { CallNextHookEx(None, code, wparam, lparam) };
    }
    let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
    let vk = VIRTUAL_KEY(info.vkCode as u16);
    let down = matches!(wparam.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
    let bit = match vk {
        VK_LCONTROL | VK_RCONTROL | VK_CONTROL => REC_CTRL,
        VK_LMENU | VK_RMENU | VK_MENU => REC_ALT,
        VK_LSHIFT | VK_RSHIFT | VK_SHIFT => REC_SHIFT,
        VK_LWIN | VK_RWIN => REC_WIN,
        _ => 0,
    };
    let mods = REC_MODS.with(Cell::get);
    if bit != 0 {
        REC_MODS.with(|m| m.set(if down { mods | bit } else { mods & !bit }));
    } else if down && !REC_DONE.with(Cell::get) {
        REC_DONE.with(|d| d.set(true));
        if let Some(hwnd) = SETTINGS_HWND.with(Cell::get) {
            let _ = unsafe { PostMessageW(Some(hwnd), WM_RECORDED, WPARAM(mods as usize), LPARAM(vk.0 as isize)) };
        }
    }
    // Combinação feita e todas as teclas soltas: desliga o gancho.
    let recording = SETTINGS.with(|s| s.try_borrow().map(|s| s.as_ref().is_some_and(|s| s.recording)).unwrap_or(true));
    if !down && REC_DONE.with(Cell::get) && REC_MODS.with(Cell::get) == 0 && !recording {
        unhook_keyboard();
    }
    LRESULT(1)
}

// --- Mensagens ------------------------------------------------------------------------------

fn point_dips(lparam: LPARAM, scale: f32) -> (f32, f32) {
    let x = (lparam.0 & 0xFFFF) as i16 as f32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
    (x / scale, y / scale)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEMOVE => {
            let first = with_settings(|s| {
                let (x, y) = point_dips(lparam, s.scale);
                if let Some(field) = s.dragging {
                    s.slider_from_x(field, x);
                    return false;
                }
                let hover = s.hits.iter().rev().find(|(r, _)| contains(r, x, y)).map(|(_, h)| *h);
                if hover != s.hover {
                    s.hover = hover;
                    s.redraw();
                }
                !std::mem::replace(&mut s.tracking_mouse, true)
            });
            if first == Some(true) {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                let _ = TrackMouseEvent(&mut tme);
            }
            LRESULT(0)
        }

        WM_MOUSELEAVE => {
            with_settings(|s| {
                s.tracking_mouse = false;
                if s.dragging.is_none() && s.hover.take().is_some() {
                    s.redraw();
                }
            });
            LRESULT(0)
        }

        WM_LBUTTONDOWN => {
            let drag = with_settings(|s| {
                let (x, y) = point_dips(lparam, s.scale);
                let hit = s.hits.iter().rev().find(|(r, _)| contains(r, x, y)).map(|(_, h)| *h);
                s.pressed = hit;
                if let Some(Hit::Slider(field)) = hit {
                    s.dragging = Some(field);
                    s.focus = Some(field);
                    s.slider_from_x(field, x);
                    true
                } else {
                    s.redraw();
                    false
                }
            });
            if drag == Some(true) {
                SetCapture(hwnd);
            }
            LRESULT(0)
        }

        WM_LBUTTONUP => {
            let release = with_settings(|s| {
                let (x, y) = point_dips(lparam, s.scale);
                if s.dragging.take().is_some() {
                    s.pressed = None;
                    s.redraw();
                    return true;
                }
                let hit = s.hits.iter().rev().find(|(r, _)| contains(r, x, y)).map(|(_, h)| *h);
                let pressed = s.pressed.take();
                match (pressed, hit) {
                    (Some(a), Some(b)) if a == b => s.activate(a),
                    _ => s.redraw(),
                }
                false
            });
            if release == Some(true) {
                let _ = ReleaseCapture();
            }
            LRESULT(0)
        }

        WM_CAPTURECHANGED => {
            with_settings(|s| s.dragging = None);
            LRESULT(0)
        }

        WM_KEYDOWN => {
            let key = VIRTUAL_KEY(wparam.0 as u16);
            let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
            let fine = if shift { 10.0 } else { 1.0 };
            match key {
                VK_ESCAPE => {
                    let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
                VK_LEFT | VK_DOWN => {
                    with_settings(|s| s.nudge(-fine));
                }
                VK_RIGHT | VK_UP => {
                    with_settings(|s| s.nudge(fine));
                }
                _ => {}
            }
            LRESULT(0)
        }

        WM_TIMER => {
            match wparam.0 {
                TIMER_FRAME => {
                    with_settings(|s| s.redraw());
                }
                TIMER_RESET_CONFIRM => {
                    let _ = KillTimer(Some(hwnd), TIMER_RESET_CONFIRM);
                    with_settings(|s| {
                        s.confirm_reset = false;
                        s.redraw();
                    });
                }
                _ => {}
            }
            LRESULT(0)
        }

        WM_SETTINGS_REFRESH => {
            with_settings(|s| s.redraw());
            LRESULT(0)
        }

        WM_RECORDED => {
            with_settings(|s| {
                s.on_recorded(wparam.0 as u32, lparam.0 as u16);
                s.redraw();
            });
            LRESULT(0)
        }

        // Perdeu o foco no meio da gravação: cancela (o gancho é global).
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE {
                with_settings(|s| {
                    if s.recording {
                        s.stop_recording(true);
                        s.redraw();
                    }
                });
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }

        WM_DISPLAYCHANGE => {
            with_settings(|s| {
                s.monitors = window::monitors();
                s.redraw();
            });
            LRESULT(0)
        }

        WM_DPICHANGED => {
            let suggested = &*(lparam.0 as *const RECT);
            let _ = SetWindowPos(
                hwnd,
                None,
                suggested.left,
                suggested.top,
                suggested.right - suggested.left,
                suggested.bottom - suggested.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            let dpi = (wparam.0 & 0xFFFF) as f32;
            with_settings(|s| s.set_scale(dpi.max(48.0) / 96.0));
            LRESULT(0)
        }

        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }

        WM_DESTROY => {
            teardown();
            LRESULT(0)
        }

        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
