//! HWND da ilha: estilos, posicionamento, estados (escondida/compacta/expandida),
//! região clicável, gatilhos (mouse no topo, atalho), topmost e tela cheia.
//!
//! A janela ocupa a largura inteira do monitor escolhido, colada no topo; só a região
//! clicável acompanha a ilha, então fora dela os cliques passam para o app de baixo.
//!
//! A tela de configurações (mesma thread) lê e altera `Config` pelas funções públicas da
//! seção "Configurações"; as mudanças são aplicadas por uma mensagem postada
//! (`WM_APPLY_CONFIG`), nunca no meio de um empréstimo do estado.

use std::cell::{Cell, RefCell};
use std::time::Instant;

use windows::core::{w, Result, BOOL};
use windows::UI::Composition::Compositor;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_USE_HOSTBACKDROPBRUSH,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DWM_WINDOW_CORNER_PREFERENCE,
};
use windows::Win32::Graphics::Gdi::{
    CombineRgn, CreateRectRgn, DeleteObject, EnumDisplayMonitors, GetMonitorInfoW,
    MonitorFromPoint, ScreenToClient, SetWindowRgn, HDC, HMONITOR, HRGN, MONITORINFO,
    MONITORINFOEXW, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY, RGN_OR,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{SetWinEventHook, HWINEVENTHOOK};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, ReleaseCapture, SetCapture, TrackMouseEvent, UnregisterHotKey, MOD_NOREPEAT,
    TME_LEAVE, TRACKMOUSEEVENT,
};
use windows::Win32::UI::Shell::{
    SHQueryUserNotificationState, QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::compositor::{scaled_s, set_animation_speed};
use crate::config::{CompactClick, Config, Hotkey, HotkeyAction, MonitorChoice, OpenTarget, TriggerZone};
use crate::island::{Island, Material, Metrics, SPRING_COLLAPSE, SPRING_HIDE, SPRING_RESIZE};
use crate::render::Graphics;
use crate::tray::{self, Tray, WM_ISLAND_TOGGLE, WM_OPEN_SETTINGS, WM_TRAY_MENU};
use crate::widgets::media::MediaWidget;
use crate::widgets::{Widget, WM_WIDGET};

const TIMER_EXPAND: usize = 1;
const TIMER_HIDE: usize = 2;
const TIMER_SETTLE: usize = 3;
/// Periódico (não é one-shot): checa se há app em tela cheia.
const TIMER_FULLSCREEN: usize = 4;
/// Aberta pelo atalho e o mouse nunca chegou nela: fecha sozinha.
const TIMER_HOTKEY_IDLE: usize = 5;
/// Periódico enquanto preciso: vigia o cursor na zona de gatilho (ver `poll_wanted`).
const TIMER_POLL: usize = 6;
/// Grava o arquivo de configurações (agrupa várias mudanças seguidas numa escrita só).
const TIMER_SAVE: usize = 7;

const HOTKEY_TOGGLE: i32 = 1;

/// A tela de configurações mudou `Config`: aplica o que mudou.
const WM_APPLY_CONFIG: u32 = WM_APP + 7;

const FULLSCREEN_POLL_MS: u32 = 1000;
const POLL_MS: u32 = 40;
const SAVE_DELAY_MS: u32 = 600;
/// Altura (DIPs) da faixa no topo da tela que conta como "mouse encostado no topo".
const TRIGGER_STRIP: f32 = 2.0;
/// Quanto (px) o mouse precisa andar para um clique virar arrasto (pré-visualização).
const DRAG_THRESHOLD: f32 = 4.0;

/// Tempo para as molas (e o fade final do esconder) assentarem antes de encolher a região
/// clicável. Acompanha a velocidade das animações.
fn settle_ms() -> u32 {
    let longest = SPRING_COLLAPSE
        .settle_s()
        .max(SPRING_RESIZE.settle_s())
        .max(SPRING_HIDE.settle_s())
        .max(0.22);
    (scaled_s(longest) * 1000.0) as u32 + 40
}

/// DWMWA_COLOR_NONE: remove a borda que o Windows 11 desenha em algumas janelas.
const DWMWA_COLOR_NONE: u32 = 0xFFFF_FFFE;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    /// Recolhida para dentro da borda; nada visível.
    Hidden,
    /// Notch compacto visível.
    Compact,
    Expanded,
}

/// Arrasto da ilha na pré-visualização de posição.
#[derive(Clone, Copy)]
struct Drag {
    start_x: f32,
    /// Distância (px) entre o ponto agarrado e o centro da ilha.
    grab_dx: f32,
    moved: bool,
}

struct State {
    hwnd: HWND,
    /// Janela do ícone da bandeja (dona do menu de contexto).
    tray: HWND,
    island: Island,
    config: Config,
    /// O que já foi aplicado (para aplicar só o que mudou).
    applied: Config,
    /// Arquivo de configurações desatualizado.
    dirty: bool,
    mode: Mode,
    /// Monitor onde a janela está, e seu retângulo (px de tela).
    monitor: HMONITOR,
    monitor_rect: RECT,
    /// Atalho registrado agora (`None`: nenhum, falhou ou está suspenso).
    hotkey_registered: Option<Hotkey>,
    tracking_mouse: bool,
    hidden_for_fullscreen: bool,
    /// Aberta pelo atalho: só fecha por saída do mouse depois que ele entrar nela.
    opened_by_hotkey: bool,
    hovered_since_open: bool,
    /// Desde quando o cursor está na zona de gatilho (ilha escondida, esperando o atraso).
    zone_since: Option<Instant>,
    /// Apareceu porque o mouse encostou na zona, mas ainda não entrou na ilha: fica visível
    /// enquanto o cursor estiver na zona.
    zone_reveal: bool,
    poll_running: bool,
    /// Tela de configurações numa página de posição/aparência: ilha fixa, compacta e arrastável.
    preview: bool,
    drag: Option<Drag>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    static IN_RELAYOUT: Cell<bool> = const { Cell::new(false) };
}

