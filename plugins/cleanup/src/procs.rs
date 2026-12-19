//! Processos rodando e a pasta atual de cada um (para não apagar o `node_modules` de um
//! projeto com algo rodando dentro). A leitura do PEB vem de `plugins/dev/src/ports.rs`.

use windows::Wdk::System::Threading::{NtQueryInformationProcess, PROCESSINFOCLASS};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    IsWow64Process, OpenProcess, PROCESS_BASIC_INFORMATION, PROCESS_QUERY_INFORMATION, PROCESS_VM_READ,
};

pub struct Proc {
    pub pid: u32,
    /// Nome sem ".exe", minúsculas.
    pub exe: String,
}

struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

pub fn list() -> Vec<Proc> {
    let mut out = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
        let snap = Handle(snap);
        let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(snap.0, &mut entry).is_ok();
        while ok {
            let n = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..n]).to_lowercase();
            let exe = name.strip_suffix(".exe").unwrap_or(&name).to_string();
            out.push(Proc { pid: entry.th32ProcessID, exe });
            ok = Process32NextW(snap.0, &mut entry).is_ok();
        }
    }
    out
}

/// Pasta atual do processo, lida no PEB (só processos de 64 bits que dá para ler).
pub fn current_dir(pid: u32) -> Option<String> {
    unsafe {
        let h = Handle(OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, false, pid).ok()?);
        let mut wow = windows::core::BOOL(0);
        if IsWow64Process(h.0, &mut wow).is_ok() && wow.as_bool() {
            return None;
        }
        let mut pbi = PROCESS_BASIC_INFORMATION::default();
        let mut ret = 0u32;
        let status = NtQueryInformationProcess(
            h.0,
            PROCESSINFOCLASS(0),
            &mut pbi as *mut _ as _,
            std::mem::size_of::<PROCESS_BASIC_INFORMATION>() as u32,
            &mut ret,
        );
        if status.is_err() || pbi.PebBaseAddress.is_null() {
            return None;
        }
        let read = |addr: u64, out: *mut core::ffi::c_void, size: usize| -> bool {
            ReadProcessMemory(h.0, addr as _, out, size, None).is_ok()
        };
        // PEB+0x20 = ProcessParameters; +0x38 = CurrentDirectory.DosPath (UNICODE_STRING).
        let mut params = 0u64;
        if !read(pbi.PebBaseAddress as u64 + 0x20, &mut params as *mut _ as _, 8) || params == 0 {
            return None;
        }
        let mut us = [0u8; 16];
        if !read(params + 0x38, us.as_mut_ptr() as _, 16) {
            return None;
        }
        let len = u16::from_le_bytes([us[0], us[1]]) as usize;
        let buffer = u64::from_le_bytes(us[8..16].try_into().ok()?);
        if len == 0 || len > 4096 || buffer == 0 {
            return None;
        }
        let mut text = vec![0u16; len / 2];
        if !read(buffer, text.as_mut_ptr() as _, len) {
            return None;
        }
        Some(String::from_utf16_lossy(&text).trim_end_matches('\\').to_string())
    }
}

/// Pastas atuais de todos os processos que dá para ler (minúsculas, sem barra no fim).
pub fn all_cwds() -> Vec<String> {
    list()
        .into_iter()
        .filter(|p| p.pid > 4)
        .filter_map(|p| current_dir(p.pid))
        .map(|c| c.to_lowercase())
        .filter(|c| c.len() > 3)
        .collect()
}

/// Algum processo está com a pasta atual em `dir` ou dentro dela?
pub fn in_use(dir: &str, cwds: &[String]) -> bool {
    let d = dir.trim_end_matches('\\').to_lowercase();
    cwds.iter().any(|c| *c == d || (c.starts_with(&d) && c.as_bytes().get(d.len()) == Some(&b'\\')))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pasta_em_uso() {
        let cwds = vec![r"c:\proj\app".to_string(), r"c:\outra".to_string()];
        assert!(in_use(r"C:\Proj\App", &cwds));
        assert!(in_use(r"C:\Proj", &cwds));
        assert!(!in_use(r"C:\Pro", &cwds));
        assert!(!in_use(r"C:\proj\app2", &cwds));
    }

    #[test]
    fn le_a_propria_pasta() {
        let me = std::process::id();
        let cwd = std::env::current_dir().unwrap().to_string_lossy().trim_end_matches('\\').to_lowercase();
        assert_eq!(current_dir(me).map(|c| c.to_lowercase()), Some(cwd));
    }
}
