//! "Ir para o Claude": além de trazer a janela do terminal, seleciona a **aba** da sessão.
//!
//! No Windows Terminal o nome de cada aba é o título do console dela, e o Claude Code põe um
//! símbolo animado na frente (◐ ◑ ✳…). Então:
//! 1. Lê o título atual do console da sessão (anexando a ele por um instante) e procura, via
//!    UI Automation, a aba com o mesmo nome (sem o símbolo do começo).
//! 2. Nenhuma ou mais de uma aba com esse nome: troca por um instante o título daquele console
//!    por uma marca única, acha a aba pela marca e devolve o título original.
//!
//! Terminais sem abas (ou sem UI Automation) ficam só com a janela na frente.

use std::sync::Mutex;
use std::time::Duration;

use windows::core::HSTRING;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::System::Console::{AttachConsole, FreeConsole, GetConsoleTitleW, SetConsoleTitleW};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationInvokePattern,
    IUIAutomationSelectionItemPattern, UIA_DocumentControlTypeId, UIA_InvokePatternId, UIA_SelectionItemPatternId,
    UIA_TabItemControlTypeId,
};

/// Anexar a um console vale para o processo inteiro: um de cada vez.
static CONSOLE: Mutex<()> = Mutex::new(());

/// Nome comparável: sem o símbolo animado do começo, minúsculo.
pub fn norm(title: &str) -> String {
    title.trim_start_matches(|c: char| !c.is_alphanumeric()).trim().to_lowercase()
}

/// Título do console do processo `pid` (com o console já anexado ou não).
fn console_title() -> Option<String> {
    let mut buf = [0u16; 512];
    let len = unsafe { GetConsoleTitleW(&mut buf) } as usize;
    (len > 0).then(|| String::from_utf16_lossy(&buf[..len.min(buf.len())]))
}

/// Abas (TabItem) da janela, com o nome.
fn tabs(uia: &IUIAutomation, hwnd: HWND) -> Vec<(IUIAutomationElement, String)> {
    let mut out = Vec::new();
    unsafe {
        let (Ok(root), Ok(walker)) = (uia.ElementFromHandle(hwnd), uia.ControlViewWalker()) else { return out };
        let mut queue: std::collections::VecDeque<(IUIAutomationElement, u32)> = [(root, 0)].into();
        let mut visited = 0;
        while let Some((element, depth)) = queue.pop_front() {
            visited += 1;
            if visited > 3000 {
                break;
            }
            let Ok(mut child) = walker.GetFirstChildElement(&element) else { continue };
            loop {
                let kind = child.CurrentControlType().unwrap_or_default();
                if kind == UIA_TabItemControlTypeId {
                    let name = child.CurrentName().map(|n| n.to_string()).unwrap_or_default();
                    out.push((child.clone(), name));
                } else if kind != UIA_DocumentControlTypeId && depth < 12 {
                    queue.push_back((child.clone(), depth + 1));
                }
                match walker.GetNextSiblingElement(&child) {
                    Ok(next) => child = next,
                    Err(_) => break,
                }
            }
        }
    }
    out
}

fn select(tab: &IUIAutomationElement) -> bool {
    unsafe {
        if let Ok(p) = tab.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId) {
            if p.Select().is_ok() {
                return true;
            }
        }
        if let Ok(p) = tab.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId) {
            return p.Invoke().is_ok();
        }
    }
    false
}

/// A única aba cujo nome bate com `title` (sem o símbolo do começo).
fn unique<'a>(list: &'a [(IUIAutomationElement, String)], title: &str) -> Option<&'a IUIAutomationElement> {
    let want = norm(title);
    if want.is_empty() {
        return None;
    }
    let mut found = list.iter().filter(|(_, name)| norm(name) == want);
    let first = found.next()?;
    found.next().is_none().then_some(&first.0)
}