/// Roda `f` com o estado, se ele não estiver emprestado (proteção contra reentrância).
fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|cell| cell.try_borrow_mut().ok()?.as_mut().map(f))
}

fn material_for(config: &Config) -> Material {
    Material {
        blur: config.blur,
        alpha: (config.opacity.clamp(0.0, 1.0) * 255.0).round() as u8,
    }
}

pub fn run() -> Result<()> {
    let config = Config::load();
    set_animation_speed(config.animation.factor());
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class_name = w!("DynamicIslandWindow");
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

        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP,
            class_name,
            w!("Dynamic Island"),
            WS_POPUP,
            0,
            0,
            100,
            100,
            None,
            None,
            Some(instance.into()),
            None,
        )?;

        configure_dwm(hwnd);
        set_host_backdrop(hwnd, config.blur);

        let monitor = resolve_monitor(&config.monitor, None);
        let (monitor_rect, metrics) = monitor_layout(monitor, &config);
        // A ordem define o índice de cada widget (usado no wParam de WM_WIDGET).
        let widgets: Vec<Box<dyn Widget>> = vec![Box::new(MediaWidget::new(hwnd, 0))];
        let island = Island::new(hwnd, metrics, material_for(&config), widgets)?;

        // Vive até o fim do loop de mensagens; ao ser descartado, remove o ícone.
        let tray = Tray::new(hwnd, None)?;

        STATE.with(|cell| {
            *cell.borrow_mut() = Some(State {
                hwnd,
                tray: tray.hwnd(),
                island,
                applied: config.clone(),
                config,
                dirty: false,
                mode: Mode::Hidden,
                monitor,
                monitor_rect,
                hotkey_registered: None,
                tracking_mouse: false,
                hidden_for_fullscreen: false,
                opened_by_hotkey: false,
                hovered_since_open: false,
                zone_since: None,
                zone_reveal: false,
                poll_running: false,
                preview: false,
                drag: None,
            })
        });
        with_state(register_hotkey);

        relayout(hwnd);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        SetTimer(Some(hwnd), TIMER_FULLSCREEN, FULLSCREEN_POLL_MS, None);
        update_fullscreen_visibility(hwnd);
        settle_rest(hwnd);
        update_poll(hwnd);
        // `--settings` (ou `--settings=posicao`, etc.) abre as configurações ao iniciar.
        if let Some(arg) = std::env::args().find(|a| a.starts_with("--settings")) {
            crate::settings::open_page(arg.split_once('=').map(|(_, page)| page));
        }

        // Outro app virou o primeiro plano: reafirma o topmost, checa tela cheia e fecha a
        // ilha aberta pelo atalho.
        let _hook: HWINEVENTHOOK = SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            None,
            Some(on_foreground_changed),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        );

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        crate::settings::close();
        save_now();
        drop(tray);
    }
    Ok(())
}

unsafe fn configure_dwm(hwnd: HWND) {
    let corner = DWMWCP_DONOTROUND;
    let border = DWMWA_COLOR_NONE;
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_WINDOW_CORNER_PREFERENCE,
        &corner as *const _ as _,
        std::mem::size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
    );
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_BORDER_COLOR,
        &border as *const _ as _,
        std::mem::size_of::<COLORREF>() as u32,
    );
}

/// O HostBackdropBrush (blur do que está atrás) só funciona com este atributo ligado.
fn set_host_backdrop(hwnd: HWND, on: bool) {
    let value = BOOL::from(on);
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_HOSTBACKDROPBRUSH,
            &value as *const _ as _,
            std::mem::size_of::<BOOL>() as u32,
        );
    }
}

// --- Monitores ------------------------------------------------------------------------------

/// Um monitor conectado.
#[derive(Clone, Debug)]
pub struct MonitorDesc {
    pub handle: HMONITOR,
    /// Nome do dispositivo (`\\.\DISPLAY1`): é o que fica salvo na configuração.
    pub device: String,
    pub rect: RECT,
    pub primary: bool,
}

fn describe_monitor(handle: HMONITOR) -> Option<MonitorDesc> {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    let ok = unsafe { GetMonitorInfoW(handle, &mut info as *mut MONITORINFOEXW as *mut MONITORINFO) };
    if !ok.as_bool() {
        return None;
    }
    let end = info.szDevice.iter().position(|&c| c == 0).unwrap_or(info.szDevice.len());
    Some(MonitorDesc {
        handle,
        device: String::from_utf16_lossy(&info.szDevice[..end]),
        rect: info.monitorInfo.rcMonitor,
        primary: info.monitorInfo.dwFlags & 1 != 0, // MONITORINFOF_PRIMARY
    })
}

/// Monitores conectados, da esquerda para a direita.
pub fn monitors() -> Vec<MonitorDesc> {
    unsafe extern "system" fn collect(handle: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
        let list = unsafe { &mut *(data.0 as *mut Vec<MonitorDesc>) };
        if let Some(desc) = describe_monitor(handle) {
            list.push(desc);
        }
        BOOL::from(true)
    }
    let mut list: Vec<MonitorDesc> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(collect), LPARAM(&mut list as *mut _ as isize));
    }
    list.sort_by_key(|m| (m.rect.left, m.rect.top));
    list
}

fn primary_monitor() -> HMONITOR {
    unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) }
}

fn cursor_monitor() -> HMONITOR {
    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
        MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST)
    }
}

