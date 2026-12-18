//! HWND da ilha: estilos, posicionamento, estados (escondida/compacta/expandida),
//! região clicável, atalho global e topmost.

use std::cell::RefCell;

use windows::core::{w, Result, BOOL};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_USE_HOSTBACKDROPBRUSH,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DWM_WINDOW_CORNER_PREFERENCE,
};
use windows::Win32::Graphics::Gdi::{
    CombineRgn, CreateRectRgn, DeleteObject, GetMonitorInfoW, RGN_OR, MonitorFromPoint, ScreenToClient,
    SetWindowRgn, HRGN, MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{SetWinEventHook, HWINEVENTHOOK};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, TrackMouseEvent, MOD_NOREPEAT, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows::Win32::UI::Shell::{
    SHQueryUserNotificationState, QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::config::Config;
use crate::island::{Backdrop, Island, Metrics, SPRING_COLLAPSE, SPRING_HIDE, SPRING_RESIZE};
use crate::widgets::media::MediaWidget;
use crate::widgets::{Widget, WM_WIDGET};

const TIMER_EXPAND: usize = 1;
const TIMER_HIDE: usize = 2;
const TIMER_SETTLE: usize = 3;
/// Periódico (não é one-shot): checa se há app em tela cheia.
const TIMER_FULLSCREEN: usize = 4;
/// Aberta pelo atalho e o mouse nunca chegou nela: fecha sozinha.
const TIMER_HOTKEY_IDLE: usize = 5;

const HOTKEY_TOGGLE: i32 = 1;

const HOVER_EXPAND_DELAY_MS: u32 = 350;
const LEAVE_DELAY_MS: u32 = 350;
const HOTKEY_IDLE_MS: u32 = 5000;
const FULLSCREEN_POLL_MS: u32 = 1000;
/// Altura (DIPs) da faixa invisível no topo que faz a ilha escondida descer.
const TRIGGER_STRIP: f32 = 2.0;

/// Tempo para as molas assentarem antes de encolher a região clicável.
fn settle_ms() -> u32 {
    let longest = SPRING_COLLAPSE
        .settle_s()
        .max(SPRING_RESIZE.settle_s())
        .max(SPRING_HIDE.settle_s());
    (longest * 1000.0) as u32 + 40
}

/// DWMWA_COLOR_NONE: remove a borda que o Windows 11 desenha em algumas janelas.
const DWMWA_COLOR_NONE: u32 = 0xFFFF_FFFE;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    /// Acima da tela; só uma faixa fina no topo detecta o mouse.
    Hidden,
    /// Notch compacto visível.
    Compact,
    Expanded,
}

struct State {
    hwnd: HWND,
    island: Island,
    config: Config,
    mode: Mode,
    tracking_mouse: bool,
    hidden_for_fullscreen: bool,
    /// Aberta pelo atalho: só fecha por saída do mouse depois que ele entrar nela.
    opened_by_hotkey: bool,
    hovered_since_open: bool,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

/// Roda `f` com o estado, se ele não estiver emprestado (proteção contra reentrância).
fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|cell| cell.try_borrow_mut().ok()?.as_mut().map(f))
}

pub fn run() -> Result<()> {
    let config = Config::load();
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

        let backdrop = Backdrop::from_env();
        configure_dwm(hwnd, backdrop);

        let metrics = metrics_for(hwnd);
        // A ordem define o índice de cada widget (usado no wParam de WM_WIDGET).
        let widgets: Vec<Box<dyn Widget>> = vec![Box::new(MediaWidget::new(hwnd, 0))];
        let island = Island::new(hwnd, metrics, backdrop, widgets)?;

        if let Some(hotkey) = config.toggle_hotkey {
            if let Err(e) = RegisterHotKey(
                Some(hwnd),
                HOTKEY_TOGGLE,
                hotkey.modifiers | MOD_NOREPEAT,
                hotkey.key.0 as u32,
            ) {
                // Outro app já usa a combinação: segue sem atalho.
                eprintln!("não foi possível registrar o atalho {hotkey:?}: {e:?}");
            }
        }

        STATE.with(|cell| {
            *cell.borrow_mut() = Some(State {
                hwnd,
                island,
                config,
                mode: Mode::Hidden,
                tracking_mouse: false,
                hidden_for_fullscreen: false,
                opened_by_hotkey: false,
                hovered_since_open: false,
            })
        });

        place_window(hwnd, metrics);
        apply_region(hwnd);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        SetTimer(Some(hwnd), TIMER_FULLSCREEN, FULLSCREEN_POLL_MS, None);

        // Outro app virou o primeiro plano: reafirma o topmost e fecha a ilha aberta pelo atalho.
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
    }
    Ok(())
}

unsafe fn configure_dwm(hwnd: HWND, backdrop: Backdrop) {
    let enable = BOOL::from(true);
    let corner = DWMWCP_DONOTROUND;
    let border = DWMWA_COLOR_NONE;
    if backdrop == Backdrop::Host {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_HOSTBACKDROPBRUSH,
            &enable as *const _ as _,
            std::mem::size_of::<BOOL>() as u32,
        );
    }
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

