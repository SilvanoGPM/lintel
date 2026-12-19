//! `node_modules` e pastas de build de projetos parados.
//!
//! Uma pasta só é artefato com o arquivo-marcador do projeto ao lado (`node_modules` com
//! `package.json`, `target` com `Cargo.toml`...), e só entra na limpeza se o projeto não muda
//! há `idle_days` e nenhum processo está rodando dentro dele. `dist`/`build` genéricos ficam
//! de fora (podem ser entregáveis).
//!
//! No Windows, as pastas vêm da última verificação do disco (`*.artifacts.txt` no cache) e de
//! uma busca rasa nas pastas de projetos. No WSL, um `find` roda dentro de cada distro que
//! já está rodando (o `\\wsl.localhost` é lento demais para isso).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::delete::measure;
use super::{Action, Cat, Config, Item};
use crate::{cache, procs, shell, util};

const PKG: &[&str] = &["package.json"];
const DOTNET: &[&str] = &["*.csproj", "*.fsproj", "*.vbproj"];
const GRADLE: &[&str] = &["build.gradle", "build.gradle.kts", "settings.gradle", "settings.gradle.kts", "pubspec.yaml"];
const PY: &[&str] = &["pyproject.toml", "requirements.txt", "setup.py", "Pipfile"];

/// (nome da pasta, marcadores no projeto; `*.ext` = qualquer arquivo com a extensão).
const KINDS: &[(&str, &[&str])] = &[
    ("node_modules", PKG),
    ("target", &["Cargo.toml", r"target\CACHEDIR.TAG"]),
    (".next", PKG),
    (".nuxt", PKG),
    (".turbo", PKG),
    (".parcel-cache", PKG),
    (".svelte-kit", PKG),
    (".angular", PKG),
    ("obj", DOTNET),
    ("bin", DOTNET),
    (".gradle", GRADLE),
    ("build", GRADLE),
    (".dart_tool", &["pubspec.yaml"]),
    (".venv", PY),
    ("venv", PY),
];

/// Pastas onde a busca não entra (sistema, apps e ferramentas).
const SKIP: &[&str] = &[
    "windows",
    "program files",
    "program files (x86)",
    "programdata",
    "appdata",
    "$recycle.bin",
    "system volume information",
    "$windows.~bt",
    "$windows.~ws",
    "$sysreset",
    "recovery",
    "msocache",
    "scoop",
    "go",
];

pub fn is_artifact_name(name: &str) -> bool {
    KINDS.iter().any(|(k, _)| k.eq_ignore_ascii_case(name))
}

/// A busca não desce nesta pasta (ocultas como `.vscode`/`.cargo`, sistema e apps).
pub fn skip_dir(name: &str, _depth: usize) -> bool {
    name.starts_with('.') || SKIP.iter().any(|s| s.eq_ignore_ascii_case(name))
}

fn markers_of(name: &str) -> &'static [&'static str] {
    KINDS.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, m)| *m).unwrap_or(&[])
}

fn has_marker(project: &Path, markers: &[&str]) -> bool {
    markers.iter().any(|m| match m.strip_prefix("*.") {
        Some(ext) => std::fs::read_dir(project).is_ok_and(|rd| {
            rd.flatten().any(|e| e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case(ext)))
        }),
        None => project.join(m).exists(),
    })
}

/// Última mudança do projeto, fora dos artefatos: itens da raiz, `src` e o índice do git.
pub fn last_used(project: &Path) -> u64 {
    let mtime = |p: &Path| std::fs::symlink_metadata(p).and_then(|m| m.modified()).map(util::unix_of).unwrap_or(0);
    let mut newest = mtime(project);
    for sub in ["", "src", "app", "lib"] {
        let dir = if sub.is_empty() { project.to_path_buf() } else { project.join(sub) };
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if is_artifact_name(&name) || name == ".git" {
                continue;
            }
            newest = newest.max(mtime(&e.path()));
        }
    }
    newest.max(mtime(&project.join(r".git\index"))).max(mtime(&project.join(r".git\HEAD")))
}

/// Projeto e tipo de um artefato, se ele for válido (marcador ao lado, fora de outro
/// `node_modules`).
pub fn validate(path: &Path) -> Option<(PathBuf, String)> {
    let name = path.file_name()?.to_string_lossy().into_owned();
    let project = path.parent()?.to_path_buf();
    let lower = project.to_string_lossy().to_lowercase();
    if lower.contains(r"\node_modules\") || lower.ends_with(r"\node_modules") {
        return None;
    }
    if !has_marker(&project, markers_of(&name)) {
        return None;
    }
    Some((project, name))
}

/// Busca rasa por artefatos (para quando não há verificação do disco).
fn walk(root: &Path, max_depth: usize, out: &mut Vec<PathBuf>) {
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let Ok(ft) = e.file_type() else { continue };
            if !ft.is_dir() || ft.is_symlink() {
                continue;
            }
            let name = e.file_name().to_string_lossy().into_owned();
            if is_artifact_name(&name) {
                out.push(e.path());
            } else if depth < max_depth && !skip_dir(&name, depth + 1) {
                stack.push((e.path(), depth + 1));
            }
        }
    }
}

