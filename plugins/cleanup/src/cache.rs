//! Cache binário da última verificação de cada unidade (`cache\cleanup\C.bin`), para a janela
//! abrir na hora. Guarda só o que não dá para recalcular (os totais saem de `Tree::totals`).
//! Também grava a lista pequena de artefatos (`C.artifacts.txt`) que a limpeza usa sem
//! precisar carregar a árvore.

use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use crate::scan::{BigFile, Dir, ExtStat, Tree};

const MAGIC: &[u8; 8] = b"ICLEAN02";

pub fn dir(data_dir: &Path) -> PathBuf {
    data_dir.join("cache").join("cleanup")
}

pub fn tree_file(data_dir: &Path, drive: char) -> PathBuf {
    dir(data_dir).join(format!("{drive}.bin"))
}

pub fn artifacts_file(data_dir: &Path, drive: char) -> PathBuf {
    dir(data_dir).join(format!("{drive}.artifacts.txt"))
}

struct W<T: Write>(T);
impl<T: Write> W<T> {
    fn u8(&mut self, v: u8) -> std::io::Result<()> {
        self.0.write_all(&[v])
    }
    fn u16(&mut self, v: u16) -> std::io::Result<()> {
        self.0.write_all(&v.to_le_bytes())
    }
    fn u32(&mut self, v: u32) -> std::io::Result<()> {
        self.0.write_all(&v.to_le_bytes())
    }
    fn u64(&mut self, v: u64) -> std::io::Result<()> {
        self.0.write_all(&v.to_le_bytes())
    }
    fn str(&mut self, s: &str) -> std::io::Result<()> {
        self.u32(s.len() as u32)?;
        self.0.write_all(s.as_bytes())
    }
}

struct R<T: Read>(T);
impl<T: Read> R<T> {
    fn bytes<const N: usize>(&mut self) -> std::io::Result<[u8; N]> {
        let mut b = [0u8; N];
        self.0.read_exact(&mut b)?;
        Ok(b)
    }
    fn u8(&mut self) -> std::io::Result<u8> {
        Ok(self.bytes::<1>()?[0])
    }
    fn u16(&mut self) -> std::io::Result<u16> {
        Ok(u16::from_le_bytes(self.bytes()?))
    }
    fn u32(&mut self) -> std::io::Result<u32> {
        Ok(u32::from_le_bytes(self.bytes()?))
    }
    fn u64(&mut self) -> std::io::Result<u64> {
        Ok(u64::from_le_bytes(self.bytes()?))
    }
    fn str(&mut self) -> std::io::Result<String> {
        let n = self.u32()? as usize;
        if n > 512 * 1024 * 1024 {
            return Err(bad());
        }
        let mut v = vec![0u8; n];
        self.0.read_exact(&mut v)?;
        String::from_utf8(v).map_err(|_| bad())
    }
}

fn bad() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, "cache inválido")
}

pub fn save(tree: &Tree, path: &Path) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("tmp");
    {
        let mut w = W(BufWriter::with_capacity(1 << 20, File::create(&tmp)?));
        w.0.write_all(MAGIC)?;
        w.str(&tree.root_path)?;
        w.u64(tree.scanned_at)?;
        w.u64(tree.took_ms)?;
        w.u32(tree.denied)?;
        w.str(&tree.names)?;
        w.u32(tree.dirs.len() as u32)?;
        for d in &tree.dirs {
            w.u32(d.parent)?;
            w.u32(d.name_off)?;
            w.u16(d.name_len)?;
            w.u8(d.flags)?;
            w.u64(d.own_size)?;
            w.u64(d.own_alloc)?;
            w.u32(d.own_files)?;
            w.u32(d.own_mtime)?;
            w.u32(d.child_start)?;
            w.u32(d.child_count)?;
        }
        w.u32(tree.exts.len() as u32)?;
        for e in &tree.exts {
            w.str(&e.ext)?;
            w.u64(e.size)?;
            w.u64(e.alloc)?;
            w.u32(e.count)?;
        }
        w.u32(tree.top.len() as u32)?;
        for f in &tree.top {
            w.str(&f.name)?;
            w.u64(f.size)?;
            w.u64(f.alloc)?;
            w.u32(f.dir)?;
            w.u32(f.mtime)?;
        }
        w.0.flush()?;
    }
    std::fs::rename(&tmp, path)
}

