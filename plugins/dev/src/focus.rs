//! Qual projeto está em foco: uma thread espera a janela da frente mudar
//! (`EVENT_SYSTEM_FOREGROUND`) e o título dela mudar (`EVENT_OBJECT_NAMECHANGE`: o VS Code
//! troca o título a cada arquivo e pode trocar de pasta na mesma janela), com um pequeno
//! atraso para os eventos assentarem.
//!
//! Cada janela é **fonte** (VS Code, Cursor, Zed, Explorer), **neutra** (a própria ilha,
//! barra de tarefas, Iniciar, Alt+Tab, área de trabalho e, por opção, terminais: não mudam
//! nada) ou **outra** (limpa o projeto).

use std::cell::RefCell;
use std::sync::{Arc, Mutex};

use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Threading::{
    GetCurrentThreadId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::WindowsAndMessaging::{
    GetAncestor, GetClassNameW, GetForegroundWindow, GetMessageW, GetWindowTextW, GetWindowThreadProcessId, KillTimer,
    PostThreadMessageW, SetTimer, EVENT_OBJECT_NAMECHANGE, EVENT_SYSTEM_FOREGROUND, GA_ROOTOWNER, MSG, OBJID_WINDOW,
    WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_APP, WM_TIMER,
};
use windows::core::PWSTR;

use crate::paths::from_uri;
use crate::resolve::{explorer_url, project_root, vscode_title, zed_title, Project, Resolver, Source};

/// O que a thread de foco precisa saber das configurações.
#[derive(Clone, Debug)]
pub struct FocusConfig {
    pub vscode: bool,
    pub cursor: bool,
    pub zed: bool,
    pub explorer: bool,
    pub keep_on_terminal: bool,
    pub roots: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Neutral,
    Clear,
    Source(Source),
}

const NEUTRAL_CLASSES: &[&str] = &[
    "Shell_TrayWnd", "Shell_SecondaryTrayWnd", "Progman", "WorkerW", "XamlExplorerHostIslandWindow",
    "MultitaskingViewFrame", "TaskListThumbnailWnd", "NotifyIconOverflowWindow", "TopLevelWindowForOverflowXamlIsland",
    "ForegroundStaging", "LauncherTipWnd", "#32768",
];
const NEUTRAL_EXES: &[&str] = &[
    "lintel", "dynamic-island", "island-dev", "startmenuexperiencehost", "searchhost", "searchapp", "shellexperiencehost",
    "textinputhost", "lockapp", "shellhost", "widgets", "systemsettingsbroker",
];
const TERMINAL_EXES: &[&str] = &[
    "windowsterminal", "openconsole", "conhost", "cmd", "powershell", "pwsh", "wezterm-gui", "alacritty", "mintty",
    "wsl", "wslhost", "ubuntu", "tabby", "hyper", "warp",
];
const TERMINAL_CLASSES: &[&str] = &["ConsoleWindowClass", "CASCADIA_HOSTING_WINDOW_CLASS"];

/// Classifica a janela da frente.
pub fn classify(exe: &str, class: &str, cfg: &FocusConfig) -> Kind {
    let exe = exe.to_lowercase();
    if NEUTRAL_CLASSES.contains(&class) || NEUTRAL_EXES.contains(&exe.as_str()) {
        return Kind::Neutral;
    }
    if TERMINAL_EXES.contains(&exe.as_str()) || TERMINAL_CLASSES.contains(&class) {
        return if cfg.keep_on_terminal { Kind::Neutral } else { Kind::Clear };
    }
    match exe.as_str() {
        "code" | "code - insiders" | "codium" if cfg.vscode => Kind::Source(Source::VsCode),
        "cursor" if cfg.cursor => Kind::Source(Source::Cursor),
        "zed" if cfg.zed => Kind::Source(Source::Zed),
        "explorer" if class == "CabinetWClass" && cfg.explorer => Kind::Source(Source::Explorer),
        // O resto do explorer.exe (barra, área de trabalho) já caiu nas classes neutras.
        "explorer" => Kind::Neutral,
        "" => Kind::Neutral, // sem acesso (janela de administrador): não dá para saber
        _ => Kind::Clear,
    }
}

fn exe_of(hwnd: HWND) -> String {
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return String::new() };
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(h);
        if !ok {
            return String::new();
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        let file = path.rsplit('\\').next().unwrap_or(&path).to_string();
        file.strip_suffix(".exe").or_else(|| file.strip_suffix(".EXE")).unwrap_or(&file).to_string()
    }
}

fn text_of(hwnd: HWND) -> String {
    let mut buf = [0u16; 512];
    let len = unsafe { GetWindowTextW(hwnd, &mut buf) }.max(0) as usize;
    String::from_utf16_lossy(&buf[..len])
}

