//! Plugin "Favoritos": pastas do Windows e do WSL para abrir no Explorer, VS Code, Zed,
//! Cursor ou Windows Terminal, pela paleta de comandos ou pela ilha expandida.
//!
//! Caminhos do WSL podem vir como `\\wsl.localhost\Ubuntu\home\...`, `\\wsl$\Ubuntu\...` ou
//! direto como `/home/...` (usa a primeira distribuição instalada). Cada app recebe o caminho
//! do jeito que entende: o Explorer, o UNC; editores e terminal abrem *dentro* do WSL.

#![windows_subsystem = "windows"]

mod web;

use std::collections::HashSet;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command as Process, Stdio};

use island_sdk::ui::*;
use island_sdk::{json, run, setting, Alert, Align, Command, Ctx, Event, HostMsg, Node, NodeKind, TextStyle, Value, View};
use windows::core::{w, HSTRING};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Registry::{RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, KEY_READ, RRF_RT_REG_SZ};
use windows::Win32::Foundation::HGLOBAL;
use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::UI::Shell::{
    FileOpenDialog, IFileOpenDialog, ShellExecuteW, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const ACCENT: &str = "#FBBF24";

// --- Apps -------------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum App {
    Explorer,
    VsCode,
    Zed,
    Cursor,
    Terminal,
}

impl App {
    const ALL: [App; 5] = [App::Explorer, App::VsCode, App::Zed, App::Cursor, App::Terminal];

    fn parse(s: &str) -> Option<App> {
        Some(match s {
            "explorer" => App::Explorer,
            "vscode" => App::VsCode,
            "zed" => App::Zed,
            "cursor" => App::Cursor,
            "terminal" => App::Terminal,
            _ => return None,
        })
    }

    fn key(self) -> &'static str {
        match self {
            App::Explorer => "explorer",
            App::VsCode => "vscode",
            App::Zed => "zed",
            App::Cursor => "cursor",
            App::Terminal => "terminal",
        }
    }

    fn label(self) -> &'static str {
        match self {
            App::Explorer => "Explorer",
            App::VsCode => "VS Code",
            App::Zed => "Zed",
            App::Cursor => "Cursor",
            App::Terminal => "Terminal",
        }
    }

    fn glyph(self) -> &'static str {
        match self {
            App::Explorer => "EC50",
            App::VsCode | App::Cursor => "E943",
            App::Zed => "E70F",
            App::Terminal => "E756",
        }
    }
}

fn local_appdata() -> PathBuf {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_default()
}

/// Executável de cada app (ou `None` se não estiver instalado).
fn app_exe(app: App) -> Option<PathBuf> {
    let local = local_appdata();
    let program_files = std::env::var_os("ProgramFiles").map(PathBuf::from).unwrap_or_default();
    let candidates: Vec<PathBuf> = match app {
        App::Explorer => return Some(PathBuf::from("explorer.exe")),
        App::VsCode => vec![
            local.join(r"Programs\Microsoft VS Code\Code.exe"),
            program_files.join(r"Microsoft VS Code\Code.exe"),
        ],
        App::Zed => vec![local.join(r"Programs\Zed\bin\zed.exe"), program_files.join(r"Zed\bin\zed.exe")],
        App::Cursor => vec![local.join(r"Programs\cursor\Cursor.exe"), program_files.join(r"Cursor\Cursor.exe")],
        App::Terminal => vec![local.join(r"Microsoft\WindowsApps\wt.exe")],
    };
    candidates.into_iter().find(|p| p.exists())
}

// --- Caminhos (Windows e WSL) -----------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
enum Location {
    Windows(String),
    Wsl { distro: String, path: String },
}

