//! Preferências do usuário, salvas em `%APPDATA%\Lintel\config.toml`.
//!
//! O arquivo usa um subconjunto simples de TOML (`chave = valor`, com strings, números e
//! booleanos) e pode ser editado à mão. Cada chave é lida isoladamente: uma linha inválida
//! cai no valor padrão sem afetar as outras. Para testes, `ISLAND_CONFIG` aponta outro arquivo.

use std::path::PathBuf;

use windows::Win32::UI::Input::KeyboardAndMouse::*;

/// Combinação global de teclas (registrada com `RegisterHotKey`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hotkey {
    pub modifiers: HOT_KEY_MODIFIERS,
    pub key: VIRTUAL_KEY,
}

/// Teclas com nome próprio (o resto: letras, dígitos, F1–F24 ou código hexadecimal).
const NAMED_KEYS: &[(VIRTUAL_KEY, &str)] = &[
    (VK_BACK, "Backspace"),
    (VK_SPACE, "Espaço"),
    (VK_RETURN, "Enter"),
    (VK_ESCAPE, "Esc"),
    (VK_TAB, "Tab"),
    (VK_DELETE, "Delete"),
    (VK_INSERT, "Insert"),
    (VK_HOME, "Home"),
    (VK_END, "End"),
    (VK_PRIOR, "PageUp"),
    (VK_NEXT, "PageDown"),
    (VK_UP, "Cima"),
    (VK_DOWN, "Baixo"),
    (VK_LEFT, "Esquerda"),
    (VK_RIGHT, "Direita"),
    (VK_PAUSE, "Pause"),
    (VK_SNAPSHOT, "PrintScreen"),
];

impl Hotkey {
    /// A tecla Win apertada e solta sozinha (sem `RegisterHotKey`: ver `winkey`).
    pub const WIN_TAP: Hotkey = Hotkey { modifiers: MOD_WIN, key: VK_LWIN };

    pub fn is_win_tap(&self) -> bool {
        *self == Self::WIN_TAP
    }

    /// Lê textos como `"Win+Backspace"`, `"Ctrl+Alt+I"`, `"Win+F12"` ou `"Ctrl+0x2D"`
    /// (sem diferenciar maiúsculas). É o inverso de `Display`.
    pub fn parse(text: &str) -> Option<Self> {
        let mut modifiers = HOT_KEY_MODIFIERS(0);
        let mut key = None;
        for part in text.split('+').map(str::trim) {
            if part.is_empty() {
                return None;
            }
            match part.to_ascii_lowercase().as_str() {
                "win" | "super" => modifiers |= MOD_WIN,
                "ctrl" | "control" => modifiers |= MOD_CONTROL,
                "alt" => modifiers |= MOD_ALT,
                "shift" => modifiers |= MOD_SHIFT,
                _ => key = Some(parse_key(part)?),
            }
        }
        match key {
            Some(key) => Some(Self { modifiers, key }),
            // "Win" sozinha.
            None if modifiers == MOD_WIN => Some(Self::WIN_TAP),
            None => None,
        }
    }

    /// Partes para exibir como "teclas" separadas (ex.: ["Win", "Backspace"]).
    pub fn parts(&self) -> Vec<String> {
        self.to_string().split('+').map(str::to_string).collect()
    }
}

/// Texto legível e persistível, como `"Win+Backspace"`.
impl std::fmt::Display for Hotkey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.is_win_tap() {
            return f.write_str("Win");
        }
        for (flag, name) in [(MOD_CONTROL, "Ctrl"), (MOD_ALT, "Alt"), (MOD_SHIFT, "Shift"), (MOD_WIN, "Win")] {
            if self.modifiers.0 & flag.0 != 0 {
                write!(f, "{name}+")?;
            }
        }
        let key = self.key;
        if let Some((_, name)) = NAMED_KEYS.iter().find(|(vk, _)| *vk == key) {
            return f.write_str(name);
        }
        if (VK_F1.0..VK_F1.0 + 24).contains(&key.0) {
            return write!(f, "F{}", key.0 - VK_F1.0 + 1);
        }
        match char::from_u32(key.0 as u32) {
            Some(c) if c.is_ascii_alphanumeric() => write!(f, "{c}"),
            _ => write!(f, "0x{:02X}", key.0),
        }
    }
}

