//! Limpeza: cada categoria analisa (o que dá para limpar e quanto) e executa.
//!
//! - **Temporários do Windows** (`temp`): apagados de vez.
//! - **node_modules e builds de projetos parados** (`projects`): apagados de vez.
//! - **Docker e WSL** (`docker`, `wsl`): `prune` do Docker, `apt-get clean` nas distros e a
//!   compactação dos discos virtuais (`.vhdx`), o único passo que devolve o espaço ao Windows.

pub mod delete;
pub mod docker;
pub mod projects;
pub mod temp;
pub mod wsl;

use std::path::{Path, PathBuf};

pub use delete::Outcome;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Cat {
    Temp,
    Projects,
    Docker,
}

impl Cat {
    pub const ALL: [Cat; 3] = [Cat::Temp, Cat::Projects, Cat::Docker];

    pub fn title(self) -> &'static str {
        match self {
            Cat::Temp => "Temporários do Windows",
            Cat::Projects => "node_modules e builds de projetos parados",
            Cat::Docker => "Docker e WSL",
        }
    }

    pub fn glyph(self) -> &'static str {
        match self {
            Cat::Temp => "E74D",
            Cat::Projects => "E943",
            Cat::Docker => "E7B8",
        }
    }
}

/// Onde roda um comando do Docker: o `docker.exe` do Windows ou o de uma distro.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DockerHost {
    Windows(String),
    Wsl(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// Apagar de vez estes caminhos inteiros.
    Delete(Vec<PathBuf>),
    /// Apagar o conteúdo destas pastas (itens mais velhos que `min_age_s`).
    DeleteContents { dirs: Vec<PathBuf>, min_age_s: u64 },
    RecycleBin,
    /// Comandos do Docker em sequência (cada um com seus argumentos).
    Docker { host: DockerHost, commands: Vec<Vec<String>> },
    /// `apt-get clean` como root numa distro.
    Apt { distro: String },
    /// Apagar pastas dentro de uma distro (`rm -rf`).
    WslDelete { distro: String, paths: Vec<String> },
    /// Compactar discos virtuais (fecha o Docker Desktop e o WSL; pede administrador).
    CompactVhd { files: Vec<PathBuf> },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub id: String,
    pub cat: Cat,
    pub title: String,
    pub detail: String,
    /// Estimativa do que libera (None = desconhecido).
    pub size: Option<u64>,
    /// Entra no "limpar o recomendado" e começa marcado na janela.
    pub default_on: bool,
    /// Aviso mostrado na confirmação (ex.: perda de dados, fecha o Docker).
    pub warning: Option<String>,
    /// Caminho para "abrir no Explorer" (quando faz sentido).
    pub open: Option<PathBuf>,
    pub action: Action,
}

/// Configurações que a análise usa.
#[derive(Clone, Debug)]
pub struct Config {
    pub data_dir: PathBuf,
    pub idle_days: u64,
    pub temp_min_age_h: u64,
    pub roots: Vec<String>,
    pub wsl_projects: bool,
}

/// Resultado de uma execução.
#[derive(Default, Debug, Clone)]
pub struct Report {
    pub outcome: Outcome,
    pub notes: Vec<String>,
}

/// Analisa as categorias pedidas (em paralelo). Itens sem nada para limpar ficam de fora.
pub fn analyze(cfg: &Config, cats: &[Cat]) -> Vec<Item> {
    let mut items: Vec<Item> = std::thread::scope(|s| {
        let hs: Vec<_> = cats
            .iter()
            .map(|&c| {
                s.spawn(move || match c {
                    Cat::Temp => temp::analyze(cfg),
                    Cat::Projects => projects::analyze(cfg),
                    Cat::Docker => {
                        let mut v = docker::analyze();
                        v.extend(wsl::analyze());
                        v
                    }
                })
            })
            .collect();
        hs.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
    });
    items.sort_by_key(|i| i.cat);
    items
}

/// Executa os itens (em ordem). `log` recebe uma linha por passo.
pub fn run(items: &[Item], dry: bool, log: &dyn Fn(String)) -> Report {
    let mut report = Report::default();
    for item in items {
        let prefix = if dry { "[simulação] " } else { "" };
        log(format!("{prefix}{}: {}", item.title, item.detail));
        let r = match &item.action {
            Action::Delete(paths) => {
                let mut o = Outcome::default();
                for p in paths {
                    match delete::delete(p, dry) {
                        Ok(x) => {
                            log(format!("  {} {} ({})", if dry { "apagaria" } else { "apagado" }, p.display(), crate::util::size(x.freed)));
                            o.add(x);
                        }
                        Err(e) => {
                            log(format!("  {e}"));
                            o.failed += 1;
                        }
                    }
                }
                Ok(o)
            }
            Action::DeleteContents { dirs, min_age_s } => {
                let mut o = Outcome::default();
                for d in dirs {
                    o.add(delete::delete_contents(d, *min_age_s, dry));
                }
                Ok(o)
            }
            Action::RecycleBin => temp::empty_recycle_bin(dry),
            Action::Docker { host, commands } => docker::run(host, commands, item.size, dry),
            Action::Apt { distro } => wsl::apt_clean(distro, item.size, dry),
            Action::WslDelete { distro, paths } => wsl::delete(distro, paths, item.size, dry),
            Action::CompactVhd { files } => wsl::compact(files, dry, log),
        };
        match r {
            Ok(o) => {
                if o.failed > 0 {
                    log(format!("  {} itens ficaram (em uso ou sem permissão)", o.failed));
                }
                report.outcome.add(o);
            }
            Err(e) => {
                log(format!("  falhou: {e}"));
                report.notes.push(format!("{}: {e}", item.title));
            }
        }
    }
    report
}

/// Soma das estimativas conhecidas.
pub fn total(items: &[Item]) -> u64 {
    items.iter().filter_map(|i| i.size).sum()
}

pub fn exists(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok()
}

#[cfg(test)]
mod real {
    use super::*;

    /// Só leitura: analisa a máquina e simula a limpeza de tudo (`dry`).
    /// `cargo test -p island-cleanup analisa_a_maquina -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn analisa_a_maquina() {
        let cfg = Config {
            data_dir: std::env::temp_dir().join("island-cleanup-real"),
            idle_days: 30,
            temp_min_age_h: 24,
            roots: Vec::new(),
            wsl_projects: true,
        };
        let t = std::time::Instant::now();
        let items = analyze(&cfg, &Cat::ALL);
        println!("análise em {:?}", t.elapsed());
        for i in items.iter().filter(|i| i.cat != Cat::Projects) {
            println!(
                "{}{:<28} {:>10}  {}{}",
                if i.default_on { "[x] " } else { "[ ] " },
                i.title,
                i.size.map(crate::util::size).unwrap_or("?".into()),
                i.detail,
                i.warning.as_ref().map(|w| format!("  ⚠ {w}")).unwrap_or_default()
            );
        }
        println!("projetos: {} itens", items.iter().filter(|i| i.cat == Cat::Projects).count());
        let r = run(&items, true, &|l| println!("{l}"));
        println!("simulação: {:?} · notas {:?}", r.outcome, r.notes);
    }
}
