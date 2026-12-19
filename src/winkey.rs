//! A tecla Win sozinha como atalho (da ilha ou da paleta).
//!
//! `RegisterHotKey` não aceita um modificador sozinho, então isto usa um gancho de teclado de
//! baixo nível: a Win apertada e solta sem nenhuma outra tecla no meio dispara o atalho. Para
//! o menu Iniciar não abrir, a Win solta de verdade é engolida e, no lugar dela, vão uma tecla
//! neutra (sem função, 0xE8) e uma Win solta sintética: o Windows vê uma "combinação" e não
//! abre o menu. Win+E, Win+D, Win+Shift+S… passam intactas.

use std::cell::Cell;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP,
    VIRTUAL_KEY, VK_LWIN, VK_RWIN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, PostMessageW, SetWindowsHookExW, UnhookWindowsHookEx, HC_ACTION, HHOOK, KBDLLHOOKSTRUCT,
    LLKHF_INJECTED, WH_KEYBOARD_LL, WM_HOTKEY, WM_KEYDOWN, WM_SYSKEYDOWN,
};

/// Tecla sem função usada para "disfarçar" a Win solta (a mesma que o AutoHotkey usa).
const MASK_KEY: VIRTUAL_KEY = VIRTUAL_KEY(0xE8);

/// Detector do toque na Win: só o estado, sem Windows (para os testes).
#[derive(Default, Clone, Copy, Debug)]
pub struct TapDetector {
    /// A Win está apertada.
    down: bool,
    /// Outra tecla foi apertada enquanto a Win estava apertada.
    other: bool,
}

impl TapDetector {
    /// Uma tecla (`win`: é a Win) desceu (`down`) ou subiu. `true`: foi um toque na Win
    /// sozinha (na subida dela).
    pub fn event(&mut self, win: bool, down: bool) -> bool {
        if win {
            if down {
                // Repetição automática (Win segurada) não reinicia nada.
                if !self.down {
                    self.down = true;
                    self.other = false;
                }
                false
            } else {
                let tap = self.down && !self.other;
                self.down = false;
                tap
            }
        } else {
            if down && self.down {
                self.other = true;
            }
            false
        }
    }
}

thread_local! {
    static HOOK: Cell<Option<HHOOK>> = const { Cell::new(None) };
    static TARGET: Cell<Option<(HWND, i32)>> = const { Cell::new(None) };
    static DETECTOR: Cell<TapDetector> = Cell::new(TapDetector::default());
}

/// Liga (`on`) ou desliga a Win sozinha para o atalho `id` (mandado como `WM_HOTKEY` para
/// `hwnd`). `false` se a Win sozinha já está com o outro atalho (como um `RegisterHotKey` em
/// uso) ou o gancho não pôde ser instalado.
pub fn set(hwnd: HWND, id: i32, on: bool) -> bool {
    let current = TARGET.with(Cell::get);
    if !on {
        if current.is_some_and(|(_, t)| t == id) {
            TARGET.with(|t| t.set(None));
            unhook();
        }
        return true;
    }
    if current.is_some_and(|(_, t)| t != id) {
        return false;
    }
    if HOOK.with(Cell::get).is_none() {
        let hook = unsafe {
            SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), GetModuleHandleW(None).ok().map(|m| m.into()), 0)
        };
        match hook {
            Ok(h) => HOOK.with(|c| c.set(Some(h))),
            Err(_) => return false,
        }
    }
    DETECTOR.with(|d| d.set(TapDetector::default()));
    TARGET.with(|t| t.set(Some((hwnd, id))));
    true
}

fn unhook() {
    if let Some(h) = HOOK.with(Cell::take) {
        unsafe {
            let _ = UnhookWindowsHookEx(h);
        }
    }
}

fn key_input(vk: VIRTUAL_KEY, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: 0, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    }
}

unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code != HC_ACTION as i32 {
        return unsafe { CallNextHookEx(None, code, wparam, lparam) };
    }
    let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
    // O que nós mesmos (ou outro programa) injetamos passa direto.
    if info.flags.0 & LLKHF_INJECTED.0 != 0 {
        return unsafe { CallNextHookEx(None, code, wparam, lparam) };
    }
    let vk = VIRTUAL_KEY(info.vkCode as u16);
    let win = vk == VK_LWIN || vk == VK_RWIN;
    let down = matches!(wparam.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
    let mut detector = DETECTOR.with(Cell::get);
    let tap = detector.event(win, down);
    DETECTOR.with(|d| d.set(detector));
    if tap {
        if let Some((hwnd, id)) = TARGET.with(Cell::get) {
            // Tecla neutra + a Win solta sintética, nesta ordem, no lugar da Win solta real.
            let inputs = [
                key_input(MASK_KEY, KEYBD_EVENT_FLAGS(0)),
                key_input(MASK_KEY, KEYEVENTF_KEYUP),
                key_input(vk, KEYEVENTF_KEYUP | KEYEVENTF_EXTENDEDKEY),
            ];
            let sent = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
            if sent as usize == inputs.len() {
                let _ = unsafe { PostMessageW(Some(hwnd), WM_HOTKEY, WPARAM(id as usize), LPARAM(0)) };
                return LRESULT(1);
            }
            // Não deu para injetar: deixa a Win solta real seguir (senão ela ficaria "presa").
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::TapDetector;

    #[test]
    fn tap_alone() {
        let mut d = TapDetector::default();
        assert!(!d.event(true, true));
        assert!(!d.event(true, true)); // repetição automática
        assert!(d.event(true, false));
    }

    #[test]
    fn combos_are_not_taps() {
        let mut d = TapDetector::default();
        d.event(true, true);
        d.event(false, true); // Win+E
        d.event(false, false);
        assert!(!d.event(true, false));
        // O próximo toque sozinho volta a valer.
        d.event(true, true);
        assert!(d.event(true, false));
    }

    #[test]
    fn keys_before_win_do_not_count() {
        let mut d = TapDetector::default();
        d.event(false, true);
        d.event(false, false);
        d.event(true, true);
        assert!(d.event(true, false));
    }

    #[test]
    fn win_up_without_down_is_ignored() {
        let mut d = TapDetector::default();
        assert!(!d.event(true, false));
    }
}
