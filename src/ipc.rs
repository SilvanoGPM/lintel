//! Comunicação entre processos da ilha.
//!
//! - **Instância única**: um mutex nomeado por instância (`ISLAND_INSTANCE`, para testes
//!   não colidirem com a ilha do dia a dia). Abrir o app de novo só manda um comando para a
//!   instância que já roda (`--settings`, `--palette` ou mostrar a ilha) e sai.
//! - **`--send <plugin>`**: lê JSON da entrada padrão e entrega ao plugin dentro da ilha.
//!   Os hooks do Claude Code usam isto. Junta ao JSON quem é o processo `claude` acima na
//!   árvore e a janela do terminal dele (para o clique no alerta levar até lá). Sai rápido e
//!   em silêncio, sempre com código 0 (um hook nunca deve atrapalhar o Claude).

use std::collections::HashMap;
use std::io::Read;

use island_sdk::{json, Value};
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, HWND, LPARAM, WPARAM};
use windows::Win32::System::Console::{AttachConsole, FreeConsole, GetConsoleTitleW, GetConsoleWindow};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{CreateMutexW, GetCurrentProcessId};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GetAncestor, SendMessageTimeoutW, GA_ROOTOWNER, SMTO_ABORTIFHUNG, WM_COPYDATA,
};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;

/// `dwData` dos comandos em WM_COPYDATA.
pub const COPYDATA_COMMAND: usize = 0x15_1A_4D;

pub const WINDOW_CLASS: &str = "DynamicIslandWindow";

/// Nome da instância (padrão "default").
pub fn instance() -> String {
    std::env::var("ISLAND_INSTANCE").ok().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "default".into())
}

/// Título da janela da ilha (único por instância).
pub fn window_title() -> String {
    match instance().as_str() {
        "default" => "Lintel".to_string(),
        other => format!("Lintel [{other}]"),
    }
}

/// Mantém o mutex da instância enquanto o app roda.
pub struct InstanceGuard(#[allow(dead_code)] HANDLE);

/// `Some` = esta é a primeira instância. `None` = já existe uma (o comando foi repassado).
pub fn claim_instance(command: &str) -> Option<InstanceGuard> {
    let name = HSTRING::from(format!("Local\\DynamicIsland-{}", instance()));
    unsafe {
        let handle = CreateMutexW(None, false, &name).ok()?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = CloseHandle(handle);
            send_command(command);
            return None;
        }
        Some(InstanceGuard(handle))
    }
}

fn island_window() -> Option<HWND> {
    unsafe {
        FindWindowW(&HSTRING::from(WINDOW_CLASS), &HSTRING::from(window_title()))
            .ok()
            .filter(|h| !h.is_invalid())
    }
}

/// Manda um comando de texto para a ilha que já está rodando. `true` = entregue.
pub fn send_command(command: &str) -> bool {
    let Some(hwnd) = island_window() else { return false };
    // Quem abriu o app de novo foi o usuário: a ilha pode trazer a paleta/configurações
    // para a frente.
    unsafe {
        let mut pid = 0u32;
        windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let _ = windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(pid);
    }
    let bytes = command.as_bytes();
    let data = COPYDATASTRUCT {
        dwData: COPYDATA_COMMAND,
        cbData: bytes.len() as u32,
        lpData: bytes.as_ptr() as *mut _,
    };
    unsafe {
        let mut result = 0usize;
        SendMessageTimeoutW(
            hwnd,
            WM_COPYDATA,
            WPARAM(0),
            LPARAM(&data as *const _ as isize),
            SMTO_ABORTIFHUNG,
            2000,
            Some(&mut result),
        )
        .0 != 0
    }
}