/// O monitor onde a ilha deve ficar. `current`: onde ela está (usado ao seguir o mouse).
fn resolve_monitor(choice: &MonitorChoice, current: Option<HMONITOR>) -> HMONITOR {
    match choice {
        MonitorChoice::Primary => primary_monitor(),
        MonitorChoice::Mouse => current
            .filter(|m| describe_monitor(*m).is_some())
            .unwrap_or_else(cursor_monitor),
        MonitorChoice::Device(name) => monitors()
            .into_iter()
            .find(|m| m.device.eq_ignore_ascii_case(name))
            .map(|m| m.handle)
            // O monitor escolhido foi desconectado: usa o principal (sem esquecer a escolha).
            .unwrap_or_else(primary_monitor),
    }
}

/// Retângulo do monitor e geometria da ilha nele (DPI do monitor × tamanho escolhido).
fn monitor_layout(handle: HMONITOR, config: &Config) -> (RECT, Metrics) {
    let desc = describe_monitor(handle).or_else(|| describe_monitor(primary_monitor()));
    let rect = desc.map(|d| d.rect).unwrap_or(RECT { left: 0, top: 0, right: 1920, bottom: 1080 });
    let (mut dpi_x, mut dpi_y) = (96u32, 96u32);
    unsafe {
        let _ = GetDpiForMonitor(handle, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
    }
    let scale = dpi_x.max(48) as f32 / 96.0 * config.size;
    let width = (rect.right - rect.left) as f32;
    (rect, Metrics::new(scale, width, config.position))
}

/// Recoloca a janela no monitor certo, na escala certa, e refaz a região clicável.
fn relayout(hwnd: HWND) {
    if IN_RELAYOUT.with(|r| r.replace(true)) {
        return;
    }
    let target = with_state(|s| {
        let current = (s.config.monitor == MonitorChoice::Mouse).then_some(s.monitor);
        let handle = resolve_monitor(&s.config.monitor, current);
        let (rect, metrics) = monitor_layout(handle, &s.config);
        s.monitor = handle;
        s.monitor_rect = rect;
        let _ = s.island.set_metrics(metrics);
        (rect, metrics.window_size())
    });
    if let Some((rect, (w, h))) = target {
        unsafe {
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), rect.left, rect.top, w, h, SWP_NOACTIVATE);
        }
        apply_region(hwnd);
    }
    IN_RELAYOUT.with(|r| r.set(false));
}

// --- Região clicável e zona de gatilho -------------------------------------------------------

/// A faixa no topo da janela que detecta o mouse com a ilha escondida (só na zona "Só a
/// ilha": as outras zonas são vigiadas por `poll_tick`, sem capturar cliques).
fn hidden_strip(s: &State) -> Option<(i32, i32, i32)> {
    if !s.config.reveal_on_hover || s.config.trigger_zone != TriggerZone::Island {
        return None;
    }
    let shape = s.island.shape(false);
    let height = (TRIGGER_STRIP * s.island.scale()).ceil().max(1.0) as i32;
    Some((shape.x as i32, (shape.x + shape.w) as i32, height))
}

fn rect_region(left: i32, top: i32, right: i32, bottom: i32) -> HRGN {
    unsafe { CreateRectRgn(left, top, right, bottom) }
}

/// Região clicável da janela conforme o estado. Fora dela, o clique passa para o app de baixo.
fn apply_region(hwnd: HWND) {
    let Some((mode, metrics, shape, ear, strip)) = with_state(|s| {
        (s.mode, s.island.metrics(), s.island.shape(false), s.island.ear_size() as i32, hidden_strip(s))
    }) else {
        return;
    };
    unsafe {
        let rgn = match mode {
            // A ilha expandida, suas orelhas e o overshoot da mola.
            Mode::Expanded => {
                let (l, t, r, b) = metrics.expanded_bounds();
                rect_region(l, t, r, b)
            }
            // O notch compacto + a faixa das orelhas no topo. Só retângulos: uma região GDI
            // não tem antialiasing, então ela nunca deve cortar pixels desenhados (as curvas
            // ficam inteiras dentro dela e o resto é transparente).
            Mode::Compact => {
                let (left, right) = (shape.x as i32, (shape.x + shape.w) as i32);
                let body = rect_region(left, 0, right + 1, (shape.y + shape.h) as i32 + 1);
                let ears = rect_region(left - ear, 0, right + ear, ear + 1);
                CombineRgn(Some(body), Some(body), Some(ears), RGN_OR);
                let _ = DeleteObject(ears.into());
                body
            }
            Mode::Hidden => match strip {
                Some((left, right, height)) => rect_region(left, 0, right, height),
                None => rect_region(0, 0, 0, 0),
            },
        };
        SetWindowRgn(hwnd, Some(rgn), true);
    }
}

/// Região larga o bastante para qualquer forma (durante molas de mudança de largura).
fn apply_loose_region(hwnd: HWND) {
    if let Some((l, t, r, b)) = with_state(|s| s.island.metrics().expanded_bounds()) {
        unsafe {
            SetWindowRgn(hwnd, Some(rect_region(l, t, r, b)), true);
        }
    }
}

