//! Estado do git do projeto: branch, ahead/behind, mudanças, stash, commits sem push.
//!
//! No Windows chama o `git.exe`; no WSL roda o `git` de dentro da distro (o do Windows em
//! `\\wsl.localhost` é lento e cai em "dubious ownership"). Sempre com
//! `GIT_OPTIONAL_LOCKS=0`, para não brigar com o editor pelo `index.lock`.

use crate::paths::Location;
use crate::shell::{self, sq};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Commit {
    pub hash: String,
    pub subject: String,
    /// Segundos desde 1970 (data do commit).
    pub time: i64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GitInfo {
    /// Nome da branch, ou o hash curto com HEAD solto.
    pub branch: String,
    pub detached: bool,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    pub staged: u32,
    pub modified: u32,
    pub deleted: u32,
    pub conflicts: u32,
    pub untracked: u32,
    pub stash: u32,
    /// Commits que não estão em nenhum remoto (até 5) e o total deles.
    pub unpushed: Vec<Commit>,
    pub unpushed_total: u32,
    pub last: Option<Commit>,
    pub remote: Option<String>,
}

/// Lê o `git status --porcelain=v2 --branch --show-stash`.
pub fn parse_status(text: &str) -> GitInfo {
    let mut g = GitInfo::default();
    let mut oid = String::new();
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("# branch.oid ") {
            oid = rest.trim().to_string();
        } else if let Some(rest) = line.strip_prefix("# branch.head ") {
            let head = rest.trim();
            if head == "(detached)" {
                g.detached = true;
            } else {
                g.branch = head.to_string();
            }
        } else if let Some(rest) = line.strip_prefix("# branch.upstream ") {
            g.upstream = Some(rest.trim().to_string());
        } else if let Some(rest) = line.strip_prefix("# branch.ab ") {
            for part in rest.split_whitespace() {
                if let Some(n) = part.strip_prefix('+') {
                    g.ahead = n.parse().unwrap_or(0);
                } else if let Some(n) = part.strip_prefix('-') {
                    g.behind = n.parse().unwrap_or(0);
                }
            }
        } else if let Some(rest) = line.strip_prefix("# stash ") {
            g.stash = rest.trim().parse().unwrap_or(0);
        } else if line.starts_with("1 ") || line.starts_with("2 ") {
            let xy: Vec<char> = line[2..].chars().take(2).collect();
            if xy.len() == 2 {
                if xy[0] != '.' {
                    g.staged += 1;
                }
                match xy[1] {
                    'M' | 'T' => g.modified += 1,
                    'D' => g.deleted += 1,
                    _ => {}
                }
            }
        } else if line.starts_with("u ") {
            g.conflicts += 1;
        } else if line.starts_with("? ") {
            g.untracked += 1;
        }
    }
    if g.detached {
        g.branch = if oid.len() >= 7 { oid[..7].to_string() } else { "HEAD".into() };
    }
    g
}

/// Linhas "hash\ttempo\tassunto".
fn parse_log(text: &str) -> Vec<Commit> {
    text.lines()
        .filter_map(|l| {
            let mut parts = l.splitn(3, '\t');
            let hash = parts.next()?.trim().to_string();
            let time = parts.next()?.trim().parse().ok()?;
            let subject = parts.next().unwrap_or("").trim().to_string();
            (!hash.is_empty()).then_some(Commit { hash, subject, time })
        })
        .collect()
}