/// Comando para a instância existente a partir dos argumentos desta.
pub fn command_from_args() -> String {
    for arg in std::env::args().skip(1) {
        if arg.starts_with("--settings") {
            return arg.trim_start_matches("--").to_string();
        }
        if arg == "--palette" || arg.starts_with("--palette=") {
            return arg.trim_start_matches("--").to_string();
        }
        // `--action=plugin:id` (atalhos e automação: o mesmo que clicar no comando da paleta).
        if let Some(target) = arg.strip_prefix("--action=") {
            // `--value=...` opcional (texto ou JSON), como o valor de um seletor.
            let value = std::env::args().find_map(|a| a.strip_prefix("--value=").map(String::from)).unwrap_or_default();
            return format!("action {target}\n{value}");
        }
        if arg == "--expand" {
            return "expand".into();
        }
        // `--tooltip=x,y` (px da janela da ilha): mostra a dica daquele ponto (testes).
        if let Some(point) = arg.strip_prefix("--tooltip=") {
            return format!("tooltip {point}");
        }
        // `--install=<arquivo.zip|pasta>`: instala um plugin (caminho relativo vira absoluto).
        if let Some(path) = arg.strip_prefix("--install=") {
            let path = std::path::absolute(path).map(|p| p.display().to_string()).unwrap_or_else(|_| path.to_string());
            return format!("install\n{path}");
        }
    }
    "show".into()
}

/// Comando recebido (na instância principal).
pub fn handle(text: &str) {
    let (head, body) = text.split_once('\n').unwrap_or((text, ""));
    let mut words = head.split_whitespace();
    match words.next().unwrap_or("") {
        "show" => crate::window::show_island(),
        cmd if cmd == "palette" || cmd.starts_with("palette=") => {
            // A consulta pode ter espaços: vem do cabeçalho inteiro.
            crate::palette::open_with(head.split_once('=').map(|(_, q)| q));
        }
        cmd if cmd.starts_with("settings") => {
            crate::settings::open_page(cmd.split_once('=').map(|(_, page)| page));
        }
        "action" => {
            let Some((plugin, id)) = words.next().and_then(|t| t.split_once(':')) else { return };
            let value = if body.is_empty() {
                Value::Null
            } else {
                serde_json::from_str(body).unwrap_or(Value::String(body.to_string()))
            };
            crate::window::dispatch_action(plugin, id, value);
        }
        "expand" => crate::window::expand_island(),
        "tooltip" => {
            let point = words.next().and_then(|p| p.split_once(','));
            if let Some((Ok(x), Ok(y))) = point.map(|(x, y)| (x.trim().parse::<f32>(), y.trim().parse::<f32>())) {
                crate::window::test_tooltip(x, y);
            }
        }
        "install" => crate::settings::install_package_path(body.trim()),
        // Sai como o "Sair" da bandeja: fecha as janelas, salva e encerra os plugins.
        "quit" => unsafe { windows::Win32::UI::WindowsAndMessaging::PostQuitMessage(0) },
        "send" => {
            let Some(plugin) = words.next() else { return };
            let data = serde_json::from_str(body).unwrap_or(Value::String(body.to_string()));
            crate::window::send_external(plugin, data);
        }
        _ => {}
    }
}

// --- Modo `--send` (hooks) ------------------------------------------------------------------

struct Proc {
    parent: u32,
    exe: String,
}

fn process_table() -> HashMap<u32, Proc> {
    let mut map = HashMap::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return map };
        let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(snap, &mut entry).is_ok();
        while ok {
            let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
            let exe = String::from_utf16_lossy(&entry.szExeFile[..len]).to_ascii_lowercase();
            map.insert(entry.th32ProcessID, Proc { parent: entry.th32ParentProcessID, exe });
            ok = Process32NextW(snap, &mut entry).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    map
}

/// PID do primeiro `claude.exe` (ou `node` rodando o Claude) acima deste processo.
fn claude_ancestor(table: &HashMap<u32, Proc>) -> Option<u32> {
    let mut pid = unsafe { GetCurrentProcessId() };
    for _ in 0..16 {
        let proc = table.get(&pid)?;
        if pid != unsafe { GetCurrentProcessId() } && (proc.exe == "claude.exe" || proc.exe == "claude") {
            return Some(pid);
        }
        if proc.parent == 0 || proc.parent == pid {
            return None;
        }
        pid = proc.parent;
    }
    None
}