fn parse_key(name: &str) -> Option<VIRTUAL_KEY> {
    if let Some((vk, _)) = NAMED_KEYS.iter().find(|(_, n)| n.eq_ignore_ascii_case(name)) {
        return Some(*vk);
    }
    let lower = name.to_ascii_lowercase();
    match lower.as_str() {
        "back" => return Some(VK_BACK),
        "space" | "espaco" => return Some(VK_SPACE),
        "return" => return Some(VK_RETURN),
        "escape" => return Some(VK_ESCAPE),
        "del" => return Some(VK_DELETE),
        _ => {}
    }
    if let Some(hex) = lower.strip_prefix("0x") {
        return u16::from_str_radix(hex, 16).ok().filter(|v| *v > 0 && *v < 0xFF).map(VIRTUAL_KEY);
    }
    if let Some(n) = lower.strip_prefix('f').and_then(|n| n.parse::<u16>().ok()) {
        return (1..=24).contains(&n).then(|| VIRTUAL_KEY(VK_F1.0 + n - 1));
    }
    // Letras e dígitos: o código virtual é o próprio ASCII maiúsculo.
    let mut chars = name.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if c.is_ascii_alphanumeric() => Some(VIRTUAL_KEY(c.to_ascii_uppercase() as u16)),
        _ => None,
    }
}

/// Opções com poucos valores fixos: nome persistido + rótulo na tela.
macro_rules! choice_enum {
    ($(#[$m:meta])* $name:ident { $($variant:ident = $key:literal / $label:literal),+ $(,)? }) => {
        $(#[$m])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum $name { $($variant),+ }

        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$variant),+];
            pub fn key(self) -> &'static str { match self { $($name::$variant => $key),+ } }
            pub fn label(self) -> &'static str { match self { $($name::$variant => $label),+ } }
            pub fn from_key(text: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|v| v.key().eq_ignore_ascii_case(text))
            }
            pub fn index(self) -> usize { Self::ALL.iter().position(|v| *v == self).unwrap_or(0) }
        }
    };
}

choice_enum!(
    /// O que o atalho faz quando a ilha já está aberta.
    HotkeyAction { Toggle = "toggle" / "Alternar", OpenOnly = "open" / "Só abrir" }
);
choice_enum!(
    /// Em que estado o atalho abre a ilha.
    OpenTarget { Expanded = "expanded" / "Expandida", Compact = "compact" / "Compacta" }
);
choice_enum!(
    /// Onde encostar o mouse no topo faz a ilha aparecer.
    TriggerZone { Island = "island" / "Só a ilha", FullEdge = "edge" / "Borda inteira", Custom = "custom" / "Personalizada" }
);
choice_enum!(
    /// Clique na ilha compacta.
    CompactClick { Expand = "expand" / "Expandir", PlayPause = "playpause" / "Tocar/pausar" }
);
choice_enum!(
    AnimationSpeed { Smooth = "smooth" / "Suave", Normal = "normal" / "Padrão", Fast = "fast" / "Rápida", Off = "off" / "Desligadas" }
);

impl AnimationSpeed {
    /// Multiplicador das durações (`None` = sem animação).
    pub fn factor(self) -> Option<f32> {
        match self {
            AnimationSpeed::Smooth => Some(1.35),
            AnimationSpeed::Normal => Some(1.0),
            AnimationSpeed::Fast => Some(0.7),
            AnimationSpeed::Off => None,
        }
    }
}

