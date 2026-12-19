//! Verificação de uma unidade inteira (sem administrador), como o WizTree mostra.
//!
//! Cada pasta é lida em lote com `GetFileInformationByHandleEx(FileFullDirectoryInfo)`, que
//! traz tamanho, tamanho alocado, atributos e data de todos os itens sem abrir arquivo por
//! arquivo. Várias threads dividem uma pilha de pastas.
//!
//! Só as **pastas** ficam na memória (com os totais dos arquivos de cada uma). Os arquivos
//! viram o resumo por extensão e a lista dos maiores. Os de uma pasta são relidos quando a
//! linha "[N arquivos]" é aberta na janela. Pontos de reparse (junctions como `Application
//! Data`, links simbólicos) não são seguidos. Hardlinks contam uma vez por nome.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, GetFileInformationByHandleEx, FileFullDirectoryInfo, FILE_FLAG_BACKUP_SEMANTICS, FILE_FULL_DIR_INFO,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};

use crate::util;

pub const NONE: u32 = u32::MAX;
const FILE_LIST_DIRECTORY: u32 = 1;
const ATTR_DIRECTORY: u32 = 0x10;
const ATTR_REPARSE: u32 = 0x400;
/// Quantos maiores arquivos guardar.
pub const TOP_FILES: usize = 1000;

pub const F_DENIED: u8 = 1;
pub const F_DELETED: u8 = 2;

/// Uma pasta. Os filhos de uma pasta ficam em índices contíguos (`child_start..+child_count`),
/// porque são acrescentados juntos quando ela é lida.
#[derive(Clone, Default, Debug)]
pub struct Dir {
    pub parent: u32,
    pub name_off: u32,
    pub name_len: u16,
    pub flags: u8,
    /// Arquivos diretamente nesta pasta.
    pub own_size: u64,
    pub own_alloc: u64,
    pub own_files: u32,
    pub own_mtime: u32,
    pub child_start: u32,
    pub child_count: u32,
    // Totais da subárvore (recalculados por `Tree::totals`).
    pub size: u64,
    pub alloc: u64,
    pub files: u32,
    pub dirs: u32,
    pub mtime: u32,
}

impl Dir {
    pub fn is(&self, flag: u8) -> bool {
        self.flags & flag != 0
    }
}

#[derive(Clone, Default, Debug, PartialEq)]
pub struct ExtStat {
    /// Minúsculas, sem o ponto ("" = sem extensão).
    pub ext: String,
    pub size: u64,
    pub alloc: u64,
    pub count: u32,
}

#[derive(Clone, Default, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct BigFile {
    pub size: u64,
    pub alloc: u64,
    pub dir: u32,
    pub mtime: u32,
    pub name: String,
}

/// Resultado de uma verificação.
#[derive(Default)]
pub struct Tree {
    /// "C:\".
    pub root_path: String,
    pub dirs: Vec<Dir>,
    pub names: String,
    pub exts: Vec<ExtStat>,
    pub top: Vec<BigFile>,
    pub denied: u32,
    pub scanned_at: u64,
    pub took_ms: u64,
}

impl Tree {
    pub fn name(&self, i: u32) -> &str {
        let d = &self.dirs[i as usize];
        &self.names[d.name_off as usize..d.name_off as usize + d.name_len as usize]
    }

    pub fn path(&self, mut i: u32) -> String {
        let mut parts = Vec::new();
        while i != NONE {
            parts.push(self.name(i));
            i = self.dirs[i as usize].parent;
        }
        let mut out = String::new();
        for p in parts.iter().rev() {
            out = if out.is_empty() { p.to_string() } else { util::join(&out, p) };
        }
        out
    }

