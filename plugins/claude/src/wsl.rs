//! Claude Code dentro do WSL: processos `claude` das distros em execução, os hooks no
//! `~/.claude/settings.json` de cada uma e os caminhos de lá vistos do Windows.
//!
//! Só consulta distros que já estão rodando (`wsl -l --running`): listar não acorda nada,
//! e o `ps` roda só com a ilha à vista.

use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Uma distro vista agora.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Scan {
    pub distro: String,
    /// `$HOME` do usuário padrão.
    pub home: String,
    /// PIDs (do Linux) dos processos do Claude Code.
    pub claude: Vec<u32>,
    /// Existe `~/.claude` (o Claude Code já rodou nesta distro).
    pub has_claude_dir: bool,
    /// Os hooks da ilha estão no `settings.json` desta distro.
    pub hooked: bool,
}

impl Scan {
    /// `\\wsl.localhost\<distro>\<home>\.claude\<arquivo>`.
    pub fn claude_file(&self, name: &str) -> Option<PathBuf> {
        (!self.home.is_empty()).then(|| unc(&self.distro, &format!("{}/.claude/{name}", self.home.trim_end_matches('/'))))
    }
}

/// Caminho do Windows para um arquivo do Linux.
pub fn unc(distro: &str, linux: &str) -> PathBuf {
    PathBuf::from(format!(r"\\wsl.localhost\{distro}{}", linux.replace('/', "\\")))
}

fn run(args: &[&str]) -> Option<Vec<u8>> {
    let out = Command::new("wsl.exe")
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    out.status.success().then_some(out.stdout)
}

/// Saída do `wsl -l` (UTF-16LE), sem a docker-desktop.
pub fn decode_list(bytes: &[u8]) -> Vec<String> {
    let units: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    String::from_utf16_lossy(&units)
        .lines()
        .map(|l| l.trim_matches(|c: char| c.is_whitespace() || c == '\0').to_string())
        .filter(|l| !l.is_empty() && !l.to_lowercase().starts_with("docker-desktop"))
        .collect()
}

pub fn running() -> Vec<String> {
    run(&["-l", "--running", "-q"]).map(|b| decode_list(&b)).unwrap_or_default()
}

/// Todas as distros instaladas (instalar os hooks pode acordar uma parada).
pub fn installed() -> Vec<String> {
    run(&["-l", "-q"]).map(|b| decode_list(&b)).unwrap_or_default()
}

const SCRIPT: &str = r#"echo "H:$HOME"; [ -d "$HOME/.claude" ] && echo "C"; grep -qs -- '--send claude' "$HOME/.claude/settings.json" && echo "K"; ps -u "$(id -u)" -o pid=,args= 2>/dev/null"#;

pub fn scan(distro: &str) -> Option<Scan> {
    let out = run(&["-d", distro, "-e", "sh", "-c", SCRIPT])?;
    Some(parse_scan(distro, &String::from_utf8_lossy(&out)))
}

/// É o Claude Code? O binário nativo (`claude`) ou o pacote do npm rodando no node.
fn is_claude(args: &str) -> bool {
    let first = args.split_whitespace().next().unwrap_or("");
    let name = first.rsplit('/').next().unwrap_or(first);
    name == "claude" || args.contains("@anthropic-ai/claude-code/") || args.contains("/claude-code/cli.js")
}

pub fn parse_scan(distro: &str, out: &str) -> Scan {
    let mut scan = Scan { distro: distro.to_string(), ..Default::default() };
    for line in out.lines() {
        let line = line.trim();
        if let Some(home) = line.strip_prefix("H:") {
            scan.home = home.to_string();
        } else if line == "C" {
            scan.has_claude_dir = true;
        } else if line == "K" {
            scan.hooked = true;
        } else if let Some((pid, args)) = line.split_once(char::is_whitespace) {
            if let Ok(pid) = pid.parse::<u32>() {
                if is_claude(args.trim()) {
                    scan.claude.push(pid);
                }
            }
        }
    }
    scan
}

/// Lê as distros rodando.
pub fn scan_running() -> Vec<Scan> {
    running().iter().filter_map(|d| scan(d)).collect()
}

/// O caminho do Windows (`C:\...\dynamic-island.exe`) visto de dentro da distro.
pub fn linux_path(distro: &str, windows: &str) -> Option<String> {
    let out = run(&["-d", distro, "-e", "wslpath", "-u", windows])?;
    let path = String::from_utf8_lossy(&out).trim().to_string();
    path.starts_with('/').then_some(path)
}

/// `$HOME` e se existe `~/.claude` (acorda a distro, se estiver parada).
pub fn home(distro: &str) -> Option<(String, bool)> {
    let out = run(&["-d", distro, "-e", "sh", "-c", r#"echo "$HOME"; [ -d "$HOME/.claude" ] && echo C"#])?;
    let text = String::from_utf8_lossy(&out);
    let mut lines = text.lines().map(str::trim);
    let home = lines.next().filter(|h| h.starts_with('/'))?.to_string();
    Some((home, lines.any(|l| l == "C")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leitura() {
        let out = "H:/home/me\nC\nK\n  120     1 -bash\n  34720 claude\n  34915 node -e const f=1\n  500 node /usr/lib/node_modules/@anthropic-ai/claude-code/cli.js\n  600 /home/me/.local/bin/claude --resume\n  700 vim claude.txt\n";
        let s = parse_scan("Ubuntu", out);
        assert_eq!(s.home, "/home/me");
        assert!(s.has_claude_dir && s.hooked);
        assert_eq!(s.claude, [34720, 500, 600]);
        assert_eq!(s.claude_file("settings.json").unwrap(), PathBuf::from(r"\\wsl.localhost\Ubuntu\home\me\.claude\settings.json"));
    }

    #[test]
    fn lista_utf16() {
        let bytes: Vec<u8> = "Ubuntu\r\ndocker-desktop\r\n\0".encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        assert_eq!(decode_list(&bytes), ["Ubuntu"]);
    }
}