/// O cursor (coordenadas de tela) está na zona de gatilho? Retorna o monitor dela.
fn zone_hit(s: &State, pt: POINT) -> Option<HMONITOR> {
    let follow = s.config.monitor == MonitorChoice::Mouse;
    let handle = if follow {
        unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) }
    } else {
        s.monitor
    };
    let (rect, metrics) = if handle == s.monitor {
        (s.monitor_rect, s.island.metrics())
    } else {
        monitor_layout(handle, &s.config)
    };
    let strip = (TRIGGER_STRIP * metrics.scale).ceil().max(1.0) as i32;
    if pt.x < rect.left || pt.x >= rect.right || pt.y < rect.top || pt.y >= rect.top + strip {
        return None;
    }
    let x = (pt.x - rect.left) as f32;
    let hit = match s.config.trigger_zone {
        TriggerZone::Island => {
            let c = metrics.compact_shape(s.island.compact_width());
            x >= c.x && x <= c.x + c.w
        }
        TriggerZone::FullEdge => true,
        TriggerZone::Custom => {
            // Largura em DIPs do monitor (não acompanha o tamanho da ilha).
            let half = s.config.trigger_width as f32 * metrics.scale / s.config.size / 2.0;
            (x - metrics.center).abs() <= half
        }
    };
    hit.then_some(handle)
}

/// O timer de vigia do cursor é necessário agora?
fn poll_wanted(s: &State) -> bool {
    let watching_hidden = s.mode == Mode::Hidden
        && s.config.reveal_on_hover
        && !s.hidden_for_fullscreen
        && (s.config.trigger_zone != TriggerZone::Island
            || s.config.monitor == MonitorChoice::Mouse
            || s.zone_since.is_some());
    watching_hidden || (s.mode == Mode::Compact && s.zone_reveal)
}

fn update_poll(hwnd: HWND) {
    let Some((wanted, running)) = with_state(|s| {
        let wanted = poll_wanted(s);
        let running = std::mem::replace(&mut s.poll_running, wanted);
        (wanted, running)
    }) else {
        return;
    };
    unsafe {
        match (wanted, running) {
            (true, false) => {
                SetTimer(Some(hwnd), TIMER_POLL, POLL_MS, None);
            }
            (false, true) => {
                let _ = KillTimer(Some(hwnd), TIMER_POLL);
            }
            _ => {}
        }
    }
}

enum PollAction {
    Keep,
    Reveal(HMONITOR),
    Leave,
}

fn poll_tick(hwnd: HWND) {
    let mut pt = POINT::default();
    if unsafe { GetCursorPos(&mut pt) }.is_err() {
        return;
    }
    let inside = cursor_inside(hwnd);
    let action = with_state(|s| match s.mode {
        Mode::Hidden if s.config.reveal_on_hover && !s.hidden_for_fullscreen => match zone_hit(s, pt) {
            Some(handle) => {
                let since = *s.zone_since.get_or_insert_with(Instant::now);
                if since.elapsed().as_millis() as u32 >= s.config.reveal_delay_ms {
                    PollAction::Reveal(handle)
                } else {
                    PollAction::Keep
                }
            }
            None => {
                s.zone_since = None;
                PollAction::Keep // `update_poll` decide se continua
            }
        },
        // Apareceu pela zona: fica enquanto o cursor estiver nela; entrou na ilha, o
        // rastreio normal do mouse assume.
        Mode::Compact if s.zone_reveal => {
            if inside {
                s.zone_reveal = false;
                PollAction::Keep
            } else if zone_hit(s, pt).is_some() {
                PollAction::Keep
            } else {
                s.zone_reveal = false;
                PollAction::Leave
            }
        }
        _ => PollAction::Keep,
    });
    match action {
        Some(PollAction::Reveal(handle)) => reveal(hwnd, Some(handle), true),
        Some(PollAction::Leave) => schedule_hide(hwnd),
        _ => {}
    }
    update_poll(hwnd);
}

/// Mostra a ilha compacta (no monitor `handle`, se ela segue o mouse).
fn reveal(hwnd: HWND, handle: Option<HMONITOR>, by_zone: bool) {
    let moved = with_state(|s| {
        s.zone_since = None;
        match handle {
            Some(h) if s.config.monitor == MonitorChoice::Mouse && h != s.monitor => {
                s.monitor = h;
                true
            }
            _ => false,
        }
    });
    if moved == Some(true) {
        relayout(hwnd);
    }
    go(hwnd, Mode::Compact);
    // Depois de `go` (que zera a marca ao sair do compacto): o cursor ainda não está na ilha.
    if by_zone && !cursor_inside(hwnd) {
        with_state(|s| s.zone_reveal = true);
        update_poll(hwnd);
    }
}

// --- Estados --------------------------------------------------------------------------------

/// Estado de repouso: escondida, ou compacta quando algo pede a ilha sempre à vista.
fn rest_mode(s: &State) -> Mode {
    let keep = s.preview
        || s.config.always_visible
        || (s.config.visible_while_playing && s.island.widgets_want_visible());
    if keep {
        Mode::Compact
    } else {
        Mode::Hidden
    }
}

/// Muda de estado: anima a ilha e ajusta a região clicável.
fn go(hwnd: HWND, mode: Mode) {
    let Some((prev, rest)) = with_state(|s| (std::mem::replace(&mut s.mode, mode), rest_mode(s))) else {
        return;
    };
    if prev == mode {
        return;
    }
    let back_to_rest = mode == Mode::Hidden || mode == rest;
    unsafe {
        let _ = KillTimer(Some(hwnd), TIMER_SETTLE);
        let _ = KillTimer(Some(hwnd), TIMER_EXPAND);
        if back_to_rest {
            let _ = KillTimer(Some(hwnd), TIMER_HOTKEY_IDLE);
        }
    }
    with_state(|s| {
        if back_to_rest {
            s.opened_by_hotkey = false;
        }
        if mode != Mode::Compact {
            s.zone_reveal = false;
        }
        let _ = s.island.set_state(mode != Mode::Hidden, mode == Mode::Expanded);
    });

    let grows = matches!((prev, mode), (_, Mode::Expanded) | (Mode::Hidden, Mode::Compact));
    if grows {
        // A região cresce antes da animação, para o mouse não "cair" para fora dela.
        apply_region(hwnd);
    } else {
        // A região encolhe só depois que a mola assentar.
        unsafe {
            SetTimer(Some(hwnd), TIMER_SETTLE, settle_ms(), None);
        }
    }
    update_poll(hwnd);
}