fn class_of(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) }.max(0) as usize;
    String::from_utf16_lossy(&buf[..len])
}

/// O projeto de uma janela fonte (`None` = não é projeto: limpa).
fn resolve(source: Source, hwnd: HWND, title: &str, resolver: &mut Resolver) -> Option<Project> {
    match source {
        Source::VsCode | Source::Cursor => {
            let (names, distro, other_remote) = vscode_title(title, &resolver.profiles.clone());
            if other_remote {
                return None;
            }
            let loc = resolver.find(&names, Some(distro.as_deref()), false)?;
            Some(Project::new(loc, source))
        }
        Source::Zed => {
            let names = zed_title(title);
            let loc = resolver.find(&names, None, true)?;
            Some(Project::new(loc, source))
        }
        Source::Explorer => {
            let url = explorer_url(hwnd)?;
            let folder = from_uri(&url, resolver.distros())?;
            Some(Project::new(project_root(&folder)?, source))
        }
        Source::Forced => None,
    }
}

struct Thread {
    cfg: Arc<Mutex<FocusConfig>>,
    resolver: Resolver,
    send: Box<dyn Fn(Option<Project>) -> bool>,
    /// Último projeto mandado (`Some(None)` = limpo).
    last: Option<Option<String>>,
    timer: usize,
    /// Gancho de mudança de título, só no processo do editor/Explorer em foco (um gancho
    /// global receberia cada mudança de nome de todos os apps, como um navegador com vídeo).
    names: Option<(u32, HWINEVENTHOOK)>,
}

impl Thread {
    fn watch_titles(&mut self, pid: Option<u32>) {
        if self.names.map(|(p, _)| p) == pid {
            return;
        }
        if let Some((_, h)) = self.names.take() {
            unsafe {
                let _ = UnhookWinEvent(h);
            }
        }
        if let Some(pid) = pid.filter(|p| *p != 0) {
            let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
            let h = unsafe { SetWinEventHook(EVENT_OBJECT_NAMECHANGE, EVENT_OBJECT_NAMECHANGE, None, Some(hook), pid, 0, flags) };
            if !h.is_invalid() {
                self.names = Some((pid, h));
            }
        }
    }
}

thread_local! {
    static STATE: RefCell<Option<Thread>> = const { RefCell::new(None) };
    /// Chegou evento durante uma avaliação (as chamadas COM ao Explorer processam mensagens e
    /// podem chamar o gancho no meio dela): reagenda ao terminar.
    static AGAIN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn evaluate() {
    evaluate_once();
    if AGAIN.with(|a| a.replace(false)) {
        debounce();
    }
}

fn evaluate_once() {
    STATE.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else { return };
        let Some(t) = guard.as_mut() else { return };
        let cfg = t.cfg.lock().map(|c| c.clone()).ok();
        let Some(cfg) = cfg else { return };
        t.resolver.set_roots(cfg.roots.clone());
        let fg = unsafe { GetForegroundWindow() };
        if fg.is_invalid() {
            return;
        }
        let root = unsafe { GetAncestor(fg, GA_ROOTOWNER) };
        let hwnd = if root.is_invalid() { fg } else { root };
        let (exe, class) = (exe_of(hwnd), class_of(hwnd));
        let project = match classify(&exe, &class, &cfg) {
            Kind::Neutral => return,
            Kind::Clear => {
                t.watch_titles(None);
                None
            }
            Kind::Source(source) => {
                let mut pid = 0u32;
                unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
                t.watch_titles(Some(pid));
                resolve(source, hwnd, &text_of(hwnd), &mut t.resolver)
            }
        };
        let key = project.as_ref().map(|p| p.root.key());
        if t.last.as_ref() == Some(&key) {
            return;
        }
        t.last = Some(key);
        if !(t.send)(project) {
            unsafe {
                let _ = PostThreadMessageW(GetCurrentThreadId(), windows::Win32::UI::WindowsAndMessaging::WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }
    });
}

/// Agenda uma avaliação daqui a pouco (junta rajadas de eventos).
fn debounce() {
    STATE.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            AGAIN.with(|a| a.set(true));
            return;
        };
        if let Some(t) = guard.as_mut() {
            unsafe {
                if t.timer != 0 {
                    let _ = KillTimer(None, t.timer);
                }
                t.timer = SetTimer(None, 0, 250, None);
            }
        }
    });
}

unsafe extern "system" fn hook(_: HWINEVENTHOOK, event: u32, hwnd: HWND, id_object: i32, id_child: i32, _: u32, _: u32) {
    if event == EVENT_OBJECT_NAMECHANGE {
        if id_object != OBJID_WINDOW.0 || id_child != 0 {
            return;
        }
        let fg = unsafe { GetForegroundWindow() };
        let root = unsafe { GetAncestor(fg, GA_ROOTOWNER) };
        if hwnd != fg && hwnd != root {
            return;
        }
    }
    debounce();
}

