//! Rodar programas sem console (no Windows e dentro do WSL).

use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Roda e devolve (saiu com sucesso, stdout). `None` se nem deu para iniciar.
pub fn run(program: &str, args: &[&str], env: &[(&str, &str)]) -> Option<(bool, String)> {
    let mut cmd = Command::new(program);
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).creation_flags(CREATE_NO_WINDOW);
    for (k, v) in env {
        cmd.env(k, v);
    }
    let out = cmd.output().ok()?;
    Some((out.status.success(), String::from_utf8_lossy(&out.stdout).into_owned()))
}

/// Inicia sem esperar (abrir apps).
pub fn spawn(program: &str, args: &[String]) -> Result<(), String> {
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

/// Roda um script `sh` dentro de uma distro do WSL.
pub fn wsl_sh(distro: &str, script: &str) -> Option<(bool, String)> {
    run("wsl.exe", &["-d", distro, "-e", "sh", "-c", script], &[])
}

/// Distros do WSL rodando agora (sem acordar nenhuma).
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
}