/// Leva a ilha ao estado de repouso, se nada a estiver segurando (mouse em cima, aberta
/// pelo atalho, arrasto, tela cheia). Não mexe na ilha expandida.
fn settle_rest(hwnd: HWND) {
    let Some((mode, rest, busy)) = with_state(|s| {
        let busy = s.hidden_for_fullscreen || s.drag.is_some() || s.zone_reveal || s.opened_by_hotkey;
        (s.mode, rest_mode(s), busy)
    }) else {
        return;
    };
    if busy {
        return;
    }
    match (mode, rest) {
        (Mode::Hidden, Mode::Compact) => go(hwnd, Mode::Compact),
        (Mode::Compact, Mode::Hidden) if !cursor_inside(hwnd) => go(hwnd, Mode::Hidden),
        _ => {}
    }
}

unsafe extern "system" fn on_foreground_changed(
    _hook: HWINEVENTHOOK,
    _event: u32,
    foreground: HWND,
    _id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    let Some(hwnd) = with_state(|s| s.hwnd) else { return };
    let _ = SetWindowPos(
        hwnd,
        Some(HWND_TOPMOST),
        0,
        0,
        0,
        0,
        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
    );
    update_fullscreen_visibility(hwnd);
    // Aberta pelo atalho e o usuário foi para outro app sem passar pela ilha: fecha (se o
    // fechamento automático estiver ligado). A barra de tarefas e as janelas do próprio app
    // (menu da bandeja, configurações) não contam: clicar no ícone da bandeja ativa a barra
    // antes de o clique chegar, e a ilha fecharia e reabriria em seguida.
    let close = with_state(|s| {
        (s.opened_by_hotkey && !s.hovered_since_open && s.config.hotkey_auto_close_s > 0)
            .then(|| rest_mode(s))
    })
    .flatten();
    if let Some(rest) = close {
        if !is_shell_or_own(foreground) && !cursor_inside(hwnd) {
            go(hwnd, rest);
        }
    }
}

fn class_name(window: HWND) -> String {
    let mut class = [0u16; 64];
    let len = unsafe { GetClassNameW(window, &mut class) }.max(0) as usize;
    String::from_utf16_lossy(&class[..len])
}

/// Barra de tarefas (e o menu de ícones ocultos da bandeja) ou janela deste processo?
fn is_shell_or_own(window: HWND) -> bool {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
    if pid == std::process::id() {
        return true;
    }
    matches!(
        class_name(window).as_str(),
        "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "NotifyIconOverflowWindow"
            | "TopLevelWindowForOverflowXamlIsland"
    )
}

/// A janela em primeiro plano cobre o monitor inteiro (jogo/vídeo sem borda)?
fn foreground_covers(monitor: RECT) -> bool {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_invalid() || is_shell_or_own(fg) {
            return false;
        }
        if matches!(class_name(fg).as_str(), "Progman" | "WorkerW") {
            return false; // área de trabalho
        }
        // Janela maximizada comum (com barra de título): com a barra de tarefas escondida
        // sozinha, ou num monitor sem barra, ela também cobre o monitor inteiro.
        let style = WINDOW_STYLE(GetWindowLongW(fg, GWL_STYLE) as u32);
        if IsZoomed(fg).as_bool() && style.contains(WS_CAPTION) {
            return false;
        }
        let mut r = RECT::default();
        if GetWindowRect(fg, &mut r).is_err() {
            return false;
        }
        r.left <= monitor.left && r.top <= monitor.top && r.right >= monitor.right && r.bottom >= monitor.bottom
    }
}

fn track_mouse_leave(hwnd: HWND) {
    let mut tme = TRACKMOUSEEVENT {
        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_LEAVE,
        hwndTrack: hwnd,
        dwHoverTime: 0,
    };
    unsafe {
        let _ = TrackMouseEvent(&mut tme);
    }
}

/// O cursor está de fato sobre a ilha visível? (Um WM_MOUSELEAVE pode chegar sem o mouse
/// ter saído, por exemplo quando outra janela aparece sob um cursor parado.)
fn cursor_inside(hwnd: HWND) -> bool {
    let mut pt = POINT::default();
    unsafe {
        if GetCursorPos(&mut pt).is_err() || !ScreenToClient(hwnd, &mut pt).as_bool() {
            return false;
        }
    }
    with_state(|s| {
        s.mode != Mode::Hidden && s.island.current_shape().contains(pt.x as f32, pt.y as f32)
    })
    .unwrap_or(false)
}

/// Agenda o fechamento quando o mouse sai, exceto se a ilha foi aberta pelo atalho e o
/// mouse ainda nem passou por ela.
fn schedule_hide(hwnd: HWND) {
    let delay = with_state(|s| {
        let pinned = s.opened_by_hotkey && !s.hovered_since_open;
        (s.mode != Mode::Hidden && !pinned && s.drag.is_none()).then_some(s.config.hide_delay_ms)
    })
    .flatten();
    if let Some(delay) = delay {
        unsafe {
            SetTimer(Some(hwnd), TIMER_HIDE, delay.max(1), None);
        }
    }
}

