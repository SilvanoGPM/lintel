//! "Ir para o player": traz para a frente a janela de onde a mídia está tocando.
//!
//! O Windows diz só qual app é a fonte (AppUserModelId), não a janela nem a aba. Por isso:
//! 1. Janela do app (ou qualquer janela) com o título da mídia no título: é ela (no
//!    navegador, isso significa que a aba já é a ativa daquela janela).
//! 2. Navegador com a mídia numa aba de fundo: procura a aba pelo nome via UI Automation (só
//!    na barra de abas, sem descer no conteúdo das páginas) e a seleciona.
//! 3. Senão, a janela principal do app; e, para apps da Store, ativa pelo AppUserModelId.

use windows::core::{BOOL, HSTRING, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationInvokePattern,
    IUIAutomationLegacyIAccessiblePattern, IUIAutomationSelectionItemPattern, UIA_DocumentControlTypeId,
    UIA_InvokePatternId, UIA_LegacyIAccessiblePatternId, UIA_SelectionItemPatternId, UIA_TabItemControlTypeId,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindow, GetWindowLongW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
    SetForegroundWindow, ShowWindow, GWL_EXSTYLE, GW_OWNER, SW_RESTORE, SW_SHOWNORMAL, WS_EX_TOOLWINDOW,
};

struct Win {
    hwnd: HWND,
    title: String,
    exe: String,
}

/// Janelas de app visíveis (as que aparecem no Alt+Tab), na ordem Z (a mais à frente primeiro).
fn app_windows() -> Vec<Win> {
    unsafe extern "system" fn collect(hwnd: HWND, out: LPARAM) -> BOOL {
        let out = &mut *(out.0 as *mut Vec<HWND>);
        out.push(hwnd);
        BOOL(1)
    }
    let mut all: Vec<HWND> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(collect), LPARAM(&mut all as *mut _ as isize));
    }
    all.into_iter()
        .filter_map(|hwnd| unsafe {
            if !IsWindowVisible(hwnd).as_bool() || GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.is_invalid()) {
                return None;
            }
            if GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0 {
                return None;
            }
            let mut buf = [0u16; 512];
            let len = GetWindowTextW(hwnd, &mut buf).max(0) as usize;
            if len == 0 {
                return None;
            }
            let title = String::from_utf16_lossy(&buf[..len]);
            Some(Win { hwnd, title, exe: exe_stem(hwnd) })
        })
        .collect()
}

/// "brave" para uma janela do brave.exe.
fn exe_stem(hwnd: HWND) -> String {
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return String::new() };
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(process);
        if !ok {
            return String::new();
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        let file = path.rsplit('\\').next().unwrap_or(&path);
        file.trim_end_matches(".exe").trim_end_matches(".EXE").to_lowercase()
    }
}

/// Trecho do título usado para reconhecer a janela/aba (títulos de aba vêm com
/// " - YouTube", contadores "(3)" etc.; o começo do título da mídia basta).
fn title_key(title: &str) -> String {
    title.chars().take(32).collect::<String>().trim().to_lowercase()
}

fn bring(hwnd: HWND) {
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
    }
}

/// Procura, na barra de abas da janela, a aba cujo nome contém `key` e a seleciona.
fn select_tab(hwnd: HWND, key: &str) -> bool {
    find_tab(hwnd, |name| name.contains(key)).is_some_and(|tab| unsafe { activate(&tab) })
}

