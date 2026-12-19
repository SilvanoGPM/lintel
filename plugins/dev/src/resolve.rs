//! Do título da janela ao caminho do projeto.
//!
//! - **VS Code/Cursor:** o título padrão é `[●] arquivo - raiz[ [WSL: Ubuntu]] - [perfil -] Visual Studio Code`;
//!   o caminho da raiz vem do índice que o próprio editor guarda em
//!   `workspaceStorage\*\workspace.json` (toda pasta já aberta).
//! - **Zed:** título `raiz — arquivo`; os caminhos vêm do banco local do Zed, lido só como bytes
//!   (sem SQLite e sem travar nada).
//! - **Explorer:** a pasta da aba ativa (Shell.Application), subindo até a raiz do repositório.
//! - Também valem os favoritos do plugin Favoritos e as "Pastas de projetos" configuradas.

use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime};

use island_sdk::Value;
use windows::core::{w, Interface};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CoCreateInstance, IServiceProvider, CLSCTX_ALL};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Shell::{IShellBrowser, IShellWindows, IWebBrowser2, ShellWindows, SID_STopLevelBrowser};
use windows::Win32::UI::WindowsAndMessaging::FindWindowExW;

use crate::paths::{from_uri, locate, Location};
use crate::tech::MARKERS;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    VsCode,
    Cursor,
    Zed,
    Explorer,
    Forced,
}

impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Source::VsCode => "VS Code",
            Source::Cursor => "Cursor",
            Source::Zed => "Zed",
            Source::Explorer => "Explorer",
            Source::Forced => "teste",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Project {
    pub root: Location,
    pub name: String,
    pub source: Source,
}

impl Project {
    pub fn new(root: Location, source: Source) -> Self {
        Project { name: root.name(), root, source }
    }
}

// --- Títulos ----------------------------------------------------------------------------------

/// O que o título do VS Code/Cursor diz: nomes candidatos (da direita para a esquerda, sem o
/// app e sem perfis) e a distro do WSL (`Some(None)` = janela local).
pub fn vscode_title(title: &str, profiles: &[String]) -> (Vec<String>, Option<String>, bool) {
    let t = title.trim().trim_start_matches('●').trim();
    let mut parts: Vec<&str> = t.split(" - ").map(str::trim).collect();
    if parts.len() > 1 {
        let last = parts[parts.len() - 1].to_lowercase();
        if ["visual studio code", "cursor", "vscodium", "code - insiders", "windsurf"].iter().any(|a| last.contains(a)) {
            parts.pop();
        }
    }
    let mut names = Vec::new();
    let mut distro = None;
    let mut remote_other = false;
    for part in parts.iter().rev() {
        let mut p = part.to_string();
        for (tag, is_wsl) in [("[WSL: ", true), ("[SSH: ", false), ("[Dev Container", false), ("[Codespaces", false)] {
            if let Some(i) = p.find(tag) {
                let inner = p[i + tag.len()..].split(']').next().unwrap_or("").trim().to_string();
                if is_wsl {
                    distro = Some(inner);
                } else {
                    remote_other = true;
                }
                p.truncate(i);
            }
        }
        for suffix in [" (Workspace)", " (Espaço de Trabalho)", "[Extension Development Host]", "[Administrator]", "[Administrador]"] {
            if let Some(i) = p.find(suffix) {
                p.truncate(i);
            }
        }
        let p = p.trim().to_string();
        if p.is_empty() || profiles.iter().any(|x| x.eq_ignore_ascii_case(&p)) {
            continue;
        }
        names.push(p);
    }
    (names, distro, remote_other)
}

/// Nomes das raízes no título do Zed (`raiz — arquivo`, várias raízes separadas por vírgula).
pub fn zed_title(title: &str) -> Vec<String> {
    let head = title.split(" — ").next().unwrap_or(title);
    let head = head.trim().trim_end_matches(['↙', '↗']).trim();
    if head.is_empty() || head == "empty project" || head.eq_ignore_ascii_case("zed") {
        return Vec::new();
    }
    head.split(", ").map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()
}