/// Atalho (ou ícone da bandeja, `from_tray`): abre no estado escolhido, ou fecha.
fn on_hotkey(hwnd: HWND, from_tray: bool) {
    let Some((mode, rest, action, opens, auto_close, follow)) = with_state(|s| {
        (
            s.mode,
            rest_mode(s),
            s.config.hotkey_action,
            s.config.hotkey_opens,
            s.config.hotkey_auto_close_s,
            s.config.monitor == MonitorChoice::Mouse,
        )
    }) else {
        return;
    };
    let mut target = match opens {
        OpenTarget::Expanded => Mode::Expanded,
        OpenTarget::Compact => Mode::Compact,
    };
    // Compacta já é o repouso (sempre visível): o atalho expande.
    if target == Mode::Compact && rest == Mode::Compact {
        target = Mode::Expanded;
    }
    let is_open = mode == Mode::Expanded || (mode == target && mode != rest);
    if is_open {
        if from_tray || action == HotkeyAction::Toggle {
            let close_to = if mode == Mode::Expanded && cursor_inside(hwnd) { Mode::Compact } else { rest };
            go(hwnd, close_to);
        }
        return;
    }

    // Seguindo o mouse: abre no monitor onde ele está.
    if follow && mode == Mode::Hidden {
        let here = cursor_monitor();
        if with_state(|s| std::mem::replace(&mut s.monitor, here) != here) == Some(true) {
            relayout(hwnd);
        }
    }
    with_state(|s| {
        s.opened_by_hotkey = true;
        s.hovered_since_open = false;
        s.zone_reveal = false;
    });
    go(hwnd, target);
    if cursor_inside(hwnd) {
        with_state(|s| s.hovered_since_open = true);
    }
    if auto_close > 0 {
        unsafe {
            SetTimer(Some(hwnd), TIMER_HOTKEY_IDLE, auto_close * 1000, None);
        }
    }
}

/// Esconde a janela enquanto houver vídeo/jogo/apresentação em tela cheia.
fn update_fullscreen_visibility(hwnd: HWND) {
    let Some((enabled, monitor)) = with_state(|s| (s.config.hide_in_fullscreen, s.monitor_rect)) else {
        return;
    };
    let fullscreen = enabled
        && (matches!(
            unsafe { SHQueryUserNotificationState() },
            Ok(QUNS_BUSY | QUNS_RUNNING_D3D_FULL_SCREEN | QUNS_PRESENTATION_MODE)
        ) || foreground_covers(monitor));
    let changed = with_state(|s| std::mem::replace(&mut s.hidden_for_fullscreen, fullscreen) != fullscreen);
    if changed != Some(true) {
        return;
    }
    if fullscreen {
        go(hwnd, Mode::Hidden);
    }
    unsafe {
        let _ = ShowWindow(hwnd, if fullscreen { SW_HIDE } else { SW_SHOWNOACTIVATE });
    }
    if !fullscreen {
        settle_rest(hwnd);
    }
    update_poll(hwnd);
}

// --- Configurações --------------------------------------------------------------------------

fn register_hotkey(s: &mut State) {
    unsafe {
        let _ = UnregisterHotKey(Some(s.hwnd), HOTKEY_TOGGLE);
    }
    s.hotkey_registered = s.config.toggle_hotkey.filter(|h| try_register(s.hwnd, *h));
    tray::set_hotkey_label(s.hotkey_registered.map(|h| h.to_string()));
}

fn try_register(hwnd: HWND, hotkey: Hotkey) -> bool {
    unsafe { RegisterHotKey(Some(hwnd), HOTKEY_TOGGLE, hotkey.modifiers | MOD_NOREPEAT, hotkey.key.0 as u32).is_ok() }
}

/// Aplica as diferenças entre a configuração já aplicada e a atual.
fn apply_config(hwnd: HWND) {
    let Some((old, new)) = with_state(|s| (std::mem::replace(&mut s.applied, s.config.clone()), s.config.clone())) else {
        return;
    };
    if old.animation != new.animation {
        set_animation_speed(new.animation.factor());
    }
    if old.blur != new.blur {
        set_host_backdrop(hwnd, new.blur);
    }
    if old.blur != new.blur || old.opacity != new.opacity {
        with_state(|s| s.island.set_material(material_for(&new)));
    }
    if old.toggle_hotkey != new.toggle_hotkey {
        with_state(register_hotkey);
    }
    if old.monitor != new.monitor || old.size != new.size || old.position != new.position {
        relayout(hwnd);
    } else {
        apply_region(hwnd);
    }
    if old.hide_in_fullscreen != new.hide_in_fullscreen {
        update_fullscreen_visibility(hwnd);
    }
    settle_rest(hwnd);
    update_poll(hwnd);
    if with_state(|s| s.dirty) == Some(true) {
        unsafe {
            SetTimer(Some(hwnd), TIMER_SAVE, SAVE_DELAY_MS, None);
        }
    }
    crate::settings::refresh();
}

fn save_now() {
    with_state(|s| {
        if std::mem::take(&mut s.dirty) {
            if let Err(e) = s.config.save() {
                eprintln!("não foi possível salvar as configurações: {e}");
            }
        }
    });
}

fn post_apply() {
    if let Some(hwnd) = with_state(|s| s.hwnd) {
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_APPLY_CONFIG, WPARAM(0), LPARAM(0));
        }
    }
}

/// Cópia da configuração atual.
pub fn config() -> Option<Config> {
    with_state(|s| s.config.clone())
}

/// Altera a configuração; a ilha aplica a mudança logo em seguida e o arquivo é gravado.
pub fn update_config(f: impl FnOnce(&mut Config)) {
    let changed = with_state(|s| {
        let before = s.config.clone();
        f(&mut s.config);
        s.config.clamp();
        let changed = s.config != before;
        s.dirty |= changed;
        changed
    });
    if changed == Some(true) {
        post_apply();
    }
}