/// Em qual monitor a ilha fica.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MonitorChoice {
    Primary,
    /// Segue o mouse: aparece no monitor em cujo topo o mouse encostou.
    Mouse,
    /// Um monitor específico, pelo nome de dispositivo (`\\.\DISPLAY2`). Se ele sumir, usa
    /// o principal.
    Device(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    // --- Atalho
    /// `None` = sem atalho.
    pub toggle_hotkey: Option<Hotkey>,
    pub hotkey_action: HotkeyAction,
    pub hotkey_opens: OpenTarget,
    /// Aberta pelo atalho e não tocada: fecha sozinha depois disso. 0 = nunca.
    pub hotkey_auto_close_s: u32,
    /// Abre a paleta de comandos. `None` = sem atalho.
    pub palette_hotkey: Option<Hotkey>,
    /// Fixa ou solta a ilha (alterna `always_visible`). `None` = sem atalho.
    pub pin_hotkey: Option<Hotkey>,

    // --- Plugins
    /// Plugins desligados (por id). Os demais encontrados rodam.
    pub plugins_disabled: Vec<String>,

    // --- Mouse
    /// Encostar o mouse no topo da tela faz a ilha aparecer.
    pub reveal_on_hover: bool,
    /// Quanto tempo o mouse precisa ficar no topo para a ilha aparecer.
    pub reveal_delay_ms: u32,
    /// Quanto tempo depois de o mouse sair a ilha se esconde.
    pub hide_delay_ms: u32,
    pub trigger_zone: TriggerZone,
    /// Largura (DIPs) da zona personalizada, centrada na ilha.
    pub trigger_width: u32,
    /// Parar o mouse sobre a ilha compacta expande (senão, expande com clique ou atalho).
    pub expand_on_hover: bool,
    pub expand_delay_ms: u32,

    // --- Visibilidade
    /// Nunca se esconde (fica compacta).
    pub always_visible: bool,
    /// Fica visível (compacta) enquanto há mídia tocando.
    pub visible_while_playing: bool,
    pub hide_in_fullscreen: bool,
    pub compact_click: CompactClick,

    // --- Posição
    pub monitor: MonitorChoice,
    /// Posição horizontal do centro da ilha: 0 = o mais à esquerda possível, 1 = o mais à
    /// direita (sempre com a ilha expandida inteira dentro do monitor).
    pub position: f32,

    // --- Aparência
    /// Escala da ilha (multiplica a escala de DPI).
    pub size: f32,
    /// Largura máxima da ilha compacta (DIPs, antes da escala). Passando disso, o espaço do
    /// meio encolhe e, se ainda não couber, os itens de menor prioridade saem.
    pub compact_max_width: u32,
    /// Largura da ilha expandida (DIPs, antes da escala).
    pub expanded_width: u32,
    /// Opacidade do preto.
    pub opacity: f32,
    /// Blur do que está atrás da ilha.
    pub blur: bool,
    pub animation: AnimationSpeed,
    /// Tema da ilha: id de um pronto (`"dracula"`) ou do usuário (`"user:<slug>"`).
    pub theme: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            toggle_hotkey: Some(Hotkey { modifiers: MOD_WIN, key: VK_BACK }),
            palette_hotkey: Some(Hotkey { modifiers: MOD_WIN | MOD_SHIFT, key: VK_F12 }),
            pin_hotkey: None,
            plugins_disabled: Vec::new(),
            hotkey_action: HotkeyAction::Toggle,
            hotkey_opens: OpenTarget::Expanded,
            hotkey_auto_close_s: 5,
            reveal_on_hover: true,
            reveal_delay_ms: 0,
            hide_delay_ms: 350,
            trigger_zone: TriggerZone::Island,
            trigger_width: 600,
            expand_on_hover: false,
            expand_delay_ms: 350,
            always_visible: false,
            visible_while_playing: false,
            hide_in_fullscreen: true,
            compact_click: CompactClick::Expand,
            monitor: MonitorChoice::Primary,
            position: 0.5,
            size: 1.0,
            compact_max_width: 760,
            expanded_width: 520,
            opacity: 1.0,
            blur: false,
            animation: AnimationSpeed::Normal,
            theme: crate::theme::DEFAULT_ID.to_string(),
        }
    }
}

// Limites (também usados pelos controles da tela de configurações).
pub const REVEAL_DELAY_MAX: u32 = 1500;
pub const HIDE_DELAY_MAX: u32 = 3000;
pub const EXPAND_DELAY_MAX: u32 = 2000;
pub const AUTO_CLOSE_MAX: u32 = 60;
pub const TRIGGER_WIDTH_RANGE: (u32, u32) = (120, 3840);
pub const SIZE_RANGE: (f32, f32) = (0.8, 1.4);
pub const COMPACT_MAX_RANGE: (u32, u32) = (248, 1400);
pub const EXPANDED_WIDTH_RANGE: (u32, u32) = (380, 900);
pub const OPACITY_RANGE: (f32, f32) = (0.4, 1.0);

/// Pasta de dados em `%APPDATA%`.
const DATA_DIR: &str = "Lintel";
/// Pasta de dados de antes do nome Lintel.
const LEGACY_DATA_DIR: &str = "dynamic-island";