/// Pastas de projetos: as da configuração, as do plugin Desenvolvimento e os Favoritos
/// (só caminhos do Windows; o WSL tem a própria busca).
fn roots(cfg: &Config) -> Vec<PathBuf> {
    let mut out: Vec<String> = cfg.roots.clone();
    let read = |file: &str, key: &str| -> Vec<String> {
        std::fs::read_to_string(cfg.data_dir.join("plugin-data").join(file))
            .ok()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
            .and_then(|v| v.get(key).and_then(|l| l.as_array()).cloned())
            .unwrap_or_default()
            .iter()
            .filter_map(|x| x.get("path").and_then(|p| p.as_str()).map(str::to_string))
            .collect()
    };
    out.extend(read("dev.json", "roots"));
    out.extend(read("favorites.json", "favorites"));
    let mut seen = HashSet::new();
    out.into_iter()
        .map(|s| PathBuf::from(s.trim()))
        .filter(|p| util::drive_of(p).is_some() && p.is_dir())
        .filter(|p| seen.insert(p.to_string_lossy().to_lowercase()))
        .collect()
}

pub fn analyze(cfg: &Config) -> Vec<Item> {
    // Candidatos: última verificação de cada unidade + busca nas pastas de projetos.
    let mut candidates: Vec<(PathBuf, Option<u64>)> = Vec::new();
    let mut from_scan = false;
    if let Ok(rd) = std::fs::read_dir(cache::dir(&cfg.data_dir)) {
        for e in rd.flatten() {
            if e.file_name().to_string_lossy().ends_with(".artifacts.txt") {
                from_scan = true;
                candidates.extend(cache::load_artifacts(&e.path()).into_iter().map(|(p, s)| (PathBuf::from(p), Some(s))));
            }
        }
    }
    let mut walked = Vec::new();
    let mut search = roots(cfg);
    if search.is_empty() && !from_scan {
        search.extend(util::env_dir("USERPROFILE"));
    }
    for r in &search {
        walk(r, 5, &mut walked);
    }
    candidates.extend(walked.into_iter().map(|p| (p, None)));
    let mut seen = HashSet::new();
    candidates.retain(|(p, _)| seen.insert(p.to_string_lossy().to_lowercase()));

    let cwds = procs::all_cwds();
    let now = util::now_unix();
    let idle_s = cfg.idle_days * 86_400;
    let mut items = Vec::new();
    for (path, size) in candidates {
        if !path.is_dir() {
            continue;
        }
        let Some((project, kind)) = validate(&path) else { continue };
        let used = last_used(&project);
        if now.saturating_sub(used) < idle_s {
            continue;
        }
        if procs::in_use(&project.to_string_lossy(), &cwds) {
            continue;
        }
        let size = size.unwrap_or_else(|| measure(&path).0);
        if size < 1024 * 1024 {
            continue;
        }
        let name = project.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        items.push(Item {
            id: format!("proj:{}", path.to_string_lossy().to_lowercase()),
            cat: Cat::Projects,
            title: format!("{name} · {kind}"),
            detail: format!("{} · sem mudanças {}", project.display(), util::ago(used)),
            size: Some(size),
            default_on: true,
            warning: None,
            open: Some(project),
            action: Action::Delete(vec![path]),
        });
    }
    if cfg.wsl_projects {
        for distro in shell::running_distros() {
            items.extend(wsl_analyze(&distro, cfg.idle_days));
        }
    }
    items.sort_by(|a, b| b.size.cmp(&a.size));
    items
}

// --- WSL --------------------------------------------------------------------------------------