// --- Índice -----------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Origin {
    /// Pastas configuradas e favoritos: o usuário disse que são projetos.
    User,
    Editor,
    /// Lista de perfis do VS Code (sem data de uso).
    Profiles,
}

#[derive(Clone, Debug)]
struct Entry {
    name: String,
    loc: Location,
    origin: Origin,
    /// Uso mais recente (segundos), quando se sabe.
    used: u64,
}

fn appdata() -> PathBuf {
    std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_default()
}

fn local_appdata() -> PathBuf {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_default()
}

fn mtime(p: &Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

fn secs(t: Option<SystemTime>) -> u64 {
    t.and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs())
}

pub struct Resolver {
    distros: Vec<String>,
    /// Pastas de projetos (configuração) e o arquivo de dados do plugin Favoritos.
    roots: Vec<String>,
    favorites_file: Option<PathBuf>,
    entries: Vec<Entry>,
    /// Nomes de perfis do VS Code (aparecem no título).
    pub profiles: Vec<String>,
    stamp: Vec<Option<SystemTime>>,
    checked: Option<Instant>,
    zed_bytes: Vec<u8>,
    zed_stamp: Vec<Option<SystemTime>>,
}

fn editor_dirs() -> Vec<PathBuf> {
    ["Code", "Cursor"].iter().map(|a| appdata().join(a).join("User")).collect()
}

fn zed_files() -> Vec<PathBuf> {
    let db = local_appdata().join(r"Zed\db\0-stable");
    vec![db.join("db.sqlite"), db.join("db.sqlite-wal")]
}

impl Resolver {
    pub fn new(distros: Vec<String>, favorites_file: Option<PathBuf>) -> Self {
        Resolver {
            distros,
            roots: Vec::new(),
            favorites_file,
            entries: Vec::new(),
            profiles: Vec::new(),
            stamp: Vec::new(),
            checked: None,
            zed_bytes: Vec::new(),
            zed_stamp: Vec::new(),
        }
    }

    pub fn distros(&self) -> &[String] {
        &self.distros
    }

    pub fn set_roots(&mut self, roots: Vec<String>) {
        if roots != self.roots {
            self.roots = roots;
            self.checked = None;
            self.stamp.clear();
        }
    }

    fn current_stamp(&self) -> Vec<Option<SystemTime>> {
        let mut s: Vec<Option<SystemTime>> = editor_dirs()
            .iter()
            .flat_map(|d| [mtime(&d.join("workspaceStorage")), mtime(&d.join(r"globalStorage\storage.json"))])
            .collect();
        s.push(self.favorites_file.as_deref().and_then(mtime));
        s
    }

