//! Docker: contêineres parados, imagens soltas, cache de build, imagens e volumes sem uso.
//!
//! O `prune` libera espaço **dentro** do disco virtual do Docker (`docker_data.vhdx`); o
//! arquivo no Windows só diminui depois de compactar (`wsl::compact`). Por isso o resultado
//! vai em `Outcome::inside`, não em `freed`.

use std::path::PathBuf;
use std::time::Duration;

use super::delete::Outcome;
use super::{Action, Cat, DockerHost, Item};
use crate::shell;

/// "9.549GB", "12.3kB", "1.2GB (50%)", "106kB (virtual 513MB)" → bytes (unidades SI, como o
/// Docker mostra).
pub fn parse_size(text: &str) -> Option<u64> {
    let t = text.trim().split_whitespace().next()?;
    let split = t.find(|c: char| c.is_ascii_alphabetic())?;
    let (num, unit) = t.split_at(split);
    let n: f64 = num.trim().replace(',', ".").parse().ok()?;
    let mul = match unit.to_ascii_uppercase().as_str() {
        "B" => 1.0,
        "KB" => 1e3,
        "MB" => 1e6,
        "GB" => 1e9,
        "TB" => 1e12,
        _ => return None,
    };
    Some((n * mul) as u64)
}

/// Linhas do `docker system df --format '{{json .}}'`: tipo → recuperável.
pub fn parse_df(out: &str) -> Vec<(String, u64)> {
    out.lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l.trim()).ok())
        .filter_map(|v| {
            let kind = v.get("Type")?.as_str()?.to_string();
            let rec = parse_size(v.get("Reclaimable")?.as_str()?)?;
            Some((kind, rec))
        })
        .collect()
}

/// "Reclaimable:\t9.549GB" do `docker builder du`.
pub fn parse_builder_du(out: &str) -> Option<u64> {
    out.lines().find_map(|l| l.trim().strip_prefix("Reclaimable:").and_then(parse_size))
}

/// Soma do "Total reclaimed space: 1.2GB" das saídas do prune.
pub fn parse_reclaimed(out: &str) -> u64 {
    out.lines()
        .filter_map(|l| l.trim().strip_prefix("Total reclaimed space:").or_else(|| l.trim().strip_prefix("Total:")).and_then(parse_size))
        .sum()
}

/// `docker.exe` do Windows (no PATH ou no Docker Desktop).
pub fn windows_exe() -> Option<String> {
    let in_path = std::env::var_os("PATH").and_then(|p| std::env::split_paths(&p).map(|d| d.join("docker.exe")).find(|f| f.is_file()));
    let desktop = std::env::var_os("ProgramFiles")
        .map(|p| PathBuf::from(p).join(r"Docker\Docker\resources\bin\docker.exe"))
        .filter(|f| f.is_file());
    in_path.or(desktop).map(|p| p.to_string_lossy().into_owned())
}

fn exec(host: &DockerHost, args: &[&str], timeout: Duration) -> Option<(bool, String)> {
    match host {
        DockerHost::Windows(exe) => shell::run_timeout(exe, args, timeout).map(|(ok, out, err)| (ok, out + &err)),
        DockerHost::Wsl(d) => {
            let mut a = vec!["-d", d.as_str(), "-e", "docker"];
            a.extend(args);
            shell::run_timeout("wsl.exe", &a, timeout).map(|(ok, out, err)| (ok, out + &err))
        }
    }
}

/// Nome do engine (`docker info`), ou `None` se o Docker está parado.
fn engine_name(host: &DockerHost) -> Option<String> {
    let (ok, out) = exec(host, &["info", "--format", "{{.Name}}"], Duration::from_secs(20))?;
    let name = out.lines().next()?.trim().to_string();
    (ok && !name.is_empty() && !name.to_lowercase().contains("error")).then_some(name)
}

fn sum_sizes(out: &str) -> u64 {
    out.lines().filter_map(parse_size).sum()
}

