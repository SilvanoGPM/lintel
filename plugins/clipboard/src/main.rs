//! Histórico da área de transferência: guarda os textos copiados (de qualquer app) e os
//! oferece na paleta como uma sublista pesquisável. Escolher um item o copia de novo e, com
//! "Colar direto", cola no app em que você estava.
//!
//! Respeita os marcadores de privacidade do Windows (o que gerenciadores de senha marcam
//! como privado não entra) e a lista de apps ignorados.

use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use island_sdk::{run, Command, Ctx, Event, HostMsg};
use serde_json::{json, Value};
use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HGLOBAL, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardOwner,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VIRTUAL_KEY, VK_CONTROL,
    VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT, VK_V,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetClassNameW, GetForegroundWindow, GetMessageW,
    GetWindowThreadProcessId, RegisterClassW, HWND_MESSAGE, MSG, WINDOW_EX_STYLE, WINDOW_STYLE, WNDCLASSW,
};

const WM_CLIPBOARDUPDATE: u32 = 0x031D;
/// Textos maiores que isto não entram (evita guardar arquivos inteiros).
const MAX_CHARS: usize = 100_000;

#[derive(Clone, Debug, PartialEq)]
struct Entry {
    id: u64,
    text: String,
    /// Instante (Unix) da cópia.
    at: i64,
    /// Executável de quem copiou ("Code.exe").
    app: String,
}

struct Settings {
    max_items: usize,
    paste: bool,
    persist: bool,
    ignore_apps: Vec<String>,
}

impl Settings {
    fn from(v: &Value) -> Self {
        let ignore = v.get("ignore_apps").and_then(Value::as_str).unwrap_or("KeePass.exe, KeePassXC.exe, 1Password.exe, Bitwarden.exe");
        Self {
            max_items: v.get("max_items").and_then(Value::as_f64).unwrap_or(50.0).clamp(10.0, 500.0) as usize,
            paste: v.get("paste").and_then(Value::as_bool).unwrap_or(true),
            persist: v.get("persist").and_then(Value::as_bool).unwrap_or(false),
            ignore_apps: ignore.split([',', ';']).map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty()).collect(),
        }
    }
}

enum Custom {
    Copied { text: String, app: String },
}

// --- Histórico (puro) -----------------------------------------------------------------------

/// Põe o texto no topo (sem repetir) e corta no máximo. `false` = ignorado.
fn push(history: &mut Vec<Entry>, next_id: &mut u64, text: String, app: String, at: i64, max: usize) -> bool {
    if text.trim().is_empty() || text.chars().count() > MAX_CHARS {
        return false;
    }
    history.retain(|e| e.text != text);
    *next_id += 1;
    history.insert(0, Entry { id: *next_id, text, at, app });
    history.truncate(max);
    true
}

/// Primeira linha com conteúdo, com espaços colapsados, até 80 caracteres.
fn title_of(text: &str) -> String {
    let line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    let collapsed: String = line.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = collapsed.chars().take(80).collect();
    if collapsed.chars().count() > 80 {
        out.push('…');
    }
    out
}

/// "14:32", "ontem 09:10" ou "12/03 18:00".
fn when(at: i64, now: i64, offset_min: i32) -> String {
    let local = |t: i64| t + offset_min as i64 * 60;
    let day = |t: i64| local(t).div_euclid(86400);
    let secs = local(at).rem_euclid(86400);
    let hm = format!("{:02}:{:02}", secs / 3600, secs / 60 % 60);
    match day(now) - day(at) {
        0 => hm,
        1 => format!("ontem {hm}"),
        _ => {
            // Data civil (Hinnant) só para dia/mês.
            let z = day(at) + 719468;
            let era = z.div_euclid(146097);
            let doe = z - era * 146097;
            let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
            let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
            let mp = (5 * doy + 2) / 153;
            let d = doy - (153 * mp + 2) / 5 + 1;
            let m = if mp < 10 { mp + 3 } else { mp - 9 };
            format!("{d:02}/{m:02} {hm}")
        }
    }
}

