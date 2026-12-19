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
use std::collections::VecDeque;
use std::time::Instant;

use island_sdk::{Alert, IslandState, Value as JsonValue};

use windows::core::{w, Result, BOOL, HSTRING};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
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
    GetKeyState, RegisterHotKey, ReleaseCapture, SetCapture, SetFocus, TrackMouseEvent, UnregisterHotKey,
    MOD_NOREPEAT, TME_LEAVE, TRACKMOUSEEVENT, VIRTUAL_KEY, VK_DOWN, VK_ESCAPE, VK_LEFT, VK_RETURN, VK_RIGHT,
    VK_SHIFT, VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::UI::Shell::{
    SHQueryUserNotificationState, QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::compositor::{scaled_s, set_animation_speed};
use crate::config::{CompactClick, Config, Hotkey, HotkeyAction, MonitorChoice, OpenTarget, TriggerZone};
use crate::island::{Island, Material, Metrics, SPRING_COLLAPSE, SPRING_HIDE, SPRING_RESIZE};
use crate::render::Graphics;
use crate::plugins::{Host, WM_PLUGIN};
use crate::tray::{self, Tray, WM_ISLAND_TOGGLE, WM_OPEN_PALETTE, WM_OPEN_SETTINGS, WM_TRAY_MENU};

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
/// Fim do alerta atual.
const TIMER_ALERT: usize = 8;
/// Reinício de plugins que caíram.
const TIMER_PLUGIN_RESTART: usize = 9;
/// Relógio do cabeçalho da ilha expandida (periódico enquanto expandida).
const TIMER_CLOCK: usize = 10;
/// Escondida por um tempo: devolve memória ao Windows (não a cada esconder, para não
/// pesar na próxima aparição).
const TIMER_TRIM: usize = 11;
const TRIM_AFTER_MS: u32 = 90_000;

const HOTKEY_TOGGLE: i32 = 1;
const HOTKEY_PALETTE: i32 = 2;
const HOTKEY_PIN: i32 = 3;
/// Atalhos dos plugins: `HOTKEY_PLUGIN + índice` em `State::plugin_hotkeys`.
const HOTKEY_PLUGIN: i32 = 100;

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
    /// Janela que tinha o foco antes de a ilha pegar o teclado (volta para ela ao fechar).
    prev_foreground: isize,
    /// Desde quando o cursor está na zona de gatilho (ilha escondida, esperando o atraso).
    zone_since: Option<Instant>,
    /// Apareceu porque o mouse encostou na zona, mas ainda não entrou na ilha: fica visível
    /// enquanto o cursor estiver na zona.
    zone_reveal: bool,
    poll_running: bool,
    /// Tela de configurações numa página de posição/aparência: ilha fixa, compacta e arrastável.
    preview: bool,
    /// As configurações estão em primeiro plano por baixo da ilha (escura sobre escuro, a ilha
    /// quase some e pegaria os cliques do cabeçalho delas): a ilha fica escondida.
    settings_covered: bool,
    drag: Option<Drag>,
    /// Arrastando a barra de uma mídia: (plugin, ação, chave da barra).
    seek: Option<(String, String, String)>,
    /// Plugins: processos, views e comandos.
    host: Host,
    /// Alertas esperando a vez (o atual fica na ilha).
    alerts: VecDeque<(String, Alert)>,
    alert_shown: bool,
    palette_registered: Option<Hotkey>,
    pin_registered: Option<Hotkey>,
    /// Atalhos declarados pelos plugins rodando, com o que de fato ficou registrado.
    plugin_hotkeys: Vec<(crate::plugins::PluginHotkey, Option<Hotkey>)>,
    plugin_hotkeys_suspended: bool,
    clock_minute: u32,
    /// A paleta está aberta (no lugar da ilha, que se esconde).
    palette_open: bool,
}

/// Comandos recebidos por WM_COPYDATA, processados fora do envio.
const WM_IPC: u32 = WM_APP + 31;

thread_local! {
    static PENDING_IPC: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    static IN_RELAYOUT: Cell<bool> = const { Cell::new(false) };
}

/// Roda `f` com o estado, se ele não estiver emprestado (proteção contra reentrância).
fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|cell| cell.try_borrow_mut().ok()?.as_mut().map(f))
}

fn material_for(config: &Config) -> Material {
    let t = crate::theme::current();
    Material {
        blur: config.blur,
        alpha: (config.opacity.clamp(0.0, 1.0) * 255.0).round() as u8,
        background: t.colors.background,
        background_end: t.colors.background_end,
        gradient: t.gradient,
        border: t.colors.border,
        border_width: t.border_width,
        expanded_radius: t.expanded_radius,
        ears: t.ears,
    }
}

/// Torna ativo o tema da configuração (se ele sumiu, o padrão). `true` = mudou.
fn load_theme(config: &Config) -> bool {
    crate::theme::set(crate::theme::load(&config.theme).unwrap_or_default())
}

/// Reaplica o tema ativo na ilha, na paleta e nas dicas.
fn apply_theme(hwnd: HWND) {
    with_state(|s| {
        let material = material_for(&s.config);
        let _ = s.island.set_theme(material);
    });
    crate::palette::refresh_theme();
    crate::tooltip::hide(hwnd);
    relayout(hwnd);
    settle_rest(hwnd);
}

/// O tema ativo foi editado (tela de configurações): relê, aplica e grava logo depois.
pub fn theme_edited() {
    let Some((hwnd, config)) = with_state(|s| (s.hwnd, s.config.clone())) else { return };
    if load_theme(&config) {
        apply_theme(hwnd);
    }
    unsafe {
        SetTimer(Some(hwnd), TIMER_SAVE, SAVE_DELAY_MS, None);
    }
    crate::settings::refresh();
}