/// O atalho configurado está registrado? (`false` = outro programa já usa a combinação.)
pub fn hotkey_registered() -> bool {
    with_state(|s| s.config.toggle_hotkey.is_none() || s.hotkey_registered == s.config.toggle_hotkey)
        .unwrap_or(false)
}

/// Tenta trocar o atalho. Se a combinação estiver em uso, mantém o anterior e retorna `false`.
pub fn try_set_hotkey(hotkey: Option<Hotkey>) -> bool {
    let ok = with_state(|s| {
        unsafe {
            let _ = UnregisterHotKey(Some(s.hwnd), HOTKEY_TOGGLE);
        }
        let ok = hotkey.is_none_or(|h| try_register(s.hwnd, h));
        if ok {
            s.dirty |= s.config.toggle_hotkey != hotkey;
            s.config.toggle_hotkey = hotkey;
            s.applied.toggle_hotkey = hotkey;
            s.hotkey_registered = hotkey;
            tray::set_hotkey_label(hotkey.map(|h| h.to_string()));
        } else {
            register_hotkey(s);
        }
        ok
    })
    .unwrap_or(false);
    post_apply();
    ok
}

/// Desliga o atalho enquanto a tela de configurações grava um novo (senão ele dispara).
pub fn suspend_hotkey(suspend: bool) {
    with_state(|s| {
        if suspend {
            unsafe {
                let _ = UnregisterHotKey(Some(s.hwnd), HOTKEY_TOGGLE);
            }
            s.hotkey_registered = None;
        } else {
            register_hotkey(s);
        }
    });
}

/// Pré-visualização: mantém a ilha compacta à vista e permite arrastá-la.
pub fn set_preview(on: bool) {
    let changed = with_state(|s| std::mem::replace(&mut s.preview, on) != on);
    if changed == Some(true) {
        post_apply();
    }
}

pub fn graphics() -> Option<(Compositor, Graphics)> {
    with_state(|s| s.island.graphics())
}

/// Monitor onde a ilha está agora.
pub fn current_monitor() -> Option<HMONITOR> {
    with_state(|s| s.monitor)
}

// --- Mensagens ------------------------------------------------------------------------------

fn point_from_lparam(lparam: LPARAM) -> (f32, f32) {
    let x = (lparam.0 & 0xFFFF) as i16 as f32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
    (x, y)
}

