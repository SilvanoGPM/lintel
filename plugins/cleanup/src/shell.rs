//! Rodar programas sem console (no Windows e dentro do WSL). Cópia enxuta de
//! `plugins/dev/src/shell.rs` (os plugins não compartilham crate).

use std::io::Read;
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Roda e devolve (saiu com sucesso, stdout, stderr). `None` se nem deu para iniciar ou se
/// passou do tempo (o processo é encerrado).
pub fn run_timeout(program: &str, args: &[&str], timeout: Duration) -> Option<(bool, String, String)> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .ok()?;
    // Lê as saídas em threads (senão um pipe cheio trava o processo).
    let mut out = child.stdout.take()?;
    let mut err = child.stderr.take()?;
    let t_out = std::thread::spawn(move || {
        let mut v = Vec::new();
        let _ = out.read_to_end(&mut v);
        v
    });
    let t_err = std::thread::spawn(move || {
        let mut v = Vec::new();
        let _ = err.read_to_end(&mut v);
        v
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if start.elapsed() > timeout => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(_) => break None,
        }
    };
    let out = t_out.join().unwrap_or_default();
    let err = t_err.join().unwrap_or_default();
    let status = status?;
    Some((status.success(), String::from_utf8_lossy(&out).into_owned(), String::from_utf8_lossy(&err).into_owned()))
}

/// Inicia sem esperar.
pub fn spawn(program: &str, args: &[&str]) -> Result<(), String> {
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Não foi possível abrir {program}: {e}"))
}

/// Texto entre aspas simples para o `sh`.
pub fn sq(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// Roda um script `sh` dentro de uma distro do WSL (como o usuário padrão ou como root).
pub fn wsl_sh(distro: &str, root: bool, script: &str, timeout: Duration) -> Option<(bool, String)> {
    let mut args = vec!["-d", distro];
    if root {
        args.extend(["-u", "root"]);
    }
    args.extend(["-e", "sh", "-c", script]);
    run_timeout("wsl.exe", &args, timeout).map(|(ok, out, _)| (ok, out))
}

/// Distros do WSL rodando agora (sem acordar nenhuma; sem as do Docker Desktop).
pub fn running_distros() -> Vec<String> {
    let mut cmd = Command::new("wsl.exe");
    cmd.args(["-l", "--running", "-q"]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).creation_flags(CREATE_NO_WINDOW);
    let Ok(out) = cmd.output() else { return Vec::new() };
    if !out.status.success() {
        return Vec::new();
    }
    decode_wsl_list(&out.stdout)
}

/// A saída do `wsl.exe -l` vem em UTF-16LE.
pub fn decode_wsl_list(bytes: &[u8]) -> Vec<String> {
    let units: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    String::from_utf16_lossy(&units)
        .lines()
        .map(|l| l.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}' || c == '\0').to_string())
        .filter(|l| !l.is_empty() && !l.to_lowercase().starts_with("docker-desktop"))
        .collect()
}

/// Algum processo com este nome (sem ".exe", minúsculas) está rodando?
pub fn process_running(name: &str) -> bool {
    crate::procs::list().iter().any(|p| p.exe.eq_ignore_ascii_case(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aspas_e_lista() {
        assert_eq!(sq("a b"), "'a b'");
        assert_eq!(sq("it's"), r"'it'\''s'");
        let raw: Vec<u8> = "Ubuntu\r\ndocker-desktop\r\n".encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(decode_wsl_list(&raw), ["Ubuntu"]);
    }

    #[test]
    fn tempo_limite() {
        let r = run_timeout("cmd", &["/c", "echo oi"], Duration::from_secs(10)).unwrap();
        assert!(r.0 && r.1.contains("oi"));
        assert!(run_timeout("cmd", &["/c", "ping -n 5 127.0.0.1 >nul"], Duration::from_millis(300)).is_none());
    }
}