fn metrics_for(hwnd: HWND) -> Metrics {
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
    Metrics {
        scale: dpi as f32 / 96.0,
    }
}

/// Centraliza horizontalmente, colada no topo do monitor principal.
fn place_window(hwnd: HWND, metrics: Metrics) {
    unsafe {
        let monitor = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let _ = GetMonitorInfoW(monitor, &mut info);
        let m: RECT = info.rcMonitor;
        let (w, h) = metrics.window_size();
        let x = m.left + (m.right - m.left - w) / 2;
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, m.top, w, h, SWP_NOACTIVATE);
    }
}

/// Região clicável da janela conforme o estado. Fora dela, o clique passa para o app de baixo.
fn apply_region(hwnd: HWND) {
    let Some((mode, shape, reveal, scale, ear)) = with_state(|s| {
        (
            s.mode,
            s.island.shape(false),
            s.config.reveal_on_hover,
            s.island.scale(),
            s.island.ear_size() as i32,
        )
    }) else {
        return;
    };
    unsafe {
        let rgn = match mode {
            // Janela inteira: a ilha expandida (e sua mola) ocupa quase tudo.
            Mode::Expanded => None,
            // O notch compacto + a faixa das orelhas no topo. Só retângulos: uma região GDI
            // não tem antialiasing, então ela nunca deve cortar pixels desenhados (as curvas
            // ficam inteiras dentro dela e o resto é transparente).
            Mode::Compact => {
                let (left, right) = (shape.x as i32, (shape.x + shape.w) as i32);
                let body = CreateRectRgn(left, 0, right + 1, (shape.y + shape.h) as i32 + 1);
                let ears = CreateRectRgn(left - ear, 0, right + ear, ear + 1);
                CombineRgn(Some(body), Some(body), Some(ears), RGN_OR);
                let _ = DeleteObject(ears.into());
                Some(body)
            }
            // Escondida: só uma faixa fina colada no topo (ou nada, se o hover estiver desligado).
            Mode::Hidden if reveal => Some(CreateRectRgn(
                shape.x as i32,
                0,
                (shape.x + shape.w) as i32,
                (TRIGGER_STRIP * scale).ceil().max(1.0) as i32,
            )),
            Mode::Hidden => Some(CreateRectRgn(0, 0, 0, 0)),
        };
        SetWindowRgn(hwnd, rgn.map(|r: HRGN| r), true);
    }
}

/// Muda de estado: anima a ilha e ajusta a região clicável.
fn go(hwnd: HWND, mode: Mode) {
    let Some(prev) = with_state(|s| std::mem::replace(&mut s.mode, mode)) else {
        return;
    };
    if prev == mode {
        return;
    }
    unsafe {
        let _ = KillTimer(Some(hwnd), TIMER_SETTLE);
        let _ = KillTimer(Some(hwnd), TIMER_EXPAND);
        if mode != Mode::Expanded {
            let _ = KillTimer(Some(hwnd), TIMER_HOTKEY_IDLE);
        }
    }
    with_state(|s| {
        if mode == Mode::Hidden {
            s.opened_by_hotkey = false;
        }
        let _ = s.island.set_state(mode != Mode::Hidden, mode == Mode::Expanded);
    });

    let grows = matches!(
        (prev, mode),
        (_, Mode::Expanded) | (Mode::Hidden, Mode::Compact)
    );
    if grows {
        // A região cresce antes da animação, para o mouse não "cair" para fora dela.
        apply_region(hwnd);
    } else {
        // A região encolhe só depois que a mola assentar.
        unsafe {
            SetTimer(Some(hwnd), TIMER_SETTLE, settle_ms(), None);
        }
    }
}

