//! Abre os links e programas de um hábito.

use windows::core::{w, HSTRING};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{
    BHID_EnumItems, IEnumShellItems, IShellItem, SHCreateItemFromParsingName, ShellExecuteW, SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use crate::model::{Link, LinkKind};

/// Abre um link (URL, pasta, .exe/.lnk ou `shell:AppsFolder\<id>`).
pub fn open(link: &Link) {
    let target = link.target.trim();
    if target.is_empty() {
        return;
    }
    let target = match link.kind {
        // "duolingo.com" sem esquema: o ShellExecute não sabe abrir.
        LinkKind::Url if !target.contains("://") && !target.starts_with("mailto:") => format!("https://{target}"),
        _ => target.to_string(),
    };
    island_sdk::allow_foreground();
    unsafe {
        ShellExecuteW(None, w!("open"), &HSTRING::from(target), None, None, SW_SHOWNORMAL);
    }
}

/// Apps do menu Iniciar (`shell:AppsFolder`, como na paleta da ilha): (nome, alvo para abrir).
pub fn start_menu_apps() -> Vec<(String, String)> {
    unsafe fn list() -> windows::core::Result<Vec<(String, String)>> {
        let folder: IShellItem = SHCreateItemFromParsingName(w!("shell:AppsFolder"), None)?;
        let items: IEnumShellItems = folder.BindToHandler(None, &BHID_EnumItems)?;
        let mut out = Vec::new();
        loop {
            let mut batch = [None];
            let mut fetched = 0u32;
            if items.Next(&mut batch, Some(&mut fetched)).is_err() || fetched == 0 {
                break;
            }
            let Some(item) = batch[0].take() else { break };
            let get = |kind| {
                item.GetDisplayName(kind).ok().map(|p| {
                    let s = p.to_string().unwrap_or_default();
                    CoTaskMemFree(Some(p.0 as _));
                    s
                })
            };
            let (Some(name), Some(parsing)) = (get(SIGDN_NORMALDISPLAY), get(SIGDN_PARENTRELATIVEPARSING)) else { continue };
            let lower = format!("{} {}", name.to_lowercase(), parsing.to_lowercase());
            // Desinstaladores, leia-me e páginas de ajuda só poluem a lista.
            if ["uninstall", "desinstalar", "readme", ".url", ".chm", ".txt", ".html"].iter().any(|k| lower.contains(k)) {
                continue;
            }
            out.push((name, format!("shell:AppsFolder\\{parsing}")));
        }
        out.sort_by_key(|a| a.0.to_lowercase());
        out.dedup();
        Ok(out)
    }
    unsafe { list().unwrap_or_default() }
}

pub fn open_all(links: &[Link]) {
    for l in links {
        open(l);
    }
}