    pub fn children(&self, i: u32) -> impl Iterator<Item = u32> + '_ {
        let d = &self.dirs[i as usize];
        (d.child_start..d.child_start + d.child_count).filter(|&c| !self.dirs[c as usize].is(F_DELETED))
    }

    /// Recalcula os totais de cada subárvore a partir dos próprios arquivos (filhos sempre
    /// têm índice maior que o pai).
    pub fn totals(&mut self) {
        for d in &mut self.dirs {
            if d.is(F_DELETED) {
                d.size = 0;
                d.alloc = 0;
                d.files = 0;
                d.dirs = 0;
                d.mtime = 0;
            } else {
                d.size = d.own_size;
                d.alloc = d.own_alloc;
                d.files = d.own_files;
                d.dirs = 0;
                d.mtime = d.own_mtime;
            }
        }
        for i in (1..self.dirs.len()).rev() {
            let c = self.dirs[i].clone();
            if c.is(F_DELETED) || c.parent == NONE {
                continue;
            }
            let p = &mut self.dirs[c.parent as usize];
            p.size += c.size;
            p.alloc += c.alloc;
            p.files += c.files;
            p.dirs += 1 + c.dirs;
            p.mtime = p.mtime.max(c.mtime);
        }
    }

    /// Tira uma pasta da árvore (depois de excluída) e desconta dos ancestrais.
    pub fn remove_dir(&mut self, i: u32) {
        let d = self.dirs[i as usize].clone();
        self.dirs[i as usize].flags |= F_DELETED;
        let mut p = d.parent;
        while p != NONE {
            let a = &mut self.dirs[p as usize];
            a.size = a.size.saturating_sub(d.size);
            a.alloc = a.alloc.saturating_sub(d.alloc);
            a.files = a.files.saturating_sub(d.files);
            a.dirs = a.dirs.saturating_sub(1 + d.dirs);
            p = a.parent;
        }
        let top = std::mem::take(&mut self.top);
        self.top = top.into_iter().filter(|f| !self.is_inside(f.dir, i)).collect();
    }

    /// Desconta um arquivo excluído da pasta e dos ancestrais.
    pub fn remove_file(&mut self, dir: u32, size: u64, alloc: u64) {
        let o = &mut self.dirs[dir as usize];
        o.own_size = o.own_size.saturating_sub(size);
        o.own_alloc = o.own_alloc.saturating_sub(alloc);
        o.own_files = o.own_files.saturating_sub(1);
        let mut p = dir;
        while p != NONE {
            let a = &mut self.dirs[p as usize];
            a.size = a.size.saturating_sub(size);
            a.alloc = a.alloc.saturating_sub(alloc);
            a.files = a.files.saturating_sub(1);
            p = a.parent;
        }
    }

    /// `i` é `ancestor` ou está dentro dele.
    pub fn is_inside(&self, mut i: u32, ancestor: u32) -> bool {
        while i != NONE {
            if i == ancestor {
                return true;
            }
            i = self.dirs[i as usize].parent;
        }
        false
    }

    /// Pastas que parecem artefatos de build (`node_modules`, `target`...) fora das pastas
    /// de sistema e de apps: (caminho, alocado). A validação (arquivo-marcador ao lado,
    /// projeto parado) fica para a limpeza.
    pub fn artifacts(&self) -> Vec<(String, u64)> {
        let mut out = Vec::new();
        if self.dirs.is_empty() {
            return out;
        }
        let mut stack = vec![(0u32, 0usize)];
        while let Some((i, depth)) = stack.pop() {
            for c in self.children(i) {
                let name = self.name(c);
                if crate::clean::projects::is_artifact_name(name) {
                    let d = &self.dirs[c as usize];
                    if d.alloc > 0 {
                        out.push((self.path(c), d.alloc));
                    }
                    continue;
                }
                if crate::clean::projects::skip_dir(name, depth + 1) {
                    continue;
                }
                stack.push((c, depth + 1));
            }
        }
        out
    }
}

// --- Varredura --------------------------------------------------------------------------------

/// Andamento, lido pela janela enquanto a verificação roda.
#[derive(Default)]
pub struct Progress {
    pub files: AtomicU64,
    pub dirs: AtomicU32,
    pub alloc: AtomicU64,
    pub current: Mutex<String>,
    pub cancel: AtomicBool,
}

struct Work {
    index: u32,
    path: String,
}

struct Shared {
    dirs: Vec<Dir>,
    names: String,
    stack: Vec<Work>,
    active: usize,
    denied: u32,
}

#[derive(Default)]
struct Local {
    exts: HashMap<Box<str>, ExtStat>,
    top: BinaryHeap<Reverse<BigFile>>,
    ext_buf: String,
}