/// O `wsl.exe` do terminal acima deste processo (o hook veio de dentro do WSL): o mais alto
/// da sequência de `wsl.exe`, que é o que está preso ao console da aba.
fn wsl_ancestor(table: &HashMap<u32, Proc>) -> Option<u32> {
    let mut pid = table.get(&unsafe { GetCurrentProcessId() })?.parent;
    let mut found = None;
    for _ in 0..16 {
        let Some(proc) = table.get(&pid) else { break };
        if proc.exe == "wsl.exe" {
            found = Some(pid);
        } else if found.is_some() {
            break;
        }
        if proc.parent == 0 || proc.parent == pid {
            break;
        }
        pid = proc.parent;
    }
    found
}

/// Valor de `--nome=valor` nos argumentos.
fn arg_value(name: &str) -> Option<String> {
    let prefix = format!("--{name}=");
    std::env::args().find_map(|a| a.strip_prefix(&prefix).map(str::to_string)).filter(|v| !v.is_empty())
}

/// Janela de topo do terminal onde o processo `pid` roda (Windows Terminal, conhost...).
fn terminal_window(pid: u32) -> Option<(HWND, String)> {
    unsafe {
        let _ = FreeConsole();
        AttachConsole(pid).ok()?;
        let console = GetConsoleWindow();
        // O título do console é o nome da aba no Windows Terminal (o plugin usa para achar a
        // aba certa).
        let mut buf = [0u16; 512];
        let len = GetConsoleTitleW(&mut buf) as usize;
        let title = String::from_utf16_lossy(&buf[..len.min(buf.len())]);
        let _ = FreeConsole();
        if console.is_invalid() {
            return None;
        }
        // No Windows Terminal, a "janela do console" é um pseudo-console cujo dono é a janela
        // do terminal.
        let root = GetAncestor(console, GA_ROOTOWNER);
        Some((if root.is_invalid() { console } else { root }, title))
    }
}

/// Guarda a janela do terminal, o processo dono do console e o título dele.
fn insert_terminal(map: &mut serde_json::Map<String, Value>, console_pid: u32) {
    if let Some((hwnd, title)) = terminal_window(console_pid) {
        map.insert("_hwnd".into(), json!(hwnd.0 as isize));
        map.insert("_console_pid".into(), json!(console_pid));
        map.insert("_title".into(), json!(title));
    }
}

/// `lintel --send <plugin>`: entrega a entrada padrão ao plugin. Sempre sai com 0.
pub fn run_send(plugin: &str) -> ! {
    // Bytes, não String: um caractere inválido não pode descartar o evento inteiro.
    let mut bytes = Vec::new();
    let _ = std::io::stdin().take(1 << 20).read_to_end(&mut bytes);
    let input = String::from_utf8_lossy(&bytes).to_string();
    let mut data: Value = serde_json::from_str(input.trim()).unwrap_or_else(|_| json!({ "text": input.trim() }));
    if let Value::Object(map) = &mut data {
        let table = process_table();
        if let Some(pid) = claude_ancestor(&table) {
            map.insert("_claude_pid".into(), json!(pid));
            insert_terminal(map, pid);
        } else if let Some(distro) = arg_value("wsl-distro") {
            // Hook do Claude dentro do WSL: o PID (do Linux) vem no comando (`$PPID`), e a
            // janela é a do `wsl.exe` do terminal.
            map.insert("_wsl_distro".into(), json!(distro));
            if let Some(pid) = arg_value("wsl-pid").and_then(|p| p.parse::<u32>().ok()) {
                map.insert("_wsl_pid".into(), json!(pid));
            }
            if let Some(console) = wsl_ancestor(&table) {
                insert_terminal(map, console);
            }
        }
    }
    let text = format!("send {plugin}\n{data}");
    send_command(&text);
    std::process::exit(0);
}

#[allow(dead_code)]
fn _unused(_: PCWSTR) {}
