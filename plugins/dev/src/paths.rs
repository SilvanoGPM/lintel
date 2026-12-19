//! Caminhos do Windows e do WSL: `C:\...`, `\\wsl.localhost\Distro\...`, `\\wsl$\...`, URIs do
//! VS Code (`file:///c%3A/...`, `vscode-remote://wsl%2Bubuntu/...`) e do Explorer.

use windows::core::{w, HSTRING, PWSTR};
use windows::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, KEY_READ, RRF_RT_REG_SZ,
};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Location {
    Windows(String),
    Wsl { distro: String, path: String },
}

impl Location {
    /// Caminho que o Windows entende (UNC para o WSL).
    pub fn windows_path(&self) -> String {
        match self {
            Location::Windows(p) => p.clone(),
            Location::Wsl { distro, path } => format!(r"\\wsl.localhost\{distro}{}", path.replace('/', "\\")),
        }
    }

    /// Para mostrar: `C:\...` ou `~/projects/x (Ubuntu)`.
    pub fn display(&self) -> String {
        match self {
            Location::Windows(p) => {
                let profile = std::env::var("USERPROFILE").unwrap_or_default();
                match strip_prefix_ci(p, &profile) {
                    Some(rest) if !profile.is_empty() => format!("~{rest}"),
                    _ => p.clone(),
                }
            }
            Location::Wsl { distro, path } => {
                let short = match path.strip_prefix("/home/") {
                    Some(rest) => match rest.split_once('/') {
                        Some((_, tail)) => format!("~/{tail}"),
                        None => "~".to_string(),
                    },
                    None => path.clone(),
                };
                format!("{short} ({distro})")
            }
        }
    }

    pub fn is_wsl(&self) -> bool {
        matches!(self, Location::Wsl { .. })
    }

    pub fn distro(&self) -> Option<&str> {
        match self {
            Location::Wsl { distro, .. } => Some(distro),
            Location::Windows(_) => None,
        }
    }

    /// Nome da pasta (último componente).
    pub fn name(&self) -> String {
        let p = match self {
            Location::Windows(p) => p.as_str(),
            Location::Wsl { path, .. } => path.as_str(),
        };
        let trimmed = p.trim_end_matches(['\\', '/']);
        trimmed.rsplit(['\\', '/']).next().unwrap_or(trimmed).to_string()
    }

    /// Chave estável (para comparar projetos).
    pub fn key(&self) -> String {
        match self {
            Location::Windows(p) => p.trim_end_matches('\\').to_lowercase(),
            Location::Wsl { distro, path } => format!("wsl:{}:{}", distro.to_lowercase(), path.trim_end_matches('/')),
        }
    }