pub fn run() -> Result<()> {
    let config = Config::load();
    load_theme(&config);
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
            &HSTRING::from(crate::ipc::window_title()),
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
        let island = Island::new(hwnd, metrics, material_for(&config))?;
        let host = Host::new(hwnd, &config);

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
                prev_foreground: 0,
                zone_since: None,
                zone_reveal: false,
                poll_running: false,
                preview: false,
                settings_covered: false,
                drag: None,
                seek: None,
                host,
                alerts: VecDeque::new(),
                alert_shown: false,
                palette_registered: None,
                pin_registered: None,
                plugin_hotkeys: Vec::new(),
                plugin_hotkeys_suspended: false,
                clock_minute: 0,
                palette_open: false,
            })
        });
        with_state(register_hotkey);
        with_state(register_palette_hotkey);
        with_state(register_pin_hotkey);
        refresh_content(hwnd);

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
        if let Some(arg) = std::env::args().find(|a| a == "--palette" || a.starts_with("--palette=")) {
            crate::palette::open_with(arg.split_once('=').map(|(_, q)| q));
        }
        // `--install=<.zip|pasta>` com a ilha fechada: instala ao iniciar (os plugins já subiram).
        if let Some(path) = std::env::args().find_map(|a| a.strip_prefix("--install=").map(String::from)) {
            let path = std::path::absolute(&path).map(|p| p.display().to_string()).unwrap_or(path);
            crate::settings::install_package_path(&path);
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
        crate::palette::close();
        save_now();
        with_state(|s| s.host.shutdown());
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
    (
        rect,
        Metrics::new(scale, width, config.position, config.expanded_width as f32, config.compact_max_width as f32),
    )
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
    if !s.config.reveal_on_hover || s.config.trigger_zone != TriggerZone::Island || settings_hide(s) {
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
    let Some((mode, metrics, shape, ear, strip, expanded_h)) = with_state(|s| {
        (
            s.mode,
            s.island.metrics(),
            s.island.shape(false),
            s.island.ear_size() as i32,
            hidden_strip(s),
            s.island.expanded_height(),
        )
    }) else {
        return;
    };
    unsafe {
        let rgn = match mode {
            // A ilha expandida, suas orelhas e o overshoot da mola.
            Mode::Expanded => {
                let (l, t, r, b) = metrics.expanded_bounds(expanded_h);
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

/// Região larga o bastante para qualquer forma durante uma mola (mudança de largura, abrir,
/// recolher): a expandida, a compacta nova (com orelhas e folga para o "passar do ponto" da
/// mola) e tudo o que a região atual já cobria (a forma de antes). A compacta pode ser mais
/// larga que a expandida (mídia + vários medidores), então nenhuma das duas basta sozinha.
fn apply_loose_region(hwnd: HWND) {
    let Some((expanded, compact, ear, scale)) = with_state(|s| {
        (
            s.island.metrics().expanded_bounds(crate::scene::MAX_EXPANDED_H),
            s.island.shape(false),
            s.island.ear_size() as i32,
            s.island.scale(),
        )
    }) else {
        return;
    };
    let margin = ear + (24.0 * scale).ceil() as i32;
    let (mut l, mut t, mut r, mut b) = expanded;
    l = l.min(compact.x as i32 - margin);
    r = r.max((compact.x + compact.w) as i32 + margin);
    b = b.max((compact.y + compact.h) as i32 + margin);
    unsafe {
        let current = CreateRectRgn(0, 0, 0, 0);
        use windows::Win32::Graphics::Gdi::{GetRgnBox, GetWindowRgn, GDI_REGION_TYPE};
        if GetWindowRgn(hwnd, current) != GDI_REGION_TYPE(0) {
            let mut bx = RECT::default();
            if GetRgnBox(current, &mut bx) != GDI_REGION_TYPE(0) && bx.right > bx.left {
                (l, t, r, b) = (l.min(bx.left), t.min(bx.top), r.max(bx.right), b.max(bx.bottom));
            }
        }
        let _ = DeleteObject(current.into());
        SetWindowRgn(hwnd, Some(rect_region(l, t, r, b)), true);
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
        // Com a paleta aberta a ilha fica escondida: o cursor no topo não a revela.
        Mode::Hidden if s.config.reveal_on_hover && !s.hidden_for_fullscreen && !s.palette_open && !settings_hide(s) => match zone_hit(s, pt) {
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
    // Só se a ilha apareceu mesmo (com a paleta aberta, `go` não a mostra): uma marca presa
    // com a ilha escondida impediria a volta dela ao repouso (`settle_rest`).
    let shown = with_state(|s| s.mode == Mode::Compact) == Some(true);
    if by_zone && shown && !cursor_inside(hwnd) {
        with_state(|s| s.zone_reveal = true);
        update_poll(hwnd);
    }
}

// --- Estados --------------------------------------------------------------------------------

/// Estado de repouso: escondida, ou compacta quando algo pede a ilha sempre à vista.
fn rest_mode(s: &State) -> Mode {
    if s.palette_open || settings_hide(s) {
        return Mode::Hidden;
    }
    let keep = s.preview
        || s.config.always_visible
        || s.island.alert_active()
        || (s.config.visible_while_playing && s.island.content_wants_visible());
    if keep {
        Mode::Compact
    } else {
        Mode::Hidden
    }
}

/// Muda de estado: anima a ilha e ajusta a região clicável.
fn go(hwnd: HWND, mode: Mode) {
    // A paleta ocupa o lugar da ilha: nada a traz de volta enquanto ela estiver aberta.
    if mode != Mode::Hidden && with_state(|s| s.palette_open) == Some(true) {
        return;
    }
    let Some((prev, rest)) = with_state(|s| (std::mem::replace(&mut s.mode, mode), rest_mode(s))) else {
        return;
    };
    if prev == mode {
        return;
    }
    crate::tooltip::hide(hwnd);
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
        s.host.set_island_state(match mode {
            Mode::Hidden => IslandState::Hidden,
            Mode::Compact => IslandState::Compact,
            Mode::Expanded => IslandState::Expanded,
        });
        if mode != Mode::Hidden {
            s.island.hover(None);
        }
    });
    unsafe {
        if mode == Mode::Expanded {
            // O relógio do cabeçalho: confere o minuto a cada poucos segundos.
            with_state(|s| {
                s.clock_minute = crate::scene::current_minute();
                let _ = s.island.refresh_clock();
            });
            SetTimer(Some(hwnd), TIMER_CLOCK, 5000, None);
        } else {
            let _ = KillTimer(Some(hwnd), TIMER_CLOCK);
        }
    }

    if mode != Mode::Expanded {
        release_keyboard(hwnd);
    }

    let grows = matches!((prev, mode), (_, Mode::Expanded) | (Mode::Hidden, Mode::Compact));
    if grows {
        // A região cresce antes da animação, para o mouse não "cair" para fora dela, e cobre
        // as duas formas enquanto a mola anda (a compacta pode ser mais larga que a expandida);
        // a exata vem quando ela assentar.
        apply_loose_region(hwnd);
        unsafe {
            SetTimer(Some(hwnd), TIMER_SETTLE, settle_ms(), None);
        }
    } else {
        // A região encolhe só depois que a mola assentar. Até lá, cobre também a forma de
        // destino: ao recolher, a compacta pode ser mais larga que a expandida.
        if mode != Mode::Hidden {
            apply_loose_region(hwnd);
        }
        unsafe {
            SetTimer(Some(hwnd), TIMER_SETTLE, settle_ms(), None);
        }
    }
    update_poll(hwnd);
}

/// Leva a ilha ao estado de repouso, se nada a estiver segurando (mouse em cima, aberta
/// pelo atalho, arrasto, tela cheia). Não mexe na ilha expandida.
/// A ilha some por causa das configurações (fora das páginas que a pré-visualizam).
fn settings_hide(s: &State) -> bool {
    s.settings_covered && !s.preview
}

/// Confere se as configurações estão em primeiro plano por baixo da ilha compacta e, se isso
/// mudou, esconde a ilha ou a traz de volta. Chamada quando o primeiro plano muda e quando a
/// janela das configurações abre, fecha, move ou muda de tamanho.
pub fn update_settings_cover() {
    let Some(hwnd) = with_state(|s| s.hwnd) else { return };
    let covered = unsafe {
        let settings = crate::settings::window_handle();
        // `ISLAND_TEST_SETTINGS_FG`: testes sem tirar o foco de quem usa o PC.
        let test_fg = std::env::var_os("ISLAND_TEST_SETTINGS_FG").is_some();
        match settings.filter(|h| (test_fg || GetForegroundWindow() == *h) && !IsIconic(*h).as_bool()) {
            None => false,
            Some(settings) => {
                let (mut win, mut set) = (RECT::default(), RECT::default());
                let _ = GetWindowRect(hwnd, &mut win);
                let _ = GetWindowRect(settings, &mut set);
                with_state(|s| {
                    // A área da ilha compacta (com as orelhas), em px de tela.
                    let shape = s.island.shape(false);
                    let ear = s.island.ear_size();
                    let left = win.left + (shape.x - ear) as i32;
                    let right = win.left + (shape.x + shape.w + ear) as i32;
                    let bottom = win.top + (shape.y + shape.h) as i32;
                    set.left < right && set.right > left && set.top < bottom && set.bottom > win.top
                })
                .unwrap_or(false)
            }
        }
    };
    let changed = with_state(|s| std::mem::replace(&mut s.settings_covered, covered) != covered);
    if changed == Some(true) {
        if covered {
            with_state(|s| {
                s.zone_reveal = false;
                s.zone_since = None;
            });
        }
        settle_rest(hwnd);
        apply_region(hwnd);
    }
}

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
    update_settings_cover();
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
    // Aberta pelo atalho: a ilha pega o teclado (Tab/setas/Enter/Esc), como a paleta, já com
    // o foco no primeiro item (o botão da paleta).
    take_keyboard(hwnd);
    if target == Mode::Expanded {
        with_state(|s| s.island.focus_first());
    }
    if auto_close > 0 {
        unsafe {
            SetTimer(Some(hwnd), TIMER_HOTKEY_IDLE, auto_close * 1000, None);
        }
    }
}

/// A ilha passa a receber o teclado: tira o `WS_EX_NOACTIVATE` e vem para a frente,
/// lembrando quem tinha o foco.
fn take_keyboard(hwnd: HWND) {
    if std::env::var_os("ISLAND_TEST_NOACTIVATE").is_some() {
        return;
    }
    unsafe {
        let prev = GetForegroundWindow();
        if prev == hwnd {
            return;
        }
        with_state(|s| s.prev_foreground = prev.0 as isize);
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex & !(WS_EX_NOACTIVATE.0 as isize));
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
    }
}

/// Devolve o teclado: a ilha volta a não pegar foco e, se ainda estava na frente, o foco
/// volta para a janela de antes.
fn release_keyboard(hwnd: HWND) {
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        if ex & WS_EX_NOACTIVATE.0 as isize != 0 {
            return;
        }
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex | WS_EX_NOACTIVATE.0 as isize);
        let prev = with_state(|s| std::mem::take(&mut s.prev_foreground)).unwrap_or(0);
        if GetForegroundWindow() == hwnd && prev != 0 {
            let prev = HWND(prev as *mut _);
            if IsWindow(Some(prev)).as_bool() {
                let _ = SetForegroundWindow(prev);
            }
        }
    }
}

/// Teclas com a ilha no foco: Tab/Shift+Tab e setas andam entre os itens da expandida,
/// Enter/Espaço ativam, Esc fecha.
fn on_key(hwnd: HWND, vk: VIRTUAL_KEY) -> bool {
    use crate::scene::FocusMove;
    let Some((mode, rest, auto_close)) = with_state(|s| (s.mode, rest_mode(s), s.config.hotkey_auto_close_s)) else {
        return false;
    };
    let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
    let movement = match vk {
        VK_TAB if shift => Some(FocusMove::Prev),
        VK_TAB => Some(FocusMove::Next),
        VK_UP => Some(FocusMove::Up),
        VK_DOWN => Some(FocusMove::Down),
        VK_LEFT => Some(FocusMove::Left),
        VK_RIGHT => Some(FocusMove::Right),
        _ => None,
    };
    let handled = match (mode, vk) {
        (_, VK_ESCAPE) => {
            go(hwnd, rest);
            true
        }
        (Mode::Expanded, VK_RETURN | VK_SPACE) => {
            if let Some((plugin, action)) = with_state(|s| s.island.focused()).flatten() {
                dispatch_action(&plugin, &action, JsonValue::Null);
            }
            true
        }
        (Mode::Expanded, _) if movement.is_some() => {
            with_state(|s| s.island.move_focus(movement.expect("checado")));
            true
        }
        (Mode::Compact, VK_RETURN | VK_SPACE | VK_DOWN | VK_TAB) => {
            go(hwnd, Mode::Expanded);
            with_state(|s| s.island.focus_first());
            true
        }
        _ => false,
    };
    // Usando o teclado: o fechamento automático recomeça a contar.
    if handled && auto_close > 0 && with_state(|s| s.opened_by_hotkey) == Some(true) {
        unsafe {
            SetTimer(Some(hwnd), TIMER_HOTKEY_IDLE, auto_close * 1000, None);
        }
    }
    handled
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

// --- Plugins: conteúdo, alertas e ações ------------------------------------------------------

/// A forma mudou de tamanho: ajusta a região clicável conforme o estado.
fn region_after_resize(hwnd: HWND) {
    match with_state(|s| s.mode) {
        // Escondida: só a faixa de gatilho muda de largura.
        Some(Mode::Hidden) => apply_region(hwnd),
        // Visível: libera a área durante a mola e recalcula quando assentar.
        Some(_) => unsafe {
            apply_loose_region(hwnd);
            SetTimer(Some(hwnd), TIMER_SETTLE, settle_ms(), None);
        },
        None => {}
    }
}

/// Recompõe o conteúdo da ilha a partir das views dos plugins.
fn refresh_content(hwnd: HWND) {
    // Plugins que ligaram/desligaram (ou atalhos gravados): refaz os atalhos deles.
    with_state(|s| {
        let defs = s.host.hotkey_defs();
        if defs.len() != s.plugin_hotkeys.len() || defs.iter().zip(&s.plugin_hotkeys).any(|(a, (b, _))| a != b) {
            register_plugin_hotkeys(s, defs);
        }
    });
    let resized = with_state(|s| {
        let content = s.host.content();
        s.island.set_content(content).unwrap_or(false)
    });
    if resized == Some(true) {
        region_after_resize(hwnd);
    }
    // Começou/parou de tocar: pode mudar o repouso ("visível enquanto toca mídia").
    settle_rest(hwnd);
}

/// Escondida: devolve ao Windows os buffers da GPU (WARP, em memória) e o working set.
/// O que for preciso volta sozinho quando a ilha aparecer.
fn release_memory() {
    if let Some((_, graphics)) = graphics() {
        graphics.trim();
    }
    unsafe {
        use windows::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}

/// Mostra o próximo alerta da fila, se nenhum estiver na ilha.
fn show_next_alert(hwnd: HWND) {
    let next = with_state(|s| {
        if s.alert_shown {
            return None;
        }
        let next = s.alerts.pop_front()?;
        s.alert_shown = true;
        let duration = next.1.duration_ms;
        let resized = s.island.set_alert(Some(next)).unwrap_or(false);
        Some((duration, resized))
    })
    .flatten();
    let Some((duration, resized)) = next else { return };
    if resized {
        region_after_resize(hwnd);
    }
    unsafe {
        let _ = KillTimer(Some(hwnd), TIMER_ALERT);
        if duration > 0 {
            SetTimer(Some(hwnd), TIMER_ALERT, duration.max(1500), None);
        }
    }
    settle_rest(hwnd);
}

/// Tira o alerta atual e mostra o próximo (ou volta ao repouso).
fn end_alert(hwnd: HWND) {
    unsafe {
        let _ = KillTimer(Some(hwnd), TIMER_ALERT);
    }
    let resized = with_state(|s| {
        if !std::mem::take(&mut s.alert_shown) {
            return false;
        }
        s.island.set_alert(None).unwrap_or(false)
    });
    if resized == Some(true) {
        region_after_resize(hwnd);
    }
    if with_state(|s| !s.alerts.is_empty()) == Some(true) {
        show_next_alert(hwnd);
    } else {
        settle_rest(hwnd);
    }
}

fn queue_alert(hwnd: HWND, plugin: String, alert: Alert) {
    // Mesmo id do alerta que está na ilha: troca no lugar (ex.: "pedindo permissão" vira
    // "terminou"), com o prazo do novo. Senão, entra na fila (substituindo um igual).
    let replaced = with_state(|s| {
        if s.alert_shown && s.island.current_alert_is(&plugin, &alert.id) {
            let duration = alert.duration_ms;
            let resized = s.island.set_alert(Some((plugin, alert))).unwrap_or(false);
            Some((duration, resized))
        } else {
            s.alerts.retain(|(p, a)| !(p == &plugin && a.id == alert.id));
            s.alerts.push_back((plugin, alert));
            None
        }
    })
    .flatten();
    if let Some((duration, resized)) = replaced {
        if resized {
            region_after_resize(hwnd);
        }
        unsafe {
            let _ = KillTimer(Some(hwnd), TIMER_ALERT);
            if duration > 0 {
                SetTimer(Some(hwnd), TIMER_ALERT, duration.max(1500), None);
            }
        }
        settle_rest(hwnd);
        return;
    }
    show_next_alert(hwnd);
}

fn dismiss_alert(hwnd: HWND, plugin: &str, id: &str) {
    with_state(|s| s.alerts.retain(|(p, a)| !(p == plugin && a.id == id)));
    let current = with_state(|s| s.alert_shown && s.island.current_alert_is(plugin, id)) == Some(true);
    if current {
        end_alert(hwnd);
    }
}

/// Processa o que os plugins mandaram.
fn on_plugin_messages(hwnd: HWND) {
    let Some(changes) = with_state(|s| s.host.drain()) else { return };
    if changes.content {
        refresh_content(hwnd);
    }
    // Dispensas antes dos novos: "tira o antigo e mostra o novo" no mesmo lote funciona.
    for (plugin, id) in changes.dismissed {
        dismiss_alert(hwnd, &plugin, &id);
    }
    for (plugin, alert) in changes.alerts {
        queue_alert(hwnd, plugin, alert);
    }
    if changes.commands {
        crate::palette::refresh();
    }
    if changes.info || changes.content {
        crate::settings::refresh();
    }
    if changes.restart_pending {
        unsafe {
            SetTimer(Some(hwnd), TIMER_PLUGIN_RESTART, 1000, None);
        }
    }
}

/// Uma ação da interface (nó clicado, comando, botão): `core:*` é da própria ilha; o
/// resto vai ao plugin dono.
pub fn dispatch_action(plugin: &str, action: &str, value: JsonValue) {
    if plugin == "core" {
        match action {
            "core:palette" => crate::palette::open_from_island(),
            "core:settings" => crate::settings::open(),
            _ => {}
        }
        return;
    }
    unsafe {
        // O clique veio do usuário: deixa o plugin (e o que ele abrir) vir para a frente.
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
    with_state(|s| s.host.action(plugin, action, value));
}

fn register_palette_hotkey(s: &mut State) {
    unregister_hotkey(s.hwnd, HOTKEY_PALETTE);
    s.palette_registered = s.config.palette_hotkey.filter(|h| register_hotkey_key(s.hwnd, HOTKEY_PALETTE, *h));
    let label = s.palette_registered.map(|h| h.to_string()).unwrap_or_default();
    s.island.set_palette_hint(label.clone());
    tray::set_palette_label((!label.is_empty()).then_some(label));
}

// --- API para a paleta e as configurações -----------------------------------------------------

/// Roda `f` com o host de plugins.
pub fn with_host<R>(f: impl FnOnce(&mut Host) -> R) -> Option<R> {
    with_state(|s| f(&mut s.host))
}

/// Liga/desliga um plugin (grava na configuração).
pub fn set_plugin_enabled(id: &str, enabled: bool) {
    let id = id.to_string();
    update_config(|c| {
        c.plugins_disabled.retain(|p| p != &id);
        if !enabled {
            c.plugins_disabled.push(id.clone());
        }
    });
}

/// Reinicia todos os plugins ligados.
pub fn restart_plugins() {
    with_state(|s| {
        let ids: Vec<String> = s
            .host
            .slots
            .iter()
            .map(|slot| slot.id().to_string())
            .filter(|id| s.config.plugin_enabled(id))
            .collect();
        for id in ids {
            s.host.restart(&id);
        }
    });
}

/// Relê a pasta de plugins (depois de instalar/remover).
pub fn rescan_plugins() {
    let Some(hwnd) = with_state(|s| {
        let config = s.config.clone();
        s.host.rescan(&config);
        s.hwnd
    }) else {
        return;
    };
    refresh_content(hwnd);
    crate::palette::refresh();
    crate::settings::refresh();
}

/// Mensagem externa para um plugin (`--send`).
pub fn send_external(plugin: &str, data: JsonValue) {
    with_state(|s| s.host.external(plugin, data));
}

/// Onde a paleta aparece: centro da ilha (x, px de tela), topo do monitor e escala de DPI.
pub fn palette_anchor() -> Option<(i32, i32, f32)> {
    with_state(|s| unsafe {
        let mut r = RECT::default();
        let _ = GetWindowRect(s.hwnd, &mut r);
        let mut dpi = (96u32, 96u32);
        let _ = GetDpiForMonitor(s.monitor, MDT_EFFECTIVE_DPI, &mut dpi.0, &mut dpi.1);
        (r.left + s.island.metrics().center.round() as i32, r.top, dpi.0.max(48) as f32 / 96.0)
    })
}

/// A paleta abriu/fechou: a ilha some enquanto ela está aberta.
pub fn set_palette_open(open: bool) {
    let Some(hwnd) = with_state(|s| {
        s.palette_open = open;
        if open {
            s.opened_by_hotkey = false;
        }
        // A ilha está escondida sob a paleta: nenhuma revelação pela zona vale ao fechar.
        if s.mode == Mode::Hidden {
            s.zone_reveal = false;
            s.zone_since = None;
        }
        s.host.set_palette_open(open);
        s.hwnd
    }) else {
        return;
    };
    if open {
        go(hwnd, Mode::Hidden);
    } else {
        settle_rest(hwnd);
    }
}

/// Volta para a ilha expandida (Esc na paleta aberta pela lupa), com o teclado e o foco
/// no primeiro item, como se tivesse sido aberta pelo atalho.
pub fn return_to_island(prev_foreground: isize) {
    let Some(hwnd) = with_state(|s| {
        // A paleta está terminando de fechar: já não ocupa o lugar da ilha.
        s.palette_open = false;
        s.opened_by_hotkey = true;
        s.hovered_since_open = false;
        s.zone_reveal = false;
        s.hwnd
    }) else {
        return;
    };
    go(hwnd, Mode::Expanded);
    if cursor_inside(hwnd) {
        with_state(|s| s.hovered_since_open = true);
    }
    take_keyboard(hwnd);
    // Ao fechar a ilha, o foco volta para a janela de antes da paleta (não para a paleta).
    with_state(|s| {
        if prev_foreground != 0 {
            s.prev_foreground = prev_foreground;
        }
        s.island.focus_first();
    });
}

/// Abre/fecha a ilha (como o atalho).
pub fn toggle_island() {
    if let Some(hwnd) = with_state(|s| s.hwnd) {
        on_hotkey(hwnd, true);
    }
}

/// Expande a ilha (ex.: o app foi aberto de novo).
pub fn show_island() {
    if let Some(hwnd) = with_state(|s| s.hwnd) {
        on_hotkey(hwnd, true);
    }
}

/// Mostra a dica do ponto (px da janela) como se o mouse tivesse parado ali (`--tooltip=`).
pub fn test_tooltip(x: f32, y: f32) {
    if let Some((hwnd, tip)) = with_state(|s| (s.hwnd, s.island.tooltip_at(x, y))) {
        crate::tooltip::hover(hwnd, tip);
    }
}

/// Expande a ilha se ainda não estiver expandida (`--expand`).
pub fn expand_island() {
    if let Some((hwnd, mode)) = with_state(|s| (s.hwnd, s.mode)) {
        if mode != Mode::Expanded {
            on_hotkey(hwnd, true);
        }
    }
}

/// O atalho da paleta está registrado?
pub fn palette_hotkey_registered() -> bool {
    with_state(|s| s.config.palette_hotkey.is_none() || s.palette_registered == s.config.palette_hotkey)
        .unwrap_or(false)
}

/// Tenta trocar o atalho da paleta. Se a combinação estiver em uso, mantém o anterior.
pub fn try_set_palette_hotkey(hotkey: Option<Hotkey>) -> bool {
    let ok = with_state(|s| {
        unregister_hotkey(s.hwnd, HOTKEY_PALETTE);
        let ok = hotkey.is_none_or(|h| register_hotkey_key(s.hwnd, HOTKEY_PALETTE, h));
        if ok {
            s.dirty |= s.config.palette_hotkey != hotkey;
            s.config.palette_hotkey = hotkey;
            s.applied.palette_hotkey = hotkey;
        }
        register_palette_hotkey(s);
        ok
    })
    .unwrap_or(false);
    post_apply();
    ok
}

fn register_pin_hotkey(s: &mut State) {
    unregister_hotkey(s.hwnd, HOTKEY_PIN);
    s.pin_registered = s.config.pin_hotkey.filter(|h| register_hotkey_key(s.hwnd, HOTKEY_PIN, *h));
}

/// O atalho de fixar está registrado?
pub fn pin_hotkey_registered() -> bool {
    with_state(|s| s.config.pin_hotkey.is_none() || s.pin_registered == s.config.pin_hotkey).unwrap_or(false)
}

/// Tenta trocar o atalho de fixar. Se a combinação estiver em uso, mantém o anterior.
pub fn try_set_pin_hotkey(hotkey: Option<Hotkey>) -> bool {
    let ok = with_state(|s| {
        unregister_hotkey(s.hwnd, HOTKEY_PIN);
        let ok = hotkey.is_none_or(|h| register_hotkey_key(s.hwnd, HOTKEY_PIN, h));
        if ok {
            s.dirty |= s.config.pin_hotkey != hotkey;
            s.config.pin_hotkey = hotkey;
            s.applied.pin_hotkey = hotkey;
        }
        register_pin_hotkey(s);
        ok
    })
    .unwrap_or(false);
    post_apply();
    ok
}

pub fn suspend_pin_hotkey(suspend: bool) {
    with_state(|s| {
        if suspend {
            unregister_hotkey(s.hwnd, HOTKEY_PIN);
            s.pin_registered = None;
        } else {
            register_pin_hotkey(s);
        }
    });
}

/// Fixa a ilha (sempre visível) ou a solta (volta a se esconder).
pub fn toggle_pin() {
    update_config(|c| c.always_visible = !c.always_visible);
}

/// Desliga os dois atalhos enquanto a tela de configurações grava um novo.
pub fn suspend_palette_hotkey(suspend: bool) {
    with_state(|s| {
        if suspend {
            unregister_hotkey(s.hwnd, HOTKEY_PALETTE);
            s.palette_registered = None;
        } else {
            register_palette_hotkey(s);
        }
    });
}

// --- Configurações --------------------------------------------------------------------------

fn register_hotkey(s: &mut State) {
    unregister_hotkey(s.hwnd, HOTKEY_TOGGLE);
    s.hotkey_registered = s.config.toggle_hotkey.filter(|h| try_register(s.hwnd, *h));
    tray::set_hotkey_label(s.hotkey_registered.map(|h| h.to_string()));
}

fn try_register(hwnd: HWND, hotkey: Hotkey) -> bool {
    register_hotkey_key(hwnd, HOTKEY_TOGGLE, hotkey)
}

/// Registra o atalho `id`: `RegisterHotKey`, ou o gancho de teclado (que manda o mesmo
/// `WM_HOTKEY`) para a Win sozinha e, nos atalhos de plugins, para combinações com Win que o
/// Windows reserva para si (Win+V, Win+E…), que `RegisterHotKey` recusa.
fn register_hotkey_key(hwnd: HWND, id: i32, hotkey: Hotkey) -> bool {
    if hotkey.is_win_tap() {
        return crate::winkey::set(hwnd, id, true);
    }
    if unsafe { RegisterHotKey(Some(hwnd), id, hotkey.modifiers | MOD_NOREPEAT, hotkey.key.0 as u32).is_ok() } {
        return true;
    }
    // Só para atalhos de plugins (o pedido foi o Win+V do histórico): os da ilha continuam
    // avisando quando a combinação já é de outro programa.
    let captured = id >= HOTKEY_PLUGIN
        && hotkey.modifiers.0 & windows::Win32::UI::Input::KeyboardAndMouse::MOD_WIN.0 != 0
        && crate::winkey::set_combo(hwnd, id, hotkey.modifiers, hotkey.key, true);
    if captured {
        eprintln!("atalho {hotkey} (id {id}): reservado pelo Windows, capturado pelo gancho de teclado");
    }
    captured
}

fn unregister_hotkey(hwnd: HWND, id: i32) {
    unsafe {
        let _ = UnregisterHotKey(Some(hwnd), id);
    }
    crate::winkey::set(hwnd, id, false);
    crate::winkey::set_combo(hwnd, id, Default::default(), Default::default(), false);
}

// --- Atalhos dos plugins --------------------------------------------------------------------

/// Quem já usa `hotkey` entre os atalhos da ilha (fora o atalho de plugin `except`).
fn hotkey_owner(s: &State, hotkey: Hotkey, except: Option<usize>) -> Option<String> {
    let c = &s.config;
    if c.toggle_hotkey == Some(hotkey) {
        return Some("o atalho da ilha".into());
    }
    if c.palette_hotkey == Some(hotkey) {
        return Some("o atalho da paleta".into());
    }
    if c.pin_hotkey == Some(hotkey) {
        return Some("o atalho de fixar".into());
    }
    s.plugin_hotkeys
        .iter()
        .enumerate()
        .find(|(i, (d, _))| Some(*i) != except && Hotkey::parse(&d.value) == Some(hotkey))
        .map(|(_, (d, _))| format!("“{}” ({})", d.title, d.plugin_name))
}

fn register_plugin_hotkeys(s: &mut State, defs: Vec<crate::plugins::PluginHotkey>) {
    for i in 0..s.plugin_hotkeys.len().max(defs.len()) {
        unregister_hotkey(s.hwnd, HOTKEY_PLUGIN + i as i32);
    }
    s.plugin_hotkeys = defs.into_iter().map(|d| (d, None)).collect();
    if s.plugin_hotkeys_suspended {
        return;
    }
    for i in 0..s.plugin_hotkeys.len() {
        let Some(hotkey) = Hotkey::parse(&s.plugin_hotkeys[i].0.value) else { continue };
        // Em conflito com um atalho da ilha ou de um plugin anterior, fica sem registrar
        // (a tela de configurações avisa).
        let c = &s.config;
        let taken = [c.toggle_hotkey, c.palette_hotkey, c.pin_hotkey].contains(&Some(hotkey))
            || s.plugin_hotkeys[..i].iter().any(|(d, _)| Hotkey::parse(&d.value) == Some(hotkey));
        if taken {
            continue;
        }
        if register_hotkey_key(s.hwnd, HOTKEY_PLUGIN + i as i32, hotkey) {
            s.plugin_hotkeys[i].1 = Some(hotkey);
        }
    }
}

/// Atalhos dos plugins: (declaração, registrado de fato).
pub fn plugin_hotkeys() -> Vec<(crate::plugins::PluginHotkey, bool)> {
    with_state(|s| {
        s.plugin_hotkeys
            .iter()
            .map(|(d, reg)| (d.clone(), d.value.is_empty() || (reg.is_some() && *reg == Hotkey::parse(&d.value))))
            .collect()
    })
    .unwrap_or_default()
}

/// Grava o atalho de plugin `index` (`None` = remover). Se a combinação estiver em uso,
/// mantém o anterior e diz por quem.
pub fn try_set_plugin_hotkey(index: usize, hotkey: Option<Hotkey>) -> std::result::Result<(), String> {
    let result = with_state(|s| {
        let Some((def, _)) = s.plugin_hotkeys.get(index).cloned() else { return Err("O plugin não está rodando.".to_string()) };
        let id = HOTKEY_PLUGIN + index as i32;
        if let Some(h) = hotkey {
            if let Some(owner) = hotkey_owner(s, h, Some(index)) {
                return Err(format!("{h} já é {owner}. Tente outra."));
            }
            unregister_hotkey(s.hwnd, id);
            if !register_hotkey_key(s.hwnd, id, h) {
                // Volta o anterior.
                s.plugin_hotkeys[index].1 = Hotkey::parse(&def.value).filter(|old| register_hotkey_key(s.hwnd, id, *old));
                return Err(format!("{h} já é usado pelo Windows ou por outro programa. Tente outra."));
            }
            s.plugin_hotkeys[index].1 = Some(h);
        } else {
            unregister_hotkey(s.hwnd, id);
            s.plugin_hotkeys[index].1 = None;
        }
        let text = hotkey.map(|h| h.to_string()).unwrap_or_default();
        s.plugin_hotkeys[index].0.value = text.clone();
        s.host.set_setting(&def.plugin, &def.key, JsonValue::String(text));
        Ok(())
    })
    .unwrap_or_else(|| Err("A ilha está ocupada; tente de novo.".to_string()));
    post_apply();
    result
}

/// Desliga os atalhos dos plugins enquanto a tela de configurações grava um novo.
pub fn suspend_plugin_hotkeys(suspend: bool) {
    with_state(|s| {
        s.plugin_hotkeys_suspended = suspend;
        let defs = s.plugin_hotkeys.iter().map(|(d, _)| d.clone()).collect();
        register_plugin_hotkeys(s, defs);
    });
}

fn on_plugin_hotkey(index: usize) {
    let Some(def) = with_state(|s| s.plugin_hotkeys.get(index).map(|(d, _)| d.clone())).flatten() else { return };
    if !crate::palette::open_command(&def.plugin, &def.command) {
        dispatch_action(&def.plugin, &def.command, JsonValue::Null);
    }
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
    if old.theme != new.theme && load_theme(&new) {
        apply_theme(hwnd);
    }
    if old.toggle_hotkey != new.toggle_hotkey {
        with_state(register_hotkey);
    }
    if old.palette_hotkey != new.palette_hotkey {
        with_state(register_palette_hotkey);
    }
    if old.pin_hotkey != new.pin_hotkey {
        with_state(register_pin_hotkey);
    }
    if old.plugins_disabled != new.plugins_disabled {
        with_state(|s| {
            s.host.rescan(&new);
            // Religado pelo usuário: tenta de novo mesmo se tinha desistido (falhas seguidas).
            for id in old.plugins_disabled.iter().filter(|id| !new.plugins_disabled.contains(id)) {
                s.host.set_enabled(id, true);
            }
        });
        refresh_content(hwnd);
        crate::palette::refresh();
    }
    if old.monitor != new.monitor
        || old.size != new.size
        || old.position != new.position
        || old.expanded_width != new.expanded_width
        || old.compact_max_width != new.compact_max_width
    {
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
    crate::theme::flush();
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
        unregister_hotkey(s.hwnd, HOTKEY_TOGGLE);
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
            unregister_hotkey(s.hwnd, HOTKEY_TOGGLE);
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
            crate::tooltip::hide(hwnd);
            let (x, y) = point_from_lparam(lparam);
            // Barra arrastável (posição da mídia): segue o mouse até soltar.
            let seek = with_state(|s| {
                if s.mode != Mode::Expanded {
                    return false;
                }
                let Some(hit) = s.island.seek_at(x, y) else { return false };
                let frac = s.island.seek_fraction(&hit.2, x);
                s.island.seek_preview(&hit.2, frac);
                s.seek = Some(hit);
                true
            });
            if seek == Some(true) {
                SetCapture(hwnd);
                return LRESULT(0);
            }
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
            with_state(|s| {
                s.drag = None;
                // Perdeu o mouse no meio do arrasto: desiste (a barra volta para a posição real).
                if let Some((_, _, key)) = s.seek.take() {
                    s.island.seek_preview(&key, None);
                }
            });
            LRESULT(0)
        }

        WM_MOUSEMOVE => {
            let (x, y) = point_from_lparam(lparam);
            if with_state(|s| s.drag.is_some()) == Some(true) {
                drag_to(hwnd, x);
                return LRESULT(0);
            }
            let seeking = with_state(|s| {
                let Some((_, _, key)) = s.seek.clone() else { return false };
                let frac = s.island.seek_fraction(&key, x);
                s.island.seek_preview(&key, frac);
                true
            });
            if seeking == Some(true) {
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
            if mode != Mode::Hidden {
                let tip = with_state(|s| {
                    s.island.hover(inside.then_some((x, y)));
                    inside.then(|| s.island.tooltip_at(x, y)).flatten()
                })
                .flatten();
                crate::tooltip::hover(hwnd, tip);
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
            with_state(|s| {
                s.tracking_mouse = false;
                s.island.hover(None);
            });
            crate::tooltip::hide(hwnd);
            let _ = KillTimer(Some(hwnd), TIMER_EXPAND);
            schedule_hide(hwnd);
            LRESULT(0)
        }

        WM_TIMER => {
            let id = wparam.0;
            match id {
                crate::tooltip::TIMER_TIP => {
                    crate::tooltip::timer(hwnd);
                    return LRESULT(0);
                }
                TIMER_FULLSCREEN => {
                    update_fullscreen_visibility(hwnd);
                    return LRESULT(0);
                }
                TIMER_POLL => {
                    poll_tick(hwnd);
                    return LRESULT(0);
                }
                TIMER_CLOCK => {
                    with_state(|s| {
                        let minute = crate::scene::current_minute();
                        if std::mem::replace(&mut s.clock_minute, minute) != minute {
                            let _ = s.island.refresh_clock();
                        }
                    });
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
                    let hidden = with_state(|s| {
                        let _ = s.island.on_settled();
                        s.mode == Mode::Hidden
                    });
                    if hidden == Some(true) {
                        SetTimer(Some(hwnd), TIMER_TRIM, TRIM_AFTER_MS, None);
                    }
                }
                TIMER_SAVE => save_now(),
                TIMER_TRIM => {
                    let _ = KillTimer(Some(hwnd), TIMER_TRIM);
                    let still_hidden = with_state(|s| s.mode == Mode::Hidden && !s.palette_open) == Some(true);
                    if still_hidden && !crate::settings::is_open() {
                        release_memory();
                    }
                }
                TIMER_ALERT => {
                    // Com o mouse em cima, o alerta espera mais um pouco.
                    if cursor_inside(hwnd) {
                        SetTimer(Some(hwnd), TIMER_ALERT, 1500, None);
                    } else {
                        end_alert(hwnd);
                    }
                }
                TIMER_PLUGIN_RESTART => {
                    if with_state(|s| s.host.restart_due()) == Some(true) {
                        SetTimer(Some(hwnd), TIMER_PLUGIN_RESTART, 1000, None);
                    }
                    refresh_content(hwnd);
                }
                _ => {}
            }
            LRESULT(0)
        }

        WM_HOTKEY => {
            match wparam.0 as i32 {
                HOTKEY_TOGGLE => on_hotkey(hwnd, false),
                HOTKEY_PALETTE => crate::palette::toggle(),
                HOTKEY_PIN => toggle_pin(),
                id if id >= HOTKEY_PLUGIN => on_plugin_hotkey((id - HOTKEY_PLUGIN) as usize),
                _ => {}
            }
            LRESULT(0)
        }

        WM_OPEN_PALETTE => {
            crate::palette::open();
            LRESULT(0)
        }

        WM_PLUGIN => {
            on_plugin_messages(hwnd);
            LRESULT(0)
        }

        // Outra instância (ou o hook do Claude Code) mandou um comando.
        WM_COPYDATA => {
            let data = &*(lparam.0 as *const COPYDATASTRUCT);
            if data.dwData == crate::ipc::COPYDATA_COMMAND && !data.lpData.is_null() {
                let bytes = std::slice::from_raw_parts(data.lpData as *const u8, data.cbData as usize);
                if let Ok(text) = std::str::from_utf8(bytes) {
                    // Processa depois de responder (quem mandou está esperando).
                    let text = text.to_string();
                    PENDING_IPC.with(|p| p.borrow_mut().push(text));
                    let _ = PostMessageW(Some(hwnd), WM_IPC, WPARAM(0), LPARAM(0));
                }
                return LRESULT(1);
            }
            LRESULT(0)
        }

        WM_IPC => {
            let pending: Vec<String> = PENDING_IPC.with(|p| p.borrow_mut().drain(..).collect());
            for text in pending {
                crate::ipc::handle(&text);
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
            // Soltou a barra: a mídia vai para a posição escolhida.
            let (ux, _) = point_from_lparam(lparam);
            let seek = with_state(|s| {
                let (plugin, action, key) = s.seek.take()?;
                let frac = s.island.seek_fraction(&key, ux);
                Some((plugin, action, key, frac))
            })
            .flatten();
            if let Some((plugin, action, key, frac)) = seek {
                let _ = ReleaseCapture();
                if let Some(f) = frac {
                    dispatch_action(&plugin, &action, JsonValue::from(f as f64));
                }
                // Mantém a posição escolhida até o plugin mandar a nova (sem pular de volta).
                with_state(|s| s.island.seek_preview(&key, frac));
                with_state(|s| s.island.seek_preview(&key, None));
                return LRESULT(0);
            }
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
            let target = with_state(|s| s.island.click(x, y)).flatten();
            match with_state(|s| (s.mode, s.config.compact_click, s.alert_shown)) {
                // Clique na faixa do topo (escondida): expande na hora.
                Some((Mode::Hidden, _, _)) => go(hwnd, Mode::Expanded),
                // Alerta: a ação dele (ex.: ir para o terminal) e some.
                Some((Mode::Compact, _, true)) => {
                    if let Some((plugin, action)) = target {
                        dispatch_action(&plugin, &action, JsonValue::Null);
                    }
                    end_alert(hwnd);
                }
                Some((Mode::Compact, click, false)) => {
                    if let Some((plugin, action)) = target {
                        dispatch_action(&plugin, &action, JsonValue::Null);
                    } else {
                        let handled = click == CompactClick::PlayPause
                            && with_state(|s| {
                                AllowSetForegroundWindow(ASFW_ANY).ok();
                                s.host.primary()
                            }) == Some(true);
                        if !handled {
                            go(hwnd, Mode::Expanded);
                        }
                    }
                }
                // Expandida: o clique vai para o plugin dono do elemento.
                Some((Mode::Expanded, _, _)) => {
                    if let Some((plugin, action)) = target {
                        dispatch_action(&plugin, &action, JsonValue::Null);
                    }
                }
                None => {}
            }
            LRESULT(0)
        }

        // Botão direito na ilha: o mesmo menu da bandeja, na posição do cursor.
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            if on_key(hwnd, VIRTUAL_KEY(wparam.0 as u16)) {
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }

        // Perdeu o foco (o usuário clicou em outro lugar): volta a não pegar foco.
        WM_ACTIVATE if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE => {
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex | WS_EX_NOACTIVATE.0 as isize);
            with_state(|s| {
                s.prev_foreground = 0;
                s.island.clear_focus();
            });
            LRESULT(0)
        }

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