fn subtitle_of(e: &Entry, now: i64, offset_min: i32) -> String {
    let lines = e.text.lines().count();
    let size = if lines > 1 { format!("{lines} linhas") } else { format!("{} caracteres", e.text.chars().count()) };
    let mut parts = vec![when(e.at, now, offset_min)];
    if !e.app.is_empty() {
        parts.push(e.app.trim_end_matches(".exe").trim_end_matches(".EXE").to_string());
    }
    parts.push(size);
    parts.join(" · ")
}

// --- Windows ----------------------------------------------------------------------------------

fn now_unix() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn local_offset_min() -> i32 {
    unsafe {
        let mut tz = TIME_ZONE_INFORMATION::default();
        let id = GetTimeZoneInformation(&mut tz);
        // 2 = horário de verão em vigor.
        -(tz.Bias + if id == 2 { tz.DaylightBias } else { tz.StandardBias })
    }
}

fn exe_of_window(hwnd: HWND) -> String {
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return String::new();
        }
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return String::new() };
        let mut buf = [0u16; 520];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(process);
        if !ok {
            return String::new();
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        path.rsplit('\\').next().unwrap_or("").to_string()
    }
}

fn open_clipboard(owner: Option<HWND>) -> bool {
    for _ in 0..10 {
        if unsafe { OpenClipboard(owner) }.is_ok() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

/// O que está na área de transferência agora, se for texto que pode entrar no histórico.
fn read_clipboard(hwnd: HWND) -> Option<(String, String)> {
    unsafe {
        // Marcadores de privacidade (gerenciadores de senha, apps que pedem para não registrar).
        let exclude = RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing"));
        let ignore = RegisterClipboardFormatW(w!("Clipboard Viewer Ignore"));
        let history = RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory"));
        if IsClipboardFormatAvailable(exclude).is_ok() || IsClipboardFormatAvailable(ignore).is_ok() {
            return None;
        }
        if IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32).is_err() {
            return None;
        }
        let app = GetClipboardOwner().map(exe_of_window).unwrap_or_default();
        if !open_clipboard(Some(hwnd)) {
            return None;
        }
        let text = (|| {
            if let Ok(h) = GetClipboardData(history) {
                let p = GlobalLock(HGLOBAL(h.0)) as *const u32;
                let allowed = p.is_null() || *p != 0;
                let _ = GlobalUnlock(HGLOBAL(h.0));
                if !allowed {
                    return None;
                }
            }
            let h = GetClipboardData(CF_UNICODETEXT.0 as u32).ok()?;
            let global = HGLOBAL(h.0);
            let size = GlobalSize(global) / 2;
            let ptr = GlobalLock(global) as *const u16;
            if ptr.is_null() {
                return None;
            }
            let mut len = 0;
            while len < size && *ptr.add(len) != 0 {
                len += 1;
            }
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
            let _ = GlobalUnlock(global);
            Some(s)
        })();
        let _ = CloseClipboard();
        text.map(|t| (t, app))
    }
}

fn write_clipboard(text: &str) -> bool {
    unsafe {
        if !open_clipboard(None) {
            return false;
        }
        let wide: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
        let ok = (|| {
            EmptyClipboard().ok()?;
            let global = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2).ok()?;
            let ptr = GlobalLock(global) as *mut u16;
            if ptr.is_null() {
                return None;
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
            let _ = GlobalUnlock(global);
            SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(global.0))).ok()?;
            Some(())
        })()
        .is_some();
        let _ = CloseClipboard();
        ok
    }
}

fn class_of(hwnd: HWND) -> String {
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

fn key(vk: VIRTUAL_KEY, up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: vk, wScan: 0, dwFlags: if up { KEYEVENTF_KEYUP } else { Default::default() }, time: 0, dwExtraInfo: 0 },
        },
    }
}

/// Cola (Ctrl+V) no app que voltar ao primeiro plano depois que a paleta fechar. Desiste se
/// a ilha continuar na frente ou se o usuário estiver segurando outra tecla de comando.
fn paste_when_back() {
    std::thread::spawn(|| {
        let start = Instant::now();
        loop {
            std::thread::sleep(Duration::from_millis(60));
            let fg = unsafe { GetForegroundWindow() };
            let class = class_of(fg);
            let ours = class.starts_with("DynamicIsland");
            if !fg.is_invalid() && !ours {
                break;
            }
            if start.elapsed() > Duration::from_millis(1500) {
                return;
            }
        }
        std::thread::sleep(Duration::from_millis(80));
        let held = [VK_SHIFT, VK_MENU, VK_LWIN, VK_RWIN, VK_CONTROL].iter().any(|k| unsafe { GetAsyncKeyState(k.0 as i32) } < 0);
        if held {
            return;
        }
        let inputs = [key(VK_CONTROL, false), key(VK_V, false), key(VK_V, true), key(VK_CONTROL, true)];
        unsafe {
            SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
        }
    });
}