    /// Pasta-mãe (`None` na raiz).
    pub fn parent(&self) -> Option<Location> {
        match self {
            Location::Windows(p) => {
                let t = p.trim_end_matches('\\');
                if t.len() <= 2 {
                    return None; // "C:" (raiz)
                }
                let (head, _) = t.rsplit_once('\\')?;
                if head.trim_matches('\\').is_empty() {
                    return None;
                }
                Some(Location::Windows(if head.len() == 2 && head.ends_with(':') { format!("{head}\\") } else { head.to_string() }))
            }
            Location::Wsl { distro, path } => {
                let t = path.trim_end_matches('/');
                if t.is_empty() {
                    return None;
                }
                let (head, _) = t.rsplit_once('/')?;
                Some(Location::Wsl { distro: distro.clone(), path: if head.is_empty() { "/".into() } else { head.to_string() } })
            }
        }
    }
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len() && s.is_char_boundary(prefix.len()) && s[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

/// `child` está dentro de `root` (ou é ela)? Sem diferenciar maiúsculas no Windows.
pub fn inside_windows(child: &str, root: &str) -> bool {
    let norm = |s: &str| s.replace('/', "\\").trim_end_matches('\\').to_lowercase();
    let (c, r) = (norm(child), norm(root));
    !r.is_empty() && (c == r || c.starts_with(&format!("{r}\\")))
}

/// Idem para caminhos Linux (diferencia maiúsculas).
pub fn inside_linux(child: &str, root: &str) -> bool {
    let r = root.trim_end_matches('/');
    !r.is_empty() && (child.trim_end_matches('/') == r || child.starts_with(&format!("{r}/")))
}

/// Distribuições WSL instaladas (sem as internas do Docker) e a padrão (primeira).
pub fn wsl_distros() -> Vec<String> {
    let mut out = Vec::new();
    let mut default = String::new();
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, w!(r"Software\Microsoft\Windows\CurrentVersion\Lxss"), None, KEY_READ, &mut key).is_err() {
            return out;
        }
        let read = |key: HKEY, sub: &HSTRING, name: &HSTRING| -> Option<String> {
            let mut value = [0u16; 256];
            let mut size = (value.len() * 2) as u32;
            RegGetValueW(key, sub, name, RRF_RT_REG_SZ, None, Some(value.as_mut_ptr() as *mut _), Some(&mut size)).ok().ok()?;
            let n = value.iter().position(|&c| c == 0).unwrap_or(0);
            Some(String::from_utf16_lossy(&value[..n]))
        };
        let default_guid = read(key, &HSTRING::new(), &HSTRING::from("DefaultDistribution")).unwrap_or_default();
        for i in 0.. {
            let mut name = [0u16; 128];
            let mut len = name.len() as u32;
            if RegEnumKeyExW(key, i, Some(PWSTR(name.as_mut_ptr())), &mut len, None, None, None, None).is_err() {
                break;
            }
            let guid = String::from_utf16_lossy(&name[..len as usize]);
            if let Some(distro) = read(key, &HSTRING::from(guid.as_str()), &HSTRING::from("DistributionName")) {
                if distro.to_lowercase().starts_with("docker-desktop") {
                    continue;
                }
                if guid.eq_ignore_ascii_case(&default_guid) {
                    default = distro.clone();
                }
                out.push(distro);
            }
        }
        let _ = RegCloseKey(key);
    }
    if let Some(i) = out.iter().position(|d| *d == default) {
        let d = out.remove(i);
        out.insert(0, d);
    }
    out
}

/// Caminho digitado/salvo → local. `/home/...` vai para a distro padrão.
pub fn locate(path: &str, distros: &[String]) -> Location {
    let p = path.trim();
    let lower = p.to_lowercase().replace('/', "\\");
    for prefix in [r"\\wsl.localhost\", r"\\wsl$\"] {
        if lower.starts_with(prefix) {
            // Mantém a caixa original (Linux diferencia maiúsculas).
            let original = &p.replace('/', "\\")[prefix.len()..];
            let (distro, tail) = original.split_once('\\').unwrap_or((original, ""));
            let path = format!("/{}", tail.trim_end_matches('\\').replace('\\', "/"));
            return Location::Wsl { distro: fix_distro(distro, distros), path };
        }
    }
    if p.starts_with('/') {
        if let Some(distro) = distros.first() {
            return Location::Wsl { distro: distro.clone(), path: p.trim_end_matches('/').to_string() };
        }
    }
    Location::Windows(p.trim_end_matches(['\\', '/']).replace('/', "\\"))
}