/// Primeira aba (TabItem) da janela cujo nome (minúsculo) satisfaz `matches`.
fn find_tab(hwnd: HWND, mut matches: impl FnMut(&str) -> bool) -> Option<IUIAutomationElement> {
    unsafe {
        let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()?;
        let (Ok(root), Ok(walker)) = (uia.ElementFromHandle(hwnd), uia.ControlViewWalker()) else { return None };
        // Busca em largura, sem entrar no conteúdo das páginas (Document) e com limite.
        let mut queue: std::collections::VecDeque<(IUIAutomationElement, u32)> = [(root, 0)].into();
        let mut visited = 0;
        while let Some((element, depth)) = queue.pop_front() {
            visited += 1;
            if visited > 4000 {
                break;
            }
            let Ok(mut child) = walker.GetFirstChildElement(&element) else { continue };
            loop {
                let kind = child.CurrentControlType().unwrap_or_default();
                if kind == UIA_TabItemControlTypeId {
                    let name = child.CurrentName().map(|n| n.to_string().to_lowercase()).unwrap_or_default();
                    if matches(&name) {
                        return Some(child);
                    }
                } else if kind != UIA_DocumentControlTypeId && depth < 14 {
                    queue.push_back((child.clone(), depth + 1));
                }
                match walker.GetNextSiblingElement(&child) {
                    Ok(next) => child = next,
                    Err(_) => break,
                }
            }
        }
        None
    }
}

unsafe fn activate(tab: &IUIAutomationElement) -> bool {
    if let Ok(p) = tab.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId) {
        if p.Select().is_ok() {
            return true;
        }
    }
    if let Ok(p) = tab.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId) {
        if p.Invoke().is_ok() {
            return true;
        }
    }
    if let Ok(p) = tab.GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(UIA_LegacyIAccessiblePatternId) {
        return p.DoDefaultAction().is_ok();
    }
    false
}

/// Traz para a frente o player de `source` (AppUserModelId) tocando `title`.
/// Devolve uma descrição do que fez (para o log).
pub fn focus_player(source: &str, title: &str) -> String {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let source_l = source.to_lowercase();
    let windows = app_windows();
    let of_app: Vec<&Win> =
        windows.iter().filter(|w| w.exe.len() >= 3 && source_l.contains(w.exe.as_str())).collect();
    let key = title_key(title);

    if !key.is_empty() {
        // 1. Título da mídia no título da janela (preferindo as do app de origem).
        let by_title = of_app
            .iter()
            .copied()
            .find(|w| w.title.to_lowercase().contains(&key))
            .or_else(|| windows.iter().find(|w| w.title.to_lowercase().contains(&key)));
        if let Some(w) = by_title {
            bring(w.hwnd);
            return format!("janela \"{}\"", w.title);
        }
        // 2. Aba de fundo num navegador.
        for w in &of_app {
            if select_tab(w.hwnd, &key) {
                bring(w.hwnd);
                return format!("aba em \"{}\"", w.exe);
            }
        }
    }
    // 3. Janela principal do app; app da Store pelo AppUserModelId.
    if let Some(w) = of_app.first() {
        bring(w.hwnd);
        return format!("janela do {}", w.exe);
    }
    if source.contains('!') {
        unsafe {
            ShellExecuteW(
                None,
                &HSTRING::from("open"),
                &HSTRING::from(format!("shell:AppsFolder\\{source}")),
                None,
                None,
                SW_SHOWNORMAL,
            );
        }
        return format!("app {source}");
    }
    format!("nada encontrado para {source}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Só leitura (não foca nem seleciona nada): acha janelas de navegador e conta as abas
    /// que a busca enxerga. `cargo test -p island-media -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn enxerga_abas_do_navegador() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let key = std::env::var("MEDIA_KEY").unwrap_or_default().to_lowercase();
        let all = app_windows();
        println!("janelas: {:?}", all.iter().map(|w| w.exe.as_str()).collect::<Vec<_>>());
        for w in app_windows().iter().filter(|w| ["brave", "chrome", "msedge"].contains(&w.exe.as_str())) {
            let start = std::time::Instant::now();
            let mut tabs = 0;
            let found = find_tab(w.hwnd, |name| {
                tabs += 1;
                !key.is_empty() && name.contains(&key)
            });
            println!(
                "{}: {} aba(s) vistas, título da janela casa: {}, aba da mídia achada: {}, {} ms",
                w.exe,
                tabs,
                !key.is_empty() && w.title.to_lowercase().contains(&key),
                found.is_some(),
                start.elapsed().as_millis()
            );
        }
    }
}
