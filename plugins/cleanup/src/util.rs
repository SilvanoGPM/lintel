//! Pequenas utilidades: tamanhos, datas, strings UTF-16 e caminhos longos.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Tamanho legível em base 1024, com vírgula decimal ("495,1 GB").
pub fn size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["KB", "MB", "GB", "TB", "PB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut v = bytes as f64 / 1024.0;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    let text = if v >= 100.0 { format!("{v:.0}") } else { format!("{v:.1}") };
    format!("{} {}", text.replace('.', ","), UNITS[u])
}

/// Número com separador de milhar ("3.595.089").
pub fn count(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push('.');
        }
        out.push(c);
    }
    out
}

/// Percentual com uma casa ("76,8 %").
pub fn percent(part: u64, whole: u64) -> String {
    if whole == 0 {
        return "0,0 %".into();
    }
    format!("{:.1} %", part as f64 * 100.0 / whole as f64).replace('.', ",")
}

pub fn now_unix() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// FILETIME (100 ns desde 1601) → segundos Unix.
pub fn filetime_to_unix(ft: i64) -> u64 {
    let secs = ft / 10_000_000;
    (secs - 11_644_473_600).max(0) as u64
}

pub fn unix_of(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// "há 5 min", "há 3 h", "há 12 dias".
pub fn ago(unix: u64) -> String {
    let d = now_unix().saturating_sub(unix);
    match d {
        0..=59 => "agora".into(),
        60..=3599 => format!("há {} min", d / 60),
        3600..=86_399 => format!("há {} h", d / 3600),
        _ => match d / 86_400 {
            1 => "há 1 dia".into(),
            n => format!("há {n} dias"),
        },
    }
}

/// Data local "19/12/2026 14:32".
pub fn date(unix: u64) -> String {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    if unix == 0 {
        return String::new();
    }
    let ft = (unix + 11_644_473_600) * 10_000_000;
    let ft = FILETIME { dwLowDateTime: ft as u32, dwHighDateTime: (ft >> 32) as u32 };
    let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    unsafe {
        if FileTimeToSystemTime(&ft, &mut utc).is_err() || SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).is_err() {
            return String::new();
        }
    }
    format!("{:02}/{:02}/{} {:02}:{:02}", local.wDay, local.wMonth, local.wYear, local.wHour, local.wMinute)
}

/// UTF-16 terminado em zero.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Caminho com o prefixo `\\?\` (passa dos 260 caracteres e não normaliza nomes).
pub fn long_path(path: &str) -> String {
    if path.starts_with(r"\\?\") {
        path.to_string()
    } else if let Some(unc) = path.strip_prefix(r"\\") {
        format!(r"\\?\UNC\{unc}")
    } else {
        format!(r"\\?\{path}")
    }
}

/// Junta pasta + nome sem duplicar a barra ("C:\" + "Users" = "C:\Users").
pub fn join(dir: &str, name: &str) -> String {
    if dir.ends_with('\\') {
        format!("{dir}{name}")
    } else {
        format!("{dir}\\{name}")
    }
}

/// Pasta de uma variável de ambiente (`LOCALAPPDATA`, `TEMP`...).
pub fn env_dir(var: &str) -> Option<PathBuf> {
    std::env::var_os(var).map(PathBuf::from).filter(|p| p.is_dir())
}

/// Letra da unidade de um caminho ("C").
pub fn drive_of(path: &Path) -> Option<char> {
    let s = path.to_string_lossy();
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
    let mut chars = s.chars();
    match (chars.next(), chars.next()) {
        (Some(c), Some(':')) if c.is_ascii_alphabetic() => Some(c.to_ascii_uppercase()),
        _ => None,
    }
}

/// Espaço (total, livre) de uma unidade ("C").
pub fn disk_space(letter: char) -> Option<(u64, u64)> {
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let root = wide(&format!("{letter}:\\"));
    let (mut total, mut free) = (0u64, 0u64);
    unsafe {
        GetDiskFreeSpaceExW(windows::core::PCWSTR(root.as_ptr()), None, Some(&mut total), Some(&mut free)).ok()?;
    }
    Some((total, free))
}

/// Unidades fixas (discos locais), em ordem.
pub fn fixed_drives() -> Vec<char> {
    use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
    const DRIVE_FIXED: u32 = 3;
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| (b'A' + i) as char)
        .filter(|c| {
            let root = wide(&format!("{c}:\\"));
            unsafe { GetDriveTypeW(windows::core::PCWSTR(root.as_ptr())) == DRIVE_FIXED }
        })
        .collect()
}

/// Letras de "C, D" (configuração).
pub fn parse_drives(text: &str) -> Vec<char> {
    let mut out: Vec<char> = text
        .split([',', ';', ' '])
        .filter_map(|p| p.trim().chars().next())
        .filter(char::is_ascii_alphabetic)
        .map(|c| c.to_ascii_uppercase())
        .collect();
    out.dedup();
    if out.is_empty() {
        out.push('C');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tamanhos_e_numeros() {
        assert_eq!(size(512), "512 B");
        assert_eq!(size(1536), "1,5 KB");
        assert_eq!(size(495_100_000_000), "461 GB");
        assert_eq!(size(5 * 1024 * 1024 * 1024 + 300 * 1024 * 1024), "5,3 GB");
        assert_eq!(count(3_595_089), "3.595.089");
        assert_eq!(count(12), "12");
        assert_eq!(percent(768, 1000), "76,8 %");
        assert_eq!(percent(1, 0), "0,0 %");
    }

    #[test]
    fn caminhos() {
        assert_eq!(long_path(r"C:\a"), r"\\?\C:\a");
        assert_eq!(long_path(r"\\srv\x"), r"\\?\UNC\srv\x");
        assert_eq!(join(r"C:\", "Users"), r"C:\Users");
        assert_eq!(join(r"C:\Users", "a"), r"C:\Users\a");
        assert_eq!(drive_of(Path::new(r"\\?\d:\x")), Some('D'));
        assert_eq!(parse_drives("c, d;e"), vec!['C', 'D', 'E']);
        assert_eq!(parse_drives(""), vec!['C']);
    }
}