/// Muda `legacy` para `dir` quando só a antiga existe. `Ok(true)` = mudou.
fn migrate_dir(legacy: &std::path::Path, dir: &std::path::Path) -> std::io::Result<bool> {
    if dir.exists() || !legacy.is_dir() {
        return Ok(false);
    }
    std::fs::rename(legacy, dir)?;
    Ok(true)
}

impl Config {
    /// Arquivo de configurações.
    pub fn path() -> Option<PathBuf> {
        if let Some(custom) = std::env::var_os("ISLAND_CONFIG") {
            return Some(PathBuf::from(custom));
        }
        let appdata = PathBuf::from(std::env::var_os("APPDATA")?);
        let dir = appdata.join(DATA_DIR);
        let legacy = appdata.join(LEGACY_DATA_DIR);
        // Se a mudança de pasta não deu certo (ver `migrate_data_dir`), segue com a antiga.
        let dir = if !dir.exists() && legacy.exists() { legacy } else { dir };
        Some(dir.join("config.toml"))
    }

    /// Antes do nome Lintel os dados ficavam em `%APPDATA%\dynamic-island`: na primeira vez,
    /// a pasta muda de nome (config, temas, plugins instalados, dados e históricos vão juntos).
    /// Roda no começo, antes de qualquer leitura. Com `ISLAND_CONFIG` não faz nada.
    pub fn migrate_data_dir() {
        if std::env::var_os("ISLAND_CONFIG").is_some() {
            return;
        }
        if let Some(appdata) = std::env::var_os("APPDATA") {
            let appdata = PathBuf::from(appdata);
            if let Err(e) = migrate_dir(&appdata.join(LEGACY_DATA_DIR), &appdata.join(DATA_DIR)) {
                eprintln!("não deu para mudar a pasta de dados para {DATA_DIR}: {e}");
            }
        }
    }

    /// Pasta de dados (plugins instalados, configurações dos plugins, logs): a mesma do
    /// arquivo de configurações.
    pub fn data_dir() -> PathBuf {
        Self::path()
            .and_then(|p| p.parent().map(PathBuf::from))
            .unwrap_or_else(|| std::env::temp_dir().join(DATA_DIR))
    }

    pub fn plugin_enabled(&self, id: &str) -> bool {
        !self.plugins_disabled.iter().any(|p| p == id)
    }

    /// Lê o arquivo (ou usa os padrões, se ele não existir).
    pub fn load() -> Self {
        let text = Self::path().and_then(|p| std::fs::read_to_string(p).ok());
        let mut config = Self::default();
        if let Some(text) = text {
            for (key, value) in parse_lines(&text) {
                config.set_key(&key, &value);
            }
        }
        config.clamp();
        config
    }

