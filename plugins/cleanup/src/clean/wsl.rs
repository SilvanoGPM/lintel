//! WSL: cache do apt nas distros, artefatos apagados dentro delas e a compactação dos discos
//! virtuais (`.vhdx`) do WSL e do Docker Desktop.
//!
//! Apagar algo dentro de uma distro (ou do Docker) libera espaço **dentro** do `.vhdx`; o
//! arquivo no Windows não diminui sozinho. "Compactar" fecha o Docker Desktop e o WSL e roda
//! o `diskpart` como administrador (`compact vdisk`), como a documentação do WSL recomenda.

use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS};
use windows::Win32::System::Registry::{RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, KEY_READ, RRF_RT_REG_SZ};
use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};

use super::delete::Outcome;
use super::{Action, Cat, Item};
use crate::{shell, util};

const LXSS: &str = r"Software\Microsoft\Windows\CurrentVersion\Lxss";

#[derive(Clone, Debug, PartialEq)]
pub struct Vhd {
    /// "Ubuntu", "Docker Desktop (dados)".
    pub label: String,
    pub path: PathBuf,
    pub size: u64,
    /// Distro dona do disco (para medir o uso de dentro).
    pub distro: Option<String>,
}

fn reg_string(key: HKEY, sub: &str, value: &str) -> Option<String> {
    let sub = util::wide(sub);
    let value = util::wide(value);
    let mut buf = vec![0u16; 1024];
    let mut len = (buf.len() * 2) as u32;
    let r = unsafe {
        RegGetValueW(key, PCWSTR(sub.as_ptr()), PCWSTR(value.as_ptr()), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as _), Some(&mut len))
    };
    if r != ERROR_SUCCESS {
        return None;
    }
    let n = (len as usize / 2).saturating_sub(1);
    Some(String::from_utf16_lossy(&buf[..n.min(buf.len())]))
}

fn file_size(p: &Path) -> u64 {
    std::fs::metadata(p).map(|m| m.file_size()).unwrap_or(0)
}

/// Discos virtuais do WSL (pelo registro) e do Docker Desktop.
pub fn vhds() -> Vec<Vhd> {
    let mut out = Vec::new();
    unsafe {
        let mut key = HKEY::default();
        let sub = util::wide(LXSS);
        if RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(sub.as_ptr()), None, KEY_READ, &mut key) == ERROR_SUCCESS {
            let mut i = 0;
            loop {
                let mut name = [0u16; 128];
                let mut len = name.len() as u32;
                if RegEnumKeyExW(key, i, Some(PWSTR(name.as_mut_ptr())), &mut len, None, None, None, None) != ERROR_SUCCESS {
                    break;
                }
                i += 1;
                let guid = String::from_utf16_lossy(&name[..len as usize]);
                let distro = reg_string(key, &guid, "DistributionName").unwrap_or_default();
                let Some(base) = reg_string(key, &guid, "BasePath") else { continue };
                let file = reg_string(key, &guid, "VhdFileName").unwrap_or_else(|| "ext4.vhdx".into());
                let base = base.strip_prefix(r"\\?\").unwrap_or(&base).to_string();
                let path = Path::new(&base).join(file);
                let size = file_size(&path);
                if size == 0 {
                    continue;
                }
                let docker = distro.to_lowercase().starts_with("docker-desktop");
                out.push(Vhd {
                    label: if docker { "Docker Desktop (sistema)".into() } else { distro.clone() },
                    path,
                    size,
                    distro: (!docker).then_some(distro),
                });
            }
            let _ = RegCloseKey(key);
        }
    }
    if let Some(local) = util::env_dir("LOCALAPPDATA") {
        for (rel, label) in [(r"Docker\wsl\disk\docker_data.vhdx", "Docker Desktop (dados)"), (r"Docker\wsl\data\ext4.vhdx", "Docker Desktop (dados)")] {
            let path = local.join(rel);
            let size = file_size(&path);
            if size > 0 && !out.iter().any(|v| v.path == path) {
                out.push(Vhd { label: label.into(), path, size, distro: None });
            }
        }
    }
    out
}

/// Bytes usados dentro do disco de uma distro rodando (`df /`).
fn used_inside(distro: &str) -> Option<u64> {
    let (ok, out) = shell::wsl_sh(distro, false, "df -B1 --output=used / 2>/dev/null | tail -1", Duration::from_secs(15))?;
    ok.then(|| out.trim().parse().ok()).flatten()
}