/// Inicia a thread de foco. `send` recebe cada mudança de projeto e devolve `false` quando
/// ninguém mais escuta. Retorna o id da thread (para [`poke`]).
pub fn start(cfg: Arc<Mutex<FocusConfig>>, resolver: Resolver, send: impl Fn(Option<Project>) -> bool + Send + 'static) -> u32 {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let _ = tx.send(GetCurrentThreadId());
        STATE.with(|cell| {
            *cell.borrow_mut() = Some(Thread { cfg, resolver, send: Box::new(send), last: None, timer: 0, names: None });
        });
        let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
        let h1 = SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, None, Some(hook), 0, 0, flags);
        evaluate();
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            match msg.message {
                WM_TIMER => {
                    STATE.with(|cell| {
                        if let Some(t) = cell.try_borrow_mut().ok().as_mut().and_then(|g| g.as_mut()) {
                            let _ = KillTimer(None, t.timer);
                            t.timer = 0;
                        }
                    });
                    evaluate();
                }
                m if m == WM_APP => {
                    // Configurações mudaram: esquece o último e reavalia.
                    STATE.with(|cell| {
                        if let Some(t) = cell.try_borrow_mut().ok().as_mut().and_then(|g| g.as_mut()) {
                            t.last = None;
                        }
                    });
                    evaluate();
                }
                _ => {}
            }
        }
        let _ = UnhookWinEvent(h1);
        STATE.with(|cell| {
            if let Some(t) = cell.try_borrow_mut().ok().as_mut().and_then(|g| g.as_mut()) {
                t.watch_titles(None);
            }
        });
    });
    rx.recv().unwrap_or(0)
}

/// Pede uma reavaliação (ex.: as configurações mudaram).
pub fn poke(thread: u32) {
    if thread != 0 {
        unsafe {
            let _ = PostThreadMessageW(thread, WM_APP, WPARAM(0), LPARAM(0));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classificacao() {
        let mut cfg = FocusConfig { vscode: true, cursor: true, zed: true, explorer: true, keep_on_terminal: true, roots: vec![] };
        assert_eq!(classify("Code", "Chrome_WidgetWin_1", &cfg), Kind::Source(Source::VsCode));
        assert_eq!(classify("explorer", "CabinetWClass", &cfg), Kind::Source(Source::Explorer));
        assert_eq!(classify("explorer", "Shell_TrayWnd", &cfg), Kind::Neutral);
        assert_eq!(classify("dynamic-island", "DynamicIsland", &cfg), Kind::Neutral);
        assert_eq!(classify("WindowsTerminal", "CASCADIA_HOSTING_WINDOW_CLASS", &cfg), Kind::Neutral);
        assert_eq!(classify("brave", "Chrome_WidgetWin_1", &cfg), Kind::Clear);
        cfg.keep_on_terminal = false;
        cfg.zed = false;
        assert_eq!(classify("WindowsTerminal", "CASCADIA_HOSTING_WINDOW_CLASS", &cfg), Kind::Clear);
        assert_eq!(classify("zed", "Zed::Window", &cfg), Kind::Clear);
    }
}

/// Diagnóstico: resolve as janelas abertas agora, sem mexer no foco.
/// `cargo test -p island-dev janelas_abertas -- --ignored --nocapture`
#[cfg(test)]
mod real {
    use super::*;
    use windows::core::BOOL;
    use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, IsWindowVisible};

    unsafe extern "system" fn collect(hwnd: HWND, out: LPARAM) -> BOOL {
        let list = unsafe { &mut *(out.0 as *mut Vec<HWND>) };
        if unsafe { IsWindowVisible(hwnd) }.as_bool() {
            list.push(hwnd);
        }
        BOOL(1)
    }

    #[test]
    #[ignore]
    fn janelas_abertas() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let cfg = FocusConfig { vscode: true, cursor: true, zed: true, explorer: true, keep_on_terminal: true, roots: Vec::new() };
        let mut resolver = Resolver::new(crate::paths::wsl_distros(), None);
        let mut windows: Vec<HWND> = Vec::new();
        unsafe {
            let _ = EnumWindows(Some(collect), LPARAM(&mut windows as *mut _ as isize));
        }
        for hwnd in windows {
            let (exe, class, title) = (exe_of(hwnd), class_of(hwnd), text_of(hwnd));
            if let Kind::Source(source) = classify(&exe, &class, &cfg) {
                let t = std::time::Instant::now();
                let p = resolve(source, hwnd, &title, &mut resolver);
                println!("{exe} [{class}] {title:?}\n    → {:?} ({:?})", p.map(|p| p.root), t.elapsed());
            }
        }
    }
}