impl Local {
    fn file(&mut self, name: &[u16], size: u64, alloc: u64, mtime: u32, dir: u32) {
        // Extensão em minúsculas (sem alocar para o caso comum).
        self.ext_buf.clear();
        if let Some(dot) = name.iter().rposition(|&c| c == '.' as u16) {
            let ext = &name[dot + 1..];
            if ext.len() <= 16 && dot > 0 {
                for ch in char::decode_utf16(ext.iter().copied()) {
                    self.ext_buf.extend(ch.unwrap_or('?').to_lowercase());
                }
            }
        }
        match self.exts.get_mut(self.ext_buf.as_str()) {
            Some(e) => {
                e.size += size;
                e.alloc += alloc;
                e.count += 1;
            }
            None => {
                let ext = self.ext_buf.clone();
                self.exts.insert(ext.clone().into(), ExtStat { ext, size, alloc, count: 1 });
            }
        }
        let min = self.top.peek().map(|r| r.0.size);
        if self.top.len() < TOP_FILES || min.is_some_and(|m| size > m) {
            let file = BigFile { size, alloc, dir, mtime, name: String::from_utf16_lossy(name) };
            self.top.push(Reverse(file));
            if self.top.len() > TOP_FILES {
                self.top.pop();
            }
        }
    }
}

struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Uma entrada lida de uma pasta.
pub struct Entry {
    pub name: Vec<u16>,
    pub attrs: u32,
    pub size: u64,
    pub alloc: u64,
    pub mtime: u32,
}

impl Entry {
    pub fn is_dir(&self) -> bool {
        self.attrs & ATTR_DIRECTORY != 0
    }
    pub fn is_reparse(&self) -> bool {
        self.attrs & ATTR_REPARSE != 0
    }
    pub fn name(&self) -> String {
        String::from_utf16_lossy(&self.name)
    }
}

/// Lê uma pasta inteira (sem "." e ".."). `None` = sem acesso.
pub fn read_dir(path: &str, mut each: impl FnMut(Entry)) -> Option<()> {
    let mut p = util::long_path(path);
    if p.ends_with(':') {
        p.push('\\'); // "\\?\C:" precisa da barra
    }
    let w = util::wide(&p);
    let h = unsafe {
        CreateFileW(
            PCWSTR(w.as_ptr()),
            FILE_LIST_DIRECTORY,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
        .ok()?
    };
    let h = Handle(h);
    // Buffer alinhado a 8 bytes (as entradas têm i64).
    let mut buf = vec![0u64; 8 * 1024];
    loop {
        let ok = unsafe {
            GetFileInformationByHandleEx(h.0, FileFullDirectoryInfo, buf.as_mut_ptr() as _, (buf.len() * 8) as u32).is_ok()
        };
        if !ok {
            break;
        }
        let base = buf.as_ptr() as *const u8;
        let mut off = 0usize;
        loop {
            // SAFETY: o sistema preencheu entradas encadeadas por NextEntryOffset dentro do buffer.
            let info = unsafe { &*(base.add(off) as *const FILE_FULL_DIR_INFO) };
            let len = info.FileNameLength as usize / 2;
            let name = unsafe { std::slice::from_raw_parts(info.FileName.as_ptr(), len) };
            let dots = name == [b'.' as u16] || name == [b'.' as u16, b'.' as u16];
            if !dots {
                each(Entry {
                    name: name.to_vec(),
                    attrs: info.FileAttributes,
                    size: info.EndOfFile.max(0) as u64,
                    alloc: info.AllocationSize.max(0) as u64,
                    mtime: util::filetime_to_unix(info.LastWriteTime) as u32,
                });
            }
            if info.NextEntryOffset == 0 {
                break;
            }
            off += info.NextEntryOffset as usize;
        }
    }
    Some(())
}

/// Verifica `root` ("C:\") com `threads` threads. Devolve `None` se foi cancelada.
pub fn scan(root: &str, threads: usize, progress: &Progress) -> Option<Tree> {
    let started = Instant::now();
    let mut names = String::new();
    names.push_str(root);
    let root_dir = Dir { parent: NONE, name_off: 0, name_len: root.len() as u16, ..Default::default() };
    let shared = Arc::new((
        Mutex::new(Shared {
            dirs: vec![root_dir],
            names,
            stack: vec![Work { index: 0, path: root.to_string() }],
            active: 0,
            denied: 0,
        }),
        Condvar::new(),
    ));
    let locals: Vec<Local> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..threads.max(1))
            .map(|t| {
                let shared = shared.clone();
                s.spawn(move || worker(t, &shared, progress))
            })
            .collect();
        handles.into_iter().filter_map(|h| h.join().ok()).collect()
    });
    if progress.cancel.load(Ordering::Relaxed) {
        return None;
    }
    let shared = Arc::try_unwrap(shared).ok()?.0.into_inner().ok()?;
    // Junta as extensões e os maiores arquivos das threads.
    let mut exts: HashMap<Box<str>, ExtStat> = HashMap::new();
    let mut top: Vec<BigFile> = Vec::new();
    for local in locals {
        for (k, v) in local.exts {
            let e = exts.entry(k).or_insert_with(|| ExtStat { ext: v.ext.clone(), ..Default::default() });
            e.size += v.size;
            e.alloc += v.alloc;
            e.count += v.count;
        }
        top.extend(local.top.into_iter().map(|r| r.0));
    }
    top.sort_by(|a, b| b.size.cmp(&a.size));
    top.truncate(TOP_FILES);
    let mut exts: Vec<ExtStat> = exts.into_values().collect();
    exts.sort_by(|a, b| b.alloc.cmp(&a.alloc).then(b.size.cmp(&a.size)));
    let mut tree = Tree {
        root_path: root.to_string(),
        dirs: shared.dirs,
        names: shared.names,
        exts,
        top,
        denied: shared.denied,
        scanned_at: util::now_unix(),
        took_ms: started.elapsed().as_millis() as u64,
    };
    tree.dirs.shrink_to_fit();
    tree.names.shrink_to_fit();
    tree.totals();
    Some(tree)
}