unsafe extern "system" fn on_foreground_changed(
    _hook: HWINEVENTHOOK,
    _event: u32,
    _hwnd: HWND,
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
    // Aberta pelo atalho e o usuário foi para outro app sem passar pela ilha: fecha.
    let pinned = with_state(|s| s.opened_by_hotkey && !s.hovered_since_open) == Some(true);
    if pinned && !cursor_inside(hwnd) {
        go(hwnd, Mode::Hidden);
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
    let should = with_state(|s| {
        s.mode != Mode::Hidden && !(s.opened_by_hotkey && !s.hovered_since_open)
    });
    if should == Some(true) {
        unsafe {
            SetTimer(Some(hwnd), TIMER_HIDE, LEAVE_DELAY_MS, None);
        }
    }
}

fn on_hotkey(hwnd: HWND) {
    let Some(mode) = with_state(|s| s.mode) else { return };
    if mode == Mode::Expanded {
        go(hwnd, if cursor_inside(hwnd) { Mode::Compact } else { Mode::Hidden });
        return;
    }
    with_state(|s| {
        s.opened_by_hotkey = true;
        s.hovered_since_open = false;
    });
    go(hwnd, Mode::Expanded);
    if cursor_inside(hwnd) {
        with_state(|s| s.hovered_since_open = true);
    }
    unsafe {
        SetTimer(Some(hwnd), TIMER_HOTKEY_IDLE, HOTKEY_IDLE_MS, None);
    }
}

/// Esconde a janela enquanto houver vídeo/jogo/apresentação em tela cheia.
fn update_fullscreen_visibility(hwnd: HWND) {
    let fullscreen = matches!(
        unsafe { SHQueryUserNotificationState() },
        Ok(QUNS_BUSY | QUNS_RUNNING_D3D_FULL_SCREEN | QUNS_PRESENTATION_MODE)
    );
    let changed = with_state(|s| {
        let changed = s.hidden_for_fullscreen != fullscreen;
        s.hidden_for_fullscreen = fullscreen;
        changed
    });
    if changed == Some(true) {
        if fullscreen {
            go(hwnd, Mode::Hidden);
        }
        unsafe {
            let _ = ShowWindow(hwnd, if fullscreen { SW_HIDE } else { SW_SHOWNOACTIVATE });
        }
    }
}

fn point_from_lparam(lparam: LPARAM) -> (f32, f32) {
    let x = (lparam.0 & 0xFFFF) as i16 as f32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
    (x, y)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        // Clicar na ilha nunca ativa a janela nem rouba o foco de outro app.
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),

        WM_MOUSEMOVE => {
            let (x, y) = point_from_lparam(lparam);
            let Some((first, mode, inside, reveal, hover_expand)) = with_state(|s| {
                let first = !s.tracking_mouse;
                s.tracking_mouse = true;
                // Escondida, "dentro" é a faixa de gatilho colada no topo. (Logo depois de
                // esconder, a região ainda é a janela inteira até a mola assentar, então
                // não dá para assumir que todo movimento veio da faixa.)
                let inside = if s.mode == Mode::Hidden {
                    let compact = s.island.shape(false);
                    let strip = (TRIGGER_STRIP * s.island.scale()).ceil().max(1.0);
                    x >= compact.x && x <= compact.x + compact.w && y < strip
                } else {
                    s.island.current_shape().contains(x, y)
                };
                if inside {
                    s.hovered_since_open = true;
                }
                (first, s.mode, inside, s.config.reveal_on_hover, s.config.expand_on_hover)
            }) else {
                return LRESULT(0);
            };
            if first {
                track_mouse_leave(hwnd);
            }
            if inside {
                let _ = KillTimer(Some(hwnd), TIMER_HIDE);
                match mode {
                    Mode::Hidden if reveal => go(hwnd, Mode::Compact),
                    Mode::Compact if hover_expand => {
                        SetTimer(Some(hwnd), TIMER_EXPAND, HOVER_EXPAND_DELAY_MS, None);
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
            with_state(|s| s.tracking_mouse = false);
            let _ = KillTimer(Some(hwnd), TIMER_EXPAND);
            schedule_hide(hwnd);
            LRESULT(0)
        }

        WM_TIMER => {
            let id = wparam.0;
            if id == TIMER_FULLSCREEN {
                update_fullscreen_visibility(hwnd);
                return LRESULT(0);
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
                    } else {
                        go(hwnd, Mode::Hidden);
                    }
                }
                TIMER_HOTKEY_IDLE => {
                    let untouched = with_state(|s| !s.hovered_since_open) == Some(true);
                    if untouched && !cursor_inside(hwnd) {
                        go(hwnd, Mode::Hidden);
                    }
                }
                TIMER_SETTLE => {
                    apply_region(hwnd);
                    with_state(|s| s.island.on_settled());
                }
                _ => {}
            }
            LRESULT(0)
        }

        WM_HOTKEY => {
            if wparam.0 as i32 == HOTKEY_TOGGLE {
                on_hotkey(hwnd);
            }
            LRESULT(0)
        }

        WM_LBUTTONUP => {
            let _ = KillTimer(Some(hwnd), TIMER_EXPAND);
            let (x, y) = point_from_lparam(lparam);
            match with_state(|s| s.mode) {
                // Compacta (ou clique na faixa do topo): expande na hora.
                Some(Mode::Compact | Mode::Hidden) => go(hwnd, Mode::Expanded),
                // Expandida: o clique vai para os widgets (ex.: play/pause).
                Some(Mode::Expanded) => {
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
                    // Compacta: libera a janela durante a mola e recalcula quando assentar.
                    Some(Mode::Compact) => {
                        SetWindowRgn(hwnd, None::<HRGN>, true);
                        SetTimer(Some(hwnd), TIMER_SETTLE, settle_ms(), None);
                    }
                    _ => {}
                }
            }
            LRESULT(0)
        }

        // Por enquanto, botão direito fecha (ainda não há ícone na bandeja).
        WM_RBUTTONUP => {
            PostQuitMessage(0);
            LRESULT(0)
        }

        WM_DPICHANGED | WM_DISPLAYCHANGE => {
            let metrics = metrics_for(hwnd);
            with_state(|s| {
                let _ = s.island.set_metrics(metrics);
            });
            place_window(hwnd, metrics);
            apply_region(hwnd);
            LRESULT(0)
        }

        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }

        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
