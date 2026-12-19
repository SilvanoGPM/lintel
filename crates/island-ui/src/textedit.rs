//! Campo de texto de uma linha (paleta e configurações).
//!
//! Recebe `WM_CHAR` (o Windows já compõe acentos de teclas mortas, como ´ + a = á) e
//! `WM_KEYDOWN` (setas, Home/End, apagar, Ctrl+A/C/X/V, Ctrl+setas por palavra). Índices
//! em bytes, sempre em fronteira de caractere. O desenho fica com quem usa: aqui só há o
//! estado e a posição do caret em UTF-16 (para o DirectWrite).

use windows::Win32::Foundation::{HANDLE, HGLOBAL, HWND};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::UI::Input::KeyboardAndMouse::*;

#[derive(Default, Clone)]
pub struct TextEdit {
    pub text: String,
    caret: usize,
    anchor: usize,
    /// Metade alta de um par substituto (emoji) esperando a outra metade.
    high_surrogate: Option<u16>,
}

#[derive(PartialEq, Eq, Debug)]
pub enum Key {
    /// A tecla mexeu no texto (`true`) ou só no caret/seleção (`false`).
    Handled(bool),
    NotHandled,
}

impl TextEdit {
    pub fn new(text: &str) -> Self {
        let mut e = Self { text: text.to_string(), ..Default::default() };
        e.end(false);
        e
    }

    pub fn set(&mut self, text: &str) {
        self.text = text.to_string();
        self.caret = self.text.len();
        self.anchor = self.caret;
    }

    /// Posição do caret (bytes).
    pub fn caret(&self) -> usize {
        self.caret
    }

    pub fn clear(&mut self) {
        self.set("");
    }

    pub fn selection(&self) -> Option<(usize, usize)> {
        (self.caret != self.anchor).then(|| (self.caret.min(self.anchor), self.caret.max(self.anchor)))
    }

    /// Caret e seleção em unidades UTF-16 (índices do DirectWrite).
    pub fn caret_utf16(&self) -> u32 {
        utf16_len(&self.text[..self.caret])
    }

    pub fn selection_utf16(&self) -> Option<(u32, u32)> {
        self.selection().map(|(a, b)| (utf16_len(&self.text[..a]), utf16_len(&self.text[..b])))
    }

    fn prev(&self, i: usize) -> usize {
        self.text[..i].char_indices().next_back().map_or(0, |(p, _)| p)
    }

    fn next(&self, i: usize) -> usize {
        self.text[i..].chars().next().map_or(i, |c| i + c.len_utf8())
    }

    fn word_left(&self, mut i: usize) -> usize {
        while i > 0 && self.text[..i].ends_with(char::is_whitespace) {
            i = self.prev(i);
        }
        while i > 0 && !self.text[..i].ends_with(|c: char| c.is_whitespace() || is_separator(c)) {
            i = self.prev(i);
        }
        if i > 0 && i == self.prev(i) {
            return 0;
        }
        i
    }

    fn word_right(&self, mut i: usize) -> usize {
        let len = self.text.len();
        while i < len && self.text[i..].starts_with(|c: char| c.is_whitespace() || is_separator(c)) {
            i = self.next(i);
        }
        while i < len && !self.text[i..].starts_with(|c: char| c.is_whitespace() || is_separator(c)) {
            i = self.next(i);
        }
        i
    }

    fn move_to(&mut self, i: usize, select: bool) {
        self.caret = i;
        if !select {
            self.anchor = i;
        }
    }

    pub fn end(&mut self, select: bool) {
        self.move_to(self.text.len(), select);
    }

    pub fn select_all(&mut self) {
        self.anchor = 0;
        self.caret = self.text.len();
    }

    fn delete_selection(&mut self) -> bool {
        let Some((a, b)) = self.selection() else { return false };
        self.text.replace_range(a..b, "");
        self.caret = a;
        self.anchor = a;
        true
    }

    pub fn insert(&mut self, s: &str) {
        self.delete_selection();
        // Uma linha só: quebras viram espaço.
        let clean = s.trim_end_matches(['\r', '\n']).replace("\r\n", " ").replace(['\r', '\n', '\t'], " ");
        self.text.insert_str(self.caret, &clean);
        self.caret += clean.len();
        self.anchor = self.caret;
    }

    /// `WM_CHAR`. Retorna `true` se o texto mudou.
    pub fn on_char(&mut self, unit: u16) -> bool {
        // Controles (Ctrl+A = 1, Backspace = 8, Ctrl+Backspace = 127...) são tratados no
        // WM_KEYDOWN.
        if unit < 0x20 || unit == 0x7F {
            return false;
        }
        if (0xD800..0xDC00).contains(&unit) {
            self.high_surrogate = Some(unit);
            return false;
        }
        let s = if (0xDC00..0xE000).contains(&unit) {
            match self.high_surrogate.take() {
                Some(high) => String::from_utf16_lossy(&[high, unit]),
                None => return false,
            }
        } else {
            String::from_utf16_lossy(&[unit])
        };
        self.delete_selection();
        self.text.insert_str(self.caret, &s);
        self.caret += s.len();
        self.anchor = self.caret;
        true
    }