    fn set_key(&mut self, key: &str, value: &Value) {
        let d = Self::default();
        match key {
            "hotkey" => {
                if let Value::Str(s) = value {
                    self.toggle_hotkey = if s.is_empty() { None } else { Hotkey::parse(s).or(d.toggle_hotkey) };
                }
            }
            "palette_hotkey" => {
                if let Value::Str(s) = value {
                    self.palette_hotkey = if s.is_empty() { None } else { Hotkey::parse(s).or(d.palette_hotkey) };
                }
            }
            "pin_hotkey" => {
                if let Value::Str(s) = value {
                    self.pin_hotkey = if s.is_empty() { None } else { Hotkey::parse(s).or(d.pin_hotkey) };
                }
            }
            "plugins_disabled" => {
                if let Value::Str(s) = value {
                    self.plugins_disabled =
                        s.split(',').map(str::trim).filter(|p| !p.is_empty()).map(String::from).collect();
                }
            }
            "hotkey_action" => self.hotkey_action = value.choice().unwrap_or(d.hotkey_action),
            "hotkey_opens" => self.hotkey_opens = value.choice().unwrap_or(d.hotkey_opens),
            "hotkey_auto_close_s" => self.hotkey_auto_close_s = value.uint().unwrap_or(d.hotkey_auto_close_s),
            "reveal_on_hover" => self.reveal_on_hover = value.bool().unwrap_or(d.reveal_on_hover),
            "reveal_delay_ms" => self.reveal_delay_ms = value.uint().unwrap_or(d.reveal_delay_ms),
            "hide_delay_ms" => self.hide_delay_ms = value.uint().unwrap_or(d.hide_delay_ms),
            "trigger_zone" => self.trigger_zone = value.choice().unwrap_or(d.trigger_zone),
            "trigger_width" => self.trigger_width = value.uint().unwrap_or(d.trigger_width),
            "expand_on_hover" => self.expand_on_hover = value.bool().unwrap_or(d.expand_on_hover),
            "expand_delay_ms" => self.expand_delay_ms = value.uint().unwrap_or(d.expand_delay_ms),
            "always_visible" => self.always_visible = value.bool().unwrap_or(d.always_visible),
            "visible_while_playing" => self.visible_while_playing = value.bool().unwrap_or(d.visible_while_playing),
            "hide_in_fullscreen" => self.hide_in_fullscreen = value.bool().unwrap_or(d.hide_in_fullscreen),
            "compact_click" => self.compact_click = value.choice().unwrap_or(d.compact_click),
            "monitor" => {
                if let Value::Str(s) = value {
                    self.monitor = match s.to_ascii_lowercase().as_str() {
                        "primary" | "" => MonitorChoice::Primary,
                        "mouse" => MonitorChoice::Mouse,
                        _ => MonitorChoice::Device(s.clone()),
                    };
                }
            }
            "position" => self.position = value.float().unwrap_or(d.position),
            "size" => self.size = value.float().unwrap_or(d.size),
            "compact_max_width" => self.compact_max_width = value.uint().unwrap_or(d.compact_max_width),
            "expanded_width" => self.expanded_width = value.uint().unwrap_or(d.expanded_width),
            "opacity" => self.opacity = value.float().unwrap_or(d.opacity),
            "blur" => self.blur = value.bool().unwrap_or(d.blur),
            "animation" => self.animation = value.choice().unwrap_or(d.animation),
            "theme" => {
                if let Value::Str(s) = value {
                    self.theme = if s.trim().is_empty() { d.theme } else { s.trim().to_string() };
                }
            }
            _ => {} // chave desconhecida (de outra versão): ignora
        }
    }

    /// Mantém tudo dentro dos limites aceitos.
    pub fn clamp(&mut self) {
        self.reveal_delay_ms = self.reveal_delay_ms.min(REVEAL_DELAY_MAX);
        self.hide_delay_ms = self.hide_delay_ms.min(HIDE_DELAY_MAX);
        self.expand_delay_ms = self.expand_delay_ms.min(EXPAND_DELAY_MAX);
        self.hotkey_auto_close_s = self.hotkey_auto_close_s.min(AUTO_CLOSE_MAX);
        self.trigger_width = self.trigger_width.clamp(TRIGGER_WIDTH_RANGE.0, TRIGGER_WIDTH_RANGE.1);
        let fin = |v: f32, lo: f32, hi: f32, d: f32| if v.is_finite() { v.clamp(lo, hi) } else { d };
        self.position = fin(self.position, 0.0, 1.0, 0.5);
        self.size = fin(self.size, SIZE_RANGE.0, SIZE_RANGE.1, 1.0);
        self.compact_max_width = self.compact_max_width.clamp(COMPACT_MAX_RANGE.0, COMPACT_MAX_RANGE.1);
        self.expanded_width = self.expanded_width.clamp(EXPANDED_WIDTH_RANGE.0, EXPANDED_WIDTH_RANGE.1);
        self.opacity = fin(self.opacity, OPACITY_RANGE.0, OPACITY_RANGE.1, 1.0);
    }