/// Nome da distro com a caixa certa ("ubuntu" → "Ubuntu").
fn fix_distro(name: &str, distros: &[String]) -> String {
    distros.iter().find(|d| d.eq_ignore_ascii_case(name)).cloned().unwrap_or_else(|| name.to_string())
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(b) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// URI de pasta (VS Code, Explorer) → local. `None` para remotos que não são WSL (SSH,
/// containers…).
pub fn from_uri(uri: &str, distros: &[String]) -> Option<Location> {
    if let Some(rest) = uri.strip_prefix("file:///") {
        let path = percent_decode(rest);
        return Some(locate(&path.replace('/', "\\"), distros));
    }
    if let Some(rest) = uri.strip_prefix("file://") {
        // UNC: file://wsl.localhost/Ubuntu/home/... ou file://servidor/pasta.
        let path = percent_decode(rest);
        return Some(locate(&format!(r"\\{}", path.replace('/', "\\")), distros));
    }
    if let Some(rest) = uri.strip_prefix("vscode-remote://") {
        let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
        let authority = percent_decode(authority);
        let distro = authority.strip_prefix("wsl+")?;
        let path = percent_decode(&format!("/{path}"));
        return Some(Location::Wsl { distro: fix_distro(distro, distros), path: path.trim_end_matches('/').to_string() });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn distros() -> Vec<String> {
        vec!["Ubuntu".to_string()]
    }

    #[test]
    fn caminhos_wsl() {
        let d = distros();
        assert_eq!(
            locate(r"\\wsl.localhost\Ubuntu\home\me\Projects", &d),
            Location::Wsl { distro: "Ubuntu".into(), path: "/home/me/Projects".into() }
        );
        assert_eq!(locate(r"\\wsl$\ubuntu\srv\", &d), Location::Wsl { distro: "Ubuntu".into(), path: "/srv".into() });
        assert_eq!(locate("/home/me/x", &d), Location::Wsl { distro: "Ubuntu".into(), path: "/home/me/x".into() });
        assert_eq!(locate(r"C:\proj\", &d), Location::Windows(r"C:\proj".into()));
        assert_eq!(locate("/home/me/x", &d).windows_path(), r"\\wsl.localhost\Ubuntu\home\me\x");
    }

    #[test]
    fn uris() {
        let d = distros();
        assert_eq!(
            from_uri("file:///c%3A/Users/silva/Documents/projects/mini-erp", &d),
            Some(Location::Windows(r"c:\Users\silva\Documents\projects\mini-erp".into()))
        );
        assert_eq!(
            from_uri("vscode-remote://wsl%2Bubuntu/home/silvagpm/projects/egglang", &d),
            Some(Location::Wsl { distro: "Ubuntu".into(), path: "/home/silvagpm/projects/egglang".into() })
        );
        assert_eq!(
            from_uri("file://wsl.localhost/Ubuntu/home/me/app", &d),
            Some(Location::Wsl { distro: "Ubuntu".into(), path: "/home/me/app".into() })
        );
        assert_eq!(from_uri("vscode-remote://ssh-remote%2Bserver/root", &d), None);
        assert_eq!(from_uri("file:///C:/Meus%20Projetos/a%C3%A7%C3%A3o", &d), Some(Location::Windows(r"C:\Meus Projetos\ação".into())));
    }

    #[test]
    fn dentro_e_pais() {
        assert!(inside_windows(r"C:\Proj\App\src", r"c:\proj\app"));
        assert!(inside_windows(r"c:\proj\app", r"C:\Proj\App\"));
        assert!(!inside_windows(r"C:\Proj\App2", r"C:\Proj\App"));
        assert!(inside_linux("/home/me/app/src", "/home/me/app"));
        assert!(!inside_linux("/home/me/app2", "/home/me/app"));
        assert_eq!(Location::Windows(r"C:\a\b".into()).parent(), Some(Location::Windows(r"C:\a".into())));
        assert_eq!(Location::Windows(r"C:\a".into()).parent(), Some(Location::Windows(r"C:\".into())));
        assert_eq!(Location::Windows(r"C:\".into()).parent(), None);
        assert_eq!(
            Location::Wsl { distro: "U".into(), path: "/home".into() }.parent(),
            Some(Location::Wsl { distro: "U".into(), path: "/".into() })
        );
        assert_eq!(Location::Wsl { distro: "U".into(), path: "/".into() }.parent(), None);
        assert_eq!(Location::Wsl { distro: "U".into(), path: "/home/me/proj".into() }.name(), "proj");
    }
}