/// Arrasto em andamento: move a ilha (só na horizontal) e atualiza a posição salva.
fn drag_to(hwnd: HWND, x: f32) {
    let moved = with_state(|s| {
        let drag = s.drag.as_mut()?;
        if !drag.moved && (x - drag.start_x).abs() < DRAG_THRESHOLD {
            return Some(false);
        }
        drag.moved = true;
        let grab_dx = drag.grab_dx;
        let mut metrics = s.island.metrics();
        let position = metrics.position_for(x - grab_dx);
        metrics.center = metrics.center_for(position);
        s.config.position = position;
        s.applied.position = position;
        s.dirty = true;
        let _ = s.island.set_metrics(metrics);
        Some(true)
    })
    .flatten();
    if moved == Some(true) {
        apply_region(hwnd);
        crate::settings::refresh();
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        // Clicar na ilha nunca ativa a janela nem rouba o foco de outro app.
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),

        // Na pré-visualização, a ilha compacta é arrastável: cursor de mover na horizontal.
        WM_SETCURSOR => {
            let draggable = with_state(|s| s.preview && s.mode == Mode::Compact) == Some(true);
            if draggable && cursor_inside(hwnd) {
                if let Ok(cursor) = LoadCursorW(None, IDC_SIZEWE) {
                    SetCursor(Some(cursor));
                    return LRESULT(1);
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }

        WM_LBUTTONDOWN => {
            let (x, y) = point_from_lparam(lparam);
            let grabbed = with_state(|s| {
                let shape = s.island.current_shape();
                if s.preview && s.mode == Mode::Compact && shape.contains(x, y) {
                    s.drag = Some(Drag { start_x: x, grab_dx: x - s.island.metrics().center, moved: false });
                    true
                } else {
                    false
                }
            });
            if grabbed == Some(true) {
                SetCapture(hwnd);
            }
            LRESULT(0)
        }

        WM_CAPTURECHANGED => {
            with_state(|s| s.drag = None);
            LRESULT(0)
        }

        WM_MOUSEMOVE => {
            let (x, y) = point_from_lparam(lparam);
            if with_state(|s| s.drag.is_some()) == Some(true) {
                drag_to(hwnd, x);
                return LRESULT(0);
            }
            let Some((first, mode, inside, reveal_delay, hover_expand, expand_delay)) = with_state(|s| {
                let first = !s.tracking_mouse;
                s.tracking_mouse = true;
                // Escondida, "dentro" é a faixa de gatilho colada no topo. (Logo depois de
                // esconder, a região ainda é a anterior até a mola assentar, então não dá
                // para assumir que todo movimento veio da faixa.)
                let inside = if s.mode == Mode::Hidden {
                    hidden_strip(s).is_some_and(|(left, right, height)| {
                        x >= left as f32 && x <= right as f32 && y < height as f32
                    })
                } else {
                    s.island.current_shape().contains(x, y)
                };
                if inside && s.mode != Mode::Hidden {
                    s.hovered_since_open = true;
                    s.zone_reveal = false;
                }
                (
                    first,
                    s.mode,
                    inside,
                    s.config.reveal_delay_ms,
                    s.config.expand_on_hover,
                    s.config.expand_delay_ms,
                )
            }) else {
                return LRESULT(0);
            };
            if first {
                track_mouse_leave(hwnd);
            }
            if inside {
                let _ = KillTimer(Some(hwnd), TIMER_HIDE);
                match mode {
                    Mode::Hidden if reveal_delay == 0 => reveal(hwnd, None, false),
                    Mode::Hidden => {
                        // Espera o atraso: o timer de vigia confere se o mouse continua no topo.
                        with_state(|s| {
                            s.zone_since.get_or_insert_with(Instant::now);
                        });
                        update_poll(hwnd);
                    }
                    // Reinicia a cada movimento: expande quando o mouse para em cima.
                    Mode::Compact if hover_expand => {
                        SetTimer(Some(hwnd), TIMER_EXPAND, expand_delay.max(1), None);
                    }
                    _ => {}
                }
            } else {
                let _ = KillTimer(Some(hwnd), TIMER_EXPAND);
                schedule_hide(hwnd);
            }
            LRESULT(0)
        }

        WM_MOUSELEAVE => {
            if with_state(|s| s.drag.is_some()) == Some(true) {
                return LRESULT(0);
            }
            with_state(|s| s.tracking_mouse = false);
            let _ = KillTimer(Some(hwnd), TIMER_EXPAND);
            schedule_hide(hwnd);
            LRESULT(0)
        }

        WM_TIMER => {
            let id = wparam.0;
            match id {
                TIMER_FULLSCREEN => {
                    update_fullscreen_visibility(hwnd);
                    return LRESULT(0);
                }
                TIMER_POLL => {
                    poll_tick(hwnd);
                    return LRESULT(0);
                }
                _ => {}
            }
            // Os demais timers são one-shot.
            let _ = KillTimer(Some(hwnd), id);
            match id {
                TIMER_EXPAND => go(hwnd, Mode::Expanded),
                TIMER_HIDE => {
                    if cursor_inside(hwnd) {
                        // Alarme falso: continua aberta e volta a vigiar a saída do mouse.
                        with_state(|s| s.tracking_mouse = true);
                        track_mouse_leave(hwnd);
                    } else if let Some(rest) = with_state(|s| rest_mode(s)) {
                        go(hwnd, rest);
                    }
                }
                TIMER_HOTKEY_IDLE => {
                    let untouched = with_state(|s| (!s.hovered_since_open).then(|| rest_mode(s))).flatten();
                    if let Some(rest) = untouched {
                        if !cursor_inside(hwnd) {
                            go(hwnd, rest);
                        }
                    }
                }
                TIMER_SETTLE => {
                    apply_region(hwnd);
                    with_state(|s| s.island.on_settled());
                }
                TIMER_SAVE => save_now(),
                _ => {}
            }
            LRESULT(0)
        }

        WM_HOTKEY => {
            if wparam.0 as i32 == HOTKEY_TOGGLE {
                on_hotkey(hwnd, false);
            }
            LRESULT(0)
        }

        // Clique no ícone da bandeja ou "Abrir ilha" no menu: abre/fecha sempre.
        WM_ISLAND_TOGGLE => {
            on_hotkey(hwnd, true);
            LRESULT(0)
        }

        WM_OPEN_SETTINGS => {
            crate::settings::open();
            LRESULT(0)
        }

        WM_APPLY_CONFIG => {
            apply_config(hwnd);
            LRESULT(0)
        }

        WM_LBUTTONUP => {
            let _ = KillTimer(Some(hwnd), TIMER_EXPAND);
            // Fim de um arrasto: não é clique.
            let drag = with_state(|s| s.drag.take()).flatten();
            if drag.is_some() {
                let _ = ReleaseCapture();
            }
            if drag.is_some_and(|d| d.moved) {
                post_apply(); // grava a posição nova
                return LRESULT(0);
            }
            let (x, y) = point_from_lparam(lparam);
            match with_state(|s| (s.mode, s.config.compact_click)) {
                // Clique na faixa do topo (escondida): expande na hora.
                Some((Mode::Hidden, _)) => go(hwnd, Mode::Expanded),
                Some((Mode::Compact, click)) => {
                    let handled = click == CompactClick::PlayPause
                        && with_state(|s| s.island.primary_action()).and_then(|r| r.ok()) == Some(true);
                    if !handled {
                        go(hwnd, Mode::Expanded);
                    }
                }
                // Expandida: o clique vai para os widgets (ex.: play/pause).
                Some((Mode::Expanded, _)) => {
                    with_state(|s| s.island.click(x, y));
                }
                None => {}
            }
            LRESULT(0)
        }

        WM_WIDGET => {
            let compact_changed = with_state(|s| s.island.on_widget_message(wparam.0))
                .and_then(|r| r.ok())
                .unwrap_or(false);
            if compact_changed {
                match with_state(|s| s.mode) {
                    // Escondida: só a faixa de gatilho muda de largura.
                    Some(Mode::Hidden) => apply_region(hwnd),
                    // Compacta: libera a área durante a mola e recalcula quando assentar.
                    Some(Mode::Compact) => {
                        apply_loose_region(hwnd);
                        SetTimer(Some(hwnd), TIMER_SETTLE, settle_ms(), None);
                    }
                    _ => {}
                }
            }
            // Começou/parou de tocar: pode mudar o repouso ("visível enquanto toca mídia").
            settle_rest(hwnd);
            LRESULT(0)
        }

        // Botão direito na ilha: o mesmo menu da bandeja, na posição do cursor.
        WM_RBUTTONUP => {
            if let Some(tray) = with_state(|s| s.tray) {
                let _ = PostMessageW(Some(tray), WM_TRAY_MENU, WPARAM(0), LPARAM(0));
            }
            LRESULT(0)
        }

        WM_DPICHANGED | WM_DISPLAYCHANGE => {
            relayout(hwnd);
            LRESULT(0)
        }

        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }

        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
