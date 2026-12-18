//! Preferências do usuário. Por enquanto só os valores padrão (+ overrides por variável de
//! ambiente); a tela de configurações e a persistência em disco vão preencher esta estrutura.

use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN, VIRTUAL_KEY, VK_BACK,
    VK_DELETE, VK_ESCAPE, VK_F1, VK_RETURN, VK_SPACE, VK_TAB,
};

/// Combinação global de teclas (registrada com `RegisterHotKey`).
#[derive(Clone, Copy, Debug)]
pub struct Hotkey {
    pub modifiers: HOT_KEY_MODIFIERS,
    pub key: VIRTUAL_KEY,
}

impl Hotkey {
    /// Lê textos como `"Win+Backspace"`, `"Ctrl+Alt+I"` ou `"Win+F12"` (sem diferenciar maiúsculas).
    pub fn parse(text: &str) -> Option<Self> {
        let mut modifiers = HOT_KEY_MODIFIERS(0);
        let mut key = None;
        for part in text.split('+').map(|p| p.trim().to_ascii_lowercase()) {
            match part.as_str() {
                "win" | "super" => modifiers |= MOD_WIN,
                "ctrl" | "control" => modifiers |= MOD_CONTROL,
                "alt" => modifiers |= MOD_ALT,
                "shift" => modifiers |= MOD_SHIFT,
                other => key = Some(parse_key(other)?),
            }
        }
        Some(Self {
            modifiers,
            key: key?,
        })
    }
}

fn parse_key(name: &str) -> Option<VIRTUAL_KEY> {
    let named = match name {
        "backspace" | "back" => Some(VK_BACK),
        "space" => Some(VK_SPACE),
        "enter" | "return" => Some(VK_RETURN),
        "esc" | "escape" => Some(VK_ESCAPE),
        "tab" => Some(VK_TAB),
        "delete" | "del" => Some(VK_DELETE),
        _ => None,
    };
    if named.is_some() {
        return named;
    }
    if let Some(n) = name.strip_prefix('f').and_then(|n| n.parse::<u16>().ok()) {
        return (1..=24).contains(&n).then(|| VIRTUAL_KEY(VK_F1.0 + n - 1));
    }
    // Letras e dígitos: o código virtual é o próprio ASCII maiúsculo.
    let mut chars = name.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if c.is_ascii_alphanumeric() => {
            Some(VIRTUAL_KEY(c.to_ascii_uppercase() as u16))
        }
        _ => None,
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    /// Encostar o mouse no topo da tela faz a ilha descer.
    pub reveal_on_hover: bool,
    /// Parar o mouse sobre a ilha compacta já expande (senão, expande com clique ou atalho).
    pub expand_on_hover: bool,
    /// Atalho que abre/fecha a ilha expandida. `None` = sem atalho.
    pub toggle_hotkey: Option<Hotkey>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            reveal_on_hover: true,
            expand_on_hover: false,
            toggle_hotkey: Some(Hotkey {
                modifiers: MOD_WIN,
                key: VK_BACK,
            }),
        }
    }
}

impl Config {
    /// Padrões + overrides de ambiente (até existir a tela de configurações):
    /// `ISLAND_HOTKEY="Ctrl+Alt+I"` (ou `none`) e `ISLAND_REVEAL_ON_HOVER=0`.
    pub fn load() -> Self {
        let mut config = Self::default();
        if let Ok(text) = std::env::var("ISLAND_HOTKEY") {
            config.toggle_hotkey = if text.eq_ignore_ascii_case("none") {
                None
            } else {
                Hotkey::parse(&text).or(config.toggle_hotkey)
            };
        }
        if let Ok(v) = std::env::var("ISLAND_REVEAL_ON_HOVER") {
            config.reveal_on_hover = !matches!(v.as_str(), "0" | "false" | "no");
        }
        config
    }
}
