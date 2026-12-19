//! Janelas nativas do plugin: "Hoje" (lista do dia) e o Painel (visão geral, hábito, editor).
//!
//! Uma thread de UI própria, criada quando a primeira janela abre e encerrada quando a última
//! fecha (a memória de desenho volta). O laço do plugin pede coisas por [`open`], [`notify`]
//! e [`close`]; as janelas mudam os dados direto no `Store` (com o lock) e avisam o laço
//! com `Custom::Changed`.

pub mod gfx;
pub mod widgets;

mod charts;
mod dashboard;
mod detail;
mod editor;
mod snooze;
mod today;

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMSBT_MAINWINDOW, DWMSBT_TRANSIENTWINDOW, DWMWA_SYSTEMBACKDROP_TYPE,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DWM_SYSTEMBACKDROP_TYPE, DWM_WINDOW_CORNER_PREFERENCE,
};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, ScreenToClient, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::StationsAndDesktops::{CloseDesktop, OpenInputDesktop, DESKTOP_ACCESS_FLAGS, DESKTOP_CONTROL_FLAGS};
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Controls::{MARGINS, WM_MOUSELEAVE};
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::{Custom, Env};
use gfx::{r, Gfx, Paint, R};
use widgets::Frame;

#[derive(Clone, Debug, PartialEq)]
pub enum Screen {
    /// `focus`: hábito com o campo de motivo aberto. `activate`: pegar o foco (aberta pelo
    /// usuário) ou não (aberta sozinha no começo do dia).
    Today { focus: Option<String>, activate: bool },
    Overview,
    Habit(String),
    Editor { id: Option<String>, name: String },
    /// "Adiar até que horas?" de um hábito.
    Snooze(String),
}

enum Req {
    Open(Arc<Env>, Screen),
    Snapshot(Arc<Env>, PathBuf),
}

#[derive(Default)]
struct Shared {
    /// Thread de UI rodando (0 = parada).
    thread: u32,
    starting: bool,
    queue: Vec<Req>,
}

static SHARED: Mutex<Shared> = Mutex::new(Shared { thread: 0, starting: false, queue: Vec::new() });

const WM_WAKE: u32 = WM_APP + 1;
const WM_NOTIFY_DATA: u32 = WM_APP + 2;
const WM_QUIT_UI: u32 = WM_APP + 3;
const TIMER_TIP: usize = 1;

fn request(req: Req) {
    let Ok(mut s) = SHARED.lock() else { return };
    s.queue.push(req);
    if s.thread != 0 {
        unsafe {
            let _ = PostThreadMessageW(s.thread, WM_WAKE, WPARAM(0), LPARAM(0));
        }
    } else if !s.starting {
        s.starting = true;
        std::thread::spawn(ui_thread);
    }
}

pub fn open(env: Arc<Env>, screen: Screen) {
    request(Req::Open(env, screen));
}

/// Desenha as capturas de cada tela em `dir` (PNG), sem abrir janelas.
pub fn snapshot(env: Arc<Env>, dir: PathBuf) {
    request(Req::Snapshot(env, dir));
}

/// Os dados mudaram: as janelas abertas se redesenham.
pub fn notify() {
    post(WM_NOTIFY_DATA);
}

pub fn close() {
    post(WM_QUIT_UI);
}

fn post(msg: u32) {
    if let Ok(s) = SHARED.lock() {
        if s.thread != 0 {
            unsafe {
                let _ = PostThreadMessageW(s.thread, msg, WPARAM(0), LPARAM(0));
            }
        }
    }
}

/// O usuário está no PC: sessão desbloqueada e alguma entrada nos últimos 2 minutos.
pub fn user_present() -> bool {
    // Testes: `ISLAND_HABITS_PRESENT=1` trata o usuário como presente.
    if std::env::var("ISLAND_HABITS_PRESENT").is_ok_and(|v| v == "1") {
        return true;
    }
    unsafe {
        // Com a tela bloqueada, a área de trabalho de entrada é a do Winlogon: não abre.
        match OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_ACCESS_FLAGS(0x0100)) {
            Ok(desk) => {
                let _ = CloseDesktop(desk);
            }
            Err(_) => return false,
        }
        let mut info = LASTINPUTINFO { cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
        if !GetLastInputInfo(&mut info).as_bool() {
            return true;
        }
        GetTickCount().wrapping_sub(info.dwTime) < 120_000
    }
}

// --- Telas -----------------------------------------------------------------------------------