/// Procura artefatos no `$HOME` da distro. Sai uma seção com as pastas atuais dos processos
/// e uma linha por artefato válido: `kb<TAB>última-mudança<TAB>caminho`.
const WSL_SCRIPT: &str = r#"
for p in /proc/[0-9]*; do c=$(readlink "$p/cwd" 2>/dev/null) && echo "@cwd $c"; done
find "$HOME" -xdev \( -path "$HOME/.*" -o -path '*/.git' \) -prune -o -type d \( -name node_modules -o -name target -o -name .next -o -name .nuxt -o -name .turbo -o -name .parcel-cache -o -name .svelte-kit -o -name .angular -o -name .venv -o -name venv -o -name .dart_tool \) -prune -print 2>/dev/null |
while IFS= read -r d; do
  p=${d%/*}; n=${d##*/}
  case "$p" in */node_modules|*/node_modules/*) continue;; esac
  ok=0
  case "$n" in
    target) { [ -f "$p/Cargo.toml" ] || [ -f "$d/CACHEDIR.TAG" ]; } && ok=1;;
    .venv|venv) { [ -f "$p/pyproject.toml" ] || [ -f "$p/requirements.txt" ] || [ -f "$p/setup.py" ]; } && ok=1;;
    .dart_tool) [ -f "$p/pubspec.yaml" ] && ok=1;;
    *) [ -f "$p/package.json" ] && ok=1;;
  esac
  [ $ok = 1 ] || continue
  m=$(stat -c %Y "$p" "$p"/* "$p/src" "$p/.git/index" 2>/dev/null | sort -n | tail -1)
  kb=$(du -sk "$d" 2>/dev/null | cut -f1)
  printf '%s\t%s\t%s\n' "$kb" "$m" "$d"
done
"#;

pub struct WslFound {
    pub path: String,
    pub kb: u64,
    pub mtime: u64,
}

pub fn parse_wsl(out: &str) -> (Vec<String>, Vec<WslFound>) {
    let mut cwds = Vec::new();
    let mut found = Vec::new();
    for line in out.lines() {
        if let Some(c) = line.strip_prefix("@cwd ") {
            cwds.push(c.trim_end_matches('/').to_string());
            continue;
        }
        let mut parts = line.splitn(3, '\t');
        let (Some(kb), Some(m), Some(path)) = (parts.next(), parts.next(), parts.next()) else { continue };
        let (Ok(kb), Ok(mtime)) = (kb.trim().parse::<u64>(), m.trim().parse::<u64>()) else { continue };
        if path.starts_with('/') {
            found.push(WslFound { path: path.to_string(), kb, mtime });
        }
    }
    (cwds, found)
}

fn wsl_analyze(distro: &str, idle_days: u64) -> Vec<Item> {
    let Some((_, out)) = shell::wsl_sh(distro, false, WSL_SCRIPT, Duration::from_secs(180)) else { return Vec::new() };
    let (cwds, found) = parse_wsl(&out);
    let now = util::now_unix();
    found
        .into_iter()
        .filter(|f| now.saturating_sub(f.mtime) >= idle_days * 86_400 && f.kb >= 1024)
        .filter(|f| {
            let project = f.path.rsplit_once('/').map_or("", |(p, _)| p);
            !cwds.iter().any(|c| c == project || c.starts_with(&format!("{project}/")))
        })
        .map(|f| {
            let (project, kind) = f.path.rsplit_once('/').unwrap_or(("", &f.path));
            let name = project.rsplit('/').next().unwrap_or(project);
            Item {
                id: format!("wslproj:{distro}:{}", f.path),
                cat: Cat::Projects,
                title: format!("{name} · {kind}"),
                detail: format!("WSL {distro} · {project} · sem mudanças {}", util::ago(f.mtime)),
                size: Some(f.kb * 1024),
                default_on: true,
                warning: None,
                open: Some(PathBuf::from(format!(r"\\wsl.localhost\{distro}{}", project.replace('/', "\\")))),
                action: Action::WslDelete { distro: distro.to_string(), paths: vec![f.path.clone()] },
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::tests::fixture;
    use std::fs;

    #[test]
    fn marcadores() {
        let root = fixture("projects");
        let p = root.join("app");
        fs::create_dir_all(p.join("node_modules/dep/node_modules")).unwrap();
        fs::create_dir_all(p.join("target")).unwrap();
        fs::create_dir_all(p.join("dist")).unwrap();
        fs::create_dir_all(root.join("solto/node_modules")).unwrap();
        fs::create_dir_all(root.join("dotnet/obj")).unwrap();
        fs::write(p.join("package.json"), "{}").unwrap();
        fs::write(root.join("dotnet/App.csproj"), "<Project/>").unwrap();

        assert!(validate(&p.join("node_modules")).is_some());
        assert!(validate(&p.join("node_modules/dep/node_modules")).is_none(), "aninhado");
        assert!(validate(&p.join("target")).is_none(), "sem Cargo.toml");
        fs::write(p.join("Cargo.toml"), "").unwrap();
        assert_eq!(validate(&p.join("target")).map(|(_, k)| k), Some("target".to_string()));
        assert!(validate(&root.join("solto/node_modules")).is_none(), "sem package.json");
        assert!(validate(&root.join("dotnet/obj")).is_some());
        assert!(!is_artifact_name("dist"));
        assert!(skip_dir(".vscode", 1) && skip_dir("AppData", 3) && !skip_dir("projetos", 1));

        let mut found = Vec::new();
        walk(&root, 5, &mut found);
        let names: HashSet<String> = found.iter().map(|f| f.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/")).collect();
        assert!(names.contains("app/node_modules") && names.contains("app/target") && names.contains("dotnet/obj"));
        assert!(!names.iter().any(|n| n.contains("dep/node_modules")), "não desce em node_modules");

        // Projeto recém-mexido: "última mudança" é agora.
        assert!(util::now_unix() - last_used(&p) < 120);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn saida_do_wsl() {
        let out = "@cwd /home/u/app\n@cwd /\n2048\t1700000000\t/home/u/velho/node_modules\nlixo\n10\tx\t/a\n";
        let (cwds, found) = parse_wsl(out);
        assert_eq!(cwds, ["/home/u/app", ""]);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].kb, 2048);
        assert_eq!(found[0].path, "/home/u/velho/node_modules");
    }
}
