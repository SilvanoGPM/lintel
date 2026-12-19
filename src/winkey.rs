//! A tecla Win sozinha como atalho (da ilha ou da paleta), e combinações com Win que o
//! Windows reserva para si (Win+V, Win+E…), que `RegisterHotKey` recusa.
//!
//! `RegisterHotKey` não aceita um modificador sozinho, então isto usa um gancho de teclado de
//! baixo nível: a Win apertada e solta sem nenhuma outra tecla no meio dispara o atalho. Para
//! o menu Iniciar não abrir, a Win solta de verdade é engolida e, no lugar dela, vão uma tecla
//! neutra (sem função, 0xE8) e uma Win solta sintética: o Windows vê uma "combinação" e não
//! abre o menu. Win+E, Win+D, Win+Shift+S… passam intactas.
//!
//! Combinação capturada: a tecla principal (descida, repetições e subida) é engolida com os
//! modificadores exatos apertados, e a mesma tecla neutra vai no lugar, para a Win (ou Alt)
//! solta depois não abrir o menu Iniciar (ou a barra de menus).

use std::cell::Cell;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, HOT_KEY_MODIFIERS, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN, VIRTUAL_KEY, VK_CONTROL, VK_LWIN,
    VK_MENU, VK_RWIN, VK_SHIFT,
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

/// Combinação capturada pelo gancho.
#[derive(Clone, Copy, Debug)]
struct Combo {
    hwnd: HWND,
    id: i32,
    modifiers: HOT_KEY_MODIFIERS,
    key: VIRTUAL_KEY,
}

thread_local! {
    static HOOK: Cell<Option<HHOOK>> = const { Cell::new(None) };
    static TARGET: Cell<Option<(HWND, i32)>> = const { Cell::new(None) };
    static DETECTOR: Cell<TapDetector> = Cell::new(TapDetector::default());
    static COMBOS: std::cell::RefCell<Vec<Combo>> = const { std::cell::RefCell::new(Vec::new()) };
    /// Tecla principal de uma combinação capturada, ainda apertada (engole repetições e a subida).
    static HELD: Cell<Option<VIRTUAL_KEY>> = const { Cell::new(None) };
}

fn ensure_hook() -> bool {
    if HOOK.with(Cell::get).is_some() {
        return true;
    }
    let hook =
        unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), GetModuleHandleW(None).ok().map(|m| m.into()), 0) };
    match hook {
        Ok(h) => {
            HOOK.with(|c| c.set(Some(h)));
            true
        }
        Err(_) => false,
    }
}

/// Sem Win sozinha nem combinações, o gancho sai (não fica vendo toda tecla à toa).
fn unhook_if_idle() {
    if TARGET.with(Cell::get).is_none() && COMBOS.with(|c| c.borrow().is_empty()) {
        unhook();
    }
}

/// Captura (`on`) ou solta a combinação `modifiers`+`key` para o atalho `id`. `false` se o
/// gancho não pôde ser instalado.
pub fn set_combo(hwnd: HWND, id: i32, modifiers: HOT_KEY_MODIFIERS, key: VIRTUAL_KEY, on: bool) -> bool {
    COMBOS.with(|c| c.borrow_mut().retain(|x| x.id != id));
    if !on {
        unhook_if_idle();
        return true;
    }
    if !ensure_hook() {
        return false;
    }
    COMBOS.with(|c| c.borrow_mut().push(Combo { hwnd, id, modifiers, key }));
    true
}

/// Modificadores apertados agora (lado esquerdo ou direito).
fn modifiers_down() -> HOT_KEY_MODIFIERS {
    let down = |vk: VIRTUAL_KEY| unsafe { GetAsyncKeyState(vk.0 as i32) } < 0;
    let mut m = HOT_KEY_MODIFIERS(0);
    if down(VK_CONTROL) {
        m |= MOD_CONTROL;
    }
    if down(VK_MENU) {
        m |= MOD_ALT;
    }
    if down(VK_SHIFT) {
        m |= MOD_SHIFT;
    }
    if down(VK_LWIN) || down(VK_RWIN) {
        m |= MOD_WIN;
    }
    m
}