pub fn load(path: &Path) -> std::io::Result<Tree> {
    let mut r = R(BufReader::with_capacity(1 << 20, File::open(path)?));
    if &r.bytes::<8>()? != MAGIC {
        return Err(bad());
    }
    let root_path = r.str()?;
    let scanned_at = r.u64()?;
    let took_ms = r.u64()?;
    let denied = r.u32()?;
    let names = r.str()?;
    let n = r.u32()? as usize;
    if n > 50_000_000 {
        return Err(bad());
    }
    let mut dirs = Vec::with_capacity(n);
    for _ in 0..n {
        let d = Dir {
            parent: r.u32()?,
            name_off: r.u32()?,
            name_len: r.u16()?,
            flags: r.u8()?,
            own_size: r.u64()?,
            own_alloc: r.u64()?,
            own_files: r.u32()?,
            own_mtime: r.u32()?,
            child_start: r.u32()?,
            child_count: r.u32()?,
            ..Default::default()
        };
        let end = d.name_off as usize + d.name_len as usize;
        if end > names.len() || !names.is_char_boundary(d.name_off as usize) || !names.is_char_boundary(end) {
            return Err(bad());
        }
        if (d.child_start as u64 + d.child_count as u64) > n as u64 && d.child_count > 0 {
            return Err(bad());
        }
        dirs.push(d);
    }
    // Pais sempre antes dos filhos (o cálculo dos totais depende disso).
    if dirs.iter().enumerate().any(|(i, d)| i > 0 && d.parent as usize >= i) {
        return Err(bad());
    }
    let mut exts = Vec::new();
    for _ in 0..r.u32()? {
        exts.push(ExtStat { ext: r.str()?, size: r.u64()?, alloc: r.u64()?, count: r.u32()? });
    }
    let mut top = Vec::new();
    for _ in 0..r.u32()? {
        let f = BigFile { name: r.str()?, size: r.u64()?, alloc: r.u64()?, dir: r.u32()?, mtime: r.u32()? };
        if f.dir as usize >= n {
            return Err(bad());
        }
        top.push(f);
    }
    let mut tree = Tree { root_path, dirs, names, exts, top, denied, scanned_at, took_ms };
    tree.totals();
    Ok(tree)
}

pub fn save_artifacts(list: &[(String, u64)], path: &Path) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let text: String = list.iter().map(|(p, s)| format!("{s}\t{p}\n")).collect();
    std::fs::write(path, text)
}

pub fn load_artifacts(path: &Path) -> Vec<(String, u64)> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let (s, p) = l.split_once('\t')?;
            Some((p.to_string(), s.parse().ok()?))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::{scan, tests::fixture, Progress};

    #[test]
    fn ida_e_volta() {
        let root = fixture("cache");
        std::fs::create_dir_all(root.join("p/node_modules/x")).unwrap();
        std::fs::write(root.join("p/node_modules/x/i.js"), vec![1u8; 2000]).unwrap();
        std::fs::write(root.join("p/ação.txt"), vec![1u8; 30]).unwrap();
        let t = scan(&root.to_string_lossy(), 2, &Progress::default()).unwrap();
        let file = root.join("t.bin");
        save(&t, &file).unwrap();
        let back = load(&file).unwrap();
        assert_eq!(back.dirs.len(), t.dirs.len());
        assert_eq!(back.dirs[0].size, t.dirs[0].size);
        assert_eq!(back.names, t.names);
        assert_eq!(back.exts, t.exts);
        assert_eq!(back.top, t.top);
        assert_eq!(back.scanned_at, t.scanned_at);
        let arts = back.artifacts();
        assert_eq!(arts.len(), 1);
        assert!(arts[0].0.ends_with(r"p\node_modules"));
        let af = root.join("a.txt");
        save_artifacts(&arts, &af).unwrap();
        assert_eq!(load_artifacts(&af), arts);
        // Arquivo corrompido não derruba nada.
        std::fs::write(&file, b"ICLEAN02lixo").unwrap();
        assert!(load(&file).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }
}