/// Distribuições WSL instaladas (sem as internas do Docker).
fn wsl_distros() -> Vec<String> {
    let mut out = Vec::new();
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, w!(r"Software\Microsoft\Windows\CurrentVersion\Lxss"), None, KEY_READ, &mut key).is_err() {
            return out;
        }
        for i in 0.. {
            let mut name = [0u16; 128];
            let mut len = name.len() as u32;
            if RegEnumKeyExW(key, i, Some(windows::core::PWSTR(name.as_mut_ptr())), &mut len, None, None, None, None).is_err() {
                break;
            }
            let sub = HSTRING::from_wide(&name[..len as usize]);
            let mut value = [0u16; 256];
            let mut size = (value.len() * 2) as u32;
            if RegGetValueW(key, &sub, w!("DistributionName"), RRF_RT_REG_SZ, None, Some(value.as_mut_ptr() as *mut _), Some(&mut size)).is_ok() {
                let n = value.iter().position(|&c| c == 0).unwrap_or(0);
                let distro = String::from_utf16_lossy(&value[..n]);
                if !distro.to_lowercase().starts_with("docker-desktop") {
                    out.push(distro);
                }
            }
        }
        let _ = RegCloseKey(key);
    }
    out
}

fn locate(path: &str, distros: &[String]) -> Location {
    let p = path.trim();
    let lower = p.to_lowercase().replace('/', "\\");
    for prefix in [r"\\wsl.localhost\", r"\\wsl$\"] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            // Mantém a caixa original do caminho (Linux diferencia maiúsculas).
            let original = &p.replace('/', "\\")[prefix.len()..];
            let _ = rest;
            let (distro, tail) = original.split_once('\\').unwrap_or((original, ""));
            return Location::Wsl { distro: distro.to_string(), path: format!("/{}", tail.replace('\\', "/")) };
        }
    }
    if p.starts_with('/') {
        if let Some(distro) = distros.first() {
            return Location::Wsl { distro: distro.clone(), path: p.to_string() };
        }
    }
    Location::Windows(p.to_string())
}

impl Location {
    /// Caminho que o Windows entende (UNC para o WSL).
    fn windows_path(&self) -> String {
        match self {
            Location::Windows(p) => p.clone(),
            Location::Wsl { distro, path } => format!(r"\\wsl.localhost\{distro}{}", path.replace('/', "\\")),
        }
    }

    fn display(&self) -> String {
        match self {
            Location::Windows(p) => p.clone(),
            Location::Wsl { distro, path } => format!("{distro}: {path}"),
        }
    }

    fn is_wsl(&self) -> bool {
        matches!(self, Location::Wsl { .. })
    }
}

fn spawn(program: &PathBuf, args: &[String]) -> Result<(), String> {
    let mut p = Process::new(program);
    p.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    // CLIs (zed.exe, wt.exe) não devem abrir um console à toa.
    p.creation_flags(CREATE_NO_WINDOW);
    p.spawn().map(|_| ()).map_err(|e| format!("Não foi possível abrir {}: {e}", program.display()))
}

fn open(app: App, location: &Location) -> Result<(), String> {
    let exe = app_exe(app).ok_or_else(|| format!("{} não está instalado.", app.label()))?;
    let args: Vec<String> = match (app, location) {
        (App::Explorer, loc) => vec![loc.windows_path()],
        (App::VsCode | App::Cursor, Location::Windows(p)) => vec![p.clone()],
        (App::VsCode | App::Cursor, Location::Wsl { distro, path }) => {
            vec!["--folder-uri".into(), format!("vscode-remote://wsl+{distro}{path}")]
        }
        (App::Zed, Location::Windows(p)) => vec![p.clone()],
        (App::Zed, Location::Wsl { distro, path }) => vec!["--wsl".into(), distro.clone(), path.clone()],
        (App::Terminal, Location::Windows(p)) => vec!["-w".into(), "0".into(), "nt".into(), "-d".into(), p.clone()],
        (App::Terminal, Location::Wsl { distro, path }) => vec![
            "-w".into(),
            "0".into(),
            "nt".into(),
            "wsl.exe".into(),
            "-d".into(),
            distro.clone(),
            "--cd".into(),
            path.clone(),
        ],
    };
    spawn(&exe, &args)
}

// --- Configurações ----------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct Favorite {
    name: String,
    location: Location,
    open_with: Option<App>,
    pinned: bool,
}

impl Favorite {
    fn id(&self) -> String {
        let mut h: u64 = 0xcbf29ce484222325;
        for b in self.location.windows_path().to_lowercase().bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        format!("{h:016x}")
    }
}

/// Link (favorito do navegador).
#[derive(Clone, Debug)]
struct Link {
    /// Título salvo (vazio = ainda não veio da página).
    name: String,
    url: String,
    pinned: bool,
}