fn host_items(host: &DockerHost) -> Vec<Item> {
    let (suffix, place) = match host {
        DockerHost::Windows(_) => (String::new(), "Docker Desktop".to_string()),
        DockerHost::Wsl(d) => (format!(" (WSL {d})"), format!("Docker no WSL {d}")),
    };
    let key = match host {
        DockerHost::Windows(_) => "win".to_string(),
        DockerHost::Wsl(d) => d.clone(),
    };
    let t = Duration::from_secs(60);
    // Estimativas: `system df` quando funciona; senão, comando por comando.
    let df = exec(host, &["system", "df", "--format", "{{json .}}"], t).filter(|(ok, _)| *ok).map(|(_, o)| parse_df(&o)).unwrap_or_default();
    let of = |kind: &str| df.iter().find(|(k, _)| k.eq_ignore_ascii_case(kind)).map(|(_, v)| *v);
    let containers = of("Containers").or_else(|| {
        exec(host, &["ps", "-a", "--filter", "status=exited", "--filter", "status=created", "--format", "{{.Size}}"], t).map(|(_, o)| sum_sizes(&o))
    });
    let dangling = exec(host, &["image", "ls", "-f", "dangling=true", "--format", "{{.Size}}"], t).map(|(_, o)| sum_sizes(&o));
    let build = of("Build Cache").or_else(|| exec(host, &["builder", "du"], t).and_then(|(_, o)| parse_builder_du(&o)));
    let images = of("Images");
    let volumes = of("Local Volumes");
    let cmd = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<String>>();
    let mut out = Vec::new();
    let prune_size = match (containers, dangling) {
        (None, None) => None,
        (c, d) => Some(c.unwrap_or(0) + d.unwrap_or(0)),
    };
    out.push(Item {
        id: format!("docker:prune:{key}"),
        cat: Cat::Docker,
        title: format!("Contêineres parados e imagens soltas{suffix}"),
        detail: format!("{place} · docker container prune + image prune"),
        size: prune_size,
        default_on: true,
        warning: None,
        open: None,
        action: Action::Docker { host: host.clone(), commands: vec![cmd(&["container", "prune", "-f"]), cmd(&["image", "prune", "-f"])] },
    });
    out.push(Item {
        id: format!("docker:build:{key}"),
        cat: Cat::Docker,
        title: format!("Cache de build{suffix}"),
        detail: format!("{place} · o próximo build de cada imagem demora mais"),
        size: build,
        default_on: true,
        warning: None,
        open: None,
        action: Action::Docker { host: host.clone(), commands: vec![cmd(&["builder", "prune", "-a", "-f"])] },
    });
    out.push(Item {
        id: format!("docker:images:{key}"),
        cat: Cat::Docker,
        title: format!("Imagens sem contêiner{suffix}"),
        detail: format!("{place} · são baixadas ou refeitas quando precisar"),
        size: images,
        default_on: false,
        warning: Some("Imagens sem contêiner serão apagadas; elas são baixadas ou refeitas quando precisar.".into()),
        open: None,
        action: Action::Docker { host: host.clone(), commands: vec![cmd(&["image", "prune", "-a", "-f"])] },
    });
    out.push(Item {
        id: format!("docker:volumes:{key}"),
        cat: Cat::Docker,
        title: format!("Volumes sem contêiner{suffix}"),
        detail: format!("{place} · APAGA DADOS (bancos de dados etc.)"),
        size: volumes,
        default_on: false,
        warning: Some("Os dados dos volumes sem contêiner (bancos de dados, uploads...) serão apagados de vez.".into()),
        open: None,
        action: Action::Docker { host: host.clone(), commands: vec![cmd(&["volume", "prune", "-a", "-f"])] },
    });
    out.retain(|i| i.size != Some(0));
    out
}

pub fn analyze() -> Vec<Item> {
    let mut out = Vec::new();
    let mut engines = Vec::new();
    if let Some(exe) = windows_exe() {
        let host = DockerHost::Windows(exe);
        if let Some(name) = engine_name(&host) {
            engines.push(name);
            out.extend(host_items(&host));
        }
    }
    // Docker instalado dentro de uma distro (não a integração do Docker Desktop, que é o
    // mesmo engine).
    for d in shell::running_distros() {
        let has = shell::wsl_sh(&d, false, "command -v docker >/dev/null 2>&1 && echo sim", Duration::from_secs(15))
            .is_some_and(|(_, o)| o.trim() == "sim");
        if !has {
            continue;
        }
        let host = DockerHost::Wsl(d);
        if let Some(name) = engine_name(&host) {
            if !engines.contains(&name) {
                engines.push(name);
                out.extend(host_items(&host));
            }
        }
    }
    out
}

pub fn run(host: &DockerHost, commands: &[Vec<String>], estimate: Option<u64>, dry: bool) -> Result<Outcome, String> {
    if dry {
        return Ok(Outcome { inside: estimate.unwrap_or(0), ..Default::default() });
    }
    let mut reclaimed = 0u64;
    for c in commands {
        let args: Vec<&str> = c.iter().map(String::as_str).collect();
        let (ok, out) = exec(host, &args, Duration::from_secs(1800)).ok_or("o Docker não respondeu")?;
        if !ok {
            let msg = out.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("erro").trim().to_string();
            return Err(format!("docker {}: {msg}", c.join(" ")));
        }
        reclaimed += parse_reclaimed(&out);
    }
    Ok(Outcome { inside: reclaimed, removed: 1, ..Default::default() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tamanhos_do_docker() {
        assert_eq!(parse_size("9.549GB"), Some(9_549_000_000));
        assert_eq!(parse_size("12.3kB"), Some(12_300));
        assert_eq!(parse_size("1.2GB (50%)"), Some(1_200_000_000));
        assert_eq!(parse_size("106kB (virtual 513MB)"), Some(106_000));
        assert_eq!(parse_size("0B"), Some(0));
        assert_eq!(parse_size("x"), None);
        assert_eq!(parse_builder_du("ID\tRECLAIMABLE\nPrivate:\t8.641GB\nReclaimable:\t9.549GB\nTotal:\t\t9.549GB"), Some(9_549_000_000));
        let df = r#"{"Active":"2","Reclaimable":"1.2GB (50%)","Size":"2.3GB","TotalCount":"5","Type":"Images"}
{"Active":"0","Reclaimable":"500MB","Size":"500MB","TotalCount":"3","Type":"Build Cache"}"#;
        assert_eq!(parse_df(df), vec![("Images".into(), 1_200_000_000), ("Build Cache".into(), 500_000_000)]);
        assert_eq!(parse_reclaimed("Deleted Containers:\nabc\n\nTotal reclaimed space: 1.5GB\nTotal reclaimed space: 0B"), 1_500_000_000);
    }
}
