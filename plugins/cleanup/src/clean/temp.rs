//! Temporários do Windows: `%TEMP%`, `C:\Windows\Temp`, Lixeira, miniaturas e despejos de
//! falha. Tudo é apagado de vez; o que está em uso é pulado.

use std::path::{Path, PathBuf};

use windows::core::PCWSTR;
use windows::Win32::UI::Shell::{SHEmptyRecycleBinW, SHQueryRecycleBinW, SHERB_NOCONFIRMATION, SHERB_NOPROGRESSUI, SHERB_NOSOUND, SHQUERYRBINFO};

use super::delete::{measure, Outcome};
use super::{Action, Cat, Config, Item};
use crate::util;

/// Tamanho do que está dentro de `dir` e tem mais de `min_age_s` (sem contar `dir`).
fn old_contents(dir: &Path, min_age_s: u64) -> Option<(u64, usize)> {
    let rd = std::fs::read_dir(dir).ok()?;
    let now = util::now_unix();
    let (mut size, mut n) = (0u64, 0usize);
    for e in rd.flatten() {
        let (s, newest) = measure(&e.path());
        if min_age_s == 0 || now.saturating_sub(newest) >= min_age_s {
            size += s;
            n += 1;
        }
    }
    Some((size, n))
}

fn contents_item(id: &str, title: &str, dirs: Vec<PathBuf>, min_age_s: u64, extra: &str) -> Option<Item> {
    let (mut size, mut n) = (0u64, 0usize);
    let mut found = Vec::new();
    for d in dirs {
        if let Some((s, k)) = old_contents(&d, min_age_s) {
            size += s;
            n += k;
            found.push(d);
        }
    }
    if n == 0 {
        return None;
    }
    let open = found.first().cloned();
    let place = found.iter().map(|d| d.display().to_string()).collect::<Vec<_>>().join(" · ");
    Some(Item {
        id: id.into(),
        cat: Cat::Temp,
        title: title.into(),
        detail: format!("{n} itens{extra} · {place}"),
        size: Some(size),
        default_on: true,
        warning: None,
        open,
        action: Action::DeleteContents { dirs: found, min_age_s },
    })
}

pub fn recycle_bin_size() -> Option<(u64, u64)> {
    let mut info = SHQUERYRBINFO { cbSize: std::mem::size_of::<SHQUERYRBINFO>() as u32, i64Size: 0, i64NumItems: 0 };
    unsafe { SHQueryRecycleBinW(PCWSTR::null(), &mut info).ok()? };
    Some((info.i64Size.max(0) as u64, info.i64NumItems.max(0) as u64))
}

pub fn empty_recycle_bin(dry: bool) -> Result<Outcome, String> {
    let (size, n) = recycle_bin_size().unwrap_or((0, 0));
    if dry || n == 0 {
        return Ok(Outcome { freed: size, removed: n, ..Default::default() });
    }
    unsafe {
        SHEmptyRecycleBinW(None, PCWSTR::null(), SHERB_NOCONFIRMATION | SHERB_NOPROGRESSUI | SHERB_NOSOUND)
            .map_err(|e| format!("Não foi possível esvaziar a Lixeira: {}", e.message()))?;
    }
    Ok(Outcome { freed: size, removed: n, ..Default::default() })
}

pub fn analyze(cfg: &Config) -> Vec<Item> {
    let mut out = Vec::new();
    let age = cfg.temp_min_age_h * 3600;
    let age_text = if cfg.temp_min_age_h > 0 { format!(" com mais de {} h", cfg.temp_min_age_h) } else { String::new() };
    let local = util::env_dir("LOCALAPPDATA");

    if let Some(t) = util::env_dir("TEMP") {
        out.extend(contents_item("temp:user", "Temporários do usuário", vec![t], age, &age_text));
    }
    let win = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    out.extend(contents_item("temp:windows", "Temporários do Windows", vec![Path::new(&win).join("Temp")], age, &age_text));

    if let Some((size, n)) = recycle_bin_size().filter(|(_, n)| *n > 0) {
        out.push(Item {
            id: "temp:recycle".into(),
            cat: Cat::Temp,
            title: "Lixeira".into(),
            detail: format!("{n} itens em todas as unidades"),
            size: Some(size),
            default_on: true,
            warning: None,
            open: None,
            action: Action::RecycleBin,
        });
    }

    if let Some(l) = &local {
        let dir = l.join(r"Microsoft\Windows\Explorer");
        let files: Vec<PathBuf> = std::fs::read_dir(&dir)
            .map(|rd| {
                rd.flatten()
                    .map(|e| e.path())
                    .filter(|p| {
                        let n = p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
                        n.starts_with("thumbcache_") && n.ends_with(".db")
                    })
                    .collect()
            })
            .unwrap_or_default();
        let size: u64 = files.iter().map(|f| measure(f).0).sum();
        if size > 1024 * 1024 {
            out.push(Item {
                id: "temp:thumbs".into(),
                cat: Cat::Temp,
                title: "Miniaturas do Explorer".into(),
                detail: format!("{} arquivos (o Explorer recria; as em uso ficam)", files.len()),
                size: Some(size),
                default_on: true,
                warning: None,
                open: Some(dir),
                action: Action::Delete(files),
            });
        }
    }

    let mut dumps = Vec::new();
    if let Some(l) = &local {
        dumps.push(l.join("CrashDumps"));
        dumps.push(l.join(r"Microsoft\Windows\WER\ReportArchive"));
        dumps.push(l.join(r"Microsoft\Windows\WER\ReportQueue"));
    }
    if let Some(pd) = util::env_dir("ProgramData") {
        dumps.push(pd.join(r"Microsoft\Windows\WER\ReportArchive"));
        dumps.push(pd.join(r"Microsoft\Windows\WER\ReportQueue"));
    }
    dumps.retain(|d| d.is_dir());
    out.extend(contents_item("temp:dumps", "Despejos de falha e relatórios de erro", dumps, 0, ""));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conteudo_velho() {
        let root = crate::scan::tests::fixture("temp");
        std::fs::write(root.join("a.tmp"), vec![0u8; 300]).unwrap();
        std::fs::create_dir_all(root.join("d")).unwrap();
        std::fs::write(root.join("d").join("b.tmp"), vec![0u8; 200]).unwrap();
        assert_eq!(old_contents(&root, 0), Some((500, 2)));
        assert_eq!(old_contents(&root, 3600), Some((0, 0)));
        assert!(contents_item("x", "X", vec![root.clone()], 3600, "").is_none());
        let it = contents_item("x", "X", vec![root.clone()], 0, "").unwrap();
        assert_eq!(it.size, Some(500));
        let _ = std::fs::remove_dir_all(&root);
    }
}