impl Link {
    fn id(&self) -> String {
        let mut h: u64 = 0xcbf29ce484222325;
        for b in self.url.bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        format!("{h:016x}")
    }

    fn label(&self) -> String {
        if self.name.trim().is_empty() {
            web::host_label(&self.url)
        } else {
            self.name.clone()
        }
    }
}

struct Settings {
    favorites: Vec<Favorite>,
    raw: Vec<Value>,
    links: Vec<Link>,
    raw_links: Vec<Value>,
    default_app: App,
    show_apps: bool,
}

impl Settings {
    fn from(v: &Value, distros: &[String]) -> Self {
        let raw: Vec<Value> = v.get("favorites").and_then(Value::as_array).cloned().unwrap_or_default();
        let favorites = raw
            .iter()
            .filter_map(|f| {
                let path = f.get("path").and_then(Value::as_str)?.trim().to_string();
                if path.is_empty() {
                    return None;
                }
                let location = locate(&path, distros);
                let mut name = f.get("name").and_then(Value::as_str).unwrap_or("").trim().to_string();
                if name.is_empty() {
                    name = path.trim_end_matches(['\\', '/']).rsplit(['\\', '/']).next().unwrap_or(&path).to_string();
                }
                Some(Favorite {
                    name,
                    location,
                    open_with: f.get("open_with").and_then(Value::as_str).and_then(App::parse),
                    pinned: f.get("pinned").and_then(Value::as_bool).unwrap_or(true),
                })
            })
            .collect();
        let raw_links: Vec<Value> = v.get("links").and_then(Value::as_array).cloned().unwrap_or_default();
        let links = raw_links
            .iter()
            .filter_map(|l| {
                let url = l.get("url").and_then(Value::as_str)?.trim();
                if url.is_empty() {
                    return None;
                }
                Some(Link {
                    name: l.get("name").and_then(Value::as_str).unwrap_or("").trim().to_string(),
                    url: web::normalize(url),
                    pinned: l.get("pinned").and_then(Value::as_bool).unwrap_or(true),
                })
            })
            .collect();
        let default_app = App::parse(&setting(v, "default_app", "vscode".to_string())).unwrap_or(App::VsCode);
        Self { favorites, raw, links, raw_links, default_app, show_apps: setting(v, "show_apps", true) }
    }

    fn app_for(&self, f: &Favorite) -> App {
        let app = f.open_with.unwrap_or(self.default_app);
        // Sem o app instalado, o Explorer abre (melhor que nada).
        if app_exe(app).is_some() {
            app
        } else {
            App::Explorer
        }
    }
}

// --- Interface --------------------------------------------------------------------------------

fn installed_apps() -> Vec<App> {
    App::ALL.into_iter().filter(|a| app_exe(*a).is_some()).collect()
}

/// Favicon do link já no cache (ou nada).
fn link_icon(cache: &Option<PathBuf>, link: &Link) -> Option<String> {
    let path = web::icon_path(cache.as_ref()?, &link.url);
    path.exists().then(|| path.to_string_lossy().into_owned())
}

/// Barra de links, como a de favoritos do navegador: ícone do site + nome curto.
fn links_bar(cfg: &Settings, cache: &Option<PathBuf>) -> Option<Node> {
    let pinned: Vec<&Link> = cfg.links.iter().filter(|l| l.pinned).take(6).collect();
    if pinned.is_empty() {
        return None;
    }
    let tiles = pinned
        .into_iter()
        .map(|l| {
            let id = l.id();
            let icon_node = match link_icon(cache, l) {
                Some(path) => image_on(path, 28.0, 8.0, "#F2F2F5"),
                None => icon("E774", 20.0, Some("dim")),
            };
            column_centered(
                4.0,
                vec![
                    icon_node,
                    node(NodeKind::Text {
                        text: l.label(),
                        style: TextStyle::Caption,
                        color: Some("dim".into()),
                        max_width: Some(64.0),
                        lines: Some(1),
                        align: Align::Center,
                    }),
                ],
            )
            .action(format!("link:{id}"))
            .key(format!("link-{id}"))
        })
        .collect();
    Some(row_gap(10.0, tiles))
}