pub fn analyze() -> Vec<Item> {
    let mut out = Vec::new();
    let running = shell::running_distros();
    for d in &running {
        let kb = shell::wsl_sh(d, true, "du -sk /var/cache/apt/archives 2>/dev/null | cut -f1", Duration::from_secs(30))
            .and_then(|(_, o)| o.trim().parse::<u64>().ok())
            .unwrap_or(0);
        if kb > 1024 {
            out.push(Item {
                id: format!("wsl:apt:{d}"),
                cat: Cat::Docker,
                title: format!("Cache do apt (WSL {d})"),
                detail: "Pacotes .deb já instalados (apt-get clean)".into(),
                size: Some(kb * 1024),
                default_on: true,
                warning: None,
                open: None,
                action: Action::Apt { distro: d.clone() },
            });
        }
    }
    let disks = vhds();
    let total: u64 = disks.iter().map(|v| v.size).sum();
    if total > 1024 * 1024 * 1024 {
        // Estimativa: o que o arquivo tem a mais do que o usado dentro (só distros rodando).
        let estimate: u64 = disks
            .iter()
            .filter_map(|v| {
                let d = v.distro.as_ref().filter(|d| running.contains(d))?;
                Some(v.size.saturating_sub(used_inside(d)?))
            })
            .sum();
        let list = disks.iter().map(|v| format!("{} {}", v.label, util::size(v.size))).collect::<Vec<_>>().join(" · ");
        out.push(Item {
            id: "vhd:compact".into(),
            cat: Cat::Docker,
            title: "Compactar os discos virtuais do WSL e do Docker".into(),
            detail: format!("Devolve ao Windows o espaço liberado dentro deles · {list}"),
            size: (estimate > 0).then_some(estimate),
            default_on: false,
            warning: Some(
                "Fecha o Docker Desktop e todas as distros do WSL e pede permissão de administrador (diskpart). \
                 Pode levar alguns minutos; o Docker Desktop é aberto de novo no fim."
                    .into(),
            ),
            open: disks.first().and_then(|v| v.path.parent().map(Path::to_path_buf)),
            action: Action::CompactVhd { files: disks.iter().map(|v| v.path.clone()).collect() },
        });
    }
    out
}

pub fn apt_clean(distro: &str, estimate: Option<u64>, dry: bool) -> Result<Outcome, String> {
    if dry {
        return Ok(Outcome { inside: estimate.unwrap_or(0), ..Default::default() });
    }
    let (ok, _) = shell::wsl_sh(distro, true, "apt-get clean", Duration::from_secs(300)).ok_or("o WSL não respondeu")?;
    if !ok {
        return Err("apt-get clean falhou".into());
    }
    Ok(Outcome { inside: estimate.unwrap_or(0), removed: 1, ..Default::default() })
}

/// Apaga pastas dentro da distro (só caminhos absolutos com um artefato no fim).
pub fn delete(distro: &str, paths: &[String], estimate: Option<u64>, dry: bool) -> Result<Outcome, String> {
    let safe: Vec<&String> = paths
        .iter()
        .filter(|p| p.starts_with('/') && p.matches('/').count() >= 3 && !p.contains("/../") && !p.contains("/.git"))
        .filter(|p| p.rsplit('/').next().is_some_and(super::projects::is_artifact_name))
        .collect();
    if safe.is_empty() {
        return Err("caminho recusado".into());
    }
    if dry {
        return Ok(Outcome { inside: estimate.unwrap_or(0), ..Default::default() });
    }
    let script = format!("rm -rf -- {}", safe.iter().map(|p| shell::sq(p)).collect::<Vec<_>>().join(" "));
    let (ok, _) = shell::wsl_sh(distro, false, &script, Duration::from_secs(900)).ok_or("o WSL não respondeu")?;
    if !ok {
        return Err("rm falhou (algum arquivo em uso?)".into());
    }
    Ok(Outcome { inside: estimate.unwrap_or(0), removed: safe.len() as u64, ..Default::default() })
}

