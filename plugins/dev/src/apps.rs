//! Abrir o projeto no Explorer, VS Code, Cursor, Zed ou Terminal (como o plugin Favoritos:
//! no WSL, editores e terminal abrem dentro da distro), links e área de transferência.

use std::path::PathBuf;

use windows::core::HSTRING;
use windows::Win32::Foundation::{HANDLE, HGLOBAL};
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use crate::paths::Location;
use crate::shell;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum App {
    Explorer,
    VsCode,
    Cursor,
    Zed,
    Terminal,
}

impl App {
    pub fn parse(s: &str) -> Option<App> {
        Some(match s {
            "explorer" => App::Explorer,
            "vscode" => App::VsCode,
            "cursor" => App::Cursor,
            "zed" => App::Zed,
            "terminal" => App::Terminal,
            _ => return None,
        })
    }
    pub fn key(self) -> &'static str {
        match self {
            App::Explorer => "explorer",
            App::VsCode => "vscode",
            App::Cursor => "cursor",
            App::Zed => "zed",
            App::Terminal => "terminal",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            App::Explorer => "Explorer",
            App::VsCode => "VS Code",
            App::Cursor => "Cursor",
            App::Zed => "Zed",
            App::Terminal => "Terminal",
        }
    }
    pub fn glyph(self) -> &'static str {
        match self {
            App::Explorer => "EC50",
            App::VsCode | App::Cursor => "E943",
            App::Zed => "E70F",
            App::Terminal => "E756",
        }
    }
}

fn env_dir(name: &str) -> PathBuf {
    std::env::var_os(name).map(PathBuf::from).unwrap_or_default()
}

/// Executável do app (`None` se não estiver instalado).
pub fn app_exe(app: App) -> Option<PathBuf> {
    let local = env_dir("LOCALAPPDATA");
    let pf = env_dir("ProgramFiles");
    let candidates: Vec<PathBuf> = match app {
        App::Explorer => return Some(PathBuf::from("explorer.exe")),
        App::VsCode => vec![local.join(r"Programs\Microsoft VS Code\Code.exe"), pf.join(r"Microsoft VS Code\Code.exe")],
        App::Cursor => vec![local.join(r"Programs\cursor\Cursor.exe"), pf.join(r"Cursor\Cursor.exe")],
        App::Zed => vec![local.join(r"Programs\Zed\bin\zed.exe"), pf.join(r"Zed\bin\zed.exe")],
        App::Terminal => vec![local.join(r"Microsoft\WindowsApps\wt.exe")],
    };
    candidates.into_iter().find(|p| p.exists())
}

pub fn open(app: App, location: &Location) -> Result<(), String> {
    let exe = app_exe(app).ok_or_else(|| format!("{} não está instalado.", app.label()))?;
    let args: Vec<String> = match (app, location) {
        (App::Explorer, loc) => vec![loc.windows_path()],
        (App::VsCode | App::Cursor, Location::Windows(p)) => vec![p.clone()],
        (App::VsCode | App::Cursor, Location::Wsl { distro, path }) => {
            vec!["--folder-uri".into(), format!("vscode-remote://wsl+{distro}{path}")]
        }
        (App::Zed, Location::Windows(p)) => vec![p.clone()],
        (App::Zed, Location::Wsl { distro, path }) => vec!["--wsl".into(), distro.clone(), path.clone()],
        (App::Terminal, Location::Windows(p)) => vec!["-w".into(), "0".into(), "nt".into(), "-d".into(), p.clone()],
        (App::Terminal, Location::Wsl { distro, path }) => {
            ["-w", "0", "nt", "wsl.exe", "-d", distro, "--cd", path].iter().map(|s| s.to_string()).collect()
        }
    };
    shell::spawn(&exe.to_string_lossy(), &args)
}

pub fn open_url(url: &str) {
    unsafe {
        ShellExecuteW(None, &HSTRING::from("open"), &HSTRING::from(url), None, None, SW_SHOWNORMAL);
    }
}

pub fn copy(text: &str) -> bool {
    let bytes: Vec<u8> = text.encode_utf16().chain(Some(0)).flat_map(u16::to_le_bytes).collect();
    unsafe {
        for _ in 0..5 {
            if OpenClipboard(None).is_ok() {
                let ok = (|| {
                    EmptyClipboard().ok()?;
                    let global: HGLOBAL = GlobalAlloc(GMEM_MOVEABLE, bytes.len()).ok()?;
                    let ptr = GlobalLock(global) as *mut u8;
                    if ptr.is_null() {
                        return None;
                    }
                    std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
                    let _ = GlobalUnlock(global);
                    SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(global.0))).ok()?;
                    Some(())
                })()
                .is_some();
                let _ = CloseClipboard();
                return ok;
            }
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        false
    }
}