/// Seleciona, na janela `hwnd`, a aba do console do processo `console_pid` (`fallback` = o
/// título visto no último evento, se o console não puder ser lido). Devolve o que fez.
pub fn select_session_tab(hwnd: HWND, console_pid: Option<u32>, fallback: Option<&str>) -> String {
    let Ok(_guard) = CONSOLE.lock() else { return "console ocupado".into() };
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let Ok(uia) = (unsafe { CoCreateInstance::<_, IUIAutomation>(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }) else {
        return "sem UI Automation".into();
    };
    let list = tabs(&uia, hwnd);
    if list.len() < 2 {
        return "janela sem abas (ou só uma)".into();
    }
    let attached = console_pid.is_some_and(|pid| unsafe {
        let _ = FreeConsole();
        AttachConsole(pid).is_ok()
    });
    let title = if attached { console_title() } else { None }.or_else(|| fallback.map(str::to_string));
    let result = (|| {
        // 1. Pelo nome.
        if let Some(tab) = title.as_deref().and_then(|t| unique(&list, t)) {
            return if select(tab) { "aba achada pelo título".to_string() } else { "aba achada, mas não selecionou".to_string() };
        }
        if !attached {
            return "aba não achada (console indisponível)".to_string();
        }
        // 2. Pela marca: o Claude pode reescrever o título a qualquer momento (o símbolo
        //    animado), então põe a marca de novo a cada tentativa.
        let original = title.clone().unwrap_or_default();
        let marker = format!("island-{}-{}", std::process::id(), console_pid.unwrap_or(0));
        let mut done = None;
        for _ in 0..6 {
            unsafe {
                let _ = SetConsoleTitleW(&HSTRING::from(marker.as_str()));
            }
            std::thread::sleep(Duration::from_millis(80));
            let list = tabs(&uia, hwnd);
            if let Some((tab, _)) = list.iter().find(|(_, name)| name.contains(&marker)) {
                done = Some(select(tab));
                break;
            }
        }
        unsafe {
            let _ = SetConsoleTitleW(&HSTRING::from(original.as_str()));
        }
        match done {
            Some(true) => "aba achada pela marca".to_string(),
            Some(false) => "aba achada pela marca, mas não selecionou".to_string(),
            None => "aba não achada".to_string(),
        }
    })();
    if attached {
        unsafe {
            let _ = FreeConsole();
        }
    }
    result
}

#[cfg(test)]
mod tests {
    /// Só leitura, no PC real: para cada `claude.exe`, o título do console bate com uma aba
    /// do Windows Terminal? (`cargo test -p island-claude abas_reais -- --ignored --nocapture`)
    #[test]
    #[ignore]
    fn abas_reais() {
        use windows::core::w;
        use windows::Win32::System::Console::ATTACH_PARENT_PROCESS;
        use windows::Win32::UI::WindowsAndMessaging::FindWindowW;
        let mut report = Vec::new();
        unsafe {
            let _ = super::CoInitializeEx(None, super::COINIT_MULTITHREADED);
            let uia: super::IUIAutomation = super::CoCreateInstance(&super::CUIAutomation, None, super::CLSCTX_INPROC_SERVER).unwrap();
            let wt = FindWindowW(w!("CASCADIA_HOSTING_WINDOW_CLASS"), None).unwrap();
            let list = super::tabs(&uia, wt);
            report.push(format!("abas: {:?}", list.iter().map(|(_, n)| n.clone()).collect::<Vec<_>>()));
            let mut pids = crate::claude_processes();
            {
                use windows::Win32::System::Diagnostics::ToolHelp::*;
                let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).unwrap();
                let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
                let mut ok = Process32FirstW(snap, &mut e).is_ok();
                while ok {
                    let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(0);
                    if String::from_utf16_lossy(&e.szExeFile[..len]).eq_ignore_ascii_case("wsl.exe") {
                        pids.push(e.th32ProcessID);
                    }
                    ok = Process32NextW(snap, &mut e).is_ok();
                }
            }
            for pid in pids {
                let _ = super::FreeConsole();
                let title = if super::AttachConsole(pid).is_ok() { super::console_title() } else { None };
                let _ = super::FreeConsole();
                let found = title.as_deref().and_then(|t| super::unique(&list, t)).is_some();
                report.push(format!("claude {pid}: título {title:?} → aba única: {found}"));
            }
            let _ = super::AttachConsole(ATTACH_PARENT_PROCESS);
        }
        println!("{}", report.join("\n"));
    }

    #[test]
    fn nome_sem_simbolo() {
        assert_eq!(super::norm("◑ dev-project-plugin"), "dev-project-plugin");
        assert_eq!(super::norm("✳ ADRs e context map"), "adrs e context map");
        assert_eq!(super::norm("  ⠂ Claude Code "), "claude code");
        assert_eq!(super::norm("◐"), "");
    }
}