/// URL do remoto → página web (GitHub, GitLab, Bitbucket…). `None` se não parecer web.
pub fn web_url(remote: &str) -> Option<String> {
    let r = remote.trim();
    let (host, path) = if let Some(rest) = r.strip_prefix("https://").or_else(|| r.strip_prefix("http://")) {
        let rest = rest.split_once('@').map_or(rest, |(_, after)| after);
        rest.split_once('/')?
    } else if let Some(rest) = r.strip_prefix("ssh://") {
        let rest = rest.split_once('@').map_or(rest, |(_, after)| after);
        let (host, path) = rest.split_once('/')?;
        (host.split(':').next().unwrap_or(host), path)
    } else if let Some((user_host, path)) = r.split_once(':') {
        // scp: git@github.com:dono/repo.git
        if user_host.contains('/') || user_host.len() == 1 {
            return None; // caminho local (C:\...)
        }
        (user_host.split_once('@').map_or(user_host, |(_, h)| h), path)
    } else {
        return None;
    };
    let path = path.trim_end_matches('/').trim_end_matches(".git");
    if host.is_empty() || path.is_empty() {
        return None;
    }
    Some(format!("https://{host}/{path}"))
}

/// Ícone do remoto ("github", "gitlab", "bitbucket" ou "git").
pub fn remote_kind(url: &str) -> &'static str {
    let u = url.to_lowercase();
    if u.contains("github") {
        "github"
    } else if u.contains("gitlab") {
        "gitlab"
    } else if u.contains("bitbucket") {
        "bitbucket"
    } else {
        "git"
    }
}

const COMMANDS: &[&[&str]] = &[
    &["status", "--porcelain=v2", "--branch", "--show-stash"],
    &["log", "-n", "5", "--format=%h%x09%ct%x09%s", "HEAD", "--not", "--remotes"],
    &["rev-list", "--count", "HEAD", "--not", "--remotes"],
    &["log", "-1", "--format=%h%x09%ct%x09%s"],
    &["config", "--get", "remote.origin.url"],
];
const SEP: &str = "@@ISLAND-SEP@@";

/// Roda os comandos e devolve (sucesso, saída) de cada um.
fn run_all(root: &Location) -> Option<Vec<(bool, String)>> {
    match root {
        Location::Windows(path) => Some(
            COMMANDS
                .iter()
                .map(|args| {
                    let mut full = vec!["-C", path.as_str()];
                    full.extend_from_slice(args);
                    shell::run("git", &full, &[("GIT_OPTIONAL_LOCKS", "0"), ("GIT_TERMINAL_PROMPT", "0")])
                        .unwrap_or((false, String::new()))
                })
                .collect(),
        ),
        Location::Wsl { distro, path } => {
            let mut script = format!("export GIT_OPTIONAL_LOCKS=0 GIT_TERMINAL_PROMPT=0; cd {} || exit 97; ", sq(path));
            for args in COMMANDS {
                let quoted: Vec<String> = args.iter().map(|a| sq(a)).collect();
                script.push_str(&format!("git {} 2>/dev/null; echo \"{SEP} $?\"; ", quoted.join(" ")));
            }
            let (_, out) = shell::wsl_sh(distro, &script)?;
            let mut results = Vec::new();
            let mut rest = out.as_str();
            for _ in COMMANDS {
                let (chunk, after) = rest.split_once(SEP)?;
                let (code, after) = after.split_once('\n').unwrap_or((after, ""));
                results.push((code.trim() == "0", chunk.to_string()));
                rest = after;
            }
            Some(results)
        }
    }
}

/// Estado do git. `Ok(None)`: não é um repositório.
pub fn read(root: &Location) -> Result<Option<GitInfo>, String> {
    let results = run_all(root).ok_or_else(|| "não foi possível rodar o git".to_string())?;
    let ok = |i: usize| results.get(i).filter(|(ok, _)| *ok).map(|(_, out)| out.as_str());
    let Some(status) = ok(0) else { return Ok(None) };
    let mut g = parse_status(status);
    g.remote = ok(4).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    if g.remote.is_some() {
        g.unpushed = parse_log(ok(1).unwrap_or(""));
        g.unpushed_total = ok(2).and_then(|s| s.trim().parse().ok()).unwrap_or(g.unpushed.len() as u32);
    }
    g.last = parse_log(ok(3).unwrap_or("")).into_iter().next();
    Ok(Some(g))
}