    /// Relê os índices se algo mudou (no máximo a cada 3 s).
    fn refresh(&mut self) {
        if self.checked.is_some_and(|c| c.elapsed().as_secs() < 3) {
            return;
        }
        self.checked = Some(Instant::now());
        let stamp = self.current_stamp();
        if stamp == self.stamp && !self.entries.is_empty() {
            return;
        }
        self.stamp = stamp;
        let mut entries = Vec::new();
        let mut profiles = Vec::new();
        for dir in editor_dirs() {
            let Ok(rd) = std::fs::read_dir(dir.join("workspaceStorage")) else { continue };
            for ws in rd.flatten() {
                let file = ws.path().join("workspace.json");
                let Ok(text) = std::fs::read_to_string(&file) else { continue };
                let Ok(v) = serde_json::from_str::<Value>(&text) else { continue };
                let Some(uri) = v.get("folder").and_then(Value::as_str) else { continue };
                let Some(loc) = from_uri(uri, &self.distros) else { continue };
                let used = secs(mtime(&ws.path().join("state.vscdb")).max(mtime(&file)));
                entries.push(Entry { name: loc.name(), loc, origin: Origin::Editor, used });
            }
            let Ok(text) = std::fs::read_to_string(dir.join(r"globalStorage\storage.json")) else { continue };
            let Ok(v) = serde_json::from_str::<Value>(&text) else { continue };
            if let Some(map) = v.pointer("/profileAssociations/workspaces").and_then(Value::as_object) {
                for uri in map.keys() {
                    if let Some(loc) = from_uri(uri, &self.distros) {
                        entries.push(Entry { name: loc.name(), loc, origin: Origin::Profiles, used: 0 });
                    }
                }
            }
            if let Some(list) = v.get("userDataProfiles").and_then(Value::as_array) {
                profiles.extend(list.iter().filter_map(|p| p.get("name").and_then(Value::as_str)).map(str::to_string));
            }
        }
        if let Some(fav) = self.favorites_file.as_deref() {
            if let Some(list) = std::fs::read_to_string(fav)
                .ok()
                .and_then(|t| serde_json::from_str::<Value>(&t).ok())
                .and_then(|v| v.get("favorites").and_then(Value::as_array).cloned())
            {
                for f in list {
                    if let Some(path) = f.get("path").and_then(Value::as_str).filter(|p| !p.trim().is_empty()) {
                        let loc = locate(path, &self.distros);
                        entries.push(Entry { name: loc.name(), loc, origin: Origin::User, used: 0 });
                    }
                }
            }
        }
        for root in &self.roots {
            let loc = locate(root, &self.distros);
            let Ok(rd) = std::fs::read_dir(loc.windows_path()) else { continue };
            for child in rd.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())) {
                let name = child.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') {
                    continue;
                }
                let child_loc = match &loc {
                    Location::Windows(p) => Location::Windows(format!(r"{}\{name}", p.trim_end_matches('\\'))),
                    Location::Wsl { distro, path } => {
                        Location::Wsl { distro: distro.clone(), path: format!("{}/{name}", path.trim_end_matches('/')) }
                    }
                };
                entries.push(Entry { name, loc: child_loc, origin: Origin::User, used: 0 });
            }
        }
        self.entries = entries;
        self.profiles = profiles;
    }

    /// Caminhos do banco do Zed que terminam em `/name` ou `\name`.
    fn zed_candidates(&mut self, name: &str) -> Vec<Location> {
        let files = zed_files();
        let stamp: Vec<Option<SystemTime>> = files.iter().map(|f| mtime(f)).collect();
        if stamp != self.zed_stamp {
            self.zed_stamp = stamp;
            self.zed_bytes.clear();
            for f in &files {
                if let Ok(bytes) = std::fs::read(f) {
                    self.zed_bytes.extend_from_slice(&bytes);
                    self.zed_bytes.push(0);
                }
            }
        }
        scan_paths(&self.zed_bytes, name).into_iter().map(|p| locate(&p, &self.distros)).collect()
    }

    /// O melhor caminho para um dos `names` (na ordem dada).
    pub fn find(&mut self, names: &[String], wsl: Option<Option<&str>>, zed_first: bool) -> Option<Location> {
        self.refresh();
        for name in names {
            let mut cands: Vec<(u8, u64, Location)> = self
                .entries
                .iter()
                .filter(|e| e.name.eq_ignore_ascii_case(name))
                .map(|e| {
                    let rank = match e.origin {
                        // (0 = caminhos do banco do Zed, logo abaixo, quando a janela é dele.)
                        Origin::User => 1,
                        Origin::Editor => 2,
                        Origin::Profiles => 3,
                    };
                    (rank, e.used, e.loc.clone())
                })
                .collect();
            if zed_first {
                for (i, loc) in self.zed_candidates(name).into_iter().enumerate() {
                    cands.push((0, u64::MAX - i as u64, loc));
                }
            }
            match wsl {
                Some(Some(distro)) => cands.retain(|(.., l)| l.distro().is_some_and(|d| d.eq_ignore_ascii_case(distro))),
                Some(None) => cands.retain(|(.., l)| !l.is_wsl()),
                None => {}
            }
            // Mais confiável primeiro; no empate, o usado mais recentemente.
            cands.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
            for (.., loc) in cands {
                // Só confere pastas do Windows (olhar no WSL pode acordar a distro).
                if loc.is_wsl() || Path::new(&loc.windows_path()).is_dir() {
                    return Some(loc);
                }
            }
        }
        None
    }
}