fn view(cfg: &Settings, apps: &[App], cache: &Option<PathBuf>) -> View {
    let pinned: Vec<&Favorite> = cfg.favorites.iter().filter(|f| f.pinned).take(5).collect();
    let links = links_bar(cfg, cache);
    let expanded = (!pinned.is_empty() || links.is_some()).then(|| {
        let mut rows = Vec::new();
        for f in pinned {
            let id = f.id();
            let main = cfg.app_for(f);
            let mut children = vec![
                icon(if f.location.is_wsl() { "E7F4" } else { "E8B7" }, 16.0, Some(ACCENT)),
                column(
                    0.0,
                    vec![
                        text(f.name.clone(), TextStyle::Body),
                        text_color(f.location.display(), TextStyle::Caption, "dim"),
                    ],
                )
                .grow(1.0),
            ];
            if cfg.show_apps {
                // O app principal primeiro; depois Explorer, editor e Terminal.
                let mut shown = vec![main];
                for app in [App::Explorer, App::VsCode, App::Zed, App::Cursor, App::Terminal] {
                    if apps.contains(&app) && !shown.contains(&app) && shown.len() < 4 {
                        shown.push(app);
                    }
                }
                for app in shown {
                    children.push(button(app.glyph(), 28.0, &format!("open:{id}:{}", app.key())));
                }
            }
            rows.push(row_gap(10.0, children).action(format!("open:{id}")).key(format!("fav-{id}")));
        }
        if let Some(bar) = links {
            if !rows.is_empty() {
                rows.push(gap(2.0));
            }
            rows.push(bar);
        }
        column(6.0, rows)
    });
    View { compact: None, compact_shared: None, expanded, priority: 15, wants_visible: false, primary: false, ambient: false }
}

fn commands(cfg: &Settings, apps: &[App]) -> Vec<Command> {
    let mut items = Vec::new();
    for f in &cfg.favorites {
        let id = f.id();
        let main = cfg.app_for(f);
        items.push(
            Command::new(format!("open:{id}"), format!("Abrir {}", f.name))
                .subtitle(format!("{} · {}", main.label(), f.location.display()))
                .icon(if f.location.is_wsl() { "E7F4" } else { "E8B7" })
                .keywords(&["favorito", "pasta", "projeto", "abrir"])
                .pinned(f.pinned),
        );
        for &app in apps {
            if app == main {
                continue;
            }
            items.push(
                Command::new(format!("open:{id}:{}", app.key()), format!("Abrir {} no {}", f.name, app.label()))
                    .subtitle(f.location.display())
                    .icon(app.glyph())
                    .keywords(&["favorito", "pasta", app.key()]),
            );
        }
    }
    for l in &cfg.links {
        items.push(
            Command::new(format!("link:{}", l.id()), l.label())
                .subtitle(l.url.clone())
                .icon("E774")
                .keywords(&["link", "site", "favorito", &web::host_label(&l.url)])
                .pinned(l.pinned),
        );
    }
    items.push(Command::new("add", "Favoritos: adicionar pasta…").icon("E710").keywords(&["favorito", "pasta", "novo"]));
    items.push(
        Command::new("add-link", "Favoritos: adicionar link copiado")
            .subtitle("Usa o endereço que está na área de transferência")
            .icon("E71B")
            .keywords(&["favorito", "link", "url", "site", "bookmark", "novo"]),
    );
    items
}

/// Seletor de pasta (no próprio processo do plugin).
fn pick_folder() -> Option<String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let options = dialog.GetOptions().ok()?;
        dialog.SetOptions(options | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM).ok()?;
        let _ = dialog.SetTitle(w!("Adicionar pasta aos favoritos"));
        dialog.Show(None).ok()?;
        let item = dialog.GetResult().ok()?;
        let path = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let text = path.to_string().ok();
        CoTaskMemFree(Some(path.0 as *const _));
        text
    }
}

/// Texto da área de transferência.
fn clipboard_text() -> Option<String> {
    unsafe {
        OpenClipboard(None).ok()?;
        let text = (|| {
            let handle = GetClipboardData(CF_UNICODETEXT.0 as u32).ok()?;
            let global = HGLOBAL(handle.0);
            let ptr = GlobalLock(global) as *const u16;
            if ptr.is_null() {
                return None;
            }
            let mut len = 0;
            while *ptr.add(len) != 0 && len < 8192 {
                len += 1;
            }
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
            let _ = GlobalUnlock(global);
            Some(s)
        })();
        let _ = CloseClipboard();
        text
    }
}