/// Janela invisível (só mensagens) que recebe o aviso de cada cópia.
fn watch(tx: Sender<Event<Custom>>) {
    std::thread::spawn(move || unsafe {
        thread_local! {
            static TX: std::cell::RefCell<Option<Sender<Event<Custom>>>> = const { std::cell::RefCell::new(None) };
        }
        TX.with(|t| *t.borrow_mut() = Some(tx));
        extern "system" fn proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
            if msg == WM_CLIPBOARDUPDATE {
                // Deixa quem acabou de copiar (e quem lê logo depois) usar a área de
                // transferência antes: abrir no mesmo instante faz a leitura deles falhar.
                std::thread::sleep(Duration::from_millis(120));
                if let Some((text, app)) = read_clipboard(hwnd) {
                    TX.with(|t| {
                        if let Some(tx) = t.borrow().as_ref() {
                            let _ = tx.send(Event::Custom(Custom::Copied { text, app }));
                        }
                    });
                }
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let class = w!("DynamicIslandClipboardWatch");
        let wc = WNDCLASSW { lpfnWndProc: Some(proc), hInstance: instance.into(), lpszClassName: class, ..Default::default() };
        RegisterClassW(&wc);
        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            PCWSTR::null(),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(instance.into()),
            None,
        ) else {
            eprintln!("não foi possível criar a janela de escuta");
            return;
        };
        if AddClipboardFormatListener(hwnd).is_err() {
            eprintln!("não foi possível escutar a área de transferência");
            return;
        }
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            DispatchMessageW(&msg);
        }
    });
}

// --- Plugin -----------------------------------------------------------------------------------

struct Plugin {
    ctx: Ctx,
    cfg: Settings,
    history: Vec<Entry>,
    next_id: u64,
    store: Option<PathBuf>,
}

impl Plugin {
    fn save(&self) {
        let Some(path) = &self.store else { return };
        if !self.cfg.persist {
            let _ = std::fs::remove_file(path);
            return;
        }
        let items: Vec<Value> = self.history.iter().map(|e| json!({ "text": e.text, "at": e.at, "app": e.app })).collect();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(path, Value::Array(items).to_string());
    }

    fn load(&mut self) {
        let Some(path) = &self.store else { return };
        if !self.cfg.persist {
            return;
        }
        let Some(Value::Array(items)) = std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()) else { return };
        for item in items.iter().rev() {
            let text = item["text"].as_str().unwrap_or("").to_string();
            let app = item["app"].as_str().unwrap_or("").to_string();
            let at = item["at"].as_i64().unwrap_or(0);
            push(&mut self.history, &mut self.next_id, text, app, at, self.cfg.max_items);
        }
    }

    fn publish(&self) {
        let (now, offset) = (now_unix(), local_offset_min());
        let children: Vec<Command> = self
            .history
            .iter()
            .map(|e| {
                // O texto inteiro (até um limite) entra na busca, não só a primeira linha.
                let body: String = e.text.chars().take(400).collect();
                Command::new(format!("paste:{}", e.id), title_of(&e.text))
                    .subtitle(subtitle_of(e, now, offset))
                    .icon("E8C8")
                    .keywords(&[body.as_str()])
            })
            .collect();
        let count = self.history.len();
        let mut commands = vec![Command::new("history", "Histórico da área de transferência")
            .subtitle(match count {
                0 => "Vazio: copie algo".to_string(),
                1 => "1 item".to_string(),
                n => format!("{n} itens"),
            })
            .icon("E77F")
            .keywords(&["clipboard", "copiar", "colar", "copiados", "ctrl+v", "win+v"])
            .pinned(true)
            .children(children)];
        if count > 0 {
            commands.push(
                Command::new("clear", "Limpar histórico da área de transferência")
                    .icon("E74D")
                    .keywords(&["clipboard", "apagar"])
                    .confirm(true),
            );
        }
        self.ctx.commands(commands);
        self.ctx.status(match count {
            0 => "Escutando. Nada copiado ainda.".to_string(),
            n => format!("{n} item(ns) no histórico{}", if self.cfg.persist { " · guardado em disco" } else { "" }),
        });
    }

    fn on_copied(&mut self, text: String, app: String) {
        if self.cfg.ignore_apps.contains(&app.to_lowercase()) {
            return;
        }
        if push(&mut self.history, &mut self.next_id, text, app, now_unix(), self.cfg.max_items) {
            self.save();
            self.publish();
        }
    }

    fn on_action(&mut self, id: &str) {
        if id == "clear" {
            self.history.clear();
            self.save();
            self.publish();
            return;
        }
        let Some(entry_id) = id.strip_prefix("paste:").and_then(|n| n.parse::<u64>().ok()) else { return };
        let Some(entry) = self.history.iter().find(|e| e.id == entry_id).cloned() else { return };
        if !write_clipboard(&entry.text) {
            self.ctx.log("não foi possível escrever na área de transferência");
            return;
        }
        if self.cfg.paste {
            paste_when_back();
        }
    }
}

