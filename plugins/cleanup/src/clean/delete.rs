//! Exclusão definitiva e para a Lixeira, com uma lista de bloqueio fixa.
//!
//! - Links (junctions, links simbólicos) são removidos **como link**: o que está do outro
//!   lado nunca é tocado (o pnpm, por exemplo, liga `node_modules` a uma loja global).
//! - Arquivos somente leitura perdem o atributo e são apagados.
//! - Arquivos em uso são pulados e contados; a exclusão continua com o resto.
//! - Caminhos longos (> 260) funcionam: o `std::fs` usa `\\?\` sozinho quando precisa.

use std::fs;
use std::os::windows::fs::MetadataExt;
use std::path::Path;

use crate::util;

const ATTR_DIRECTORY: u32 = 0x10;
const ATTR_READONLY: u32 = 0x1;

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Outcome {
    /// Bytes liberados (tamanho dos arquivos apagados).
    pub freed: u64,
    /// Arquivos e pastas apagados.
    pub removed: u64,
    /// Itens que ficaram (em uso, sem permissão).
    pub failed: u64,
    /// Liberado **dentro** de discos virtuais (Docker, distros do WSL): só volta ao Windows
    /// depois de compactar o `.vhdx`.
    pub inside: u64,
}

impl Outcome {
    pub fn add(&mut self, o: Outcome) {
        self.freed += o.freed;
        self.removed += o.removed;
        self.failed += o.failed;
        self.inside += o.inside;
    }
}

fn norm(p: &str) -> String {
    let p = p.strip_prefix(r"\\?\").unwrap_or(p);
    p.replace('/', "\\").trim_end_matches('\\').to_lowercase()
}

/// Caminhos que nunca são apagados (nem por engano de uma categoria).
pub fn is_protected(path: &Path) -> bool {
    let p = norm(&path.to_string_lossy());
    // Raiz de unidade, caminho relativo ou curto demais.
    if p.len() <= 3 || !p.as_bytes().get(1).is_some_and(|&c| c == b':') && !p.starts_with(r"\\") {
        return true;
    }
    if p.split('\\').any(|part| part == ".git") {
        return true;
    }
    let env = |v: &str| std::env::var(v).ok().map(|s| norm(&s));
    // As próprias pastas do usuário e do sistema (o que está dentro delas pode ser liberado
    // por uma categoria, mas elas mesmas não).
    for var in ["USERPROFILE", "LOCALAPPDATA", "APPDATA", "TEMP", "TMP", "SystemRoot", "ProgramData", "ProgramFiles", "ProgramFiles(x86)", "PUBLIC"] {
        if env(var).is_some_and(|e| e == p) {
            return true;
        }
    }
    if let Some(users) = env("USERPROFILE").and_then(|u| Path::new(&u).parent().map(|x| norm(&x.to_string_lossy()))) {
        if users == p {
            return true;
        }
    }
    let windows = env("SystemRoot").unwrap_or_else(|| r"c:\windows".into());
    if p.starts_with(&format!("{windows}\\")) && !p.starts_with(&format!("{windows}\\temp\\")) {
        return true;
    }
    for var in ["ProgramFiles", "ProgramFiles(x86)"] {
        if env(var).is_some_and(|e| p.starts_with(&format!("{e}\\"))) {
            return true;
        }
    }
    if let Some(pd) = env("ProgramData") {
        if p.starts_with(&format!("{pd}\\")) && !p.starts_with(&format!("{pd}\\microsoft\\windows\\wer\\")) {
            return true;
        }
    }
    false
}

/// Tamanho total e a modificação mais recente (Unix) de um arquivo ou pasta, sem seguir links.
pub fn measure(path: &Path) -> (u64, u64) {
    let Ok(meta) = fs::symlink_metadata(path) else { return (0, 0) };
    let mtime = meta.modified().map(util::unix_of).unwrap_or(0);
    if meta.file_type().is_symlink() {
        return (0, mtime);
    }
    if !meta.is_dir() {
        return (meta.len(), mtime);
    }
    let (mut size, mut newest) = (0u64, mtime);
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let Ok(m) = e.metadata() else { continue };
            newest = newest.max(m.modified().map(util::unix_of).unwrap_or(0));
            let ft = m.file_type();
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                stack.push(e.path());
            } else {
                size += m.len();
            }
        }
    }
    (size, newest)
}