    pub fn to_toml(&self) -> String {
        let hotkey = self.toggle_hotkey.map(|h| h.to_string()).unwrap_or_default();
        let monitor = match &self.monitor {
            MonitorChoice::Primary => "primary".to_string(),
            MonitorChoice::Mouse => "mouse".to_string(),
            MonitorChoice::Device(name) => name.clone(),
        };
        let q = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""));
        let lines = [
            "# Lintel: configurações. Pode editar à mão; o app reescreve este arquivo".to_string(),
            "# quando algo muda na tela de configurações.".to_string(),
            String::new(),
            "# Atalho (\"\" = nenhum). Ex.: \"Win+Backspace\", \"Ctrl+Alt+I\".".to_string(),
            format!("hotkey = {}", q(&hotkey)),
            format!("hotkey_action = {}  # toggle | open", q(self.hotkey_action.key())),
            format!("hotkey_opens = {}  # expanded | compact", q(self.hotkey_opens.key())),
            format!("hotkey_auto_close_s = {}  # 0 = nunca", self.hotkey_auto_close_s),
            format!(
                "palette_hotkey = {}  # paleta de comandos",
                q(&self.palette_hotkey.map(|h| h.to_string()).unwrap_or_default())
            ),
            format!(
                "pin_hotkey = {}  # fixar/soltar a ilha (sempre visível)",
                q(&self.pin_hotkey.map(|h| h.to_string()).unwrap_or_default())
            ),
            String::new(),
            "# Plugins desligados, separados por vírgula (ex.: \"sysmon,favorites\").".to_string(),
            format!("plugins_disabled = {}", q(&self.plugins_disabled.join(","))),
            String::new(),
            format!("reveal_on_hover = {}", self.reveal_on_hover),
            format!("reveal_delay_ms = {}", self.reveal_delay_ms),
            format!("hide_delay_ms = {}", self.hide_delay_ms),
            format!("trigger_zone = {}  # island | edge | custom", q(self.trigger_zone.key())),
            format!("trigger_width = {}", self.trigger_width),
            format!("expand_on_hover = {}", self.expand_on_hover),
            format!("expand_delay_ms = {}", self.expand_delay_ms),
            String::new(),
            format!("always_visible = {}", self.always_visible),
            format!("visible_while_playing = {}", self.visible_while_playing),
            format!("hide_in_fullscreen = {}", self.hide_in_fullscreen),
            format!("compact_click = {}  # expand | playpause", q(self.compact_click.key())),
            String::new(),
            format!("monitor = {}  # primary | mouse | nome do dispositivo", q(&monitor)),
            format!("position = {:.4}  # 0 = esquerda, 1 = direita", self.position),
            String::new(),
            format!("size = {:.2}", self.size),
            format!("compact_max_width = {}  # largura máxima da ilha compacta (px, antes da escala)", self.compact_max_width),
            format!("expanded_width = {}  # largura da ilha expandida (px, antes da escala)", self.expanded_width),
            format!("opacity = {:.2}", self.opacity),
            format!("blur = {}", self.blur),
            format!("animation = {}  # smooth | normal | fast | off", q(self.animation.key())),
            format!("theme = {}  # pronto (\"dracula\", \"github-light\"...) ou \"user:<arquivo>\" de themes\\", q(&self.theme)),
        ];
        let mut text = lines.join("\n");
        text.push('\n');
        text
    }

    /// Grava de forma atômica: escreve um arquivo temporário e o renomeia por cima.
    pub fn save(&self) -> std::io::Result<()> {
        let Some(path) = Self::path() else { return Ok(()) };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, self.to_toml())?;
        std::fs::rename(&tmp, &path)
    }
}

/// Valor de uma linha do arquivo.
#[derive(Debug, Clone, PartialEq)]
enum Value {
    Str(String),
    Bool(bool),
    Num(f64),
}

impl Value {
    fn bool(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            _ => None,
        }
    }
    fn float(&self) -> Option<f32> {
        match self {
            Value::Num(n) => Some(*n as f32),
            _ => None,
        }
    }
    fn uint(&self) -> Option<u32> {
        match self {
            Value::Num(n) if *n >= 0.0 && n.is_finite() => Some(n.round().min(u32::MAX as f64) as u32),
            _ => None,
        }
    }
    fn choice<T: FromKey>(&self) -> Option<T> {
        match self {
            Value::Str(s) => T::from_key_str(s),
            _ => None,
        }
    }
}

trait FromKey: Sized {
    fn from_key_str(text: &str) -> Option<Self>;
}
macro_rules! impl_from_key {
    ($($t:ty),+) => { $(impl FromKey for $t { fn from_key_str(text: &str) -> Option<Self> { <$t>::from_key(text) } })+ };
}
impl_from_key!(HotkeyAction, OpenTarget, TriggerZone, CompactClick, AnimationSpeed);