/// `git fetch` (sem perguntar senha). Retorna a mensagem de erro, se houver.
pub fn fetch(root: &Location) -> Result<(), String> {
    let ok = match root {
        Location::Windows(path) => shell::run("git", &["-C", path, "fetch", "--quiet"], &[("GIT_TERMINAL_PROMPT", "0")]),
        Location::Wsl { distro, path } => {
            shell::wsl_sh(distro, &format!("cd {} && GIT_TERMINAL_PROMPT=0 git fetch --quiet", sq(path)))
        }
    };
    match ok {
        Some((true, _)) => Ok(()),
        Some((false, _)) => Err("o git fetch falhou (rede ou credenciais)".into()),
        None => Err("não foi possível rodar o git".into()),
    }
}

/// "agora", "há 5 min", "há 3 h", "há 2 dias".
pub fn ago(time: i64, now: i64) -> String {
    let s = (now - time).max(0);
    match s {
        0..=59 => "agora".into(),
        60..=3599 => format!("há {} min", s / 60),
        3600..=86_399 => format!("há {} h", s / 3600),
        86_400..=2_591_999 => {
            let d = s / 86_400;
            format!("há {d} dia{}", if d == 1 { "" } else { "s" })
        }
        _ => {
            let m = s / 2_592_000;
            if m < 12 {
                format!("há {m} {}", if m == 1 { "mês" } else { "meses" })
            } else {
                let y = m / 12;
                format!("há {y} ano{}", if y == 1 { "" } else { "s" })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_porcelain_v2() {
        let text = "# branch.oid 1234567890abcdef\n# branch.head feat/fidelidade\n# branch.upstream origin/feat/fidelidade\n# branch.ab +2 -1\n# stash 3\n1 .M N... 100644 100644 100644 a b src/a.rs\n1 M. N... 100644 100644 100644 a b src/b.rs\n1 MM N... 100644 100644 100644 a b src/c.rs\n1 .D N... 100644 100644 000000 a b src/d.rs\n2 R. N... 100644 100644 100644 a b R100 novo\tvelho\nu UU N... 1 2 3 4 a b c conflito.rs\n? novo.txt\n? outro.txt\n";
        let g = parse_status(text);
        assert_eq!(g.branch, "feat/fidelidade");
        assert_eq!(g.upstream.as_deref(), Some("origin/feat/fidelidade"));
        assert_eq!((g.ahead, g.behind, g.stash), (2, 1, 3));
        assert_eq!((g.staged, g.modified, g.deleted, g.conflicts, g.untracked), (3, 2, 1, 1, 2));
        let detached = parse_status("# branch.oid abcdef1234\n# branch.head (detached)\n");
        assert!(detached.detached);
        assert_eq!(detached.branch, "abcdef1");
        let fresh = parse_status("# branch.oid (initial)\n# branch.head main\n");
        assert_eq!((fresh.branch.as_str(), fresh.upstream.is_none()), ("main", true));
    }

    #[test]
    fn log_e_remoto() {
        let log = parse_log("a1b2c3d\t1700000000\tfeat: tela nova\nb2c3d4e\t1700000100\tfix\tcom tab\n");
        assert_eq!(log.len(), 2);
        assert_eq!(log[1].subject, "fix\tcom tab");
        assert_eq!(web_url("git@github.com:dono/repo.git").as_deref(), Some("https://github.com/dono/repo"));
        assert_eq!(web_url("https://user:tok@gitlab.com/g/sub/repo.git").as_deref(), Some("https://gitlab.com/g/sub/repo"));
        assert_eq!(web_url("ssh://git@bitbucket.org:22/team/repo.git").as_deref(), Some("https://bitbucket.org/team/repo"));
        assert_eq!(web_url(r"C:\repos\x.git"), None);
        assert_eq!(remote_kind("https://github.com/a/b"), "github");
    }

    #[test]
    fn tempo_relativo() {
        assert_eq!(ago(100, 130), "agora");
        assert_eq!(ago(0, 7200), "há 2 h");
        assert_eq!(ago(0, 86_400), "há 1 dia");
        assert_eq!(ago(0, 86_400 * 400), "há 1 ano");
    }
}