fn worker(thread: usize, shared: &(Mutex<Shared>, Condvar), progress: &Progress) -> Local {
    let (lock, cv) = shared;
    let mut local = Local::default();
    let mut subdirs: Vec<(Vec<u16>, u32)> = Vec::new();
    let mut listed = 0u32;
    loop {
        // Pega a próxima pasta (ou termina quando não há mais nada e ninguém está lendo).
        let work = {
            let mut g = lock.lock().unwrap();
            loop {
                if progress.cancel.load(Ordering::Relaxed) {
                    g.stack.clear();
                }
                if let Some(w) = g.stack.pop() {
                    g.active += 1;
                    break Some(w);
                }
                if g.active == 0 {
                    cv.notify_all();
                    break None;
                }
                g = cv.wait(g).unwrap();
            }
        };
        let Some(work) = work else { return local };
        listed += 1;
        if thread == 0 && listed % 32 == 1 {
            if let Ok(mut c) = progress.current.try_lock() {
                c.clear();
                c.push_str(&work.path);
            }
        }
        let (mut size, mut alloc, mut files, mut mtime) = (0u64, 0u64, 0u32, 0u32);
        subdirs.clear();
        let ok = read_dir(&work.path, |e| {
            if e.is_dir() {
                if !e.is_reparse() {
                    subdirs.push((e.name, e.mtime));
                }
            } else {
                size += e.size;
                alloc += e.alloc;
                files += 1;
                mtime = mtime.max(e.mtime);
                local.file(&e.name, e.size, e.alloc, e.mtime, work.index);
            }
        })
        .is_some();
        progress.files.fetch_add(files as u64, Ordering::Relaxed);
        progress.alloc.fetch_add(alloc, Ordering::Relaxed);
        progress.dirs.fetch_add(subdirs.len() as u32, Ordering::Relaxed);
        let mut g = lock.lock().unwrap();
        let g = &mut *g;
        let start = g.dirs.len() as u32;
        {
            let d = &mut g.dirs[work.index as usize];
            d.own_size = size;
            d.own_alloc = alloc;
            d.own_files = files;
            d.own_mtime = d.own_mtime.max(mtime);
            d.child_start = start;
            d.child_count = subdirs.len() as u32;
            if !ok {
                d.flags |= F_DENIED;
            }
        }
        if !ok {
            g.denied += 1;
        }
        for (name, dmtime) in subdirs.drain(..) {
            let name = String::from_utf16_lossy(&name);
            let index = g.dirs.len() as u32;
            let name_off = g.names.len() as u32;
            g.names.push_str(&name);
            g.dirs.push(Dir {
                parent: work.index,
                name_off,
                name_len: name.len().min(u16::MAX as usize) as u16,
                own_mtime: dmtime,
                ..Default::default()
            });
            g.stack.push(Work { index, path: util::join(&work.path, &name) });
        }
        g.active -= 1;
        cv.notify_all();
    }
}

/// Arquivos de uma pasta (para a linha "[N arquivos]" aberta na janela), maiores primeiro.
pub fn files_of(path: &str) -> Vec<Entry> {
    let mut out = Vec::new();
    let _ = read_dir(path, |e| {
        if !e.is_dir() {
            out.push(e);
        }
    });
    out.sort_by(|a, b| b.alloc.cmp(&a.alloc).then(b.size.cmp(&a.size)));
    out
}