/// Lê as linhas `chave = valor`, ignorando comentários, seções e linhas inválidas.
fn parse_lines(text: &str) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('[') {
            continue;
        }
        let Some((key, rest)) = line.split_once('=') else { continue };
        let key = key.trim().to_ascii_lowercase();
        let rest = rest.trim();
        let value = if let Some(body) = rest.strip_prefix('"') {
            // String com escapes \" e \\; o que vier depois da aspa final é comentário.
            let mut s = String::new();
            let mut chars = body.chars();
            let mut closed = false;
            while let Some(c) = chars.next() {
                match c {
                    '\\' => {
                        if let Some(next) = chars.next() {
                            s.push(next);
                        }
                    }
                    '"' => {
                        closed = true;
                        break;
                    }
                    c => s.push(c),
                }
            }
            if !closed {
                continue;
            }
            Value::Str(s)
        } else {
            let token = rest.split('#').next().unwrap_or("").trim();
            match token {
                "true" => Value::Bool(true),
                "false" => Value::Bool(false),
                t => match t.parse::<f64>() {
                    Ok(n) => Value::Num(n),
                    Err(_) => continue,
                },
            }
        };
        out.push((key, value));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn muda_a_pasta_de_dados_antiga() {
        let base = std::env::temp_dir().join(format!("lintel-migra-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (legacy, dir) = (base.join(LEGACY_DATA_DIR), base.join(DATA_DIR));
        // Nenhuma das duas: nada a fazer.
        assert!(!migrate_dir(&legacy, &dir).unwrap());
        std::fs::create_dir_all(legacy.join("themes")).unwrap();
        std::fs::write(legacy.join("config.toml"), "theme = \"nord\"").unwrap();
        assert!(migrate_dir(&legacy, &dir).unwrap());
        assert!(!legacy.exists());
        assert_eq!(std::fs::read_to_string(dir.join("config.toml")).unwrap(), "theme = \"nord\"");
        assert!(dir.join("themes").is_dir());
        // A nova já existe: a antiga (se voltar a aparecer) fica onde está.
        std::fs::create_dir_all(&legacy).unwrap();
        assert!(!migrate_dir(&legacy, &dir).unwrap());
        assert!(legacy.exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn win_sozinha() {
        let h = Hotkey::parse("Win").unwrap();
        assert!(h.is_win_tap());
        assert_eq!(h.to_string(), "Win");
        assert_eq!(Hotkey::parse(&h.to_string()), Some(h));
        assert_eq!(h.parts(), vec!["Win".to_string()]);
        assert!(Hotkey::parse("Ctrl").is_none());
        assert!(!Hotkey::parse("Win+F12").unwrap().is_win_tap());
        let mut c = Config::default();
        c.set_key("palette_hotkey", &Value::Str("Win".into()));
        assert_eq!(c.palette_hotkey, Some(Hotkey::WIN_TAP));
    }

    #[test]
    fn ida_e_volta() {
        let mut c = Config::default();
        c.toggle_hotkey = Hotkey::parse("Ctrl+Alt+PageDown");
        c.pin_hotkey = Hotkey::parse("Ctrl+Alt+P");
        c.monitor = MonitorChoice::Device(r"\\.\DISPLAY2".into());
        c.position = 0.1234;
        c.trigger_zone = TriggerZone::Custom;
        c.animation = AnimationSpeed::Off;
        c.opacity = 0.8;
        c.theme = "user:meu-tema".into();
        let mut back = Config::default();
        for (k, v) in parse_lines(&c.to_toml()) {
            back.set_key(&k, &v);
        }
        assert_eq!(back, c);
    }

    #[test]
    fn linha_ruim_nao_derruba_as_outras() {
        let mut c = Config::default();
        for (k, v) in parse_lines("hide_delay_ms = abc\nblur = true\nhotkey = \"Win+F12\"\nposition = 0.25 # x\n") {
            c.set_key(&k, &v);
        }
        assert_eq!(c.hide_delay_ms, Config::default().hide_delay_ms);
        assert!(c.blur);
        assert_eq!(c.toggle_hotkey.unwrap().to_string(), "Win+F12");
        assert_eq!(c.position, 0.25);
    }

    #[test]
    fn atalho_vazio_ou_invalido() {
        let mut c = Config::default();
        for (k, v) in parse_lines("hotkey = \"\"\n") {
            c.set_key(&k, &v);
        }
        assert_eq!(c.toggle_hotkey, None);
        assert!(Hotkey::parse("Win+").is_none());
        assert!(Hotkey::parse("Shift").is_none()); // "Win" sozinha agora vale (ver win_sozinha)
        assert_eq!(Hotkey::parse("ctrl+0x2d").unwrap().to_string(), "Ctrl+Insert");
        assert_eq!(Hotkey::parse("Win+Backspace").unwrap().to_string(), "Win+Backspace");
    }
}