fn main() {
    run::<Custom>(|ctx: Ctx, rx, tx| {
        watch(tx);
        let mut p = Plugin { ctx, cfg: Settings::from(&Value::Null), history: Vec::new(), next_id: 0, store: None };
        for event in rx {
            match event {
                Event::Host(HostMsg::Init { settings, data_dir, .. }) => {
                    p.cfg = Settings::from(&settings);
                    p.store = Some(PathBuf::from(data_dir).join("cache").join("clipboard.json"));
                    p.load();
                    p.publish();
                }
                Event::Host(HostMsg::Settings { settings }) => {
                    p.cfg = Settings::from(&settings);
                    p.history.truncate(p.cfg.max_items);
                    p.save();
                    p.publish();
                }
                Event::Host(HostMsg::Action { id, .. }) => p.on_action(&id),
                Event::Host(HostMsg::Shutdown) => break,
                Event::Host(_) => {}
                Event::Custom(Custom::Copied { text, app }) => p.on_copied(text, app),
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn historico() {
        let (mut h, mut id) = (Vec::new(), 0);
        assert!(push(&mut h, &mut id, "a".into(), "x.exe".into(), 1, 3));
        assert!(push(&mut h, &mut id, "b".into(), "".into(), 2, 3));
        assert!(!push(&mut h, &mut id, "   \n ".into(), "".into(), 3, 3));
        // Repetido sobe para o topo, sem duplicar.
        assert!(push(&mut h, &mut id, "a".into(), "".into(), 4, 3));
        assert_eq!(h.iter().map(|e| e.text.as_str()).collect::<Vec<_>>(), ["a", "b"]);
        push(&mut h, &mut id, "c".into(), "".into(), 5, 3);
        push(&mut h, &mut id, "d".into(), "".into(), 6, 3);
        assert_eq!(h.iter().map(|e| e.text.as_str()).collect::<Vec<_>>(), ["d", "c", "a"]);
        assert!(!push(&mut h, &mut id, "x".repeat(MAX_CHARS + 1), "".into(), 7, 3));
    }

    #[test]
    fn rotulos() {
        assert_eq!(title_of("\n\n   fn  main()  {\n}"), "fn main() {");
        assert_eq!(title_of(&"a".repeat(90)).chars().count(), 81);
        // 2026-12-18 15:30 UTC = 12:30 em Brasília.
        let now = 1_797_607_800;
        assert_eq!(when(now - 60, now, -180), "12:29");
        assert_eq!(when(now - 86_400, now, -180), "ontem 12:30");
        assert_eq!(when(now - 5 * 86_400, now, -180), "13/12 12:30");
        let e = Entry { id: 1, text: "a\nb\nc".into(), at: now, app: "Code.exe".into() };
        assert_eq!(subtitle_of(&e, now, -180), "12:30 · Code · 3 linhas");
    }
}
