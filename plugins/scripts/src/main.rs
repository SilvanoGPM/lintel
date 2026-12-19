//! Plugin "Scripts": roda seus scripts (.bat, .cmd, .ps1, .exe, atalhos) pela paleta de
//! comandos ou por botões na ilha expandida.
//!
//! Cada script roda num processo à parte (escondido, ou com a janela do console). Enquanto
//! roda, a ilha mostra um indicador; ao terminar, um aviso com o resultado (opcional).
//! "Importar do Raycast" lê os metadados `@raycast.*` dos scripts de uma pasta.

#![windows_subsystem = "windows"]

use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::time::Instant;

use island_sdk::ui::*;
use island_sdk::{
    json, run, setting, Alert, Command, Compact, Ctx, Event, HostMsg, Node, TextStyle, Value, View,
};
use windows::core::{HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Threading::{
    CreateProcessW, GetExitCodeProcess, WaitForSingleObject, CREATE_NEW_CONSOLE, INFINITE, PROCESS_INFORMATION,
    STARTF_USESHOWWINDOW, STARTUPINFOW,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, SW_SHOWNORMAL};
const ACCENT: &str = "#A78BFA";
const DEFAULT_ICON: &str = "E756";

#[derive(Clone, Debug)]
struct Script {
    name: String,
    path: String,
    args: String,
    cwd: String,
    description: String,
    icon: String,
    show_window: bool,
    confirm: bool,
    pinned: bool,
}

impl Script {
    fn from(v: &Value) -> Option<Script> {
        let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").trim().to_string();
        let b = |k: &str, d: bool| v.get(k).and_then(Value::as_bool).unwrap_or(d);
        let path = s("path");
        if path.is_empty() {
            return None;
        }
        let mut name = s("name");
        if name.is_empty() {
            name = Path::new(&path).file_stem().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        }
        Some(Script {
            name,
            path,
            args: s("args"),
            cwd: s("cwd"),
            description: s("description"),
            icon: s("icon"),
            show_window: b("show_window", false),
            confirm: b("confirm", false),
            pinned: b("pinned", true),
        })
    }

    fn icon(&self) -> &str {
        if self.icon.is_empty() {
            DEFAULT_ICON
        } else {
            &self.icon
        }
    }

    /// Identidade estável (o índice muda quando a lista é reordenada).
    fn id(&self) -> String {
        let mut h: u64 = 0xcbf29ce484222325;
        for b in self.path.to_lowercase().bytes().chain(self.args.bytes()) {
            h ^= b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        format!("{h:016x}")
    }
}

struct Settings {
    scripts: Vec<Script>,
    raw: Vec<Value>,
    notify: bool,
}

impl Settings {
    fn from(v: &Value) -> Self {
        let raw: Vec<Value> = v.get("scripts").and_then(Value::as_array).cloned().unwrap_or_default();
        Self { scripts: raw.iter().filter_map(Script::from).collect(), raw, notify: setting(v, "notify", true) }
    }

    fn find(&self, id: &str) -> Option<&Script> {
        self.scripts.iter().find(|s| s.id() == id)
    }
}

enum Custom {
    Finished { id: String, name: String, icon: String, code: Option<i32>, secs: f32 },
    /// Fim da janela de confirmação de um botão da ilha.
    Disarm(String),
}

/// Tempo para o segundo clique confirmar um script com "pedir confirmação".
const CONFIRM_WINDOW: std::time::Duration = std::time::Duration::from_secs(3);

struct Running {
    id: String,
    name: String,
    started: Instant,
}

// --- Execução ---------------------------------------------------------------------------------

/// Linha de comando e pasta de trabalho de um script (ou `None` se o Windows abriu sozinho).
fn command_for(script: &Script) -> Result<Option<(String, PathBuf)>, String> {
    let path = PathBuf::from(&script.path);
    if !path.exists() {
        return Err(format!("Arquivo não encontrado: {}", script.path));
    }
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let cwd = if script.cwd.is_empty() {
        path.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."))
    } else {
        PathBuf::from(&script.cwd)
    };
    let args = script.args.trim();
    let line = match ext.as_str() {
        // cmd /c precisa das aspas externas para caminhos com espaços.
        "bat" | "cmd" => format!("cmd.exe /d /c \"\"{}\" {}\"", script.path, args),
        "ps1" => format!("powershell.exe -NoProfile -ExecutionPolicy Bypass -File \"{}\" {}", script.path, args),
        "exe" | "com" => format!("\"{}\" {}", script.path, args),
        _ => {
            // Atalhos e outros arquivos: o Windows decide como abrir (sem acompanhar o fim).
            let args = (!args.is_empty()).then(|| HSTRING::from(args));
            let dir = HSTRING::from(cwd.as_os_str());
            unsafe {
                let r = ShellExecuteW(
                    None,
                    windows::core::w!("open"),
                    &HSTRING::from(script.path.as_str()),
                    args.as_ref().map(|a| windows::core::PCWSTR(a.as_ptr())).unwrap_or(windows::core::PCWSTR::null()),
                    &dir,
                    SW_SHOWNORMAL,
                );
                if r.0 as isize <= 32 {
                    return Err(format!("O Windows não conseguiu abrir {}", script.path));
                }
            }
            return Ok(None);
        }
    };
    Ok(Some((line.trim_end().to_string(), cwd)))
}

/// Cria o processo com um console próprio, escondido (ou visível, se o script pedir).
///
/// Um console de verdade, sem entrada redirecionada: `timeout`, `pause` e `choice` precisam
/// dele (sem console ou com a entrada nula, falham na hora). Nada é herdado da ilha.
fn spawn(line: &str, cwd: &Path, show: bool) -> Result<HANDLE, String> {
    let mut wide: Vec<u16> = line.encode_utf16().chain(std::iter::once(0)).collect();
    let si = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        dwFlags: STARTF_USESHOWWINDOW,
        wShowWindow: if show { SW_SHOWNORMAL.0 as u16 } else { SW_HIDE.0 as u16 },
        ..Default::default()
    };
    let mut pi = PROCESS_INFORMATION::default();
    unsafe {
        CreateProcessW(
            PCWSTR::null(),
            Some(PWSTR(wide.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_NEW_CONSOLE,
            None,
            &HSTRING::from(cwd.as_os_str()),
            &si,
            &mut pi,
        )
        .map_err(|e| format!("Não foi possível iniciar: {}", e.message()))?;
        let _ = CloseHandle(pi.hThread);
    }
    Ok(pi.hProcess)
}

fn start(script: &Script, tx: &Sender<Event<Custom>>) -> Result<bool, String> {
    let Some((line, cwd)) = command_for(script)? else { return Ok(false) };
    let process = spawn(&line, &cwd, script.show_window)?.0 as isize;
    let (tx, id, name, icon) = (tx.clone(), script.id(), script.name.clone(), script.icon().to_string());
    let started = Instant::now();
    std::thread::spawn(move || {
        let handle = HANDLE(process as *mut _);
        let mut code = 0u32;
        let code = unsafe {
            WaitForSingleObject(handle, INFINITE);
            let ok = GetExitCodeProcess(handle, &mut code).is_ok();
            let _ = CloseHandle(handle);
            ok.then_some(code as i32)
        };
        let _ = tx.send(Event::Custom(Custom::Finished { id, name, icon, code, secs: started.elapsed().as_secs_f32() }));
    });
    Ok(true)
}

// --- Importação do Raycast --------------------------------------------------------------------

/// "open-maxpdv-env" → "Open maxpdv env" (títulos em formato de slug ficam legíveis).
fn humanize(title: &str) -> String {
    if title.contains(' ') || !(title.contains('-') || title.contains('_')) {
        return title.to_string();
    }
    let words = title.replace(['-', '_'], " ");
    let mut chars = words.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

/// Lê os metadados `@raycast.*` de um script.
fn parse_raycast(path: &Path) -> Option<Value> {
    let bytes = std::fs::read(path).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let mut meta = std::collections::HashMap::new();
    for line in text.lines().take(60) {
        let Some(at) = line.find("@raycast.") else { continue };
        let rest = &line[at + "@raycast.".len()..];
        let (key, value) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        meta.insert(key.trim().to_string(), value.trim().to_string());
    }
    let stem = path.file_stem()?.to_string_lossy().to_string();
    let title = meta.get("title").cloned().unwrap_or(stem);
    Some(json!({
        "name": humanize(&title),
        "path": path.display().to_string(),
        "args": "",
        "cwd": "",
        "description": meta.get("description").cloned().unwrap_or_default(),
        "icon": meta.get("icon").cloned().unwrap_or_default(),
        "show_window": meta.get("mode").is_some_and(|m| m == "fullOutput"),
        "confirm": meta.get("needsConfirmation").is_some_and(|v| v == "true"),
        "pinned": true,
    }))
}

/// Importa os scripts de uma pasta (sem repetir os que já estão na lista).
fn import_folder(folder: &str, existing: &[Value]) -> (Vec<Value>, usize) {
    let mut list = existing.to_vec();
    let known: Vec<String> = existing
        .iter()
        .filter_map(|v| v.get("path").and_then(Value::as_str).map(str::to_lowercase))
        .collect();
    let mut added = 0;
    let Ok(entries) = std::fs::read_dir(folder) else { return (list, 0) };
    let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
    paths.sort();
    for path in paths {
        let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        if !matches!(ext.as_str(), "bat" | "cmd" | "ps1") {
            continue;
        }
        if known.contains(&path.display().to_string().to_lowercase()) {
            continue;
        }
        if let Some(item) = parse_raycast(&path) {
            list.push(item);
            added += 1;
        }
    }
    (list, added)
}

// --- Interface --------------------------------------------------------------------------------

fn view(cfg: &Settings, running: &[Running], armed: &[String]) -> View {
    let pinned: Vec<&Script> = cfg.scripts.iter().filter(|s| s.pinned).collect();
    let mut sections = Vec::new();
    if !running.is_empty() {
        let names: Vec<&str> = running.iter().map(|r| r.name.as_str()).collect();
        sections.push(row_gap(
            8.0,
            vec![spinner(14.0, Some(ACCENT)), text(format!("Rodando: {}", names.join(", ")), TextStyle::Caption)],
        ));
    }
    for chunk in pinned.chunks(3) {
        let mut buttons: Vec<Node> = chunk
            .iter()
            .map(|s| {
                let busy = running.iter().any(|r| r.id == s.id());
                // Botões da ilha mandam `btn:` (a paleta já confirma do jeito dela com `run:`).
                if armed.contains(&s.id()) {
                    text_button(&format!("Rodar {}?", s.name), Some("E7BA"), &format!("btn:{}", s.id()))
                        .key(format!("btn-{}", s.id()))
                } else {
                    text_button(&s.name, Some(if busy { "E916" } else { s.icon() }), &format!("btn:{}", s.id()))
                        .key(format!("btn-{}", s.id()))
                }
            })
            .collect();
        buttons.push(spacer());
        sections.push(row_gap(8.0, buttons));
    }
    let compact = (!running.is_empty()).then(|| Compact {
        left: Vec::new(),
        right: vec![spinner(14.0, Some(ACCENT)).key("running")],
    });
    View {
        compact_shared: compact.clone(),
        compact,
        expanded: (!sections.is_empty()).then(|| column(8.0, sections)),
        priority: 20,
        wants_visible: !running.is_empty(),
        primary: false,
        ambient: false,
    }
}

fn commands(cfg: &Settings) -> Vec<Command> {
    cfg.scripts
        .iter()
        .map(|s| {
            let subtitle = if s.description.is_empty() { s.path.clone() } else { s.description.clone() };
            Command::new(format!("run:{}", s.id()), s.name.clone())
                .subtitle(subtitle)
                .icon(s.icon())
                .keywords(&["script", "rodar", "executar", "run"])
                .confirm(s.confirm)
                .pinned(s.pinned)
        })
        .collect()
}

fn alert_icon(icon: &str) -> Node {
    island_sdk::ui::icon(icon, 18.0, Some(ACCENT))
}

fn main() {
    run::<Custom>(|ctx: Ctx, rx, tx| {
        let mut cfg = Settings::from(&Value::Null);
        let mut running: Vec<Running> = Vec::new();
        let mut armed: Vec<String> = Vec::new();
        let publish = |ctx: &Ctx, cfg: &Settings, running: &[Running], armed: &[String]| {
            ctx.view(view(cfg, running, armed));
            ctx.commands(commands(cfg));
            ctx.status(match (cfg.scripts.len(), running.len()) {
                (0, _) => "Nenhum script. Adicione um ou importe do Raycast.".to_string(),
                (n, 0) => format!("{n} script(s)"),
                (n, r) => format!("{n} script(s) · {r} rodando"),
            });
        };
        for event in rx {
            match event {
                Event::Host(HostMsg::Init { settings, .. }) | Event::Host(HostMsg::Settings { settings }) => {
                    cfg = Settings::from(&settings);
                    publish(&ctx, &cfg, &running, &armed);
                }
                Event::Host(HostMsg::Action { id, value }) => {
                    // Botão da ilha num script com confirmação: o 1º clique só arma.
                    let id = match id.strip_prefix("btn:") {
                        Some(script_id) => {
                            let needs = cfg.find(script_id).is_some_and(|s| s.confirm);
                            if needs && !armed.iter().any(|a| a == script_id) {
                                armed.push(script_id.to_string());
                                let (tx, sid) = (tx.clone(), script_id.to_string());
                                std::thread::spawn(move || {
                                    std::thread::sleep(CONFIRM_WINDOW);
                                    let _ = tx.send(Event::Custom(Custom::Disarm(sid)));
                                });
                                publish(&ctx, &cfg, &running, &armed);
                                continue;
                            }
                            armed.retain(|a| a != script_id);
                            format!("run:{script_id}")
                        }
                        None => id,
                    };
                    if let Some(script_id) = id.strip_prefix("run:") {
                        let Some(script) = cfg.find(script_id).cloned() else { continue };
                        match start(&script, &tx) {
                            Ok(true) => {
                                ctx.log(format!("rodando \"{}\": {}", script.name, script.path));
                                running.push(Running { id: script.id(), name: script.name.clone(), started: Instant::now() });
                                publish(&ctx, &cfg, &running, &armed);
                            }
                            Ok(false) => {}
                            Err(e) => ctx.alert(Alert {
                                id: format!("err-{}", script.id()),
                                title: format!("{} não rodou", script.name),
                                body: e,
                                leading: Some(island_sdk::ui::icon("E783", 18.0, Some("#F87171"))),
                                trailing: None,
                                duration_ms: 6000,
                                action: None,
                                accent: Some("#F87171".into()),
                            }),
                        }
                    } else if id == "import" {
                        let Some(folder) = value.as_str() else { continue };
                        let (list, added) = import_folder(folder, &cfg.raw);
                        ctx.set_settings(json!({ "scripts": list.clone() }));
                        let mut merged = json!({ "notify": cfg.notify });
                        merged["scripts"] = Value::Array(list);
                        cfg = Settings::from(&merged);
                        publish(&ctx, &cfg, &running, &armed);
                        ctx.alert(Alert {
                            id: "import".into(),
                            title: if added == 0 { "Nenhum script novo".into() } else { format!("{added} script(s) importado(s)") },
                            body: folder.to_string(),
                            leading: Some(alert_icon("E8B5")),
                            trailing: None,
                            duration_ms: 4000,
                            action: None,
                            accent: Some(ACCENT.into()),
                        });
                    }
                }
                Event::Host(HostMsg::Shutdown) => break,
                Event::Host(_) => {}
                Event::Custom(Custom::Disarm(id)) => {
                    if armed.iter().any(|a| *a == id) {
                        armed.retain(|a| *a != id);
                        publish(&ctx, &cfg, &running, &armed);
                    }
                }
                Event::Custom(Custom::Finished { id, name, icon, code, secs }) => {
                    ctx.log(match code {
                        Some(c) => format!("\"{name}\" terminou com código {c} em {secs:.1} s"),
                        None => format!("\"{name}\" terminou sem código de saída em {secs:.1} s"),
                    });
                    if let Some(pos) = running.iter().position(|r| r.id == id) {
                        let _ = running[pos].started;
                        running.remove(pos);
                    }
                    publish(&ctx, &cfg, &running, &armed);
                    if cfg.notify {
                        let ok = code == Some(0);
                        let time = if secs < 60.0 { format!("{secs:.1} s").replace('.', ",") } else { format!("{:.0} min", secs / 60.0) };
                        ctx.alert(Alert {
                            id: format!("done-{id}"),
                            title: if ok { format!("{name} terminou") } else { format!("{name} falhou") },
                            body: match code {
                                Some(0) => format!("Concluído em {time}"),
                                Some(c) => format!("Código de saída {c} · {time}"),
                                None => format!("Encerrado · {time}"),
                            },
                            leading: Some(island_sdk::ui::icon(&icon, 18.0, Some(if ok { ACCENT } else { "#F87171" }))),
                            trailing: Some(island_sdk::ui::icon(if ok { "E73E" } else { "E711" }, 16.0, Some(if ok { "#34D399" } else { "#F87171" }))),
                            duration_ms: 4000,
                            action: None,
                            accent: Some(if ok { ACCENT } else { "#F87171" }.into()),
                        });
                    }
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn humanizes_slugs_only() {
        assert_eq!(humanize("open-maxpdv-env"), "Open maxpdv env");
        assert_eq!(humanize("Abrir projeto"), "Abrir projeto");
        assert_eq!(humanize("build"), "build");
    }

    #[test]
    fn parses_raycast_metadata() {
        let dir = std::env::temp_dir().join(format!("island-scripts-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("open-env.bat");
        std::fs::write(
            &file,
            "@echo off\r\nREM @raycast.title open-test-env\r\nREM @raycast.icon 💵\r\nREM @raycast.description Abre tudo.\r\nREM @raycast.needsConfirmation true\r\n",
        )
        .unwrap();
        let (list, added) = import_folder(dir.to_str().unwrap(), &[]);
        assert_eq!(added, 1);
        assert_eq!(list[0]["name"], "Open test env");
        assert_eq!(list[0]["icon"], "💵");
        assert_eq!(list[0]["confirm"], true);
        // Importar de novo não duplica.
        let (_, again) = import_folder(dir.to_str().unwrap(), &list);
        assert_eq!(again, 0);
        let _ = std::fs::remove_dir_all(dir);
    }
}