/// Contexto de uma ação numa tela.
pub struct Cx {
    pub env: Arc<Env>,
    pub hwnd: HWND,
    /// Fechar esta janela.
    pub close: bool,
    /// Abrir outras telas (ex.: "Abrir painel" na Hoje).
    pub open: Vec<Screen>,
}

impl Cx {
    /// Os dados mudaram aqui: o laço do plugin republica a ilha (e tira o alerta do hábito).
    pub fn changed(&self, habit: Option<&str>) {
        self.env.send(Custom::Changed(habit.map(String::from)));
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Today,
    Dashboard,
    Snooze,
}

pub trait View {
    fn kind(&self) -> Kind;
    /// Pinta a tela. Devolve a altura que o conteúdo quer (a "Hoje" ajusta a janela a ela).
    fn paint(&mut self, f: &mut Frame, env: &Env, w: f32, h: f32) -> f32;
    fn click(&mut self, id: &str, cx: &mut Cx);
    /// Abriu de novo com outra tela.
    fn show(&mut self, screen: Screen, env: &Env);
    fn key(&mut self, _vk: VIRTUAL_KEY, _cx: &mut Cx) -> bool {
        false
    }
    fn char(&mut self, _unit: u16, _cx: &mut Cx) -> bool {
        false
    }
    fn wheel(&mut self, _delta: f32) -> bool {
        false
    }
    /// Arrastar a janela por este ponto (DIPs).
    fn drag_at(&self, _x: f32, _y: f32) -> bool {
        false
    }
    /// Fecha ao perder o foco (seletores).
    fn close_on_blur(&self) -> bool {
        false
    }
}

// --- Thread de UI ----------------------------------------------------------------------------

struct Win {
    hwnd: HWND,
    canvas: gfx::Canvas,
    scale: f32,
    view: Box<dyn View>,
    env: Arc<Env>,
    hits: Vec<(R, String)>,
    tips: Vec<(R, String)>,
    hover: Option<String>,
    pressed: Option<String>,
    tip: Option<(R, String)>,
    tip_pending: Option<(R, String)>,
    tracking: bool,
    /// Ajusta a altura ao conteúdo (Hoje).
    auto_height: bool,
}

thread_local! {
    static GFX: RefCell<Option<Rc<Gfx>>> = const { RefCell::new(None) };
    static WINS: RefCell<HashMap<isize, Win>> = RefCell::new(HashMap::new());
    static COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn gfx() -> Option<Rc<Gfx>> {
    GFX.with(|g| g.borrow().clone())
}

fn ui_thread() {
    unsafe {
        let _ = windows::Win32::System::WinRT::RoInitialize(windows::Win32::System::WinRT::RO_INIT_SINGLETHREADED);
        // Garante a fila de mensagens antes de publicar o id da thread.
        let mut msg = MSG::default();
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
    }
    match Gfx::new() {
        Ok(g) => GFX.with(|c| *c.borrow_mut() = Some(Rc::new(g))),
        Err(e) => {
            eprintln!("janelas indisponíveis: {e:?}");
            if let Ok(mut s) = SHARED.lock() {
                s.starting = false;
                s.queue.clear();
            }
            return;
        }
    }
    register_class();
    if let Ok(mut s) = SHARED.lock() {
        s.thread = unsafe { GetCurrentThreadId() };
        s.starting = false;
    }
    drain();
    unsafe {
        let mut msg = MSG::default();
        loop {
            if !GetMessageW(&mut msg, None, 0, 0).as_bool() {
                break;
            }
            if msg.hwnd.is_invalid() {
                match msg.message {
                    WM_WAKE => drain(),
                    WM_NOTIFY_DATA => redraw_all(),
                    WM_QUIT_UI => {
                        let hwnds: Vec<isize> = WINS.with(|w| w.borrow().keys().copied().collect());
                        for h in hwnds {
                            let _ = DestroyWindow(HWND(h as _));
                        }
                    }
                    _ => {}
                }
            } else {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            if COUNT.with(|c| c.get()) == 0 {
                let Ok(mut s) = SHARED.lock() else { break };
                if s.queue.is_empty() {
                    s.thread = 0;
                    break;
                }
                drop(s);
                drain();
                if COUNT.with(|c| c.get()) == 0 {
                    if let Ok(mut s) = SHARED.lock() {
                        if s.queue.is_empty() {
                            s.thread = 0;
                            break;
                        }
                    }
                }
            }
        }
    }
    // Solta tudo: superfícies, device e compositor.
    if let Some(g) = GFX.with(|c| c.borrow_mut().take()) {
        g.trim();
    }
    eprintln!("janelas fechadas: thread de UI encerrada");
}

fn drain() {
    let reqs = SHARED.lock().map(|mut s| std::mem::take(&mut s.queue)).unwrap_or_default();
    for req in reqs {
        match req {
            Req::Open(env, screen) => open_screen(env, screen),
            Req::Snapshot(env, dir) => {
                if let Err(e) = snapshots(&env, &dir) {
                    eprintln!("capturas: {e}");
                }
            }
        }
    }
}

fn redraw_all() {
    let hwnds: Vec<isize> = WINS.with(|w| w.borrow().keys().copied().collect());
    for h in hwnds {
        with_win(HWND(h as _), |w| w.redraw());
    }
}

fn find(kind: Kind) -> Option<HWND> {
    WINS.with(|w| w.borrow().iter().find(|(_, win)| win.view.kind() == kind).map(|(h, _)| HWND(*h as _)))
}

/// Tira a janela do registro enquanto trata uma mensagem: assim menus e seletores modais
/// (que reentram no `wndproc`) não pegam o estado emprestado.
fn with_win<T>(hwnd: HWND, f: impl FnOnce(&mut Win) -> T) -> Option<T> {
    let mut win = WINS.with(|w| w.borrow_mut().remove(&(hwnd.0 as isize)))?;
    let out = f(&mut win);
    if unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        WINS.with(|w| w.borrow_mut().insert(hwnd.0 as isize, win));
    }
    Some(out)
}

fn open_screen(env: Arc<Env>, screen: Screen) {
    let kind = match screen {
        Screen::Today { .. } => Kind::Today,
        Screen::Snooze(_) => Kind::Snooze,
        _ => Kind::Dashboard,
    };
    let activate = !matches!(screen, Screen::Today { activate: false, .. });
    if let Some(hwnd) = find(kind) {
        let env2 = env.clone();
        with_win(hwnd, |w| {
            w.view.show(screen, &env2);
            w.redraw();
        });
        unsafe {
            if activate {
                if IsIconic(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                }
                let _ = SetForegroundWindow(hwnd);
            }
        }
        return;
    }
    let view: Box<dyn View> = match kind {
        Kind::Today => Box::new(today::Today::new(screen.clone(), &env)),
        Kind::Dashboard => Box::new(dashboard::Dashboard::new(screen.clone(), &env)),
        Kind::Snooze => Box::new(snooze::SnoozePick::new(screen.clone(), &env)),
    };
    if let Err(e) = create(env, view, activate) {
        eprintln!("não foi possível abrir a janela: {e:?}");
    }
}

fn register_class() {
    unsafe {
        let Ok(instance) = GetModuleHandleW(None) else { return };
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: w!("IslandHabitsWindow"),
            ..Default::default()
        };
        RegisterClassExW(&wc);
    }
}

/// Tamanho inicial (DIPs) e posição de cada janela.
const TODAY_W: f32 = 440.0;
const TODAY_H: f32 = 360.0;
const SNOOZE_W: f32 = 400.0;
const DASH_W: f32 = 1120.0;
const DASH_H: f32 = 760.0;

fn create(env: Arc<Env>, view: Box<dyn View>, activate: bool) -> windows::core::Result<()> {
    let Some(g) = gfx() else { return Err(windows::core::Error::empty()) };
    let kind = view.kind();
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let mut cursor = POINT::default();
        let _ = GetCursorPos(&mut cursor);
        let monitor = MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST);
        let (mut dpi, mut dpi_y) = (96u32, 96u32);
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y);
        let scale = dpi.max(48) as f32 / 96.0;
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(monitor, &mut info);
        let work = info.rcWork;

        let (style, ex, cw, ch) = match kind {
            Kind::Today => (WS_POPUP, WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW, TODAY_W, TODAY_H),
            Kind::Dashboard => (WS_OVERLAPPEDWINDOW, WS_EX_NOREDIRECTIONBITMAP, DASH_W, DASH_H),
            Kind::Snooze => (WS_POPUP, WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_TOPMOST, SNOOZE_W, 300.0),
        };
        let mut frame = RECT { left: 0, top: 0, right: (cw * scale).round() as i32, bottom: (ch * scale).round() as i32 };
        let _ = AdjustWindowRectExForDpi(&mut frame, style, false, ex, dpi);
        let (fw, fh) = (frame.right - frame.left, (frame.bottom - frame.top).min(work.bottom - work.top));
        let x = match kind {
            // Junto do clique (o botão do lembrete na ilha, o menu da Hoje), dentro da tela.
            Kind::Snooze => (cursor.x - fw / 2).clamp(work.left + 8, (work.right - fw - 8).max(work.left)),
            _ => work.left + (work.right - work.left - fw) / 2,
        };
        let y = match kind {
            Kind::Today => work.top + (56.0 * scale) as i32,
            Kind::Dashboard => work.top + (work.bottom - work.top - fh) / 2,
            Kind::Snooze => (cursor.y + (18.0 * scale) as i32).clamp(work.top + 8, (work.bottom - fh - 8).max(work.top)),
        };
        // Testes: `ISLAND_HABITS_AT=x,y` abre a janela nessa posição (ex.: fora da tela).
        let (x, y) = std::env::var("ISLAND_HABITS_AT")
            .ok()
            .and_then(|v| v.split_once(',').and_then(|(a, b)| Some((a.trim().parse().ok()?, b.trim().parse().ok()?))))
            .unwrap_or((x, y));
        let title = match kind {
            Kind::Today => "Hábitos de hoje",
            Kind::Dashboard => "Hábitos",
            Kind::Snooze => "Adiar hábito",
        };
        let hwnd = CreateWindowExW(ex, w!("IslandHabitsWindow"), &HSTRING::from(title), style, x, y, fw, fh, None, None, Some(instance.into()), None)?;

        let dark = windows::core::BOOL::from(true);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as _, 4);
        let corner = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &corner as *const _ as _, std::mem::size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32);
        let backdrop = if kind == Kind::Dashboard { DWMSBT_MAINWINDOW } else { DWMSBT_TRANSIENTWINDOW };
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, &backdrop as *const _ as _, std::mem::size_of::<DWM_SYSTEMBACKDROP_TYPE>() as u32);
        let margins = MARGINS { cxLeftWidth: -1, cxRightWidth: -1, cyTopHeight: -1, cyBottomHeight: -1 };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);

        let actual = GetDpiForWindow(hwnd);
        let scale = if actual != 0 { actual as f32 / 96.0 } else { scale };
        let mut client = RECT::default();
        let _ = GetClientRect(hwnd, &mut client);
        let canvas = g.canvas(hwnd, client.right.max(1), client.bottom.max(1))?;
        let win = Win {
            hwnd,
            canvas,
            scale,
            view,
            env,
            hits: Vec::new(),
            tips: Vec::new(),
            hover: None,
            pressed: None,
            tip: None,
            tip_pending: None,
            tracking: false,
            auto_height: kind != Kind::Dashboard,
        };
        WINS.with(|w| w.borrow_mut().insert(hwnd.0 as isize, win));
        COUNT.with(|c| c.set(c.get() + 1));
        with_win(hwnd, |w| w.redraw());
        if activate {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
        } else {
            // Aberta sozinha (sem direito de foco): por cima, sem tirar o foco de ninguém.
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
    }
    Ok(())
}