/// Apaga de vez um arquivo ou pasta (com tudo dentro). Com `dry`, só mede.
pub fn delete(path: &Path, dry: bool) -> Result<Outcome, String> {
    if is_protected(path) {
        return Err(format!("Protegido, não apagado: {}", path.display()));
    }
    let mut out = Outcome::default();
    if dry {
        out.freed = measure(path).0;
        return Ok(out);
    }
    remove(path, &mut out);
    Ok(out)
}

fn remove_file(path: &Path, meta: &fs::Metadata) -> bool {
    if fs::remove_file(path).is_ok() {
        return true;
    }
    if meta.file_attributes() & ATTR_READONLY != 0 {
        let mut perm = meta.permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perm.set_readonly(false);
        if fs::set_permissions(path, perm).is_ok() {
            return fs::remove_file(path).is_ok();
        }
    }
    false
}

fn remove(path: &Path, out: &mut Outcome) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else { return true };
    let ft = meta.file_type();
    if ft.is_symlink() {
        // Remove só o link (junction/link de pasta com RemoveDirectory, de arquivo com DeleteFile).
        let ok = if meta.file_attributes() & ATTR_DIRECTORY != 0 { fs::remove_dir(path).is_ok() } else { remove_file(path, &meta) };
        if ok {
            out.removed += 1;
        } else {
            out.failed += 1;
        }
        return ok;
    }
    if meta.is_dir() {
        let mut all = true;
        if let Ok(rd) = fs::read_dir(path) {
            for e in rd.flatten() {
                all &= remove(&e.path(), out);
            }
        } else {
            all = false;
        }
        if all && fs::remove_dir(path).is_ok() {
            out.removed += 1;
            return true;
        }
        if all {
            // Pasta somente leitura ou em uso.
            let mut perm = meta.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            perm.set_readonly(false);
            if fs::set_permissions(path, perm).is_ok() && fs::remove_dir(path).is_ok() {
                out.removed += 1;
                return true;
            }
            out.failed += 1;
        }
        return false;
    }
    let size = meta.len();
    if remove_file(path, &meta) {
        out.freed += size;
        out.removed += 1;
        true
    } else {
        out.failed += 1;
        false
    }
}

/// O que está dentro de uma pasta (a pasta fica), só itens mais velhos que `min_age_s`.
pub fn delete_contents(dir: &Path, min_age_s: u64, dry: bool) -> Outcome {
    let mut out = Outcome::default();
    let now = util::now_unix();
    let Ok(rd) = fs::read_dir(dir) else { return out };
    for e in rd.flatten() {
        let p = e.path();
        if min_age_s > 0 {
            let (_, newest) = measure(&p);
            if now.saturating_sub(newest) < min_age_s {
                continue;
            }
        }
        if let Ok(o) = delete(&p, dry) {
            out.add(o);
        }
    }
    out
}