/// Procura nos bytes caminhos absolutos que terminam exatamente em `name` (`/home/.../name`,
/// `C:\...\name`), do mais recente (fim do arquivo) para o mais antigo.
pub fn scan_paths(bytes: &[u8], name: &str) -> Vec<String> {
    let needle = name.as_bytes();
    if needle.is_empty() {
        return Vec::new();
    }
    let is_path_byte = |b: u8| b >= 0x20 && b != b'"' && b != b'<' && b != b'>' && b != b'|' && b != b'*' && b != b'?';
    let mut out: Vec<String> = Vec::new();
    let mut i = bytes.len();
    while i >= needle.len() + 2 {
        i -= 1;
        let start = i + 1 - needle.len();
        if &bytes[start..=i] != needle {
            continue;
        }
        // Antes: separador. Depois: fim do nome (separador, byte de controle ou o "0" + letras
        // que o SQLite grava depois, como em "egglang0unix"); "egglang2" e "egglang.rs" não valem.
        let sep = bytes[start - 1];
        if sep != b'/' && sep != b'\\' {
            continue;
        }
        let ends = match bytes.get(i + 1) {
            None => true,
            Some(&b'/') | Some(&b'\\') => true,
            Some(&b) if b < 0x20 => true,
            Some(&b'0') => bytes.get(i + 2).is_some_and(|b| b.is_ascii_alphabetic()),
            Some(_) => false,
        };
        if !ends {
            continue;
        }
        // Volta até o começo do caminho: "/home/", "/root/", "/mnt/", "/opt/", "/srv/" ou "X:\".
        let lo = start.saturating_sub(400);
        let mut found = None;
        let mut j = start - 1;
        while j > lo {
            j -= 1;
            if !is_path_byte(bytes[j]) {
                break;
            }
            let rest = &bytes[j..start];
            if [&b"/home/"[..], b"/root/", b"/mnt/", b"/opt/", b"/srv/", b"/workspace"].iter().any(|p| rest.starts_with(p))
                || (rest.len() > 3 && rest[0].is_ascii_alphabetic() && rest[1] == b':' && rest[2] == b'\\')
            {
                found = Some(j);
            }
        }
        if let Some(j) = found {
            let path = String::from_utf8_lossy(&bytes[j..=i]).into_owned();
            if !out.contains(&path) {
                out.push(path);
            }
        }
    }
    out
}

// --- Explorer ---------------------------------------------------------------------------------

/// URL da pasta da aba ativa de uma janela do Explorer (`file:///C:/...`). Precisa de COM (STA).
pub fn explorer_url(hwnd: HWND) -> Option<String> {
    unsafe {
        let windows: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_ALL).ok()?;
        let count = windows.Count().ok()?;
        // No Windows 11 com abas, a primeira ShellTabWindowClass é a aba visível.
        let active = FindWindowExW(Some(hwnd), None, w!("ShellTabWindowClass"), None).ok();
        let mut fallback = None;
        for i in 0..count {
            let Ok(disp) = windows.Item(&VARIANT::from(i)) else { continue };
            let Ok(browser) = disp.cast::<IWebBrowser2>() else { continue };
            let Ok(h) = browser.HWND() else { continue };
            if h.0 != hwnd.0 as isize {
                continue;
            }
            let url = browser.LocationURL().map(|b| b.to_string()).unwrap_or_default();
            let tab = (|| {
                let sp: IServiceProvider = browser.cast().ok()?;
                let sb: IShellBrowser = sp.QueryService(&SID_STopLevelBrowser).ok()?;
                sb.GetWindow().ok()
            })();
            match (active, tab) {
                (Some(a), Some(t)) if a == t => return Some(url),
                _ => {
                    fallback.get_or_insert(url);
                }
            }
        }
        fallback
    }
}