    /// `WM_KEYDOWN`.
    pub fn on_key(&mut self, vk: VIRTUAL_KEY, hwnd: HWND) -> Key {
        let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
        let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
        match vk {
            VK_LEFT => {
                let i = match (self.selection(), shift, ctrl) {
                    (Some((a, _)), false, false) => a,
                    (_, _, true) => self.word_left(self.caret),
                    _ => self.prev(self.caret),
                };
                self.move_to(i, shift);
                Key::Handled(false)
            }
            VK_RIGHT => {
                let i = match (self.selection(), shift, ctrl) {
                    (Some((_, b)), false, false) => b,
                    (_, _, true) => self.word_right(self.caret),
                    _ => self.next(self.caret),
                };
                self.move_to(i, shift);
                Key::Handled(false)
            }
            VK_HOME => {
                self.move_to(0, shift);
                Key::Handled(false)
            }
            VK_END => {
                self.end(shift);
                Key::Handled(false)
            }
            VK_BACK => {
                if self.delete_selection() {
                    return Key::Handled(true);
                }
                if self.caret == 0 {
                    return Key::Handled(false);
                }
                let from = if ctrl { self.word_left(self.caret) } else { self.prev(self.caret) };
                self.text.replace_range(from..self.caret, "");
                self.move_to(from, false);
                Key::Handled(true)
            }
            VK_DELETE => {
                if self.delete_selection() {
                    return Key::Handled(true);
                }
                if self.caret >= self.text.len() {
                    return Key::Handled(false);
                }
                let to = if ctrl { self.word_right(self.caret) } else { self.next(self.caret) };
                self.text.replace_range(self.caret..to, "");
                Key::Handled(true)
            }
            _ if ctrl && vk == VK_A => {
                self.select_all();
                Key::Handled(false)
            }
            _ if ctrl && (vk == VK_C || vk == VK_X) => {
                if let Some((a, b)) = self.selection() {
                    set_clipboard(hwnd, &self.text[a..b]);
                    if vk == VK_X {
                        self.delete_selection();
                        return Key::Handled(true);
                    }
                }
                Key::Handled(false)
            }
            _ if ctrl && vk == VK_V => {
                match get_clipboard(hwnd) {
                    Some(text) if !text.is_empty() => {
                        self.insert(&text);
                        Key::Handled(true)
                    }
                    _ => Key::Handled(false),
                }
            }
            _ => Key::NotHandled,
        }
    }
}

fn is_separator(c: char) -> bool {
    matches!(c, '\\' | '/' | '.' | '-' | '_' | ',' | ':' | ';')
}

fn utf16_len(s: &str) -> u32 {
    s.encode_utf16().count() as u32
}

pub fn get_clipboard(hwnd: HWND) -> Option<String> {
    unsafe {
        OpenClipboard(Some(hwnd)).ok()?;
        let result = (|| {
            let handle = GetClipboardData(CF_UNICODETEXT.0 as u32).ok()?;
            let global = HGLOBAL(handle.0);
            let ptr = GlobalLock(global) as *const u16;
            if ptr.is_null() {
                return None;
            }
            let mut len = 0usize;
            while *ptr.add(len) != 0 && len < 1 << 20 {
                len += 1;
            }
            let text = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
            let _ = GlobalUnlock(global);
            Some(text)
        })();
        let _ = CloseClipboard();
        result
    }
}

pub fn set_clipboard(hwnd: HWND, text: &str) -> bool {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        if OpenClipboard(Some(hwnd)).is_err() {
            return false;
        }
        let ok = (|| {
            EmptyClipboard().ok()?;
            let global = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2).ok()?;
            let ptr = GlobalLock(global) as *mut u16;
            if ptr.is_null() {
                return None;
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
            let _ = GlobalUnlock(global);
            SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(global.0))).ok()?;
            Some(())
        })()
        .is_some();
        let _ = CloseClipboard();
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_with_accents_and_words() {
        let mut e = TextEdit::new("");
        for c in "olá mundo".encode_utf16() {
            e.on_char(c);
        }
        assert_eq!(e.text, "olá mundo");
        assert_eq!(e.word_left(e.text.len()), 5);
        assert_eq!(e.word_left(5), 0);
        e.move_to(5, false);
        e.end(true);
        assert_eq!(e.selection(), Some((5, e.text.len())));
        e.on_char('x' as u16);
        assert_eq!(e.text, "olá x");
        assert_eq!(e.caret_utf16(), 5);
        // Emoji (par substituto).
        for c in "🎵".encode_utf16() {
            e.on_char(c);
        }
        assert_eq!(e.text, "olá x🎵");
    }
}