/// Manda para a Lixeira (o Windows avisa se algo for grande demais para ela e precisar ser
/// apagado de vez).
pub fn recycle(paths: &[String], owner: Option<windows::Win32::Foundation::HWND>) -> Result<(), String> {
    use windows::core::PCWSTR;
    use windows::Win32::UI::Shell::{SHFileOperationW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_WANTNUKEWARNING, FO_DELETE, SHFILEOPSTRUCTW};
    for p in paths {
        if is_protected(Path::new(p)) {
            return Err(format!("Protegido, não apagado: {p}"));
        }
    }
    // Lista terminada por dois zeros.
    let mut from: Vec<u16> = Vec::new();
    for p in paths {
        from.extend(p.encode_utf16());
        from.push(0);
    }
    from.push(0);
    let mut op = SHFILEOPSTRUCTW {
        hwnd: owner.unwrap_or_default(),
        wFunc: FO_DELETE,
        pFrom: PCWSTR(from.as_ptr()),
        pTo: PCWSTR::null(),
        fFlags: (FOF_ALLOWUNDO.0 | FOF_NOCONFIRMATION.0 | FOF_WANTNUKEWARNING.0) as u16,
        fAnyOperationsAborted: Default::default(),
        hNameMappings: std::ptr::null_mut(),
        lpszProgressTitle: PCWSTR::null(),
    };
    let r = unsafe { SHFileOperationW(&mut op) };
    if r != 0 {
        return Err(format!("A Lixeira recusou (código {r:#x})"));
    }
    if op.fAnyOperationsAborted.as_bool() {
        return Err("Cancelado".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::tests::fixture;

    #[test]
    fn bloqueios() {
        let home = std::env::var("USERPROFILE").unwrap();
        assert!(is_protected(Path::new("C:\\")));
        assert!(is_protected(Path::new("C:")));
        assert!(is_protected(Path::new("relativo\\x")));
        assert!(is_protected(Path::new(&home)));
        assert!(is_protected(Path::new(&format!("{home}\\"))));
        assert!(is_protected(Path::new(r"C:\Windows\System32")));
        assert!(!is_protected(Path::new(r"C:\Windows\Temp\x.tmp")));
        assert!(is_protected(Path::new(r"C:\Program Files\App")));
        assert!(is_protected(Path::new(r"C:\proj\.git\objects")));
        assert!(!is_protected(Path::new(r"C:\proj\node_modules")));
        assert!(!is_protected(Path::new(&format!("{home}\\proj\\node_modules"))));
        assert!(is_protected(Path::new(&std::env::var("LOCALAPPDATA").unwrap())));
    }

    #[test]
    fn apaga_sem_seguir_links() {
        let root = fixture("delete");
        let outside = root.join("fora");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("precioso.txt"), b"nao apagar").unwrap();
        let nm = root.join("proj").join("node_modules");
        fs::create_dir_all(nm.join("pkg")).unwrap();
        fs::write(nm.join("pkg").join("index.js"), vec![7u8; 4000]).unwrap();
        // Somente leitura.
        let ro = nm.join("pkg").join("ro.txt");
        fs::write(&ro, vec![1u8; 1000]).unwrap();
        let mut perm = fs::metadata(&ro).unwrap().permissions();
        perm.set_readonly(true);
        fs::set_permissions(&ro, perm).unwrap();
        // Caminho longo (> 260).
        let mut deep = nm.clone();
        for i in 0..12 {
            deep = deep.join(format!("pasta-bem-comprida-numero-{i:02}"));
        }
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("fundo.txt"), vec![2u8; 500]).unwrap();
        assert!(deep.to_string_lossy().len() > 300);
        // Junction para fora (como o pnpm faz).
        let st = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(nm.join("link")).arg(&outside).output().unwrap();
        assert!(st.status.success());
        // Hardlink para um arquivo de fora.
        fs::hard_link(outside.join("precioso.txt"), nm.join("hard.txt")).unwrap();

        let dry = delete(&nm, true).unwrap();
        assert_eq!(dry.freed, 4000 + 1000 + 500 + 10);
        assert!(nm.exists(), "simulação não apaga");

        let out = delete(&nm, false).unwrap();
        assert_eq!(out.failed, 0);
        assert_eq!(out.freed, 4000 + 1000 + 500 + 10);
        assert!(!nm.exists());
        assert_eq!(fs::read(outside.join("precioso.txt")).unwrap(), b"nao apagar");
        assert!(root.join("proj").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn conteudo_com_idade() {
        let root = fixture("contents");
        fs::write(root.join("novo.tmp"), b"x").unwrap();
        // Idade mínima enorme: nada é velho o bastante.
        let o = delete_contents(&root, 3600, false);
        assert_eq!(o.removed, 0);
        assert!(root.join("novo.tmp").exists());
        let o = delete_contents(&root, 0, false);
        assert_eq!(o.removed, 1);
        let _ = fs::remove_dir_all(&root);
    }
}