/// Script do diskpart para compactar os discos.
pub fn diskpart_script(files: &[PathBuf]) -> String {
    let mut s = String::new();
    for f in files {
        s.push_str(&format!("select vdisk file=\"{}\"\r\nattach vdisk readonly\r\ncompact vdisk\r\ndetach vdisk\r\n", f.display()));
    }
    s.push_str("exit\r\n");
    s
}

/// Roda um programa como administrador (UAC) e espera. `Err` se o usuário recusar.
fn run_elevated(program: &str, params: &str, timeout_ms: u32) -> Result<u32, String> {
    let verb = util::wide("runas");
    let file = util::wide(program);
    let params = util::wide(params);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: 0, // SW_HIDE
        ..Default::default()
    };
    unsafe {
        ShellExecuteExW(&mut info).map_err(|e| {
            if e.code().0 as u32 == 0x8007_04C7 {
                "cancelado (sem permissão de administrador)".to_string()
            } else {
                format!("não foi possível pedir administrador: {}", e.message())
            }
        })?;
        if info.hProcess.is_invalid() {
            return Err("o processo não iniciou".into());
        }
        let _ = WaitForSingleObject(info.hProcess, timeout_ms);
        let mut code = 0u32;
        let _ = GetExitCodeProcess(info.hProcess, &mut code);
        let _ = CloseHandle(info.hProcess);
        Ok(code)
    }
}

pub fn compact(files: &[PathBuf], dry: bool, log: &dyn Fn(String)) -> Result<Outcome, String> {
    let files: Vec<PathBuf> = files.iter().filter(|f| f.is_file()).cloned().collect();
    if files.is_empty() {
        return Err("nenhum disco virtual encontrado".into());
    }
    let before: u64 = files.iter().map(|f| file_size(f)).sum();
    if dry {
        log(format!("[simulação] compactaria {} discos ({})", files.len(), util::size(before)));
        return Ok(Outcome::default());
    }
    // 1. Fecha o Docker Desktop (ele religaria o WSL e prenderia o disco).
    let docker_was_running = shell::process_running("docker desktop");
    if docker_was_running {
        log("  fechando o Docker Desktop".into());
        let exe = super::docker::windows_exe().unwrap_or_else(|| "docker".into());
        let _ = shell::run_timeout(&exe, &["desktop", "stop"], Duration::from_secs(180));
    }
    // 2. Desliga o WSL.
    log("  wsl --shutdown".into());
    let _ = shell::run_timeout("wsl.exe", &["--shutdown"], Duration::from_secs(120));
    std::thread::sleep(Duration::from_secs(3));
    // 3. diskpart como administrador.
    let script = std::env::temp_dir().join("island-cleanup-compact.txt");
    std::fs::write(&script, diskpart_script(&files)).map_err(|e| format!("script do diskpart: {e}"))?;
    log("  diskpart compact vdisk (administrador)".into());
    let result = run_elevated("diskpart.exe", &format!("/s \"{}\"", script.display()), 60 * 60 * 1000);
    let _ = std::fs::remove_file(&script);
    // 4. Reabre o Docker Desktop.
    if docker_was_running {
        let exe = super::docker::windows_exe().unwrap_or_else(|| "docker".into());
        let _ = shell::spawn(&exe, &["desktop", "start"]);
    }
    let code = result?;
    let after: u64 = files.iter().map(|f| file_size(f)).sum();
    log(format!("  antes {} · depois {} (diskpart saiu com {code})", util::size(before), util::size(after)));
    Ok(Outcome { freed: before.saturating_sub(after), removed: files.len() as u64, ..Default::default() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_do_diskpart() {
        let s = diskpart_script(&[PathBuf::from(r"C:\a b\ext4.vhdx")]);
        assert!(s.starts_with("select vdisk file=\"C:\\a b\\ext4.vhdx\"\r\nattach vdisk readonly\r\ncompact vdisk\r\ndetach vdisk\r\n"));
        assert!(s.ends_with("exit\r\n"));
    }

    #[test]
    fn rm_no_wsl_so_com_artefato() {
        assert!(delete("X", &["/".into()], None, true).is_err());
        assert!(delete("X", &["/home/u/proj/src".into()], None, true).is_err());
        assert!(delete("X", &["/home/u/proj/.git/node_modules".into()], None, true).is_err());
        assert!(delete("X", &["/home/u/proj/node_modules".into()], Some(5), true).is_ok_and(|o| o.inside == 5));
    }
}