/// Parece um endereço? ("https://..." ou "dominio.tld/...", sem espaços).
fn looks_like_url(s: &str) -> bool {
    let s = s.trim();
    if s.is_empty() || s.contains(char::is_whitespace) {
        return false;
    }
    if s.starts_with("http://") || s.starts_with("https://") {
        return true;
    }
    let host = s.split('/').next().unwrap_or("");
    host.contains('.') && !host.starts_with('.') && !host.ends_with('.') && host.chars().all(|c| c.is_alphanumeric() || ".-:".contains(c))
}

fn open_url(url: &str) {
    unsafe {
        ShellExecuteW(None, &HSTRING::from("open"), &HSTRING::from(url), None, None, SW_SHOWNORMAL);
    }
}

fn error_alert(message: &str) -> Alert {
    Alert {
        id: "fav-error".into(),
        title: "Não foi possível abrir".into(),
        body: message.into(),
        leading: Some(icon("E783", 18.0, Some("#F87171"))),
        trailing: None,
        duration_ms: 5000,
        action: None,
        accent: Some("#F87171".into()),
    }
}

enum Custom {
    /// Título/ícone de um link chegaram.
    Fetched { url: String, title: Option<String>, icon: bool },
}

/// Busca título/ícone dos links que ainda não têm (uma vez por endereço nesta sessão).
fn fetch_missing(cfg: &Settings, cache: &Option<PathBuf>, asked: &mut HashSet<String>, tx: &std::sync::mpsc::Sender<Event<Custom>>) {
    let Some(cache) = cache else { return };
    for l in &cfg.links {
        let needs = l.name.is_empty() || !web::icon_path(cache, &l.url).exists();
        if needs && asked.insert(l.url.clone()) {
            let (url, cache, tx) = (l.url.clone(), cache.clone(), tx.clone());
            std::thread::spawn(move || {
                let info = web::fetch(&url, &cache);
                let _ = tx.send(Event::Custom(Custom::Fetched { url, title: info.title, icon: info.icon.is_some() }));
            });
        }
    }
}