/// Liga (`on`) ou desliga a Win sozinha para o atalho `id` (mandado como `WM_HOTKEY` para
/// `hwnd`). `false` se a Win sozinha já está com o outro atalho (como um `RegisterHotKey` em
/// uso) ou o gancho não pôde ser instalado.
pub fn set(hwnd: HWND, id: i32, on: bool) -> bool {
    let current = TARGET.with(Cell::get);
    if !on {
        if current.is_some_and(|(_, t)| t == id) {
            TARGET.with(|t| t.set(None));
            unhook_if_idle();
        }
        return true;
    }
    if current.is_some_and(|(_, t)| t != id) {
        return false;
    }
    if !ensure_hook() {
        return false;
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
    let mut held = HELD.with(Cell::get);
    let step = COMBOS.with(|c| {
        let keys: Vec<(HOT_KEY_MODIFIERS, VIRTUAL_KEY)> = c.borrow().iter().map(|x| (x.modifiers, x.key)).collect();
        // Os modificadores só são lidos quando uma tecla de combinação desce.
        combo_step(&mut held, &keys, vk, down, || modifiers_down())
    });
    HELD.with(|h| h.set(held));
    match step {
        ComboStep::Pass => {}
        ComboStep::Swallow => return LRESULT(1),
        ComboStep::Fire(index) => {
            let Some(combo) = COMBOS.with(|c| c.borrow().get(index).copied()) else { return LRESULT(1) };
            let mods = combo.modifiers;
            // A tecla neutra conta como "outra tecla" para a Win (sem menu Iniciar) e para a
            // Alt (sem barra de menus) quando elas forem soltas.
            if mods.0 & (MOD_WIN.0 | MOD_ALT.0) != 0 {
                let inputs = [key_input(MASK_KEY, KEYBD_EVENT_FLAGS(0)), key_input(MASK_KEY, KEYEVENTF_KEYUP)];
                unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
            }
            // Para o toque na Win: houve outra tecla no meio.
            let mut detector = DETECTOR.with(Cell::get);
            detector.event(false, true);
            DETECTOR.with(|d| d.set(detector));
            let _ = unsafe { PostMessageW(Some(combo.hwnd), WM_HOTKEY, WPARAM(combo.id as usize), LPARAM(0)) };
            return LRESULT(1);
        }
    }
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

/// O que fazer com uma tecla, quanto às combinações capturadas.
#[derive(Clone, Copy, Debug, PartialEq)]
enum ComboStep {
    /// Segue para o Windows.
    Pass,
    /// Engolida (repetição ou subida da tecla de uma combinação disparada).
    Swallow,
    /// Combinação `combos[i]` disparada (a tecla é engolida).
    Fire(usize),
}

/// Só o estado, sem Windows (para os testes). `held`: a tecla principal da combinação
/// disparada, engolida até subir. Os modificadores precisam ser exatamente os da combinação
/// (Win+Shift+V não dispara Win+V).
fn combo_step(
    held: &mut Option<VIRTUAL_KEY>,
    combos: &[(HOT_KEY_MODIFIERS, VIRTUAL_KEY)],
    vk: VIRTUAL_KEY,
    down: bool,
    mods: impl FnOnce() -> HOT_KEY_MODIFIERS,
) -> ComboStep {
    if *held == Some(vk) {
        if !down {
            *held = None;
        }
        return ComboStep::Swallow;
    }
    if !down || !combos.iter().any(|(_, k)| *k == vk) {
        return ComboStep::Pass;
    }
    let mods = mods();
    match combos.iter().position(|(m, k)| *k == vk && *m == mods) {
        Some(i) => {
            *held = Some(vk);
            ComboStep::Fire(i)
        }
        None => ComboStep::Pass,
    }
}

#[cfg(test)]
mod tests {
    use super::{combo_step, ComboStep, TapDetector};
    use windows::Win32::UI::Input::KeyboardAndMouse::{MOD_SHIFT, MOD_WIN, VK_A, VK_V};

    #[test]
    fn win_v_capturado() {
        let combos = [(MOD_WIN, VK_V)];
        let mut held = None;
        // Win+V: dispara, engole repetições e a subida.
        assert_eq!(combo_step(&mut held, &combos, VK_V, true, || MOD_WIN), ComboStep::Fire(0));
        assert_eq!(combo_step(&mut held, &combos, VK_V, true, || MOD_WIN), ComboStep::Swallow);
        assert_eq!(combo_step(&mut held, &combos, VK_V, false, || MOD_WIN), ComboStep::Swallow);
        assert_eq!(held, None);
        // Win+Shift+V e V sozinho passam.
        assert_eq!(combo_step(&mut held, &combos, VK_V, true, || MOD_WIN | MOD_SHIFT), ComboStep::Pass);
        assert_eq!(combo_step(&mut held, &combos, VK_V, false, || MOD_WIN | MOD_SHIFT), ComboStep::Pass);
        assert_eq!(combo_step(&mut held, &combos, VK_V, true, || Default::default()), ComboStep::Pass);
        // Outra tecla nem lê os modificadores.
        assert_eq!(combo_step(&mut held, &combos, VK_A, true, || panic!("não deveria ler")), ComboStep::Pass);
    }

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