impl Win {
    fn size_dips(&self) -> (f32, f32) {
        (self.canvas.w as f32 / self.scale, self.canvas.h as f32 / self.scale)
    }

    fn redraw(&mut self) {
        let Some(g) = gfx() else { return };
        let (w, h) = self.size_dips();
        let accent = accent();
        let mut hits = Vec::new();
        let mut tips = Vec::new();
        let mut wanted = h;
        let (hover, pressed, tip) = (self.hover.clone(), self.pressed.clone(), self.tip.clone());
        let view = &mut self.view;
        let env = self.env.clone();
        let _ = self.canvas.draw(self.scale, |dc| {
            let Some(p) = Paint::new(dc, &g) else { return };
            let mut f = Frame::new(p, accent);
            f.hover = hover;
            f.pressed = pressed;
            wanted = view.paint(&mut f, &env, w, h);
            if let Some((rc, text)) = &tip {
                draw_tip(&f, *rc, text, w, h);
            }
            hits = std::mem::take(&mut f.hits);
            tips = std::mem::take(&mut f.tips);
        });
        self.hits = hits;
        self.tips = tips;
        if self.auto_height && (wanted - h).abs() > 0.5 {
            self.fit_height(wanted);
        }
    }

    /// Ajusta a altura da janela ao conteúdo (até 85% da área útil do monitor).
    fn fit_height(&mut self, wanted: f32) {
        unsafe {
            let monitor = windows::Win32::Graphics::Gdi::MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(monitor, &mut info);
            let max = ((info.rcWork.bottom - info.rcWork.top) as f32 * 0.85) as i32;
            let h = ((wanted * self.scale).round() as i32).clamp(120, max.max(200));
            if h == self.canvas.h {
                return;
            }
            let mut rc = RECT::default();
            let _ = GetWindowRect(self.hwnd, &mut rc);
            let _ = SetWindowPos(self.hwnd, None, 0, 0, rc.right - rc.left, h, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
            // O WM_SIZE desta mudança chega com a janela fora do registro (estamos no meio
            // do redraw): a superfície acompanha aqui mesmo.
            let mut client = RECT::default();
            let _ = GetClientRect(self.hwnd, &mut client);
            let (cw, ch) = (client.right - client.left, client.bottom - client.top);
            if cw > 0 && ch > 0 && (cw, ch) != (self.canvas.w, self.canvas.h) {
                self.canvas.resize(cw, ch);
                self.redraw();
            }
        }
    }

    fn hit_at(&self, x: f32, y: f32) -> Option<String> {
        self.hits.iter().rev().find(|(rc, _)| rc.contains(x, y)).map(|(_, id)| id.clone())
    }

    fn cx(&self) -> Cx {
        Cx { env: self.env.clone(), hwnd: self.hwnd, close: false, open: Vec::new() }
    }

    /// Depois de uma ação: fecha, abre outras telas, redesenha.
    fn after(&mut self, cx: Cx) {
        if cx.close {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
        } else {
            self.redraw();
        }
        for s in cx.open {
            let env = cx.env.clone();
            // Depois desta mensagem (a janela atual ainda está fora do registro).
            if let Ok(mut sh) = SHARED.lock() {
                sh.queue.push(Req::Open(env, s));
            }
            unsafe {
                let _ = PostThreadMessageW(GetCurrentThreadId(), WM_WAKE, WPARAM(0), LPARAM(0));
            }
        }
    }
}

fn draw_tip(f: &Frame, anchor: R, text: &str, w: f32, h: f32) {
    let lines: Vec<&str> = text.lines().collect();
    let tw = lines.iter().map(|l| f.p.measure(l, 12.0, gfx::Weight::Regular)).fold(0.0, f32::max) + 18.0;
    let th = lines.len() as f32 * 17.0 + 10.0;
    let mut x = anchor.cx() - tw / 2.0;
    x = x.clamp(4.0, (w - tw - 4.0).max(4.0));
    let mut y = anchor.bottom() + 6.0;
    if y + th > h - 4.0 {
        y = anchor.y - th - 6.0;
    }
    let rc = r(x, y, tw, th);
    f.p.fill(rc, 6.0, gfx::rgba(0x2C, 0x2C, 0x2F, 0.98));
    f.p.stroke(rc, 6.0, gfx::white(0.12), 1.0);
    for (i, l) in lines.iter().enumerate() {
        f.p.text(l, r(x + 9.0, y + 5.0 + i as f32 * 17.0, tw - 18.0, 17.0), 12.0, gfx::Weight::Regular, widgets::TEXT, gfx::Align::Left);
    }
}

/// Cor de destaque do Windows (como as configurações da ilha).
fn accent() -> gfx::Color {
    use windows::UI::ViewManagement::{UIColorType, UISettings};
    UISettings::new()
        .and_then(|s| s.GetColorValue(UIColorType::AccentLight2))
        .map(|c| gfx::rgba(c.R, c.G, c.B, 1.0))
        .unwrap_or(widgets::BLUE)
}

fn point(lparam: LPARAM, scale: f32) -> (f32, f32) {
    let x = (lparam.0 & 0xFFFF) as i16 as f32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
    (x / scale, y / scale)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_NCCALCSIZE if wparam.0 != 0 => {
            // Janela sem moldura (Hoje): a área cliente é a janela inteira.
            let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
            if style & WS_POPUP.0 != 0 {
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_NCHITTEST => {
            let hit = DefWindowProcW(hwnd, msg, wparam, lparam);
            if hit.0 as u32 != HTCLIENT {
                return hit;
            }
            let mut pt = POINT { x: (lparam.0 & 0xFFFF) as i16 as i32, y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32 };
            let _ = ScreenToClient(hwnd, &mut pt);
            let drag = with_win(hwnd, |w| {
                let (x, y) = (pt.x as f32 / w.scale, pt.y as f32 / w.scale);
                w.hit_at(x, y).is_none() && w.view.drag_at(x, y)
            });
            if drag == Some(true) {
                return LRESULT(HTCAPTION as isize);
            }
            hit
        }
        WM_SIZE => {
            let (wpx, hpx) = ((lparam.0 & 0xFFFF) as i32, ((lparam.0 >> 16) & 0xFFFF) as i32);
            with_win(hwnd, |w| {
                if wpx > 0 && hpx > 0 && (wpx, hpx) != (w.canvas.w, w.canvas.h) {
                    w.canvas.resize(wpx, hpx);
                    w.redraw();
                }
            });
            LRESULT(0)
        }
        WM_GETMINMAXINFO => {
            let info = &mut *(lparam.0 as *mut MINMAXINFO);
            let scale = GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
            info.ptMinTrackSize = POINT { x: (980.0 * scale) as i32, y: (560.0 * scale) as i32 };
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let suggested = &*(lparam.0 as *const RECT);
            with_win(hwnd, |w| w.scale = (wparam.0 & 0xFFFF) as f32 / 96.0);
            let _ = SetWindowPos(
                hwnd,
                None,
                suggested.left,
                suggested.top,
                suggested.right - suggested.left,
                suggested.bottom - suggested.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            with_win(hwnd, |w| w.redraw());
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            with_win(hwnd, |w| {
                if !w.tracking {
                    let mut tme = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                    let _ = TrackMouseEvent(&mut tme);
                    w.tracking = true;
                }
                let (x, y) = point(lparam, w.scale);
                let hover = w.hit_at(x, y);
                let tip = w.tips.iter().rev().find(|(rc, _)| rc.contains(x, y)).cloned();
                let tip_changed = tip.as_ref().map(|t| &t.1) != w.tip.as_ref().map(|t| &t.1);
                if tip_changed {
                    let had = w.tip.take().is_some();
                    w.tip_pending = tip;
                    let _ = KillTimer(Some(hwnd), TIMER_TIP);
                    if w.tip_pending.is_some() {
                        SetTimer(Some(hwnd), TIMER_TIP, if had { 60 } else { 450 }, None);
                    }
                    if had {
                        w.hover = hover.clone();
                        w.redraw();
                    }
                }
                if hover != w.hover {
                    w.hover = hover;
                    w.redraw();
                }
            });
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_TIP => {
            let _ = KillTimer(Some(hwnd), TIMER_TIP);
            with_win(hwnd, |w| {
                w.tip = w.tip_pending.take();
                w.redraw();
            });
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            with_win(hwnd, |w| {
                w.tracking = false;
                let _ = KillTimer(Some(hwnd), TIMER_TIP);
                w.tip_pending = None;
                if w.hover.is_some() || w.tip.is_some() {
                    w.hover = None;
                    w.tip = None;
                    w.redraw();
                }
            });
            LRESULT(0)
        }
        WM_SETCURSOR if (lparam.0 & 0xFFFF) as u32 == HTCLIENT => {
            let hover = with_win(hwnd, |w| w.hover.clone()).flatten();
            let cursor = match hover.as_deref() {
                Some(id) if id.starts_with("field:") => IDC_IBEAM,
                Some(_) => IDC_HAND,
                None => IDC_ARROW,
            };
            if let Ok(c) = LoadCursorW(None, cursor) {
                SetCursor(Some(c));
            }
            LRESULT(1)
        }
        WM_LBUTTONDOWN => {
            let _ = SetCapture(hwnd);
            with_win(hwnd, |w| {
                let (x, y) = point(lparam, w.scale);
                w.pressed = w.hit_at(x, y);
                w.tip = None;
                w.redraw();
            });
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let _ = ReleaseCapture();
            with_win(hwnd, |w| {
                let (x, y) = point(lparam, w.scale);
                let pressed = w.pressed.take();
                let target = w.hit_at(x, y);
                match (pressed, target) {
                    (Some(p), Some(t)) if p == t => {
                        let mut cx = w.cx();
                        w.view.click(&t, &mut cx);
                        w.after(cx);
                    }
                    _ => {
                        // Clique fora de um campo tira o foco dele.
                        let mut cx = w.cx();
                        w.view.click("", &mut cx);
                        w.after(cx);
                    }
                }
            });
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as f32 / 120.0;
            with_win(hwnd, |w| {
                w.tip = None;
                if w.view.wheel(delta) {
                    w.redraw();
                }
            });
            LRESULT(0)
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let vk = VIRTUAL_KEY(wparam.0 as u16);
            let handled = with_win(hwnd, |w| {
                let mut cx = w.cx();
                let handled = w.view.key(vk, &mut cx);
                if handled {
                    w.after(cx);
                } else if vk == VK_ESCAPE {
                    cx.close = true;
                    w.after(cx);
                    return true;
                }
                handled
            });
            if handled == Some(true) {
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_CHAR => {
            let unit = wparam.0 as u16;
            with_win(hwnd, |w| {
                let mut cx = w.cx();
                if w.view.char(unit, &mut cx) {
                    w.after(cx);
                }
            });
            LRESULT(0)
        }
        WM_ACTIVATE => {
            // Ativada pelo usuário: deixa de ser "sempre no topo" (só a abertura automática é).
            let inactive = (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE;
            let blur = WINS.with(|w| w.borrow().get(&(hwnd.0 as isize)).map(|w| w.view.close_on_blur()));
            if inactive && blur == Some(true) {
                // Seletor: clicou fora, fecha (depois desta mensagem).
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            } else if !inactive && blur != Some(true) {
                let _ = SetWindowPos(hwnd, Some(HWND_NOTOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_DESTROY => {
            WINS.with(|w| w.borrow_mut().remove(&(hwnd.0 as isize)));
            COUNT.with(|c| c.set(c.get().saturating_sub(1)));
            if let Some(g) = gfx() {
                g.trim();
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

// --- Menus e seletores -------------------------------------------------------------------------

/// Menu de contexto na posição do cursor. Itens: (id, texto); "-" = separador; texto com
/// "✓ " na frente sai marcado. Devolve o id escolhido.
pub fn menu(owner: HWND, items: &[(&str, String)]) -> Option<String> {
    unsafe {
        let m = CreatePopupMenu().ok()?;
        for (i, (id, label)) in items.iter().enumerate() {
            if *id == "-" {
                let _ = AppendMenuW(m, MF_SEPARATOR, 0, None);
                continue;
            }
            let (checked, label) = match label.strip_prefix("✓ ") {
                Some(rest) => (true, rest),
                None => (false, label.as_str()),
            };
            let mut flags = MF_STRING | if checked { MF_CHECKED } else { MF_UNCHECKED };
            if *id == "title" {
                flags |= MF_GRAYED;
            }
            let _ = AppendMenuW(m, flags, i + 1, &HSTRING::from(label.replace('&', "&&")));
        }
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let chosen = TrackPopupMenuEx(m, (TPM_RETURNCMD | TPM_NONOTIFY | TPM_LEFTALIGN | TPM_TOPALIGN).0, pt.x, pt.y, owner, None).0 as usize;
        let _ = DestroyMenu(m);
        (chosen > 0).then(|| items.get(chosen - 1).map(|(id, _)| id.to_string())).flatten()
    }
}

/// Seletor de arquivo ou pasta do Windows (modal). `filter`: "Nome|*.a;*.b".
pub fn pick_path(owner: HWND, folder: bool, filter: Option<&str>) -> Option<String> {
    use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER};
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{FileOpenDialog, IFileOpenDialog, FOS_FORCEFILESYSTEM, FOS_NODEREFERENCELINKS, FOS_PICKFOLDERS, SIGDN_FILESYSPATH};
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let mut options = dialog.GetOptions().ok()?;
        options |= FOS_FORCEFILESYSTEM;
        if folder {
            options |= FOS_PICKFOLDERS;
        } else {
            // Atalhos (.lnk) ficam como atalhos: abrem o programa como o menu Iniciar.
            options |= FOS_NODEREFERENCELINKS;
        }
        dialog.SetOptions(options).ok()?;
        let (name, spec) = filter.map(|f| f.split_once('|').unwrap_or(("Arquivos", f))).unwrap_or(("", ""));
        let (name, spec) = (HSTRING::from(name), HSTRING::from(spec));
        let (all_name, all_spec) = (HSTRING::from("Todos os arquivos"), HSTRING::from("*.*"));
        if !folder && !spec.is_empty() {
            let specs = [
                COMDLG_FILTERSPEC { pszName: PCWSTR(name.as_ptr()), pszSpec: PCWSTR(spec.as_ptr()) },
                COMDLG_FILTERSPEC { pszName: PCWSTR(all_name.as_ptr()), pszSpec: PCWSTR(all_spec.as_ptr()) },
            ];
            let _ = dialog.SetFileTypes(&specs);
        }
        dialog.Show(Some(owner)).ok()?;
        let item = dialog.GetResult().ok()?;
        let path = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let text = path.to_string().ok();
        CoTaskMemFree(Some(path.0 as *const _));
        text
    }
}

// --- Capturas ----------------------------------------------------------------------------------

/// Pinta cada tela num PNG (mesmo código de desenho das janelas, sem abrir nenhuma).
fn snapshots(env: &Arc<Env>, dir: &std::path::Path) -> Result<(), String> {
    let g = gfx().ok_or("sem gráficos")?;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let first = env.store().active().next().map(|h| h.id.clone());
    let (_, day) = env.now();
    let today_first = env.store().of_day(day).first().map(|h| h.id.clone());
    let mut shots: Vec<(String, Box<dyn View>, f32, f32)> = vec![
        ("hoje".into(), Box::new(today::Today::new(Screen::Today { focus: None, activate: false }, env)), TODAY_W, 0.0),
        ("visao-geral".into(), Box::new(dashboard::Dashboard::new(Screen::Overview, env)), DASH_W, DASH_H),
        ("editor-novo".into(), Box::new(dashboard::Dashboard::new(Screen::Editor { id: None, name: "Caminhar".into() }, env)), DASH_W, DASH_H),
    ];
    if let Some(id) = &first {
        shots.push(("habito".into(), Box::new(dashboard::Dashboard::new(Screen::Habit(id.clone()), env)), DASH_W, DASH_H));
        shots.push(("editor".into(), Box::new(dashboard::Dashboard::new(Screen::Editor { id: Some(id.clone()), name: String::new() }, env)), DASH_W, DASH_H));
    }
    if let Some(id) = &today_first {
        shots.push(("hoje-motivo".into(), Box::new(today::Today::new(Screen::Today { focus: Some(id.clone()), activate: true }, env)), TODAY_W, 0.0));
        shots.push(("adiar".into(), Box::new(snooze::SnoozePick::new(Screen::Snooze(id.clone()), env)), SNOOZE_W, 0.0));
        let mut typed: Box<dyn View> = Box::new(snooze::SnoozePick::new(Screen::Snooze(id.clone()), env));
        let mut cx = Cx { env: env.clone(), hwnd: HWND::default(), close: false, open: Vec::new() };
        for u in "1945".encode_utf16() {
            typed.char(u, &mut cx);
        }
        shots.push(("adiar-digitado".into(), typed, SNOOZE_W, 0.0));
    }
    // A visão de cada hábito (para conferir todos os gráficos).
    for (i, h) in env.store().active().enumerate().skip(1) {
        shots.push((format!("habito-{i}"), Box::new(dashboard::Dashboard::new(Screen::Habit(h.id.clone()), env)), DASH_W, DASH_H));
    }
    // Editor com o seletor de apps aberto e uma busca digitada.
    {
        let mut view: Box<dyn View> = Box::new(dashboard::Dashboard::new(Screen::Editor { id: None, name: "Estudar".into() }, env));
        let mut cx = Cx { env: env.clone(), hwnd: HWND::default(), close: false, open: Vec::new() };
        view.click("ladd:app", &mut cx);
        for u in "co".encode_utf16() {
            view.char(u, &mut cx);
        }
        shots.push(("editor-apps".into(), view, DASH_W, DASH_H));
    }
    // Editor com emoji e cor livres.
    {
        let mut view: Box<dyn View> = Box::new(dashboard::Dashboard::new(Screen::Editor { id: None, name: "Violão".into() }, env));
        let mut cx = Cx { env: env.clone(), hwnd: HWND::default(), close: false, open: Vec::new() };
        for (field, text) in [("field:icon", "🦄"), ("field:color", "#8e44ad")] {
            view.click(field, &mut cx);
            for u in text.encode_utf16() {
                view.char(u, &mut cx);
            }
        }
        shots.push(("editor-livre".into(), view, DASH_W, DASH_H));
    }
    for (name, mut view, w, h) in shots {
        // Mede primeiro: a Hoje tem altura automática; o painel sai inteiro, sem rolagem.
        let mut height = if h <= 0.0 { 2000.0 } else { h };
        g.render_png(&dir.join("tmp.png"), w, 10.0, 1.0, widgets::BASE, |dc| {
            if let Some(p) = Paint::new(dc, &g) {
                let mut f = Frame::new(p, widgets::BLUE);
                height = view.paint(&mut f, env, w, height).max(if h <= 0.0 { 0.0 } else { h });
            }
        })
        .map_err(|e| e.to_string())?;
        let _ = std::fs::remove_file(dir.join("tmp.png"));
        let path = dir.join(format!("{name}.png"));
        g.render_png(&path, w, height, 1.25, widgets::BASE, |dc| {
            if let Some(p) = Paint::new(dc, &g) {
                let mut f = Frame::new(p, accent());
                view.paint(&mut f, env, w, height);
            }
        })
        .map_err(|e| format!("{name}: {e}"))?;
    }
    Ok(())
}