pub fn default_threads() -> usize {
    std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(2, 8)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    pub fn fixture(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("island-cleanup-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn verifica_uma_arvore() {
        let root = fixture("scan");
        fs::create_dir_all(root.join("a/b")).unwrap();
        fs::create_dir_all(root.join("c")).unwrap();
        fs::write(root.join("raiz.txt"), vec![0u8; 100]).unwrap();
        fs::write(root.join("a/x.JS"), vec![0u8; 5000]).unwrap();
        fs::write(root.join("a/b/y.js"), vec![0u8; 3000]).unwrap();
        fs::write(root.join("a/b/semext"), vec![0u8; 10]).unwrap();
        // Junction para "a": não pode ser seguida (senão "a" contaria duas vezes).
        let link = root.join("link");
        let st = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&link)
            .arg(root.join("a"))
            .output()
            .unwrap();
        assert!(st.status.success(), "mklink /J falhou");
        let p = Progress::default();
        let t = scan(&root.to_string_lossy(), 3, &p).unwrap();
        let r = &t.dirs[0];
        assert_eq!(r.size, 100 + 5000 + 3000 + 10);
        assert_eq!(r.files, 4);
        assert_eq!(r.dirs, 3, "a, a/b, c (a junction não conta)");
        let a = t.children(0).find(|&c| t.name(c) == "a").unwrap();
        assert_eq!(t.dirs[a as usize].size, 8010);
        assert_eq!(t.path(a), format!("{}\\a", root.to_string_lossy()));
        let js = t.exts.iter().find(|e| e.ext == "js").unwrap();
        assert_eq!((js.size, js.count), (8000, 2));
        assert!(t.exts.iter().any(|e| e.ext.is_empty() && e.count == 1));
        assert_eq!(t.top[0].name, "x.JS");
        // Excluir "a" desconta dos ancestrais.
        let mut t = t;
        t.remove_dir(a);
        assert_eq!(t.dirs[0].size, 100);
        assert_eq!(t.dirs[0].dirs, 1);
        t.totals();
        assert_eq!(t.dirs[0].size, 100);
        assert!(t.top.iter().all(|f| f.name == "raiz.txt"));
        let _ = fs::remove_dir(&link);
        let _ = fs::remove_dir_all(&root);
    }
}

/// Verificação real do C:\ (só leitura): `cargo test -p island-cleanup --release -- --ignored --nocapture`.
#[cfg(test)]
mod real {
    use super::*;

    fn private_mb() -> u64 {
        use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
        use windows::Win32::System::Threading::GetCurrentProcess;
        let mut c = PROCESS_MEMORY_COUNTERS_EX::default();
        unsafe {
            let _ = GetProcessMemoryInfo(GetCurrentProcess(), &mut c as *mut _ as _, std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32);
        }
        c.PrivateUsage as u64 / (1024 * 1024)
    }

    #[test]
    #[ignore]
    fn verifica_o_c() {
        let p = Progress::default();
        let threads = std::env::var("SCAN_THREADS").ok().and_then(|s| s.parse().ok()).unwrap_or(default_threads());
        let t = scan("C:\\", threads, &p).unwrap();
        println!("threads: {threads}");
        let r = &t.dirs[0];
        println!(
            "{} pastas, {} arquivos, {} ({} alocado) em {:.1} s; sem acesso: {}; memória privada: {} MB",
            r.dirs,
            r.files,
            crate::util::size(r.size),
            crate::util::size(r.alloc),
            t.took_ms as f64 / 1000.0,
            t.denied,
            private_mb()
        );
        let mut kids: Vec<u32> = t.children(0).collect();
        kids.sort_by_key(|&c| std::cmp::Reverse(t.dirs[c as usize].alloc));
        for c in kids.iter().take(10) {
            println!("  {:>10}  {}", crate::util::size(t.dirs[*c as usize].alloc), t.name(*c));
        }
        for e in t.exts.iter().take(5) {
            println!("  .{:<8} {:>10} {} arquivos", e.ext, crate::util::size(e.alloc), e.count);
        }
        let started = Instant::now();
        let file = std::env::temp_dir().join("island-cleanup-real.bin");
        crate::cache::save(&t, &file).unwrap();
        let saved = started.elapsed();
        let started = Instant::now();
        let back = crate::cache::load(&file).unwrap();
        println!(
            "cache: {} gravado em {:?}, lido em {:?}; artefatos: {}",
            crate::util::size(std::fs::metadata(&file).unwrap().len()),
            saved,
            started.elapsed(),
            back.artifacts().len()
        );
        let _ = std::fs::remove_file(&file);
    }
}