fn main() {
    run::<Custom>(|ctx: Ctx, rx, tx| {
        let distros = wsl_distros();
        let apps = installed_apps();
        let mut cfg = Settings::from(&Value::Null, &distros);
        let mut cache: Option<PathBuf> = None;
        let mut asked: HashSet<String> = HashSet::new();
        let publish = |ctx: &Ctx, cfg: &Settings, cache: &Option<PathBuf>| {
            ctx.view(view(cfg, &apps, cache));
            ctx.commands(commands(cfg, &apps));
            let names: Vec<&str> = apps.iter().map(|a| a.label()).collect();
            ctx.status(format!(
                "{} pasta(s) · {} link(s) · apps: {}",
                cfg.favorites.len(),
                cfg.links.len(),
                names.join(", ")
            ));
        };
        for event in rx {
            match event {
                Event::Host(HostMsg::Init { settings, data_dir, .. }) => {
                    cache = Some(PathBuf::from(data_dir).join("cache").join("favicons"));
                    cfg = Settings::from(&settings, &distros);
                    publish(&ctx, &cfg, &cache);
                    fetch_missing(&cfg, &cache, &mut asked, &tx);
                }
                Event::Host(HostMsg::Settings { settings }) => {
                    cfg = Settings::from(&settings, &distros);
                    publish(&ctx, &cfg, &cache);
                    fetch_missing(&cfg, &cache, &mut asked, &tx);
                }
                Event::Custom(Custom::Fetched { url, title, icon }) => {
                    // Título vazio no item: preenche com o da página (o usuário pode editar).
                    let mut raw = cfg.raw_links.clone();
                    let mut changed = false;
                    for item in raw.iter_mut() {
                        let same = item.get("url").and_then(Value::as_str).is_some_and(|u| web::normalize(u) == url);
                        let empty = item.get("name").and_then(Value::as_str).is_none_or(|n| n.trim().is_empty());
                        if same && empty {
                            let name = title.clone().unwrap_or_else(|| web::host_label(&url));
                            item["name"] = Value::String(name);
                            changed = true;
                        }
                    }
                    ctx.log(format!("link {url}: título {:?}, ícone {}", title.as_deref().unwrap_or("-"), if icon { "ok" } else { "não achado" }));
                    if changed {
                        ctx.set_settings(json!({ "links": raw.clone() }));
                        let mut merged = json!({
                            "favorites": cfg.raw.clone(),
                            "default_app": cfg.default_app.key(),
                            "show_apps": cfg.show_apps,
                        });
                        merged["links"] = Value::Array(raw);
                        cfg = Settings::from(&merged, &distros);
                    }
                    publish(&ctx, &cfg, &cache);
                }
                Event::Host(HostMsg::Action { id, .. }) => {
                    if id == "add" {
                        if let Some(path) = pick_folder() {
                            let name = path.trim_end_matches(['\\', '/']).rsplit(['\\', '/']).next().unwrap_or("").to_string();
                            let mut list = cfg.raw.clone();
                            list.push(json!({ "name": name, "path": path, "open_with": "default", "pinned": true }));
                            ctx.set_settings(json!({ "favorites": list.clone() }));
                            let merged = json!({
                                "favorites": list,
                                "links": cfg.raw_links.clone(),
                                "default_app": cfg.default_app.key(),
                                "show_apps": cfg.show_apps,
                            });
                            cfg = Settings::from(&merged, &distros);
                            publish(&ctx, &cfg, &cache);
                        }
                        continue;
                    }
                    if id == "add-link" {
                        match clipboard_text().filter(|t| looks_like_url(t)) {
                            Some(url) => {
                                let mut links = cfg.raw_links.clone();
                                links.push(json!({ "url": url.trim(), "name": "", "pinned": true }));
                                ctx.set_settings(json!({ "links": links.clone() }));
                                let merged = json!({
                                    "favorites": cfg.raw.clone(),
                                    "links": links,
                                    "default_app": cfg.default_app.key(),
                                    "show_apps": cfg.show_apps,
                                });
                                cfg = Settings::from(&merged, &distros);
                                publish(&ctx, &cfg, &cache);
                                fetch_missing(&cfg, &cache, &mut asked, &tx);
                            }
                            None => ctx.alert(error_alert("Copie um endereço (ex.: https://github.com) e tente de novo.")),
                        }
                        continue;
                    }
                    if let Some(link_id) = id.strip_prefix("link:") {
                        if let Some(l) = cfg.links.iter().find(|l| l.id() == link_id) {
                            ctx.log(format!("abrindo link \"{}\": {}", l.label(), l.url));
                            open_url(&l.url);
                        }
                        continue;
                    }
                    let Some(rest) = id.strip_prefix("open:") else { continue };
                    let (fav_id, app) = match rest.split_once(':') {
                        Some((f, a)) => (f, App::parse(a)),
                        None => (rest, None),
                    };
                    let Some(f) = cfg.favorites.iter().find(|f| f.id() == fav_id) else { continue };
                    let app = app.unwrap_or_else(|| cfg.app_for(f));
                    match open(app, &f.location) {
                        Ok(()) => ctx.log(format!("abrindo \"{}\" no {}: {}", f.name, app.label(), f.location.display())),
                        Err(e) => {
                            ctx.log(format!("falhou ao abrir \"{}\" no {}: {e}", f.name, app.label()));
                            ctx.alert(error_alert(&e));
                        }
                    }
                }
                Event::Host(HostMsg::Shutdown) => break,
                Event::Host(_) => {}
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wsl_paths() {
        let distros = vec!["Ubuntu".to_string()];
        assert_eq!(
            locate(r"\\wsl.localhost\Ubuntu\home\me\Projects", &distros),
            Location::Wsl { distro: "Ubuntu".into(), path: "/home/me/Projects".into() }
        );
        assert_eq!(
            locate(r"\\wsl$\Debian\srv", &distros),
            Location::Wsl { distro: "Debian".into(), path: "/srv".into() }
        );
        assert_eq!(locate("/home/me/x", &distros), Location::Wsl { distro: "Ubuntu".into(), path: "/home/me/x".into() });
        assert_eq!(locate(r"C:\proj", &distros), Location::Windows(r"C:\proj".into()));
        let loc = locate("/home/me/x", &distros);
        assert_eq!(loc.windows_path(), r"\\wsl.localhost\Ubuntu\home\me\x");
    }
}