/// De uma pasta qualquer até a raiz do projeto: a pasta com `.git` mais próxima ou, sem
/// repositório, a mais próxima com um marcador (package.json, Cargo.toml…). Nunca a pasta do
/// usuário nem a raiz do disco.
pub fn project_root(start: &Location) -> Option<Location> {
    let home = std::env::var("USERPROFILE").unwrap_or_default().to_lowercase();
    let stop = |l: &Location| match l {
        Location::Windows(p) => {
            let p = p.trim_end_matches('\\').to_lowercase();
            p.len() <= 2 || p == home
        }
        Location::Wsl { path, .. } => {
            let p = path.trim_end_matches('/');
            p.is_empty() || p == "/home" || (p.starts_with("/home/") && p.matches('/').count() == 2) || p == "/root"
        }
    };
    let mut chain = Vec::new();
    let mut cur = Some(start.clone());
    while let Some(l) = cur {
        if stop(&l) || chain.len() >= 10 {
            break;
        }
        cur = l.parent();
        chain.push(l);
    }
    for l in &chain {
        if Path::new(&l.windows_path()).join(".git").exists() {
            return Some(l.clone());
        }
    }
    chain.into_iter().find(|l| {
        let dir = PathBuf::from(l.windows_path());
        std::fs::read_dir(&dir)
            .map(|rd| rd.flatten().any(|e| MARKERS.contains(&e.file_name().to_string_lossy().to_lowercase().as_str())))
            .unwrap_or(false)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titulos_do_vscode() {
        let profiles = vec!["Nestjs".to_string()];
        let (names, distro, other) = vscode_title("● main.rs - mini-erp - Visual Studio Code", &profiles);
        assert_eq!(names, ["mini-erp", "main.rs"]);
        assert_eq!((distro, other), (None, false));
        let (names, distro, _) = vscode_title("app.ts - egglang [WSL: Ubuntu] - Nestjs - Visual Studio Code", &profiles);
        assert_eq!(names[0], "egglang");
        assert_eq!(distro.as_deref(), Some("Ubuntu"));
        let (names, ..) = vscode_title("maxpdv (Workspace) - Visual Studio Code", &profiles);
        assert_eq!(names, ["maxpdv"]);
        let (_, _, other) = vscode_title("x - root [SSH: servidor] - Visual Studio Code", &profiles);
        assert!(other);
        let (names, ..) = vscode_title("index.tsx - loja - Cursor", &profiles);
        assert_eq!(names[0], "loja");
    }

    #[test]
    fn titulos_do_zed() {
        assert_eq!(zed_title("egglang — src/main.rs"), ["egglang"]);
        assert_eq!(zed_title("api, web — README.md"), ["api", "web"]);
        assert_eq!(zed_title("remoto ↙ — x.rs"), ["remoto"]);
        assert!(zed_title("empty project").is_empty());
    }

    #[test]
    fn caminhos_nos_bytes() {
        let mut db = b"\x01\x02/home/me/projects/egglang0unix\x00junk/home/me/projects/egglang2\x05".to_vec();
        db.extend_from_slice(b"\x03C:\\Users\\me\\code\\egglang\x00/home/me/egglang/src/main.rs\x00");
        let found = scan_paths(&db, "egglang");
        assert!(found.contains(&"/home/me/projects/egglang".to_string()), "{found:?}");
        assert!(found.contains(&r"C:\Users\me\code\egglang".to_string()), "{found:?}");
        assert!(!found.iter().any(|p| p.ends_with("egglang2")));
        // A pasta de um arquivo guardado também conta.
        assert!(found.contains(&"/home/me/egglang".to_string()));
    }
}
