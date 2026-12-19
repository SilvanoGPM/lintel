//! Janela de configurações.
//!
//! Desenhada com a mesma Visual Layer (e o mesmo device Direct2D) da ilha: uma superfície do
//! tamanho da área cliente, redesenhada por inteiro a cada mudança, sobre o Mica do
//! Windows 11. Os controles (chave, slider, segmentos, seletor, gravador de atalho) são
//! próprios, no estilo do Windows 11 escuro.
//!
//! Cada mudança vale na hora, na ilha de verdade; não existe "Salvar" (o arquivo é gravado
//! logo em seguida). Nas páginas de posição e aparência a ilha fica visível e pode ser
//! arrastada no topo da tela. Ao fechar, a janela é destruída e a memória volta.

use crate::config::{COMPACT_MAX_RANGE, EXPANDED_WIDTH_RANGE};
use std::cell::{Cell, RefCell};
use std::time::Instant;

use windows::core::{w, Result, HSTRING};
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::{
    CompositionDrawingSurface, CompositionStretch, CompositionSurfaceBrush, SpriteVisual,
};
use windows::UI::ViewManagement::{UIColorType, UISettings};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_RECT_F};
use windows::Win32::Graphics::Direct2D::{
    ID2D1DeviceContext, ID2D1SolidColorBrush, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE,
    D2D1_ROUNDED_RECT,
};
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dwm::{
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMSBT_MAINWINDOW,
    DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE, DWM_SYSTEMBACKDROP_TYPE,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{MARGINS, WM_MOUSELEAVE};
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_numerics::{Matrix3x2, Vector2};

use crate::compositor::{animation_factor, create_window_target};
use crate::config::{
    AnimationSpeed, CompactClick, Config, Hotkey, HotkeyAction, MonitorChoice, OpenTarget,
    TriggerZone, AUTO_CLOSE_MAX, EXPAND_DELAY_MAX, HIDE_DELAY_MAX, OPACITY_RANGE,
    REVEAL_DELAY_MAX, SIZE_RANGE,
};
use crate::plugins::RunState;
use crate::render::{rect, rgba, Graphics};
use crate::textedit::{self, Key, TextEdit};
use crate::theme::{self, Gradient, Rgba, Theme};
use crate::tray;
use crate::window::{self, MonitorDesc};
use island_sdk::{json, Map, SettingDef, SettingKind, SettingOption, Value};

// --- Medidas (DIPs) -------------------------------------------------------------------------

const CLIENT_W: f32 = 920.0;
const CLIENT_H: f32 = 600.0;
const SIDEBAR_W: f32 = 236.0;
const NAV_Y: f32 = 96.0;
const NAV_H: f32 = 40.0;
const NAV_GAP: f32 = 4.0;
const CONTENT_X: f32 = 252.0;
const CONTENT_W: f32 = CLIENT_W - CONTENT_X - 28.0;
const ROWS_Y: f32 = 112.0;
const ROW_H: f32 = 70.0;
const ROW_GAP: f32 = 6.0;
const ROW_PAD: f32 = 20.0;
/// Onde começa a descrição na linha e a folga embaixo dela.
const ROW_DESC_Y: f32 = 35.0;
const ROW_BOTTOM_PAD: f32 = 14.0;
/// Até 3 linhas de descrição.
const DESC_MAX_H: f32 = 50.0;
/// Botão só com ícone (ex.: a engrenagem dos plugins).
const ICON_BUTTON_W: f32 = 36.0;
/// Ícone + espaço antes do texto num botão.
const BUTTON_ICON: f32 = 20.0;
/// Logo dos plugins na lista e espaço do ícone das opções.
const ROW_LOGO: f32 = 34.0;
const ROW_ICON_W: f32 = 30.0;
const L_CHANGE: &str = "\u{E70F} Alterar";
const L_REMOVE: &str = "\u{E74D} Remover";
const CONTROL_H: f32 = 32.0;
const SLIDER_W: f32 = 210.0;
/// Largura do rótulo de valor à esquerda dos sliders.
const VALUE_W: f32 = 92.0;
const TOGGLE_W: f32 = 40.0;
/// Galeria de temas: colunas, altura dos cartões e espaço entre eles.
const GRID_COLS: usize = 4;
const CARD_H: f32 = 96.0;
const CARD_GAP: f32 = 10.0;
/// Linha de cor: campo hexadecimal e amostra.
const COLOR_FIELD_W: f32 = 112.0;
const SWATCH_W: f32 = 44.0;
const TOGGLE_H: f32 = 20.0;

const WM_SETTINGS_REFRESH: u32 = WM_APP + 20;
/// Abre o seletor de arquivo/pasta pendente (fora do empréstimo do estado).
const WM_SETTINGS_PICK: u32 = WM_APP + 22;
/// O gancho de teclado gravou uma combinação: wParam = modificadores, lParam = tecla.
const WM_RECORDED: u32 = WM_APP + 21;

const TIMER_FRAME: usize = 1;
const TIMER_RESET_CONFIRM: usize = 2;

// Glifos da Segoe Fluent Icons / Segoe MDL2 Assets.
const GLYPH_CHEVRON_LEFT: &str = "\u{E76B}";
const GLYPH_CHEVRON_RIGHT: &str = "\u{E76C}";
const GLYPH_CHEVRON_DOWN: &str = "\u{E70D}";

// --- Páginas e campos -----------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Page {
    General,
    Reveal,
    Behavior,
    Shortcut,
    Position,
    Appearance,
    Plugins,
    /// Configurações de um plugin (índice no host).
    Plugin(u16),
    /// Um item de uma lista de um plugin: (plugin, configuração, item).
    PluginItem(u16, u16, u16),
    /// Editor do tema em uso (dentro de Aparência).
    ThemeEditor,
}

impl Page {
    const ALL: [Page; 7] = [
        Page::General,
        Page::Reveal,
        Page::Behavior,
        Page::Shortcut,
        Page::Position,
        Page::Appearance,
        Page::Plugins,
    ];

    fn index(self) -> usize {
        match self {
            Page::Plugin(_) | Page::PluginItem(..) => Self::ALL.len() - 1,
            Page::ThemeEditor => Page::Appearance.index(),
            page => Self::ALL.iter().position(|p| *p == page).unwrap_or(0),
        }
    }

    fn nav(self) -> &'static str {
        match self {
            Page::General => "Geral",
            Page::Reveal => "Aparecer",
            Page::Behavior => "Comportamento",
            Page::Shortcut => "Atalho",
            Page::Position => "Posição",
            Page::Appearance | Page::ThemeEditor => "Aparência",
            Page::Plugins | Page::Plugin(_) | Page::PluginItem(..) => "Plugins",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Page::General => "Geral",
            Page::Reveal => "Aparecer e esconder",
            Page::Behavior => "Comportamento",
            Page::Shortcut => "Atalho de teclado",
            Page::Position => "Posição",
            Page::Appearance => "Aparência",
            Page::ThemeEditor => "Personalizar tema",
            Page::Plugins | Page::Plugin(_) | Page::PluginItem(..) => "Plugins",
        }
    }

    fn glyph(self) -> &'static str {
        match self {
            Page::General => "\u{E713}",    // Setting
            Page::Reveal => "\u{E962}",     // Mouse
            Page::Behavior => "\u{E7C4}",   // TaskView
            Page::Shortcut => "\u{E765}",   // KeyboardClassic
            Page::Position => "\u{E7F4}",   // TVMonitor
            Page::Appearance | Page::ThemeEditor => "\u{E790}", // Color
            Page::Plugins | Page::Plugin(_) | Page::PluginItem(..) => "\u{EA86}", // Puzzle
        }
    }

    fn hint(self) -> Option<&'static str> {
        match self {
            Page::Position => Some("Com esta página aberta, a ilha fica à vista: arraste-a no topo da tela."),
            Page::Appearance => Some("A ilha fica à vista enquanto você ajusta."),
            Page::Plugins => Some("Cada plugin é um programa à parte: só os ligados rodam e gastam memória."),
            _ => None,
        }
    }

    /// A ilha fica visível (e arrastável) enquanto esta página está aberta.
    fn previews(self) -> bool {
        matches!(self, Page::Position | Page::Appearance | Page::ThemeEditor)
    }

    fn from_name(name: &str) -> Option<Page> {
        let name = name.to_ascii_lowercase();
        if name == "tema" {
            return Some(Page::ThemeEditor);
        }
        if let Some(rest) = name.strip_prefix("plugin:") {
            // `plugin:<id>` ou `plugin:<id>:<lista>:<item>` (item de uma lista).
            let mut parts = rest.split(':');
            let id = parts.next()?;
            let (pi, si) = window::with_host(|h| {
                let pi = h.slots.iter().position(|s| s.id() == id)?;
                let si = parts.next().and_then(|key| h.slots[pi].manifest.settings.iter().position(|d| d.key == key));
                Some((pi, si))
            })
            .flatten()?;
            return match (si, parts.next().and_then(|i| i.parse::<u16>().ok())) {
                (Some(si), Some(ii)) => Some(Page::PluginItem(pi as u16, si as u16, ii)),
                _ => Some(Page::Plugin(pi as u16)),
            };
        }
        Self::ALL.iter().copied().find(|p| page_key(*p) == name)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Field {
    Autostart,
    HideFullscreen,
    OpenFolder,
    Reset,
    RevealOnHover,
    RevealDelay,
    TriggerZone,
    TriggerWidth,
    HideDelay,
    ExpandOnHover,
    ExpandDelay,
    CompactClick,
    AlwaysVisible,
    VisibleWhilePlaying,
    Hotkey,
    HotkeyAction,
    HotkeyOpens,
    AutoClose,
    Monitor,
    Position,
    Center,
    Size,
    CompactMaxWidth,
    ExpandedWidth,
    Opacity,
    Blur,
    Animation,
    PaletteHotkey,
    PinHotkey,
    // Plugins.
    InstallPlugin,
    OpenPluginsFolder,
    RestartPlugins,
    PluginToggle(u16),
    PluginOpen(u16),
    PluginRemove(u16),
    PluginRestart(u16),
    PluginLog(u16),
    /// Atalho de plugin na página de Atalhos (índice em `window::plugin_hotkeys()`).
    PluginHotkey(u16),
    /// Configuração `i` do plugin da página.
    Setting(u16),
    /// Campo `i` do item da página.
    ItemField(u16),
    ItemOpen(u16, u16),
    ItemUp(u16, u16),
    ItemRemove(u16, u16),
    ListAdd(u16),
    // Tema (Aparência e o editor).
    ThemeGrid,
    /// Cartão `i` da galeria (índice em `Settings::themes`).
    ThemeCard(u16),
    ThemeCustomize,
    ThemeFile,
    ThemeImport,
    ThemeExport,
    ThemeClipboard,
    ThemeCopy,
    ThemePaste,
    ThemeName,
    ThemeManage,
    ThemeDuplicate,
    ThemeDelete,
    /// Cor `i` de `theme::COLOR_FIELDS`.
    ThemeColor(u16),
    ThemeSystemAccent,
    ThemeGradient,
    ThemeCompactRadius,
    ThemeExpandedRadius,
    ThemeEars,
    ThemeBorder,
    ThemeFont,
    ThemeAdapt,
}

impl Field {
    /// Campo do tema (texto e cores são editados no tema, não no config).
    fn is_theme_text(self) -> bool {
        matches!(self, Field::ThemeName | Field::ThemeColor(_))
    }
}

impl Field {
    /// Ícone (Segoe Fluent Icons) mostrado à esquerda da linha, para as opções da ilha.
    fn glyph(self) -> Option<&'static str> {
        Some(match self {
            Field::Autostart => "\u{E7E8}",
            Field::HideFullscreen => "\u{E740}",
            Field::OpenFolder | Field::OpenPluginsFolder => "\u{E838}",
            Field::Reset => "\u{E777}",
            Field::RevealOnHover => "\u{E962}",
            Field::RevealDelay | Field::AutoClose => "\u{E916}",
            Field::TriggerZone => "\u{E9A6}",
            Field::TriggerWidth => "\u{E799}",
            Field::HideDelay => "\u{E823}",
            Field::ExpandOnHover => "\u{E1D9}",
            Field::ExpandDelay => "\u{E81C}",
            Field::CompactClick => "\u{E7C9}",
            Field::AlwaysVisible | Field::PinHotkey => "\u{E718}",
            Field::VisibleWhilePlaying => "\u{E8D6}",
            Field::Hotkey => "\u{E765}",
            Field::HotkeyAction => "\u{E8AB}",
            Field::HotkeyOpens => "\u{E8A7}",
            Field::Monitor => "\u{E7F4}",
            Field::Position => "\u{E759}",
            Field::Center => "\u{E8E3}",
            Field::Size => "\u{E8A3}",
            Field::CompactMaxWidth => "\u{E73F}",
            Field::ExpandedWidth => "\u{E740}",
            Field::Opacity => "\u{E706}",
            Field::Blur => "\u{E81E}",
            Field::Animation => "\u{E945}",
            Field::PaletteHotkey => "\u{E721}",
            Field::PluginHotkey(_) => "\u{E765}",
            Field::InstallPlugin => "\u{E896}",
            Field::RestartPlugins => "\u{E72C}",
            Field::ThemeGrid | Field::ThemeColor(_) | Field::ThemeSystemAccent => "\u{E790}",
            Field::ThemeCustomize => "\u{E771}",
            Field::ThemeFile => "\u{E8E5}",
            Field::ThemeClipboard => "\u{E77F}",
            Field::ThemeName => "\u{E8AC}",
            Field::ThemeManage => "\u{E8C8}",
            Field::ThemeGradient => "\u{E81E}",
            Field::ThemeCompactRadius | Field::ThemeExpandedRadius | Field::ThemeEars => "\u{E740}",
            Field::ThemeBorder => "\u{E739}",
            Field::ThemeFont => "\u{E8D2}",
            Field::ThemeAdapt => "\u{EA86}",
            _ => return None,
        })
    }

    /// Chave única (animações).
    fn key(self) -> u64 {
        let pair = |a: u16, b: u16| (a as u64) << 16 | b as u64;
        match self {
            Field::PluginToggle(i) => 1 << 32 | i as u64,
            Field::PluginOpen(i) => 2 << 32 | i as u64,
            Field::PluginRemove(i) => 3 << 32 | i as u64,
            Field::PluginRestart(i) => 4 << 32 | i as u64,
            Field::PluginLog(i) => 5 << 32 | i as u64,
            Field::Setting(i) => 6 << 32 | i as u64,
            Field::ItemField(i) => 7 << 32 | i as u64,
            Field::ItemOpen(a, b) => 8 << 32 | pair(a, b),
            Field::ItemUp(a, b) => 9 << 32 | pair(a, b),
            Field::ItemRemove(a, b) => 10 << 32 | pair(a, b),
            Field::ListAdd(i) => 11 << 32 | i as u64,
            Field::PluginHotkey(i) => 12 << 32 | i as u64,
            Field::ThemeCard(i) => 13 << 32 | i as u64,
            Field::ThemeColor(i) => 14 << 32 | i as u64,
            // Os demais: a posição na lista (estável o bastante para animações).
            other => {
                let simple = [
                    Field::Autostart, Field::HideFullscreen, Field::OpenFolder, Field::Reset,
                    Field::RevealOnHover, Field::RevealDelay, Field::TriggerZone, Field::TriggerWidth,
                    Field::HideDelay, Field::ExpandOnHover, Field::ExpandDelay, Field::CompactClick,
                    Field::AlwaysVisible, Field::VisibleWhilePlaying, Field::Hotkey, Field::HotkeyAction,
                    Field::HotkeyOpens, Field::AutoClose, Field::Monitor, Field::Position, Field::Center,
                    Field::Size, Field::Opacity, Field::Blur, Field::Animation, Field::PaletteHotkey,
                    Field::InstallPlugin, Field::OpenPluginsFolder, Field::RestartPlugins,
                    Field::CompactMaxWidth, Field::ExpandedWidth, Field::PinHotkey,
                    Field::ThemeGrid, Field::ThemeCustomize, Field::ThemeFile, Field::ThemeImport,
                    Field::ThemeExport, Field::ThemeClipboard, Field::ThemeCopy, Field::ThemePaste,
                    Field::ThemeName, Field::ThemeManage, Field::ThemeDuplicate, Field::ThemeDelete,
                    Field::ThemeSystemAccent, Field::ThemeGradient, Field::ThemeCompactRadius,
                    Field::ThemeExpandedRadius, Field::ThemeEars, Field::ThemeBorder, Field::ThemeFont,
                    Field::ThemeAdapt,
                ];
                simple.iter().position(|f| *f == other).unwrap_or(999) as u64 + 1
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum HotkeyKind {
    Toggle,
    Palette,
    Pin,
    /// Atalho de plugin: índice em `window::plugin_hotkeys()`.
    Plugin(u16),
}

/// Combinação gravada agora para o atalho `kind`.
fn hotkey_of(kind: HotkeyKind) -> Option<Hotkey> {
    match kind {
        HotkeyKind::Toggle => window::config().and_then(|c| c.toggle_hotkey),
        HotkeyKind::Palette => window::config().and_then(|c| c.palette_hotkey),
        HotkeyKind::Pin => window::config().and_then(|c| c.pin_hotkey),
        HotkeyKind::Plugin(i) => window::plugin_hotkeys().get(i as usize).and_then(|(d, _)| Hotkey::parse(&d.value)),
    }
}

/// Suspende (gravando um atalho novo) ou devolve todos os atalhos.
fn suspend_all_hotkeys(suspend: bool) {
    window::suspend_hotkey(suspend);
    window::suspend_palette_hotkey(suspend);
    window::suspend_pin_hotkey(suspend);
    window::suspend_plugin_hotkeys(suspend);
}

/// Seletor de arquivo/pasta pendente (abre fora do empréstimo do estado: é modal).
#[derive(Clone, Debug)]
enum Pick {
    Install,
    /// Escreve o caminho no campo.
    Path { field: Field, folder: bool, filter: Option<String> },
    /// Botão de plugin com seletor: manda o caminho como valor da ação.
    Action { plugin: String, key: String, folder: bool },
    /// "Adicionar" numa lista: cria o item com o caminho escolhido.
    ListAdd { plugin: u16, setting: u16, key: String, folder: bool, filter: Option<String> },
    /// Menu de um `Select`: grava a opção escolhida no campo.
    Select { field: Field, options: Vec<SettingOption>, current: String },
    /// Tema: importar um .json, exportar o em uso, escolher uma cor ou a fonte.
    ThemeImport,
    ThemeExport,
    ThemeColor(u16),
    ThemeFont,
}

#[derive(Clone, Copy, Debug)]
struct SliderSpec {
    value: f32,
    min: f32,
    max: f32,
    step: f32,
}

enum Control {
    Toggle(bool),
    /// Especificação e o texto do valor.
    Slider(SliderSpec, String),
    Segments(Vec<String>, usize),
    Cycle(String),
    /// Menu suspenso (valor atual; vazio = placeholder em cinza).
    Dropdown(String, bool),
    Button(String),
    /// Vários botões (da direita para a esquerda na ordem inversa).
    Buttons(Vec<(String, Field)>),
    /// Chave liga/desliga + botões à esquerda dela.
    ToggleButtons(bool, Vec<(String, Field)>),
    /// Seleção múltipla.
    Chips(Vec<(String, bool)>),
    /// Campo de texto (com botão "Procurar…" para caminhos).
    Text { value: String, placeholder: String, browse: bool },
    Hotkey(HotkeyKind),
    /// Galeria de temas (cartões em grade, abaixo do título).
    ThemeGrid,
    /// Amostra (abre o seletor de cores) + campo hexadecimal.
    Color(String),
    /// Só texto (cabeçalho de lista).
    None,
}

struct Row {
    field: Field,
    title: String,
    desc: String,
    /// Descrição em destaque de erro (ex.: atalho em uso).
    warn: bool,
    control: Control,
    enabled: bool,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Hit {
    Nav(Page),
    /// Linha inteira de uma chave liga/desliga.
    Toggle(Field),
    Slider(Field),
    Segment(Field, usize),
    Cycle(Field, i32),
    Dropdown(Field),
    Button(Field),
    HotkeyChange(HotkeyKind),
    HotkeyClear(HotkeyKind),
    Chip(Field, usize),
    Text(Field),
    Browse(Field),
    /// Amostra de cor (abre o seletor do Windows).
    Swatch(Field),
    Back,
}

struct Fonts {
    brand: IDWriteTextFormat,
    caption: IDWriteTextFormat,
    nav: IDWriteTextFormat,
    icon: IDWriteTextFormat,
    small_icon: IDWriteTextFormat,
    title_icon: IDWriteTextFormat,
    row_icon: IDWriteTextFormat,
    button_icon: IDWriteTextFormat,
    title: IDWriteTextFormat,
    hint: IDWriteTextFormat,
    row_title: IDWriteTextFormat,
    row_desc: IDWriteTextFormat,
    control: IDWriteTextFormat,
    value: IDWriteTextFormat,
    key: IDWriteTextFormat,
    field: IDWriteTextFormat,
}

impl Fonts {
    fn new(g: &Graphics) -> Result<Self> {
        let text = if g.has_font("Segoe UI Variable Text") { "Segoe UI Variable Text" } else { "Segoe UI" };
        let display = if g.has_font("Segoe UI Variable Display") { "Segoe UI Variable Display" } else { "Segoe UI" };
        let icons = if g.has_font("Segoe Fluent Icons") { "Segoe Fluent Icons" } else { "Segoe MDL2 Assets" };
        let (n, sb) = (DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD);
        let (lead, center, trail) =
            (DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_TRAILING);
        Ok(Self {
            brand: g.text_format(display, 15.0, sb, lead)?,
            caption: g.text_format(text, 12.0, n, lead)?,
            nav: g.text_format(text, 14.0, n, lead)?,
            icon: g.text_format(icons, 16.0, n, center)?,
            small_icon: g.text_format(icons, 12.0, n, center)?,
            title_icon: g.text_format(icons, 24.0, n, center)?,
            row_icon: g.text_format(icons, 16.0, n, center)?,
            button_icon: g.text_format(icons, 13.0, n, center)?,
            title: g.text_format(display, 28.0, sb, lead)?,
            hint: g.text_format(text, 13.0, n, lead)?,
            row_title: g.text_format(text, 14.0, n, lead)?,
            row_desc: {
                // Até duas linhas, com quebra por palavra.
                let f = g.text_format(text, 12.0, n, lead)?;
                unsafe {
                    f.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP)?;
                    f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR)?;
                }
                f
            },
            control: g.text_format(text, 13.0, n, center)?,
            value: g.text_format(text, 13.0, n, trail)?,
            key: g.text_format(text, 13.0, sb, center)?,
            field: {
                let f = g.text_format(text, 13.0, n, lead)?;
                unsafe {
                    f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                    f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                }
                f
            },
        })
    }
}

// --- Estado ---------------------------------------------------------------------------------

struct Settings {
    hwnd: HWND,
    graphics: Graphics,
    _target: DesktopWindowTarget,
    sprite: SpriteVisual,
    brush: CompositionSurfaceBrush,
    surface: CompositionDrawingSurface,
    scale: f32,
    fonts: Fonts,
    accent: D2D1_COLOR_F,
    icon: Option<HICON>,
    page: Page,
    hover: Option<Hit>,
    pressed: Option<Hit>,
    /// Slider sendo arrastado.
    dragging: Option<Field>,
    /// Último slider usado: as setas do teclado o ajustam.
    focus: Option<Field>,
    hits: Vec<(D2D_RECT_F, Hit)>,
    /// Geometria dos sliders desenhados: (campo, x da trilha, largura, especificação).
    sliders: Vec<(Field, f32, f32, SliderSpec)>,
    /// Valores animados (chave → valor atual).
    anims: Vec<(u64, f32)>,
    last_frame: Instant,
    animating: bool,
    tracking_mouse: bool,
    recording: bool,
    rec_kind: HotkeyKind,
    hotkey_error: Option<(HotkeyKind, String)>,
    monitors: Vec<MonitorDesc>,
    autostart: bool,
    /// "Restaurar padrões" pede um segundo clique para confirmar.
    confirm_reset: bool,
    /// "Remover" (plugin ou item de lista) pede um segundo clique.
    confirm_remove: Option<Field>,
    /// Rolagem do conteúdo (alvo; o desenho anima até ele).
    scroll: f32,
    max_scroll: f32,
    /// Campo de texto sendo editado.
    editing: Option<(Field, TextEdit)>,
    pick: Option<Pick>,
    /// Aviso no topo da página (texto, erro?).
    notice: Option<(String, bool)>,
    /// Temas da galeria (prontos + do usuário), relidos ao entrar em Aparência.
    themes: Vec<theme::Entry>,
}

thread_local! {
    static SETTINGS: RefCell<Option<Settings>> = const { RefCell::new(None) };
    static SETTINGS_HWND: Cell<Option<HWND>> = const { Cell::new(None) };
    static CLASS_REGISTERED: Cell<bool> = const { Cell::new(false) };
    // Gravação do atalho (gancho de teclado de baixo nível).
    static HOOK: Cell<Option<HHOOK>> = const { Cell::new(None) };
    static REC_MODS: Cell<u32> = const { Cell::new(0) };
    static REC_DONE: Cell<bool> = const { Cell::new(false) };
    /// A Win foi apertada sem nada antes e nada mais desceu desde então.
    static REC_WIN_ALONE: Cell<bool> = const { Cell::new(false) };
}

fn with_settings<R>(f: impl FnOnce(&mut Settings) -> R) -> Option<R> {
    SETTINGS.with(|cell| cell.try_borrow_mut().ok()?.as_mut().map(f))
}

// --- API ------------------------------------------------------------------------------------

/// Abre a janela (ou traz para a frente, se já estiver aberta).
pub fn open() {
    open_page(None);
}

/// Abre direto numa página (`--settings=posicao`, para testes e atalhos).
pub fn open_page(page: Option<&str>) {
    let page = page.and_then(Page::from_name);
    if let Some(hwnd) = SETTINGS_HWND.with(Cell::get) {
        unsafe {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
            if std::env::var_os("ISLAND_TEST_NOACTIVATE").is_none() {
                let _ = SetForegroundWindow(hwnd);
            }
        }
        if let Some(page) = page {
            with_settings(|s| s.go_to(page));
        }
        return;
    }
    if let Err(e) = create(page.unwrap_or(Page::General)) {
        eprintln!("não foi possível abrir as configurações: {e:?}");
    }
}

/// A janela das configurações, se aberta.
pub fn window_handle() -> Option<HWND> {
    SETTINGS_HWND.with(Cell::get)
}

/// A janela de configurações está aberta?
pub fn is_open() -> bool {
    SETTINGS_HWND.with(|h| h.get().is_some())
}

pub fn close() {
    if let Some(hwnd) = SETTINGS_HWND.with(Cell::get) {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
}

/// A configuração mudou por fora (ex.: arrasto da ilha): redesenha.
pub fn refresh() {
    if let Some(hwnd) = SETTINGS_HWND.with(Cell::get) {
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_SETTINGS_REFRESH, WPARAM(0), LPARAM(0));
        }
    }
}

/// Entradas da paleta de comandos: (página, título, palavras-chave).
pub fn search_entries() -> Vec<(String, String, Vec<String>)> {
    Page::ALL
        .iter()
        .map(|p| {
            let keywords = match p {
                Page::General => &["iniciar com o windows", "autostart", "tela cheia", "fullscreen", "restaurar padrões", "pasta"][..],
                Page::Reveal => &["aparecer", "mouse", "hover", "atraso", "delay", "área", "esconder", "topo"][..],
                Page::Behavior => &["expandir", "clique", "sempre visível", "música", "tocando"][..],
                Page::Shortcut => &["atalho", "tecla", "hotkey", "teclado", "paleta", "combinação"][..],
                Page::Position => &["posição", "monitor", "tela", "centralizar", "esquerda", "direita"][..],
                Page::Appearance => &[
                    "tamanho", "opacidade", "transparência", "blur", "vidro", "animação", "velocidade", "tema", "temas",
                    "cores", "claro", "escuro", "dracula", "monokai", "sublime", "nord", "solarized", "gruvbox",
                    "catppuccin", "importar tema", "exportar tema",
                ][..],
                _ => &["plugins", "extensões", "instalar", "remover", "desinstalar"][..],
            };
            (page_key(*p), p.title().to_string(), keywords.iter().map(|k| k.to_string()).collect())
        })
        .chain(std::iter::once((
            "tema".to_string(),
            "Personalizar tema".to_string(),
            ["tema", "cores", "cor do texto", "fundo", "fonte", "borda", "contorno", "gradiente", "cantos", "orelhas", "destaque"]
                .iter()
                .map(|k| k.to_string())
                .collect(),
        )))
        .collect()
}

/// Abre a página de plugins e o seletor (.zip ou plugin.json) para instalar um.
pub fn install_plugin_dialog() {
    open_page(Some("plugins"));
    with_settings(|s| s.request_pick(Pick::Install));
}

/// Instala o pacote (`--install=<.zip|pasta>`) e mostra o resultado na página de plugins.
pub fn install_package_path(path: &str) {
    open_page(Some("plugins"));
    with_settings(|s| s.picked(Pick::Install, path.to_string()));
}

/// Nome da página para `--settings=` e a paleta (sem acentos).
fn page_key(page: Page) -> String {
    page.nav().to_lowercase().replace('ç', "c").replace('ã', "a").replace('ê', "e").replace('é', "e")
}

// --- Plugins (dados vindos do host) ---------------------------------------------------------

#[derive(Clone)]
struct PluginInfo {
    id: String,
    name: String,
    description: String,
    version: String,
    bundled: bool,
    enabled: bool,
    state: RunState,
    status: String,
    defs: Vec<SettingDef>,
    values: Map<String, Value>,
}

impl PluginInfo {
    /// Linha de estado (texto, é aviso?).
    fn state_line(&self) -> (String, bool) {
        if !self.enabled {
            return ("Desligado".into(), false);
        }
        match self.state {
            RunState::Running if !self.status.is_empty() => (format!("Rodando · {}", self.status), false),
            RunState::Running => ("Rodando".into(), false),
            RunState::Stopped => ("Iniciando…".into(), false),
            RunState::Failed => ("Parou de responder várias vezes. Veja o log e reinicie.".into(), true),
            RunState::Missing => ("Executável não encontrado: compile ou reinstale o plugin.".into(), true),
        }
    }

    fn list_item(&self, si: u16, ii: u16) -> Option<Value> {
        let def = self.defs.get(si as usize)?;
        self.values.get(&def.key)?.as_array()?.get(ii as usize).cloned()
    }
}

/// Logo SVG do plugin `i` (na ordem da lista).
fn plugin_logo(i: u16) -> Option<String> {
    window::with_host(|h| h.slots.get(i as usize).and_then(|s| s.logo.clone())).flatten()
}

/// Glifo do plugin `i` (quando não tem logo).
fn plugin_glyph(i: u16) -> String {
    let icon = window::with_host(|h| h.slots.get(i as usize).map(|s| s.manifest.icon.clone())).flatten().unwrap_or_default();
    match u32::from_str_radix(icon.trim(), 16).ok().and_then(char::from_u32) {
        Some(c) if (4..=5).contains(&icon.trim().len()) => c.to_string(),
        _ if !icon.trim().is_empty() => icon.trim().to_string(),
        _ => "\u{EA86}".into(),
    }
}

fn plugin_infos() -> Vec<PluginInfo> {
    let config = window::config().unwrap_or_default();
    window::with_host(|h| {
        h.slots
            .iter()
            .map(|s| PluginInfo {
                id: s.id().to_string(),
                name: s.manifest.name.clone(),
                description: s.manifest.description.clone(),
                version: s.manifest.version.clone(),
                bundled: s.bundled,
                enabled: config.plugin_enabled(s.id()),
                state: s.state,
                status: s.status.clone(),
                defs: s.settings_defs(),
                values: s.settings.clone(),
            })
            .collect()
    })
    .unwrap_or_default()
}

/// Item com os valores dos campos `Select` trocados pelo rótulo da opção (o id de um banco
/// vira o nome dele no título da lista).
fn with_labels(item: &Value, fields: &[SettingDef]) -> Value {
    let mut item = item.clone();
    for f in fields {
        if let SettingKind::Select { options, .. } = &f.kind {
            if let Some(v) = item.get(&f.key).and_then(Value::as_str).filter(|v| !v.is_empty()) {
                let scope = select_filter(&f.kind).and_then(|k| item.get(k)).and_then(Value::as_str).unwrap_or("");
                let found = options.iter().find(|o| o.value == v && o.scope.as_deref() == Some(scope).filter(|s| !s.is_empty()));
                if let Some(o) = found.or_else(|| options.iter().find(|o| o.value == v)) {
                    // "Status · status" → "Status"; com contexto: "Cards · Projeto X".
                    let label = o.label.split(" · ").next().unwrap_or(&o.label).to_string();
                    let label = match &o.detail {
                        Some(d) if !d.is_empty() => format!("{label} · {d}"),
                        _ => label,
                    };
                    item[&f.key] = json!(label);
                }
            }
        }
    }
    item
}

/// Campo do qual as opções de um `Select` dependem (`filter_by`).
fn select_filter(kind: &SettingKind) -> Option<&str> {
    match kind {
        SettingKind::Select { filter_by, .. } => filter_by.as_deref().filter(|k| !k.is_empty()),
        _ => None,
    }
}

/// O campo com só as opções que valem para o valor do campo irmão (`filter_by`): as sem
/// `scope` e as daquele valor. Irmão vazio: todas.
fn scoped(def: &SettingDef, siblings: &Value) -> SettingDef {
    let mut def = def.clone();
    let wanted = select_filter(&def.kind).and_then(|k| siblings.get(k)).and_then(Value::as_str).unwrap_or("").to_string();
    if let SettingKind::Select { options, filter_by: Some(_), .. } = &mut def.kind {
        if !wanted.is_empty() {
            options.retain(|o| o.scope.as_deref().is_none_or(|s| s == wanted));
        }
    }
    def
}

/// Título/subtítulo de um item: o valor do campo `key` (ou um modelo com `{campo}`). Num
/// modelo com partes separadas por " · ", some a parte cujos campos estão todos vazios.
fn fill_template(template: &str, item: &Value) -> String {
    if template.contains(" · ") && template.contains('{') {
        return template
            .split(" · ")
            .filter_map(|part| {
                let filled = fill_part(part, item);
                let keys = part.split('{').skip(1).filter_map(|r| r.split_once('}').map(|(k, _)| k));
                let any = keys.clone().count() == 0 || keys.into_iter().any(|k| !fill_part(&format!("{{{k}}}"), item).trim().is_empty());
                any.then_some(filled)
            })
            .collect::<Vec<_>>()
            .join(" · ");
    }
    fill_part(template, item)
}

fn fill_part(template: &str, item: &Value) -> String {
    let field = |key: &str| match item.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(v) => v.to_string(),
    };
    if !template.contains('{') {
        return field(template);
    }
    let mut out = String::new();
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let Some(end) = rest[start..].find('}') else { break };
        out.push_str(&field(&rest[start + 1..start + end]));
        rest = &rest[start + end + 1..];
    }
    out.push_str(rest);
    out
}

/// Item novo de uma lista, com os padrões (e o caminho escolhido, se houver).
fn new_item(fields: &[SettingDef], picked: Option<(&str, &str)>) -> Value {
    let mut item = Map::new();
    for f in fields {
        if !matches!(f.kind, SettingKind::Button { .. }) {
            item.insert(f.key.clone(), f.default_value());
        }
    }
    if let Some((key, path)) = picked {
        item.insert(key.to_string(), json!(path));
        // Nome a partir do arquivo/pasta.
        if item.get("name").is_some_and(|v| v.as_str().is_some_and(str::is_empty)) {
            let name = std::path::Path::new(path)
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default();
            item.insert("name".into(), json!(name));
        }
    }
    Value::Object(item)
}

/// Linha de configuração gerada a partir do esquema do plugin.
fn setting_row(field: Field, def: &SettingDef, value: &Value) -> Row {
    let control = match &def.kind {
        SettingKind::Toggle { .. } => Control::Toggle(value.as_bool().unwrap_or(false)),
        SettingKind::Slider { min, max, step, unit, min_label, .. } => {
            let v = value.as_f64().unwrap_or(*min);
            let label = match min_label {
                Some(l) if v <= *min => l.clone(),
                _ => {
                    let num = if step.fract() == 0.0 { format!("{}", v.round()) } else { format!("{v:.1}").replace('.', ",") };
                    format!("{num}{unit}")
                }
            };
            Control::Slider(SliderSpec { value: v as f32, min: *min as f32, max: *max as f32, step: *step as f32 }, label)
        }
        SettingKind::Choice { options, .. } => {
            let current = options.iter().position(|o| Some(o.value.as_str()) == value.as_str()).unwrap_or(0);
            let total: usize = options.iter().map(|o| o.label.chars().count()).sum();
            if options.len() <= 4 && total <= 32 {
                Control::Segments(options.iter().map(|o| o.label.clone()).collect(), current)
            } else {
                Control::Cycle(options.get(current).map(|o| o.label.clone()).unwrap_or_default())
            }
        }
        SettingKind::Multi { options, .. } => {
            let selected: Vec<&str> = value.as_array().map(|a| a.iter().filter_map(|v| v.as_str()).collect()).unwrap_or_default();
            Control::Chips(options.iter().map(|o| (o.label.clone(), selected.contains(&o.value.as_str()))).collect())
        }
        SettingKind::Text { placeholder, .. } => Control::Text {
            value: value.as_str().unwrap_or("").to_string(),
            placeholder: placeholder.clone(),
            browse: false,
        },
        SettingKind::Path { folder, .. } => Control::Text {
            value: value.as_str().unwrap_or("").to_string(),
            placeholder: if *folder { "Nenhuma pasta".into() } else { "Nenhum arquivo".into() },
            browse: true,
        },
        SettingKind::Select { options, placeholder, .. } => {
            let current = value.as_str().unwrap_or("");
            match options.iter().find(|o| o.value == current) {
                Some(o) => Control::Dropdown(o.full_label(), true),
                // Escolhido antes, mas a lista ainda não chegou do plugin: mostra o valor.
                None if !current.is_empty() && options.is_empty() => Control::Dropdown("Carregando…".into(), false),
                // Escolhido, mas fora das opções de agora (ainda carregando, ou de outro banco):
                // mostra o valor em vez de parecer apagado.
                None if !current.is_empty() => Control::Dropdown(current.to_string(), true),
                None => Control::Dropdown(
                    if options.is_empty() && placeholder.is_empty() { "Nenhuma opção".into() } else { placeholder.clone() },
                    false,
                ),
            }
        }
        SettingKind::Button { label, .. } => Control::Button(label.clone()),
        // A página do plugin troca pelo controle de atalho (precisa do índice registrado).
        SettingKind::List { .. } | SettingKind::Hotkey { .. } => Control::None,
    };
    Row { field, title: def.title.clone(), desc: def.description.clone(), warn: false, control, enabled: true }
}

/// Menu suspenso (modal) com as opções `(valor, rótulo)` na posição do cursor; devolve o
/// valor escolhido.
/// Itens do menu de um `Select`: as opções sem grupo primeiro, depois um submenu por grupo
/// (na ordem em que aparecem). O contexto (`detail`) vai à direita, fora dos submenus.
fn menu_layout(options: &[SettingOption]) -> (Vec<usize>, Vec<(String, Vec<usize>)>) {
    let mut flat = Vec::new();
    let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
    for (i, o) in options.iter().enumerate() {
        match o.group.as_deref().filter(|g| !g.is_empty()) {
            None => flat.push(i),
            Some(g) => match groups.iter_mut().find(|(name, _)| name == g) {
                Some((_, items)) => items.push(i),
                None => groups.push((g.to_string(), vec![i])),
            },
        }
    }
    // Um grupo só (ex.: filtrado pelo campo ao lado): sem submenu.
    if groups.len() == 1 {
        flat.extend(groups.remove(0).1);
    }
    (flat, groups)
}

fn pick_option(owner: HWND, options: &[SettingOption], current: &str) -> Option<String> {
    // "&" marcaria um atalho no menu.
    let text = |s: &str| HSTRING::from(s.replace('&', "&&"));
    unsafe {
        let menu = CreatePopupMenu().ok()?;
        let (flat, groups) = menu_layout(options);
        let check = |i: usize| if options[i].value == current { MF_CHECKED } else { MF_UNCHECKED };
        for &i in &flat {
            let o = &options[i];
            let label = match &o.detail {
                Some(d) if !d.is_empty() => format!("{}\t{d}", o.label),
                _ => o.label.clone(),
            };
            let _ = AppendMenuW(menu, MF_STRING | check(i), i + 1, &text(&label));
        }
        if !flat.is_empty() && !groups.is_empty() {
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        }
        for (name, items) in &groups {
            let Ok(sub) = CreatePopupMenu() else { continue };
            for &i in items {
                let _ = AppendMenuW(sub, MF_STRING | check(i), i + 1, &text(&options[i].label));
            }
            let mark = if items.iter().any(|&i| options[i].value == current) { MF_CHECKED } else { MF_UNCHECKED };
            let _ = AppendMenuW(menu, MF_POPUP | mark, sub.0 as usize, &text(name));
        }
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let flags = TPM_RETURNCMD | TPM_NONOTIFY | TPM_LEFTALIGN | TPM_TOPALIGN;
        let chosen = TrackPopupMenuEx(menu, flags.0, pt.x, pt.y, owner, None).0 as usize;
        // Destrói os submenus junto.
        let _ = DestroyMenu(menu);
        (chosen > 0).then(|| options.get(chosen - 1).map(|o| o.value.clone())).flatten()
    }
}

fn shell_open(target: &str) {
    unsafe {
        ShellExecuteW(None, w!("open"), &HSTRING::from(target), None, None, SW_SHOWNORMAL);
    }
}

/// Seletor de arquivo ou pasta do Windows (modal). `filter`: "Nome|*.a;*.b".
fn pick_path(owner: HWND, folder: bool, filter: Option<&str>) -> Option<String> {
    use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER};
    use windows::core::PCWSTR;
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{FileOpenDialog, IFileOpenDialog, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, SIGDN_FILESYSPATH};
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let mut options = dialog.GetOptions().ok()?;
        options |= FOS_FORCEFILESYSTEM;
        if folder {
            options |= FOS_PICKFOLDERS;
        }
        dialog.SetOptions(options).ok()?;
        let (name, spec) = filter.map(|f| f.split_once('|').unwrap_or(("Arquivos", f))).unwrap_or(("", ""));
        let (name, spec) = (HSTRING::from(name), HSTRING::from(spec));
        let (all_name, all_spec) = (HSTRING::from("Todos os arquivos"), HSTRING::from("*.*"));
        if !folder && !spec.is_empty() {
            let specs = [
                COMDLG_FILTERSPEC { pszName: PCWSTR(name.as_ptr()), pszSpec: PCWSTR(spec.as_ptr()) },
                COMDLG_FILTERSPEC { pszName: PCWSTR(all_name.as_ptr()), pszSpec: PCWSTR(all_spec.as_ptr()) },
            ];
            let _ = dialog.SetFileTypes(&specs);
        }
        dialog.Show(Some(owner)).ok()?;
        let item = dialog.GetResult().ok()?;
        let path = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let text = path.to_string().ok();
        CoTaskMemFree(Some(path.0 as *const _));
        text
    }
}

/// Salvar como… do Windows (modal). `filter`: "Nome|*.ext".
fn save_path(owner: HWND, file_name: &str, filter: &str) -> Option<String> {
    use windows::core::PCWSTR;
    use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER};
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{FileSaveDialog, IFileSaveDialog, FOS_FORCEFILESYSTEM, FOS_OVERWRITEPROMPT, SIGDN_FILESYSPATH};
    unsafe {
        let dialog: IFileSaveDialog = CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let options = dialog.GetOptions().ok()?;
        dialog.SetOptions(options | FOS_FORCEFILESYSTEM | FOS_OVERWRITEPROMPT).ok()?;
        let (name, spec) = filter.split_once('|').unwrap_or(("Arquivos", filter));
        let (name, spec) = (HSTRING::from(name), HSTRING::from(spec));
        let specs = [COMDLG_FILTERSPEC { pszName: PCWSTR(name.as_ptr()), pszSpec: PCWSTR(spec.as_ptr()) }];
        let _ = dialog.SetFileTypes(&specs);
        let _ = dialog.SetDefaultExtension(w!("json"));
        let _ = dialog.SetFileName(&HSTRING::from(file_name));
        dialog.Show(Some(owner)).ok()?;
        let item = dialog.GetResult().ok()?;
        let path = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let text = path.to_string().ok();
        CoTaskMemFree(Some(path.0 as *const _));
        text
    }
}

thread_local! {
    /// Cores personalizadas do seletor de cores (valem enquanto a ilha roda).
    static CUSTOM_COLORS: RefCell<[windows::Win32::Foundation::COLORREF; 16]> = RefCell::new([Default::default(); 16]);
}

/// Seletor de cores do Windows (modal). Mantém o alfa de `current`.
fn choose_color(owner: HWND, current: Rgba) -> Option<Rgba> {
    use windows::Win32::Foundation::COLORREF;
    use windows::Win32::UI::Controls::Dialogs::{ChooseColorW, CC_ANYCOLOR, CC_FULLOPEN, CC_RGBINIT, CHOOSECOLORW};
    CUSTOM_COLORS.with(|custom| {
        let mut custom = custom.borrow_mut();
        let mut cc = CHOOSECOLORW {
            lStructSize: std::mem::size_of::<CHOOSECOLORW>() as u32,
            hwndOwner: owner,
            rgbResult: COLORREF(current.r as u32 | (current.g as u32) << 8 | (current.b as u32) << 16),
            lpCustColors: custom.as_mut_ptr(),
            Flags: CC_FULLOPEN | CC_RGBINIT | CC_ANYCOLOR,
            ..Default::default()
        };
        if !unsafe { ChooseColorW(&mut cc) }.as_bool() {
            return None;
        }
        let v = cc.rgbResult.0;
        Some(Rgba::new((v & 0xFF) as u8, (v >> 8 & 0xFF) as u8, (v >> 16 & 0xFF) as u8, current.a))
    })
}

/// O tema em uso (id do config e o tema; o Escuro se o id não existir mais).
fn active_theme() -> (String, Theme) {
    let id = window::config().map(|c| c.theme).unwrap_or_else(|| theme::DEFAULT_ID.to_string());
    match theme::load(&id) {
        Some(t) => (id, t),
        // Arquivo apagado por fora: é o Escuro (e não um tema do usuário para excluir/regravar).
        None => (theme::DEFAULT_ID.to_string(), Theme::default()),
    }
}

/// Opções do menu de fontes: padrão, sugestões instaladas e as demais por letra.
fn font_options(families: &[String]) -> Vec<SettingOption> {
    const SUGGESTED: [&str; 12] = [
        "Segoe UI", "Cascadia Code", "Cascadia Mono", "JetBrains Mono", "Fira Code", "Inter", "Roboto",
        "Aptos", "Bahnschrift", "Consolas", "Calibri", "Verdana",
    ];
    let option = |value: &str, label: &str, group: Option<String>| SettingOption { group, ..SettingOption::new(value, label) };
    let mut out = vec![option("", "Padrão (Segoe UI Variable)", None)];
    for s in SUGGESTED {
        if families.iter().any(|f| f.eq_ignore_ascii_case(s)) {
            out.push(option(s, s, None));
        }
    }
    for f in families {
        // Fontes de símbolos/ícones não servem para texto.
        let lower = f.to_lowercase();
        if lower.contains("icons") || lower.contains("mdl2") || lower.contains("symbol") || lower.contains("wingdings") || lower.contains("webdings") {
            continue;
        }
        let letter = f.chars().next().map(|c| c.to_uppercase().collect::<String>()).unwrap_or_default();
        let group = if letter.chars().all(|c| c.is_alphabetic()) { letter } else { "#".into() };
        out.push(option(f, f, Some(group)));
    }
    out
}

// --- Janela ---------------------------------------------------------------------------------

fn accent_color() -> D2D1_COLOR_F {
    let (r, g, b) = accent_rgb();
    rgba(r, g, b, 1.0)
}

/// Cor de destaque do Windows (tom claro 2, o que o sistema usa no tema escuro).
pub fn accent_rgb() -> (u8, u8, u8) {
    UISettings::new()
        .and_then(|ui| ui.GetColorValue(UIColorType::AccentLight2))
        .map(|c| (c.R, c.G, c.B))
        .unwrap_or((0x99, 0xEB, 0xFF))
}

fn create(page: Page) -> Result<()> {
    let (compositor, graphics) = window::graphics().ok_or_else(windows::core::Error::empty)?;
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class_name = w!("DynamicIslandSettings");
        if !CLASS_REGISTERED.with(Cell::get) {
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(wndproc),
                hInstance: instance.into(),
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                lpszClassName: class_name,
                ..Default::default()
            };
            if RegisterClassExW(&wc) == 0 {
                return Err(windows::core::Error::from_win32());
            }
            CLASS_REGISTERED.with(|c| c.set(true));
        }

        // No monitor da ilha, centralizada na área útil.
        let monitor = window::current_monitor()
            .unwrap_or_else(|| MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY));
        let (mut dpi, mut dpi_y) = (96u32, 96u32);
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y);
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
        let ex_style = WS_EX_NOREDIRECTIONBITMAP;
        let frame_size = |dpi: u32| {
            let scale = dpi.max(48) as f32 / 96.0;
            let mut frame = RECT {
                left: 0,
                top: 0,
                right: (CLIENT_W * scale).round() as i32,
                bottom: (CLIENT_H * scale).round() as i32,
            };
            let _ = AdjustWindowRectExForDpi(&mut frame, style, false, ex_style, dpi);
            (frame.right - frame.left, frame.bottom - frame.top)
        };
        let (w, h) = frame_size(dpi);
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(monitor, &mut info);
        let work = info.rcWork;
        let mut x = work.left + (work.right - work.left - w) / 2;
        let mut y = work.top + (work.bottom - work.top - h) / 2;
        // Para capturas de teste fora da tela: ISLAND_SETTINGS_AT="x,y".
        if let Some((ax, ay)) = std::env::var("ISLAND_SETTINGS_AT")
            .ok()
            .and_then(|v| v.split_once(',').map(|(a, b)| (a.trim().parse().ok(), b.trim().parse().ok())))
            .and_then(|(a, b)| Some((a?, b?)))
        {
            (x, y) = (ax, ay);
        }

        let hwnd = CreateWindowExW(
            ex_style,
            class_name,
            w!("Configurações · Dynamic Island"),
            style,
            x,
            y,
            w,
            h,
            None,
            None,
            Some(instance.into()),
            None,
        )?;
        // Nasceu num monitor com outra escala (posição forçada): usa o DPI real da janela.
        let actual = GetDpiForWindow(hwnd);
        if actual != 0 && actual != dpi {
            dpi = actual;
            let (w, h) = frame_size(dpi);
            let _ = SetWindowPos(hwnd, None, 0, 0, w, h, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
        let scale = dpi.max(48) as f32 / 96.0;

        // Barra de título escura + Mica atrás da área cliente (transparente).
        let dark = windows::core::BOOL::from(true);
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const _ as _,
            std::mem::size_of::<windows::core::BOOL>() as u32,
        );
        let backdrop = DWMSBT_MAINWINDOW;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            &backdrop as *const _ as _,
            std::mem::size_of::<DWM_SYSTEMBACKDROP_TYPE>() as u32,
        );
        let margins = MARGINS { cxLeftWidth: -1, cxRightWidth: -1, cyTopHeight: -1, cyBottomHeight: -1 };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);

        let icon = tray::create_icon(false).ok();
        if let Some(icon) = icon {
            for kind in [ICON_SMALL, ICON_BIG] {
                SendMessageW(hwnd, WM_SETICON, Some(WPARAM(kind as usize)), Some(LPARAM(icon.0 as isize)));
            }
        }

        let target = create_window_target(&compositor, hwnd)?;
        let sprite = compositor.CreateSpriteVisual()?;
        let (pw, ph) = (CLIENT_W * scale, CLIENT_H * scale);
        let surface = graphics.surface(pw, ph)?;
        let brush = compositor.CreateSurfaceBrushWithSurface(&surface)?;
        brush.SetStretch(CompositionStretch::Fill)?;
        sprite.SetBrush(&brush)?;
        sprite.SetSize(Vector2 { X: pw.round(), Y: ph.round() })?;
        target.SetRoot(&sprite)?;

        let fonts = Fonts::new(&graphics)?;
        SETTINGS.with(|cell| {
            *cell.borrow_mut() = Some(Settings {
                hwnd,
                graphics,
                _target: target,
                sprite,
                brush,
                surface,
                scale,
                fonts,
                accent: accent_color(),
                icon,
                page,
                hover: None,
                pressed: None,
                dragging: None,
                focus: None,
                hits: Vec::new(),
                sliders: Vec::new(),
                anims: Vec::new(),
                last_frame: Instant::now(),
                animating: false,
                tracking_mouse: false,
                recording: false,
                rec_kind: HotkeyKind::Toggle,
                hotkey_error: None,
                monitors: window::monitors(),
                autostart: tray::autostart_enabled(),
                confirm_reset: false,
                confirm_remove: None,
                scroll: 0.0,
                max_scroll: 0.0,
                editing: None,
                pick: None,
                notice: None,
                themes: theme::list(),
            })
        });
        SETTINGS_HWND.with(|c| c.set(Some(hwnd)));
        with_settings(|s| s.redraw());
        // Testes automatizados: mostra sem ativar (não rouba o foco de quem usa o PC).
        if std::env::var_os("ISLAND_TEST_NOACTIVATE").is_some() {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            // Capturas automáticas: por cima de tudo, sem roubar o foco de quem usa o PC.
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        } else {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
        }
        window::set_preview(page.previews());
    }
    Ok(())
}

/// Fim da janela: solta o gancho de teclado, devolve o atalho e libera tudo.
fn teardown() {
    let state = SETTINGS.with(|cell| cell.try_borrow_mut().ok().and_then(|mut s| s.take()));
    SETTINGS_HWND.with(|c| c.set(None));
    unhook_keyboard();
    window::set_preview(false);
    if let Some(state) = state {
        if state.recording {
            // Gravando ao fechar: todos os atalhos voltam (todos foram suspensos).
            suspend_all_hotkeys(false);
        }
        if let Some(icon) = state.icon {
            unsafe {
                let _ = DestroyIcon(icon);
            }
        }
        // Solta superfície e visuals primeiro; depois o device devolve a memória.
        let graphics = state.graphics.clone();
        drop(state);
        graphics.trim();
    }
}

// --- Desenho --------------------------------------------------------------------------------

fn white(a: f32) -> D2D1_COLOR_F {
    rgba(255, 255, 255, a)
}

fn with_alpha(c: D2D1_COLOR_F, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { a: c.a * a, ..c }
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn lerp_color(a: D2D1_COLOR_F, b: D2D1_COLOR_F, t: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r: lerp(a.r, b.r, t), g: lerp(a.g, b.g, t), b: lerp(a.b, b.b, t), a: lerp(a.a, b.a, t) }
}

fn contains(r: &D2D_RECT_F, x: f32, y: f32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

/// Primitivas com um pincel reaproveitado.
struct Painter<'a> {
    dc: &'a ID2D1DeviceContext,
    brush: ID2D1SolidColorBrush,
}

impl Painter<'_> {
    fn fill(&self, r: D2D_RECT_F, radius: f32, color: D2D1_COLOR_F) {
        unsafe {
            self.brush.SetColor(&color);
            self.dc.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: radius, radiusY: radius }, &self.brush);
        }
    }

    fn stroke(&self, r: D2D_RECT_F, radius: f32, color: D2D1_COLOR_F, width: f32) {
        let half = width / 2.0;
        let r = D2D_RECT_F { left: r.left + half, top: r.top + half, right: r.right - half, bottom: r.bottom - half };
        unsafe {
            self.brush.SetColor(&color);
            self.dc.DrawRoundedRectangle(
                &D2D1_ROUNDED_RECT { rect: r, radiusX: radius, radiusY: radius },
                &self.brush,
                width,
                None,
            );
        }
    }

    /// Retângulo arredondado com gradiente linear de `a` para `b`.
    fn fill_gradient(&self, r: D2D_RECT_F, radius: f32, a: D2D1_COLOR_F, b: D2D1_COLOR_F, horizontal: bool) {
        use windows::Win32::Graphics::Direct2D::{
            Common::D2D1_GRADIENT_STOP, ID2D1RenderTarget, D2D1_EXTEND_MODE_CLAMP, D2D1_GAMMA_2_2,
            D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES,
        };
        let rt: &ID2D1RenderTarget = self.dc;
        let stops = [D2D1_GRADIENT_STOP { position: 0.0, color: a }, D2D1_GRADIENT_STOP { position: 1.0, color: b }];
        unsafe {
            let Ok(collection) = rt.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP) else { return };
            let end = if horizontal { Vector2 { X: r.right, Y: r.top } } else { Vector2 { X: r.left, Y: r.bottom } };
            let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: Vector2 { X: r.left, Y: r.top }, endPoint: end };
            let Ok(brush) = rt.CreateLinearGradientBrush(&props, None, &collection) else { return };
            rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: radius, radiusY: radius }, &brush);
        }
    }

    fn circle(&self, cx: f32, cy: f32, radius: f32, color: D2D1_COLOR_F) {
        unsafe {
            self.brush.SetColor(&color);
            self.dc.FillEllipse(
                &D2D1_ELLIPSE { point: Vector2 { X: cx, Y: cy }, radiusX: radius, radiusY: radius },
                &self.brush,
            );
        }
    }

    /// Documento SVG ocupando `r` (no transform atual, que já tem a escala de DPI).
    fn svg(&self, data: &str, r: D2D_RECT_F) {
        unsafe {
            let mut saved = Matrix3x2::default();
            self.dc.GetTransform(&mut saved);
            self.dc.SetTransform(&(Matrix3x2::translation(r.left, r.top) * saved));
            let _ = Graphics::draw_svg(self.dc, data, r.right - r.left, r.bottom - r.top);
            self.dc.SetTransform(&saved);
        }
    }

    fn text(&self, format: &IDWriteTextFormat, text: &str, r: D2D_RECT_F, color: D2D1_COLOR_F) {
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            self.brush.SetColor(&color);
            self.dc.DrawText(&wide, format, &r, &self.brush, D2D1_DRAW_TEXT_OPTIONS_CLIP | windows::Win32::Graphics::Direct2D::D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT, DWRITE_MEASURING_MODE_NATURAL);
        }
    }
}

// Chaves das animações.
const KEY_NAV: u64 = 1;
const KEY_NAV_HOVER: u64 = 100;
const KEY_RECORD: u64 = 600;
const KEY_SCROLL: u64 = 700;
const KEY_TOGGLE: u64 = 1 << 40;
const KEY_SEGMENT: u64 = 2 << 40;
const KEY_THUMB: u64 = 3 << 40;
const KEY_HOVER: u64 = 4 << 40;

/// Rótulo de botão que é um ícone (um caractere da área privada da Segoe Fluent Icons).
/// "\u{E838} Abrir pasta" → (Some(glifo), "Abrir pasta"); sem glifo na frente → (None, label).
fn split_icon_label(label: &str) -> (Option<&str>, &str) {
    let mut chars = label.char_indices();
    match (chars.next(), chars.next()) {
        (Some((_, c)), Some((i, ' '))) if ('\u{E000}'..='\u{F8FF}').contains(&c) => (Some(&label[..i]), label[i + 1..].trim_start()),
        _ => (None, label),
    }
}

fn is_icon_label(label: &str) -> bool {
    let mut chars = label.chars();
    matches!((chars.next(), chars.next()), (Some(c), None) if ('\u{E000}'..='\u{F8FF}').contains(&c))
}

fn ms_label(ms: f32, zero: &str) -> String {
    if ms < 1.0 {
        zero.to_string()
    } else if ms >= 1000.0 {
        format!("{:.2} s", ms / 1000.0).replace('.', ",")
    } else {
        format!("{} ms", ms.round())
    }
}

impl Settings {
    fn go_to(&mut self, page: Page) {
        if self.page == page {
            return;
        }
        if self.recording {
            self.stop_recording(true);
        }
        self.commit_edit();
        self.page = page;
        self.focus = None;
        self.confirm_reset = false;
        self.confirm_remove = None;
        self.notice = None;
        self.scroll = 0.0;
        self.anims.retain(|(k, _)| *k != KEY_SCROLL);
        if matches!(page, Page::Appearance | Page::ThemeEditor) {
            self.themes = theme::list();
        }
        window::set_preview(page.previews());
        self.redraw();
    }

    fn redraw(&mut self) {
        let (graphics, surface, scale) = (self.graphics.clone(), self.surface.clone(), self.scale);
        self.animating = false;
        let result = graphics.draw(&surface, scale, |dc, _, _| self.paint(dc));
        if let Err(e) = result {
            eprintln!("erro ao desenhar as configurações: {e:?}");
        }
        unsafe {
            if self.animating {
                SetTimer(Some(self.hwnd), TIMER_FRAME, 16, None);
            } else {
                let _ = KillTimer(Some(self.hwnd), TIMER_FRAME);
            }
        }
    }

    /// Valor animado que persegue `target` (suavização exponencial, quadro a quadro).
    fn anim(&mut self, key: u64, target: f32, dt: f32) -> f32 {
        let Some(slot) = self.anims.iter_mut().find(|(k, _)| *k == key) else {
            self.anims.push((key, target));
            return target;
        };
        let Some(factor) = animation_factor() else {
            slot.1 = target;
            return target;
        };
        let tau = 0.06 * factor;
        slot.1 += (target - slot.1) * (1.0 - (-dt / tau).exp());
        if (target - slot.1).abs() < 0.002 {
            slot.1 = target;
        } else {
            self.animating = true;
        }
        slot.1
    }

    fn hovered(&self, hit: Hit) -> bool {
        self.hover == Some(hit)
    }

    fn paint(&mut self, dc: &ID2D1DeviceContext) -> Result<()> {
        let config = window::config().unwrap_or_default();
        let now = Instant::now();
        // Limita o passo: depois de um tempo parado, a animação começa do valor anterior.
        let dt = (now - self.last_frame).as_secs_f32().min(1.0 / 30.0);
        self.last_frame = now;
        self.hits.clear();
        self.sliders.clear();

        let brush = unsafe { dc.CreateSolidColorBrush(&white(0.0), None)? };
        let p = Painter { dc, brush };

        // Barra lateral: um pouco mais escura que o conteúdo.
        p.fill(rect(0.0, 0.0, SIDEBAR_W, CLIENT_H), 0.0, rgba(0, 0, 0, 0.12));
        p.text(&self.fonts.brand, "Dynamic Island", rect(26.0, 26.0, 190.0, 22.0), white(1.0));
        p.text(&self.fonts.caption, "Configurações", rect(26.0, 48.0, 190.0, 18.0), white(0.6));

        let selected = self.anim(KEY_NAV, self.page.index() as f32, dt);
        for (i, page) in Page::ALL.iter().copied().enumerate() {
            let r = rect(12.0, NAV_Y + i as f32 * (NAV_H + NAV_GAP), SIDEBAR_W - 24.0, NAV_H);
            let hover = self.anim(KEY_NAV_HOVER + i as u64, self.hovered(Hit::Nav(page)) as u8 as f32, dt);
            let active = page == self.page;
            let bg = if active { 0.075 } else { 0.045 * hover };
            if bg > 0.0 {
                p.fill(r, 6.0, white(bg));
            }
            let fg = if active { 1.0 } else { 0.82 };
            p.text(&self.fonts.icon, page.glyph(), rect(r.left + 10.0, r.top, 26.0, NAV_H), white(fg));
            p.text(&self.fonts.nav, page.nav(), rect(r.left + 46.0, r.top, 160.0, NAV_H), white(fg));
            self.hits.push((r, Hit::Nav(page)));
        }
        // Indicador do item ativo (desliza entre os itens).
        let bar_y = NAV_Y + selected * (NAV_H + NAV_GAP) + (NAV_H - 16.0) / 2.0;
        p.fill(rect(12.0, bar_y, 3.0, 16.0), 1.5, self.accent);

        // Conteúdo.
        let (title, hint, back) = self.page_header();
        let mut title_x = CONTENT_X;
        if back {
            let r = rect(CONTENT_X - 6.0, 30.0, 36.0, 36.0);
            if self.hovered(Hit::Back) {
                p.fill(r, 6.0, white(0.07));
            }
            p.text(&self.fonts.icon, "\u{E72B}", r, white(0.9));
            self.hits.push((r, Hit::Back));
            title_x += 38.0;
        }
        // Ícone da seção (o mesmo da barra lateral) ou o logo do plugin.
        let logo = match self.page {
            Page::Plugin(i) | Page::PluginItem(i, ..) => plugin_logo(i),
            _ => None,
        };
        match logo {
            Some(svg) => {
                p.svg(&svg, rect(title_x + 2.0, 31.0, 32.0, 32.0));
                title_x += 44.0;
            }
            None => {
                p.text(&self.fonts.title_icon, self.page.glyph(), rect(title_x - 2.0, 29.0, 36.0, 36.0), white(0.9));
                title_x += 42.0;
            }
        }
        p.text(&self.fonts.title, &title, rect(title_x, 26.0, CONTENT_W - (title_x - CONTENT_X), 42.0), white(1.0));
        let notice = self.notice.clone();
        let hint_line = notice.as_ref().map(|(t, _)| t.clone()).or(hint);
        if let Some(hint) = &hint_line {
            let color = match &notice {
                Some((_, true)) => rgba(0xFF, 0x99, 0xA4, 1.0),
                Some((_, false)) => with_alpha(self.accent, 1.0),
                None => white(0.62),
            };
            p.text(&self.fonts.hint, hint, rect(CONTENT_X + 2.0, 70.0, CONTENT_W, 20.0), color);
        }
        let rows = self.rows(&config);
        let top = if hint_line.is_some() { ROWS_Y } else { ROWS_Y - 14.0 };
        let visible = CLIENT_H - top - 12.0;
        let heights: Vec<f32> = rows.iter().map(|r| self.row_height(r)).collect();
        let content_h = heights.iter().map(|h| h + ROW_GAP).sum::<f32>() - ROW_GAP;
        self.max_scroll = (content_h - visible).max(0.0);
        self.scroll = self.scroll.clamp(0.0, self.max_scroll);
        let scroll = self.anim(KEY_SCROLL, self.scroll, dt);
        let clip = rect(CONTENT_X - 4.0, top - 4.0, CONTENT_W + 8.0, visible + 8.0);
        unsafe { dc.PushAxisAlignedClip(&clip, windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_ALIASED) };
        let first_hit = self.hits.len();
        let mut y = top - scroll;
        for (row, h) in rows.iter().zip(&heights) {
            if y + h >= clip.top && y <= clip.bottom {
                self.paint_row(&p, row, y, *h, dt);
            }
            y += h + ROW_GAP;
        }
        unsafe { dc.PopAxisAlignedClip() };
        // Só o que está à vista é clicável.
        let mut i = first_hit;
        while i < self.hits.len() {
            let r = &mut self.hits[i].0;
            r.top = r.top.max(clip.top);
            r.bottom = r.bottom.min(clip.bottom);
            if r.bottom <= r.top {
                self.hits.remove(i);
            } else {
                i += 1;
            }
        }
        // Barra de rolagem discreta.
        if self.max_scroll > 0.0 {
            let track_h = visible;
            let thumb_h = (visible / content_h * track_h).max(32.0);
            let thumb_y = top + (track_h - thumb_h) * (scroll / self.max_scroll).clamp(0.0, 1.0);
            p.fill(rect(CLIENT_W - 12.0, thumb_y, 3.0, thumb_h), 1.5, white(0.22));
        }
        Ok(())
    }

    /// Título, dica e se mostra a seta de voltar.
    fn page_header(&self) -> (String, Option<String>, bool) {
        match self.page {
            Page::Plugin(i) => match plugin_infos().into_iter().nth(i as usize) {
                Some(info) => (info.name, Some(info.description), true),
                None => ("Plugin".into(), None, true),
            },
            Page::PluginItem(pi, si, ii) => {
                let infos = plugin_infos();
                let Some(info) = infos.get(pi as usize) else { return ("Item".into(), None, true) };
                let def = info.defs.get(si as usize);
                let item = info.list_item(si, ii);
                let title = def
                    .and_then(|d| match &d.kind {
                        SettingKind::List { item_title, fields, .. } => {
                            item.as_ref().map(|v| fill_template(item_title, &with_labels(v, fields)))
                        }
                        _ => None,
                    })
                    .filter(|t| !t.trim().is_empty())
                    .unwrap_or_else(|| "Novo item".into());
                let hint = format!("{} › {}", info.name, def.map(|d| d.title.as_str()).unwrap_or(""));
                (title, Some(hint), true)
            }
            Page::ThemeEditor => {
                let (id, t) = active_theme();
                let hint = match theme::user_slug(&id) {
                    Some(slug) => format!("“{}” · salvo em themes\\{slug}.json. Cada mudança vale na hora.", t.name),
                    None => format!("“{}” é um tema pronto: a primeira mudança cria a sua cópia.", t.name),
                };
                (Page::ThemeEditor.title().to_string(), Some(hint), true)
            }
            page => (page.title().to_string(), page.hint().map(String::from), false),
        }
    }

    /// Largura livre para título e descrição (o controle fica à direita).
    /// Largura de um botão: só ícone, ícone + texto ou só texto.
    fn button_width(&self, label: &str) -> f32 {
        if is_icon_label(label) {
            return ICON_BUTTON_W;
        }
        let (icon, text) = split_icon_label(label);
        let extra = if icon.is_some() { BUTTON_ICON } else { 0.0 };
        (self.graphics.measure(&self.fonts.control, text) + 32.0 + extra).ceil().max(88.0)
    }

    fn row_text_width(&self, row: &Row) -> f32 {
        (CONTENT_W - ROW_PAD * 2.0 - self.control_width(row) - 24.0 - self.row_lead(row)).max(180.0)
    }

    /// Espaço à esquerda do texto: logo do plugin (lista de plugins) ou ícone da opção.
    fn row_lead(&self, row: &Row) -> f32 {
        if self.plugin_list_row(row).is_some() {
            ROW_LOGO + 14.0
        } else if self.row_glyph(row).is_some() {
            ROW_ICON_W
        } else {
            0.0
        }
    }

    fn row_glyph(&self, row: &Row) -> Option<&'static str> {
        match self.page {
            Page::Plugin(_) | Page::PluginItem(..) => None,
            _ => row.field.glyph(),
        }
    }

    /// Altura da linha: a padrão, ou mais se a descrição quebrar em várias linhas (até 3),
    /// mantendo a mesma folga embaixo que em cima.
    fn row_height(&self, row: &Row) -> f32 {
        if matches!(row.control, Control::ThemeGrid) {
            let rows = self.themes.len().div_ceil(GRID_COLS) as f32;
            return (self.grid_top(row) + rows * (CARD_H + CARD_GAP) - CARD_GAP + ROW_PAD - 4.0).ceil();
        }
        if row.desc.is_empty() {
            return ROW_H;
        }
        let desc_h = self.graphics.measure_height(&self.fonts.row_desc, &row.desc, self.row_text_width(row)).min(DESC_MAX_H);
        (ROW_DESC_Y + desc_h + ROW_BOTTOM_PAD).max(ROW_H).ceil()
    }

    /// Linha de um plugin na lista: clicar abre a página dele (a chave só liga/desliga).
    fn plugin_list_row(&self, row: &Row) -> Option<u16> {
        match (self.page, row.field) {
            (Page::Plugins, Field::PluginToggle(i)) => Some(i),
            _ => None,
        }
    }

    fn paint_row(&mut self, p: &Painter, row: &Row, y: f32, h: f32, dt: f32) {
        let card = rect(CONTENT_X, y, CONTENT_W, h);
        let enabled = row.enabled;
        let dim = if enabled { 1.0 } else { 0.38 };
        let plugin_row = self.plugin_list_row(row);
        let row_hover = enabled
            && match plugin_row {
                Some(i) => self.hovered(Hit::Button(Field::PluginOpen(i))),
                None => {
                    matches!(row.control, Control::Toggle(_) | Control::ToggleButtons(..))
                        && self.hovered(Hit::Toggle(row.field))
                }
            };
        let hover = self.anim(KEY_HOVER + row.field.key(), row_hover as u8 as f32, dt);
        p.fill(card, 7.0, white(0.05 + 0.025 * hover));
        p.stroke(card, 7.0, white(0.055), 1.0);

        // Logo do plugin / ícone da opção à esquerda.
        let lead = self.row_lead(row);
        if let Some(i) = plugin_row {
            let top = y + (h - ROW_LOGO) / 2.0;
            match plugin_logo(i) {
                Some(svg) => p.svg(&svg, rect(CONTENT_X + ROW_PAD, top, ROW_LOGO, ROW_LOGO)),
                None => {
                    let tile = rect(CONTENT_X + ROW_PAD, top, ROW_LOGO, ROW_LOGO);
                    p.fill(tile, 9.0, white(0.08));
                    p.text(&self.fonts.icon, &plugin_glyph(i), tile, white(0.9 * dim));
                }
            }
        } else if let Some(glyph) = self.row_glyph(row) {
            p.text(&self.fonts.row_icon, glyph, rect(CONTENT_X + ROW_PAD - 4.0, y + 12.0, 26.0, 22.0), white(0.78 * dim));
        }
        // O texto usa o espaço que o controle deixa livre à direita.
        let text_x = CONTENT_X + ROW_PAD + lead;
        let text_w = self.row_text_width(row);
        p.text(&self.fonts.row_title, &row.title, rect(text_x, y + 12.0, text_w, 22.0), white(dim));
        let desc_color = if row.warn { rgba(0xFF, 0x99, 0xA4, 1.0) } else { white(0.62 * dim) };
        let desc_h = (h - ROW_DESC_Y - ROW_BOTTOM_PAD + 4.0).max(32.0);
        p.text(&self.fonts.row_desc, &row.desc, rect(text_x, y + ROW_DESC_Y, text_w, desc_h), desc_color);

        let x1 = CONTENT_X + CONTENT_W - ROW_PAD;
        let cy = y + h / 2.0;
        match &row.control {
            Control::Toggle(on) => {
                self.paint_toggle(p, row.field, *on, x1, cy, dim, dt);
                if enabled {
                    self.hits.push((card, Hit::Toggle(row.field)));
                }
            }
            Control::Slider(spec, label) => self.paint_slider(p, row.field, *spec, label, x1, cy, dim, enabled, dt),
            Control::Segments(options, selected) => {
                self.paint_segments(p, row.field, options, *selected, x1, cy, dim, enabled, dt)
            }
            Control::Cycle(text) => self.paint_cycle(p, row.field, text, x1, cy, dim, enabled),
            Control::Dropdown(text, chosen) => self.paint_dropdown(p, row.field, text, *chosen, x1, cy, dim, enabled),
            Control::Button(label) => {
                let label = if row.field == Field::Reset && self.confirm_reset { "Confirmar?" } else { label.as_str() };
                self.paint_button(p, Hit::Button(row.field), label, x1, cy, enabled);
            }
            Control::Buttons(buttons) => {
                self.paint_buttons(p, buttons, x1, cy, enabled);
            }
            Control::ToggleButtons(on, buttons) => {
                self.paint_toggle(p, row.field, *on, x1, cy, dim, dt);
                if enabled {
                    match plugin_row {
                        // A linha abre o plugin; só a chave (e o "Ligado") liga/desliga.
                        Some(i) => {
                            self.hits.push((card, Hit::Button(Field::PluginOpen(i))));
                            let label_w = self.graphics.measure(&self.fonts.value, "Desligado");
                            let switch = rect(x1 - TOGGLE_W - 12.0 - label_w, cy - 16.0, TOGGLE_W + 12.0 + label_w + 6.0, 32.0);
                            self.hits.push((switch, Hit::Toggle(row.field)));
                        }
                        None => self.hits.push((card, Hit::Toggle(row.field))),
                    }
                }
                let left = x1 - TOGGLE_W - 12.0 - self.graphics.measure(&self.fonts.control, "Desligado") - 20.0;
                self.paint_buttons(p, buttons, left, cy, true);
            }
            Control::Chips(chips) => self.paint_chips(p, row.field, chips, x1, cy, enabled),
            Control::Text { value, placeholder, browse } => {
                self.paint_text_field(p, row.field, value, placeholder, *browse, x1, cy, enabled)
            }
            Control::Hotkey(kind) => self.paint_hotkey(p, *kind, x1, cy, dt),
            Control::ThemeGrid => {
                let top = y + self.grid_top(row);
                self.paint_theme_grid(p, top);
            }
            Control::Color(hex) => self.paint_color(p, row.field, hex, x1, cy, enabled),
            Control::None => {}
        }
    }

    /// Botões alinhados à direita em `x1` (o primeiro fica mais à direita).
    fn paint_buttons(&mut self, p: &Painter, buttons: &[(String, Field)], x1: f32, cy: f32, enabled: bool) -> f32 {
        let mut x = x1;
        for (label, field) in buttons {
            let label = if self.confirm_remove == Some(*field) { "Confirmar?" } else { label.as_str() };
            x = self.paint_button(p, Hit::Button(*field), label, x, cy, enabled) - 8.0;
        }
        x
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_chips(&mut self, p: &Painter, field: Field, chips: &[(String, bool)], x1: f32, cy: f32, enabled: bool) {
        let mut x = x1;
        for (i, (label, on)) in chips.iter().enumerate().rev() {
            let w = (self.graphics.measure(&self.fonts.control, label) + 26.0).ceil();
            let r = rect(x - w, cy - 14.0, w, 28.0);
            let hit = Hit::Chip(field, i);
            if *on {
                p.fill(r, 14.0, with_alpha(self.accent, if self.hovered(hit) { 0.9 } else { 1.0 }));
                p.text(&self.fonts.control, label, r, rgba(0, 0, 0, 0.9));
            } else {
                p.fill(r, 14.0, white(if self.hovered(hit) { 0.1 } else { 0.055 }));
                p.stroke(r, 14.0, white(0.12), 1.0);
                p.text(&self.fonts.control, label, r, white(0.85));
            }
            if enabled {
                self.hits.push((r, hit));
            }
            x = r.left - 6.0;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_text_field(
        &mut self,
        p: &Painter,
        field: Field,
        value: &str,
        placeholder: &str,
        browse: bool,
        x1: f32,
        cy: f32,
        enabled: bool,
    ) {
        let mut right = x1;
        if browse {
            right = self.paint_button(p, Hit::Browse(field), "Procurar…", x1, cy, enabled) - 8.0;
        }
        let width = if browse { 300.0 } else { 340.0 };
        let r = rect(right - width, cy - CONTROL_H / 2.0, width, CONTROL_H);
        self.paint_text_box(p, field, value, placeholder, r, enabled);
    }

    /// Caixa de texto em `r` (com cursor e seleção quando em edição).
    #[allow(clippy::too_many_arguments)]
    fn paint_text_box(&mut self, p: &Painter, field: Field, value: &str, placeholder: &str, r: D2D_RECT_F, enabled: bool) {
        let (width, cy) = (r.right - r.left, (r.top + r.bottom) / 2.0);
        let editing = self.editing.as_ref().filter(|(f, _)| *f == field).map(|(_, e)| e.clone());
        p.fill(r, 6.0, white(if editing.is_some() { 0.035 } else if self.hovered(Hit::Text(field)) { 0.08 } else { 0.06 }));
        p.stroke(r, 6.0, white(0.09), 1.0);
        let inner = rect(r.left + 10.0, r.top, width - 20.0, CONTROL_H);
        unsafe { p.dc.PushAxisAlignedClip(&inner, windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_ALIASED) };
        match &editing {
            Some(edit) => {
                p.fill(rect(r.left + 1.0, r.bottom - 2.0, width - 2.0, 2.0), 1.0, self.accent);
                let caret_w = self.graphics.measure(&self.fonts.field, &edit.text[..edit.caret()]);
                let shift = (caret_w - (inner.right - inner.left) + 6.0).max(0.0);
                if let Some((a, b)) = edit.selection() {
                    let xa = self.graphics.measure(&self.fonts.field, &edit.text[..a]);
                    let xb = self.graphics.measure(&self.fonts.field, &edit.text[..b]);
                    p.fill(rect(inner.left - shift + xa, cy - 10.0, xb - xa, 20.0), 0.0, with_alpha(self.accent, 0.35));
                }
                p.text(&self.fonts.field, &edit.text, rect(inner.left - shift, r.top, 4000.0, CONTROL_H), white(1.0));
                p.fill(rect(inner.left - shift + caret_w, cy - 9.0, 1.5, 18.0), 0.0, white(0.95));
            }
            None if value.is_empty() => p.text(&self.fonts.field, placeholder, inner, white(0.38)),
            None => {
                // Caminhos longos: mostra o fim (o nome do arquivo importa mais).
                let full_w = self.graphics.measure(&self.fonts.field, value);
                let avail = inner.right - inner.left;
                let x = if full_w > avail { inner.right - full_w } else { inner.left };
                p.text(&self.fonts.field, value, rect(x, r.top, full_w + 8.0, CONTROL_H), white(if enabled { 0.92 } else { 0.4 }));
            }
        }
        unsafe { p.dc.PopAxisAlignedClip() };
        if enabled {
            self.hits.push((r, Hit::Text(field)));
        }
    }

    /// Largura (DIPs) que o controle da linha ocupa à direita.
    fn control_width(&self, row: &Row) -> f32 {
        let measure = |text: &str| self.graphics.measure(&self.fonts.control, text);
        let button_w = |l: &str| self.button_width(l);
        match &row.control {
            Control::Toggle(_) => TOGGLE_W + 12.0 + measure("Desligado"),
            Control::Slider(..) => SLIDER_W + VALUE_W + 16.0,
            Control::Segments(options, _) => options.iter().map(|o| (measure(o) + 28.0).ceil()).sum::<f32>() + 6.0,
            Control::Cycle(_) | Control::Dropdown(..) => 280.0,
            Control::Button(label) => button_w(label),
            Control::Buttons(buttons) => buttons.iter().map(|(l, _)| button_w(l) + 8.0).sum(),
            Control::ToggleButtons(_, buttons) => {
                TOGGLE_W + 32.0 + measure("Desligado") + buttons.iter().map(|(l, _)| button_w(l) + 8.0).sum::<f32>()
            }
            Control::Chips(chips) => chips.iter().map(|(l, _)| (measure(l) + 32.0).ceil()).sum(),
            Control::Text { browse, .. } => if *browse { 300.0 + 108.0 } else { 340.0 },
            Control::ThemeGrid => 0.0,
            Control::Color(_) => COLOR_FIELD_W + 8.0 + SWATCH_W,
            Control::Hotkey(kind) => {
                // Teclas + "Remover" + "Alterar", como `paint_hotkey` desenha.
                let current = hotkey_of(*kind);
                let keys: f32 = match current {
                    Some(h) => h
                        .parts()
                        .iter()
                        .map(|p| (self.graphics.measure(&self.fonts.key, p) + 22.0).ceil().max(34.0) + 6.0)
                        .sum(),
                    None => measure("Nenhum") + 6.0,
                };
                let buttons = button_w(L_CHANGE) + if current.is_some() { button_w(L_REMOVE) + 8.0 } else { 0.0 };
                (keys + 16.0 + buttons).max(300.0)
            }
            Control::None => 0.0,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_toggle(&mut self, p: &Painter, field: Field, on: bool, x1: f32, cy: f32, dim: f32, dt: f32) {
        let t = self.anim(KEY_TOGGLE + field.key(), on as u8 as f32, dt);
        let r = rect(x1 - TOGGLE_W, cy - TOGGLE_H / 2.0, TOGGLE_W, TOGGLE_H);
        p.fill(r, TOGGLE_H / 2.0, with_alpha(self.accent, t * dim));
        if t < 1.0 {
            p.stroke(r, TOGGLE_H / 2.0, white(0.62 * (1.0 - t) * dim), 1.0);
        }
        let hover = self.hovered(Hit::Toggle(field));
        let knob = lerp(6.0, 7.0, t) + if hover { 1.0 } else { 0.0 };
        let kx = r.left + 10.0 + t * (TOGGLE_W - 20.0);
        let knob_color = lerp_color(white(0.8), rgba(0, 0, 0, 0.86), t);
        p.circle(kx, cy, knob, with_alpha(knob_color, dim));
        let label = if on { "Ligado" } else { "Desligado" };
        p.text(&self.fonts.value, label, rect(r.left - 112.0, cy - 10.0, 100.0, 20.0), white(0.82 * dim));
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_slider(&mut self, p: &Painter, field: Field, spec: SliderSpec, label: &str, x1: f32, cy: f32, dim: f32, enabled: bool, dt: f32) {
        let tx = x1 - SLIDER_W;
        let frac = ((spec.value - spec.min) / (spec.max - spec.min)).clamp(0.0, 1.0);
        p.text(&self.fonts.value, label, rect(tx - VALUE_W - 16.0, cy - 10.0, VALUE_W, 20.0), white(0.82 * dim));
        p.fill(rect(tx, cy - 2.0, SLIDER_W, 4.0), 2.0, white(0.33 * dim));
        p.fill(rect(tx, cy - 2.0, SLIDER_W * frac, 4.0), 2.0, with_alpha(self.accent, dim));
        let thumb_x = tx + SLIDER_W * frac;
        let target = if self.dragging == Some(field) {
            0.8
        } else if self.hovered(Hit::Slider(field)) {
            1.25
        } else {
            1.0
        };
        let grow = self.anim(KEY_THUMB + field.key(), target, dt);
        p.circle(thumb_x, cy, 10.0, with_alpha(rgba(0x45, 0x45, 0x45, 1.0), dim.max(0.6)));
        p.circle(thumb_x, cy, 10.0 - 0.5, with_alpha(rgba(0x45, 0x45, 0x45, 1.0), dim.max(0.6)));
        p.circle(thumb_x, cy, 5.0 * grow, with_alpha(self.accent, dim));
        if self.focus == Some(field) && enabled {
            p.stroke(rect(tx - 16.0, cy - 16.0, SLIDER_W + 32.0, 32.0), 6.0, white(0.14), 1.0);
        }
        if enabled {
            self.hits.push((rect(tx - 12.0, cy - 16.0, SLIDER_W + 24.0, 32.0), Hit::Slider(field)));
            self.sliders.push((field, tx, SLIDER_W, spec));
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_segments(
        &mut self,
        p: &Painter,
        field: Field,
        options: &[String],
        selected: usize,
        x1: f32,
        cy: f32,
        dim: f32,
        enabled: bool,
        dt: f32,
    ) {
        let widths: Vec<f32> =
            options.iter().map(|o| (self.graphics.measure(&self.fonts.control, o) + 28.0).ceil()).collect();
        let total: f32 = widths.iter().sum::<f32>() + 6.0;
        let r = rect(x1 - total, cy - CONTROL_H / 2.0, total, CONTROL_H);
        p.fill(r, 7.0, white(0.055 * dim));
        p.stroke(r, 7.0, white(0.07 * dim), 1.0);
        let lefts: Vec<f32> = widths
            .iter()
            .scan(r.left + 3.0, |x, w| {
                let left = *x;
                *x += w;
                Some(left)
            })
            .collect();
        // Destaque deslizante entre o segmento anterior e o novo.
        let pos = self.anim(KEY_SEGMENT + field.key(), selected as f32, dt).clamp(0.0, (options.len() - 1) as f32);
        let i0 = pos.floor() as usize;
        let i1 = (i0 + 1).min(options.len() - 1);
        let f = pos - i0 as f32;
        let hx = lerp(lefts[i0], lefts[i1], f);
        let hw = lerp(widths[i0], widths[i1], f);
        for i in 0..options.len() {
            let seg = rect(lefts[i], r.top + 3.0, widths[i], CONTROL_H - 6.0);
            let hit = Hit::Segment(field, i);
            if enabled && i != selected && self.hovered(hit) {
                p.fill(seg, 5.0, white(0.05));
            }
            if enabled {
                self.hits.push((seg, hit));
            }
        }
        p.fill(rect(hx, r.top + 3.0, hw, CONTROL_H - 6.0), 5.0, white(0.13 * dim));
        p.fill(rect(hx + hw / 2.0 - 8.0, r.bottom - 5.0, 16.0, 2.5), 1.25, with_alpha(self.accent, dim));
        for (i, option) in options.iter().enumerate() {
            let seg = rect(lefts[i], r.top + 3.0, widths[i], CONTROL_H - 6.0);
            let color = if i == selected { white(dim) } else { white(0.7 * dim) };
            p.text(&self.fonts.control, option, seg, color);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_cycle(&mut self, p: &Painter, field: Field, text: &str, x1: f32, cy: f32, dim: f32, enabled: bool) {
        let width = 280.0;
        let r = rect(x1 - width, cy - CONTROL_H / 2.0, width, CONTROL_H);
        p.fill(r, 7.0, white(0.055 * dim));
        p.stroke(r, 7.0, white(0.07 * dim), 1.0);
        let left = rect(r.left, r.top, 40.0, CONTROL_H);
        let right = rect(r.right - 40.0, r.top, 40.0, CONTROL_H);
        for (area, dir, glyph) in [(left, -1, GLYPH_CHEVRON_LEFT), (right, 1, GLYPH_CHEVRON_RIGHT)] {
            let hit = Hit::Cycle(field, dir);
            if enabled && self.hovered(hit) {
                p.fill(rect(area.left + 3.0, area.top + 3.0, 34.0, CONTROL_H - 6.0), 5.0, white(0.07));
            }
            p.text(&self.fonts.small_icon, glyph, area, white(0.85 * dim));
            if enabled {
                self.hits.push((area, hit));
            }
        }
        p.text(&self.fonts.control, text, rect(r.left + 40.0, r.top, width - 80.0, CONTROL_H), white(dim));
        // O centro também avança (área grande de clique).
        if enabled {
            self.hits.push((rect(r.left + 40.0, r.top, width - 80.0, CONTROL_H), Hit::Cycle(field, 1)));
        }
    }

    /// Menu suspenso: valor atual + ▾; o clique abre a lista de opções.
    #[allow(clippy::too_many_arguments)]
    fn paint_dropdown(&mut self, p: &Painter, field: Field, text: &str, chosen: bool, x1: f32, cy: f32, dim: f32, enabled: bool) {
        let width = 280.0;
        let r = rect(x1 - width, cy - CONTROL_H / 2.0, width, CONTROL_H);
        let hit = Hit::Dropdown(field);
        let bg = if enabled && self.hovered(hit) { 0.09 } else { 0.055 };
        p.fill(r, 7.0, white(bg * dim));
        p.stroke(r, 7.0, white(0.07 * dim), 1.0);
        let text_r = rect(r.left + 12.0, r.top, width - 44.0, CONTROL_H);
        p.text(&self.fonts.field, text, text_r, white(if chosen { 1.0 } else { 0.5 } * dim));
        p.text(&self.fonts.small_icon, GLYPH_CHEVRON_DOWN, rect(r.right - 36.0, r.top, 32.0, CONTROL_H), white(0.75 * dim));
        if enabled {
            self.hits.push((r, hit));
        }
    }

    /// Botão alinhado à direita em `x1`. Retorna a borda esquerda.
    fn paint_button(&mut self, p: &Painter, hit: Hit, label: &str, x1: f32, cy: f32, enabled: bool) -> f32 {
        let icon = is_icon_label(label);
        let width = self.button_width(label);
        let r = rect(x1 - width, cy - CONTROL_H / 2.0, width, CONTROL_H);
        let pressed = self.pressed == Some(hit) && self.hovered(hit);
        let bg = if !enabled {
            0.03
        } else if pressed {
            0.045
        } else if self.hovered(hit) {
            0.1
        } else {
            0.075
        };
        p.fill(r, 6.0, white(bg));
        p.stroke(r, 6.0, white(0.08), 1.0);
        let fg = white(if enabled { 1.0 } else { 0.4 });
        match split_icon_label(label) {
            _ if icon => p.text(&self.fonts.icon, label, r, fg),
            (Some(glyph), text) => {
                // Ícone + texto, centralizados juntos.
                let tw = self.graphics.measure(&self.fonts.control, text);
                let x = r.left + ((r.right - r.left) - (BUTTON_ICON + tw)) / 2.0;
                p.text(&self.fonts.button_icon, glyph, rect(x - 2.0, r.top, 16.0, CONTROL_H), white(if enabled { 0.85 } else { 0.35 }));
                p.text(&self.fonts.control, text, rect(x + BUTTON_ICON, r.top, tw + 4.0, CONTROL_H), fg);
            }
            (None, text) => p.text(&self.fonts.control, text, r, fg),
        }
        if enabled {
            self.hits.push((r, hit));
        }
        r.left
    }

    /// Descrição de uma linha de atalho: gravando, erro, em uso por outro programa ou normal.
    fn hotkey_desc(&self, kind: HotkeyKind, registered: bool, normal: &str) -> (String, bool) {
        if self.recording && self.rec_kind == kind {
            ("Pressione a combinação. Esc cancela.".to_string(), false)
        } else if let Some((_, error)) = self.hotkey_error.as_ref().filter(|(k, _)| *k == kind) {
            (error.clone(), true)
        } else if !registered {
            ("Esta combinação está em uso (por outro programa ou outro atalho da ilha): escolha outra.".to_string(), true)
        } else {
            (normal.to_string(), false)
        }
    }

    fn paint_hotkey(&mut self, p: &Painter, kind: HotkeyKind, x1: f32, cy: f32, dt: f32) {
        let current = hotkey_of(kind);
        let recording = self.recording && self.rec_kind == kind;
        let mut left = if recording {
            self.paint_button(p, Hit::HotkeyChange(kind), "Cancelar", x1, cy, true)
        } else {
            let change = self.paint_button(p, Hit::HotkeyChange(kind), L_CHANGE, x1, cy, true);
            if current.is_some() {
                self.paint_button(p, Hit::HotkeyClear(kind), L_REMOVE, change - 8.0, cy, true)
            } else {
                change
            }
        };
        left -= 16.0;
        if recording {
            // Caixa pulsando enquanto espera as teclas.
            let phase = self.anim(KEY_RECORD, 1.0, dt);
            let text = "Pressione as teclas (ou só a Win)…";
            let width = self.graphics.measure(&self.fonts.control, text) + 32.0;
            let r = rect(left - width, cy - 15.0, width, 30.0);
            p.fill(r, 6.0, with_alpha(self.accent, 0.12 * phase));
            p.stroke(r, 6.0, with_alpha(self.accent, phase), 1.5);
            p.text(&self.fonts.control, text, r, white(1.0));
            return;
        }
        if !self.recording {
            self.anims.retain(|(k, _)| *k != KEY_RECORD);
        }
        match current {
            Some(hotkey) => {
                // Teclas como "keycaps", da direita para a esquerda.
                for part in hotkey.parts().iter().rev() {
                    let width = (self.graphics.measure(&self.fonts.key, part) + 22.0).ceil().max(34.0);
                    let r = rect(left - width, cy - 15.0, width, 30.0);
                    p.fill(r, 6.0, self.accent);
                    p.text(&self.fonts.key, part, r, rgba(0, 0, 0, 0.9));
                    left = r.left - 6.0;
                }
            }
            None => {
                p.text(&self.fonts.value, "Nenhum", rect(left - 120.0, cy - 10.0, 120.0, 20.0), white(0.62));
            }
        }
    }

    // --- Linhas de cada página --------------------------------------------------------------

    fn rows(&self, c: &Config) -> Vec<Row> {
        let row = |field, title: &str, desc: &str, control| Row {
            field,
            title: title.to_string(),
            desc: desc.to_string(),
            warn: false,
            control,
            enabled: true,
        };
        let slider = |field: Field, value: f32, min: f32, max: f32, step: f32| {
            Control::Slider(SliderSpec { value, min, max, step }, slider_label(field, value))
        };
        let segments = |labels: Vec<&'static str>, selected: usize| {
            Control::Segments(labels.into_iter().map(String::from).collect(), selected)
        };
        match self.page {
            Page::General => vec![
                row(Field::Autostart, "Iniciar com o Windows", "Abre a ilha automaticamente quando você entra no Windows.", Control::Toggle(self.autostart)),
                row(Field::HideFullscreen, "Esconder em tela cheia", "Some durante vídeos, jogos e apresentações em tela cheia.", Control::Toggle(c.hide_in_fullscreen)),
                row(Field::OpenFolder, "Arquivo de configurações", "%APPDATA%\\dynamic-island\\config.toml — dá para editar à mão.", Control::Button("\u{E838} Abrir pasta".into())),
                row(Field::Reset, "Restaurar padrões", "Volta todas as opções ao padrão (exceto iniciar com o Windows).", Control::Button("\u{E777} Restaurar".into())),
            ],
            Page::Reveal => {
                let reveal = c.reveal_on_hover;
                vec![
                    row(Field::RevealOnHover, "Aparecer ao encostar o mouse no topo", "Leve o mouse até a borda de cima da tela.", Control::Toggle(reveal)),
                    Row {
                        enabled: reveal,
                        ..row(Field::RevealDelay, "Atraso para aparecer", "Quanto tempo o mouse precisa ficar no topo.", slider(Field::RevealDelay, c.reveal_delay_ms as f32, 0.0, REVEAL_DELAY_MAX as f32, 50.0))
                    },
                    Row {
                        enabled: reveal,
                        ..row(Field::TriggerZone, "Área de ativação", "Onde, no topo, encostar o mouse faz a ilha aparecer.", segments(TriggerZone::ALL.iter().map(|z| z.label()).collect(), c.trigger_zone.index()))
                    },
                    Row {
                        enabled: reveal && c.trigger_zone == TriggerZone::Custom,
                        ..row(Field::TriggerWidth, "Largura da área", "Largura da área personalizada, centrada na ilha.", slider(Field::TriggerWidth, c.trigger_width as f32, 200.0, 2400.0, 20.0))
                    },
                    row(Field::HideDelay, "Atraso para esconder", "Quanto tempo depois de o mouse sair da ilha.", slider(Field::HideDelay, c.hide_delay_ms as f32, 0.0, HIDE_DELAY_MAX as f32, 50.0)),
                ]
            }
            Page::Behavior => vec![
                row(Field::ExpandOnHover, "Expandir ao parar o mouse em cima", "Desligado, a ilha expande com um clique ou pelo atalho.", Control::Toggle(c.expand_on_hover)),
                Row {
                    enabled: c.expand_on_hover,
                    ..row(Field::ExpandDelay, "Atraso para expandir", "Tempo com o mouse parado sobre a ilha.", slider(Field::ExpandDelay, c.expand_delay_ms as f32, 0.0, EXPAND_DELAY_MAX as f32, 50.0))
                },
                row(Field::CompactClick, "Clique na ilha compacta", "O que um clique faz com a ilha fechada.", segments(CompactClick::ALL.iter().map(|o| o.label()).collect(), c.compact_click.index())),
                row(Field::AlwaysVisible, "Sempre visível", "A ilha compacta fica sempre à vista, sem precisar do mouse.", Control::Toggle(c.always_visible)),
                row(Field::VisibleWhilePlaying, "Visível enquanto toca mídia", "Fica à vista enquanto uma música ou um vídeo estiver tocando.", Control::Toggle(c.visible_while_playing)),
            ],
            Page::Shortcut => {
                let describe = |kind: HotkeyKind, registered: bool, normal: &str| self.hotkey_desc(kind, registered, normal);
                let toggle_registered = window::hotkey_registered() || c.toggle_hotkey.is_none();
                let palette_registered = window::palette_hotkey_registered() || c.palette_hotkey.is_none();
                let (desc, warn) = describe(HotkeyKind::Toggle, toggle_registered, "Abre e fecha a ilha de qualquer lugar.");
                let (pdesc, pwarn) = describe(
                    HotkeyKind::Palette,
                    palette_registered,
                    "Abre a paleta: apps, comandos dos plugins, configurações e calculadora.",
                );
                let pin_registered = window::pin_hotkey_registered() || c.pin_hotkey.is_none();
                let (xdesc, xwarn) = describe(
                    HotkeyKind::Pin,
                    pin_registered,
                    "Alterna “Sempre visível”: a ilha fica à vista ou volta a se esconder.",
                );
                let has_hotkey = c.toggle_hotkey.is_some();
                let mut rows = vec![
                    Row { field: Field::Hotkey, title: "Atalho da ilha".into(), desc, warn, control: Control::Hotkey(HotkeyKind::Toggle), enabled: true },
                    Row {
                        field: Field::PaletteHotkey,
                        title: "Paleta de comandos".into(),
                        desc: pdesc,
                        warn: pwarn,
                        control: Control::Hotkey(HotkeyKind::Palette),
                        enabled: true,
                    },
                    Row {
                        field: Field::PinHotkey,
                        title: "Fixar ou soltar a ilha".into(),
                        desc: xdesc,
                        warn: xwarn,
                        control: Control::Hotkey(HotkeyKind::Pin),
                        enabled: true,
                    },
                ];
                rows.extend(vec![
                    Row {
                        enabled: has_hotkey,
                        ..row(Field::HotkeyAction, "Com a ilha aberta, o atalho", "Alternar: abre e fecha. Só abrir: nunca fecha a ilha.", segments(HotkeyAction::ALL.iter().map(|a| a.label()).collect(), c.hotkey_action.index()))
                    },
                    Row {
                        enabled: has_hotkey,
                        ..row(Field::HotkeyOpens, "Abrir a ilha", "Como a ilha aparece pelo atalho.", segments(OpenTarget::ALL.iter().map(|o| o.label()).collect(), c.hotkey_opens.index()))
                    },
                    Row {
                        enabled: has_hotkey,
                        ..row(Field::AutoClose, "Fechar sozinha", "Se o mouse não passar por ela (também fecha ao trocar de app).", slider(Field::AutoClose, c.hotkey_auto_close_s as f32, 0.0, AUTO_CLOSE_MAX as f32, 1.0))
                    },
                ]);
                // Atalhos dos plugins ligados (o mesmo da página de cada plugin).
                for (i, (def, registered)) in window::plugin_hotkeys().into_iter().enumerate() {
                    let kind = HotkeyKind::Plugin(i as u16);
                    let normal = if def.description.is_empty() { def.plugin_name.clone() } else { format!("{} · {}", def.plugin_name, def.description) };
                    let (desc, warn) = describe(kind, registered, &normal);
                    rows.push(Row { field: Field::PluginHotkey(i as u16), title: def.title, desc, warn, control: Control::Hotkey(kind), enabled: true });
                }
                rows
            }
            Page::Position => vec![
                row(Field::Monitor, "Monitor", "Em qual tela a ilha fica.", Control::Cycle(self.monitor_label(&c.monitor))),
                row(Field::Position, "Posição horizontal", "0% = esquerda, 100% = direita. Use as setas para ajuste fino.", slider(Field::Position, c.position * 100.0, 0.0, 100.0, 0.5)),
                row(Field::Center, "Centralizar", "Volta a ilha para o meio da tela.", Control::Button("\u{E8E3} Centralizar".into())),
            ],
            Page::Appearance => vec![
                row(Field::ThemeGrid, "Tema", "Clique para usar. Os prontos não mudam: personalizar um cria a sua cópia.", Control::ThemeGrid),
                row(Field::ThemeCustomize, "Personalizar o tema", "Cores, fonte, cantos, borda e gradiente do tema em uso.", Control::Button("\u{E70F} Personalizar…".into())),
                row(Field::ThemeFile, "Arquivo de tema", "Exporte o tema em uso para um .json ou importe um.", Control::Buttons(vec![("\u{EDE1} Exportar…".into(), Field::ThemeExport), ("\u{E8B5} Importar…".into(), Field::ThemeImport)])),
                row(Field::ThemeClipboard, "Copiar e colar", "O tema como texto, para mandar a alguém ou colar um recebido.", Control::Buttons(vec![("\u{E77F} Colar".into(), Field::ThemePaste), ("\u{E8C8} Copiar".into(), Field::ThemeCopy)])),
                row(Field::Size, "Tamanho", "Escala da ilha, além da escala do Windows.", slider(Field::Size, c.size * 100.0, SIZE_RANGE.0 * 100.0, SIZE_RANGE.1 * 100.0, 5.0)),
                row(Field::CompactMaxWidth, "Largura máxima (compacta)", "Passando disso, o meio encolhe e os itens de menor prioridade saem.", slider(Field::CompactMaxWidth, c.compact_max_width as f32, COMPACT_MAX_RANGE.0 as f32, COMPACT_MAX_RANGE.1 as f32, 10.0)),
                row(Field::ExpandedWidth, "Largura (expandida)", "Largura da ilha aberta. O Tamanho continua escalando tudo.", slider(Field::ExpandedWidth, c.expanded_width as f32, EXPANDED_WIDTH_RANGE.0 as f32, EXPANDED_WIDTH_RANGE.1 as f32, 10.0)),
                row(Field::Opacity, "Opacidade", "Quanto o fundo da ilha cobre o que está atrás.", slider(Field::Opacity, c.opacity * 100.0, OPACITY_RANGE.0 * 100.0, OPACITY_RANGE.1 * 100.0, 1.0)),
                row(Field::Blur, "Desfocar o fundo", "Blur do que está atrás. Combine com uma opacidade menor.", Control::Toggle(c.blur)),
                row(Field::Animation, "Animações", "Velocidade das transições da ilha.", segments(AnimationSpeed::ALL.iter().map(|a| a.label()).collect(), c.animation.index())),
            ],
            Page::Plugins => self.plugins_rows(),
            Page::Plugin(pi) => self.plugin_rows(pi),
            Page::PluginItem(pi, si, ii) => self.item_rows(pi, si, ii),
            Page::ThemeEditor => self.theme_rows(),
        }
    }

    // --- Tema -------------------------------------------------------------------------------

    /// Linhas do editor do tema em uso.
    fn theme_rows(&self) -> Vec<Row> {
        let (id, t) = active_theme();
        let user = theme::user_slug(&id).is_some();
        let row = |field, title: &str, desc: &str, control| Row {
            field,
            title: title.to_string(),
            desc: desc.to_string(),
            warn: false,
            control,
            enabled: true,
        };
        let slider = |field: Field, value: f32, range: (f32, f32), step: f32| {
            Control::Slider(SliderSpec { value, min: range.0, max: range.1, step }, slider_label(field, value))
        };
        let mut manage = vec![("\u{E8C8} Duplicar".to_string(), Field::ThemeDuplicate)];
        if user {
            manage.insert(0, ("\u{E74D} Excluir".to_string(), Field::ThemeDelete));
        }
        let font = if t.font.is_empty() { "Padrão (Segoe UI Variable)".to_string() } else { t.font.clone() };
        let gradient = Gradient::ALL.iter().position(|g| *g == t.gradient).unwrap_or(0);
        let mut rows = vec![
            row(Field::ThemeName, "Nome", "Como o tema aparece na galeria.", Control::Text { value: t.name.clone(), placeholder: "Nome do tema".into(), browse: false }),
            row(
                Field::ThemeManage,
                "Cópias",
                if user { "Duplique para experimentar sem perder este. Excluir volta a ilha ao Escuro." } else { "Temas prontos não mudam: duplique ou edite qualquer opção para ter o seu." },
                Control::Buttons(manage),
            ),
            row(Field::ThemeFont, "Fonte", "Do texto da ilha, da paleta e das dicas. Os ícones não mudam.", Control::Dropdown(font, true)),
            row(Field::ThemeGradient, "Fundo", "Cor sólida ou gradiente entre o Fundo e o Fundo final.", Control::Segments(Gradient::ALL.iter().map(|g| g.label().to_string()).collect(), gradient)),
        ];
        for (i, (key, label, desc)) in theme::COLOR_FIELDS.iter().enumerate() {
            match *key {
                "accent" => rows.push(row(
                    Field::ThemeSystemAccent,
                    "Usar a cor de destaque do Windows",
                    "O destaque acompanha a cor escolhida em Personalização do Windows.",
                    Control::Toggle(t.system_accent),
                )),
                "border" => rows.push(row(
                    Field::ThemeBorder,
                    "Espessura da borda",
                    "Contorno fino em volta da ilha e da paleta (bom em fundo escuro sobre fundo escuro).",
                    slider(Field::ThemeBorder, t.border_width, theme::BORDER_RANGE, 0.5),
                )),
                _ => {}
            }
            let enabled = match *key {
                "background_end" => t.gradient != Gradient::Solid,
                "accent" => !t.system_accent,
                "border" => t.border_width > 0.0,
                _ => true,
            };
            let hex = if *key == "accent" && t.system_accent { t.accent().opaque().hex() } else { t.colors.get(i).hex() };
            rows.push(Row { enabled, ..row(Field::ThemeColor(i as u16), label, desc, Control::Color(hex)) });
        }
        rows.extend([
            row(Field::ThemeCompactRadius, "Cantos da ilha compacta", "Arredondamento embaixo da ilha fechada.", slider(Field::ThemeCompactRadius, t.compact_radius, theme::COMPACT_RADIUS_RANGE, 1.0)),
            row(Field::ThemeExpandedRadius, "Cantos da ilha expandida", "Arredondamento da ilha aberta e da paleta.", slider(Field::ThemeExpandedRadius, t.expanded_radius, theme::EXPANDED_RADIUS_RANGE, 1.0)),
            row(Field::ThemeEars, "Orelhas", "Curvas côncavas que ligam o topo da tela às laterais da ilha.", Control::Toggle(t.ears)),
            row(Field::ThemeAdapt, "Adaptar as cores dos plugins", "Branco, cinza e as cores de sistema que os plugins mandam viram as do tema. Logos não mudam.", Control::Toggle(t.adapt_plugin_colors)),
        ]);
        rows
    }

    /// Altura do cabeçalho (título e descrição) da linha da galeria.
    fn grid_top(&self, row: &Row) -> f32 {
        let desc_h = self.graphics.measure_height(&self.fonts.row_desc, &row.desc, self.row_text_width(row)).min(DESC_MAX_H);
        (ROW_DESC_Y + desc_h + 12.0).ceil()
    }

    /// Cartões da galeria: miniatura da ilha nas cores do tema + nome.
    fn paint_theme_grid(&mut self, p: &Painter, top: f32) {
        let current = window::config().map(|c| c.theme).unwrap_or_default();
        let x0 = CONTENT_X + ROW_PAD;
        let card_w = (CONTENT_W - ROW_PAD * 2.0 - CARD_GAP * (GRID_COLS - 1) as f32) / GRID_COLS as f32;
        let themes = std::mem::take(&mut self.themes);
        for (i, entry) in themes.iter().enumerate() {
            let (col, line) = ((i % GRID_COLS) as f32, (i / GRID_COLS) as f32);
            let card = rect(x0 + col * (card_w + CARD_GAP), top + line * (CARD_H + CARD_GAP), card_w, CARD_H);
            let hit = Hit::Button(Field::ThemeCard(i as u16));
            let selected = entry.id == current;
            p.fill(card, 8.0, white(if self.hovered(hit) { 0.085 } else { 0.045 }));
            if selected {
                p.stroke(card, 8.0, self.accent, 2.0);
            } else {
                p.stroke(card, 8.0, white(0.07), 1.0);
            }
            // "Tela" escura com a ilha expandida pendurada no topo.
            let screen = rect(card.left + 8.0, card.top + 8.0, card_w - 16.0, 58.0);
            p.fill(screen, 5.0, rgba(0x20, 0x22, 0x28, 1.0));
            let t = &entry.theme;
            let d2 = |c: Rgba| rgba(c.r, c.g, c.b, c.alpha());
            unsafe { p.dc.PushAxisAlignedClip(&screen, windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_PER_PRIMITIVE) };
            let iw = (card_w - 44.0).min(112.0);
            let radius = (t.expanded_radius * 0.42).max(4.0);
            let island = rect(screen.left + (card_w - 16.0 - iw) / 2.0, screen.top - radius, iw, 48.0 + radius);
            if t.border_width > 0.0 {
                let b = t.border_width.max(1.0) * 0.8;
                p.fill(rect(island.left - b, island.top, iw + 2.0 * b, island.bottom - island.top + b), radius + b, d2(t.colors.border));
            }
            match t.gradient {
                Gradient::Solid => p.fill(island, radius, d2(t.colors.background)),
                g => p.fill_gradient(island, radius, d2(t.colors.background), d2(t.colors.background_end), g == Gradient::Horizontal),
            }
            // Conteúdo: anel de destaque, título, legenda e as cores de sistema.
            let (lx, ly) = (island.left + 12.0, screen.top + 10.0);
            p.circle(lx + 6.0, ly + 6.0, 6.0, d2(Rgba::mix(t.colors.background.opaque(), t.colors.track.opaque(), t.colors.track.alpha())));
            p.circle(lx + 6.0, ly + 6.0, 3.5, d2(t.accent()));
            p.fill(rect(lx + 18.0, ly + 1.0, (iw - 44.0).max(20.0), 4.5), 2.0, d2(t.colors.text));
            p.fill(rect(lx + 18.0, ly + 8.5, ((iw - 44.0) * 0.6).max(12.0), 3.5), 1.75, d2(t.colors.text_secondary));
            let dots = [t.colors.green, t.colors.yellow, t.colors.orange, t.colors.red, t.colors.blue, t.colors.purple];
            for (k, c) in dots.iter().enumerate() {
                p.circle(lx + 4.0 + k as f32 * 11.0, ly + 25.0, 3.6, d2(*c));
            }
            unsafe { p.dc.PopAxisAlignedClip() };
            // Nome (e um selo nos temas do usuário).
            let name_r = rect(card.left + 10.0, card.bottom - 26.0, card_w - 20.0 - if entry.builtin { 0.0 } else { 16.0 }, 20.0);
            p.text(&self.fonts.field, &t.name, name_r, white(if selected { 1.0 } else { 0.86 }));
            if !entry.builtin {
                p.text(&self.fonts.small_icon, "\u{E77B}", rect(card.right - 24.0, card.bottom - 26.0, 16.0, 20.0), white(0.55));
            }
            self.hits.push((card, hit));
        }
        self.themes = themes;
    }

    /// Amostra de cor (abre o seletor) + campo hexadecimal.
    #[allow(clippy::too_many_arguments)]
    fn paint_color(&mut self, p: &Painter, field: Field, hex: &str, x1: f32, cy: f32, enabled: bool) {
        let field_r = rect(x1 - COLOR_FIELD_W, cy - CONTROL_H / 2.0, COLOR_FIELD_W, CONTROL_H);
        self.paint_text_box(p, field, hex, "#RRGGBB", field_r, enabled);
        let swatch = rect(field_r.left - 8.0 - SWATCH_W, cy - 14.0, SWATCH_W, 28.0);
        let dim = if enabled { 1.0 } else { 0.38 };
        // Xadrez atrás (mostra a transparência); os cantos ficam de fora do arredondado.
        let color = Rgba::parse(hex);
        if color.is_none_or(|c| c.a < 255) {
            p.fill(swatch, 6.0, rgba(0xF2, 0xF2, 0xF2, dim));
        }
        let half = (SWATCH_W / 4.0, 7.0);
        for gx in 0..4 {
            for gy in 0..4 {
                let corner = (gx == 0 || gx == 3) && (gy == 0 || gy == 3);
                if (gx + gy) % 2 == 1 && !corner && color.is_none_or(|c| c.a < 255) {
                    let cell = rect(swatch.left + gx as f32 * half.0, swatch.top + gy as f32 * half.1, half.0, half.1);
                    p.fill(cell, 0.0, rgba(0xC8, 0xC8, 0xC8, dim));
                }
            }
        }
        if let Some(c) = color {
            p.fill(swatch, 6.0, rgba(c.r, c.g, c.b, c.alpha() * dim));
        }
        let hit = Hit::Swatch(field);
        p.stroke(swatch, 6.0, white(if enabled && self.hovered(hit) { 0.55 } else { 0.22 }), 1.0);
        if enabled {
            self.hits.push((swatch, hit));
        }
    }

    /// Muda o tema em uso. Num tema pronto, a primeira mudança cria a cópia do usuário (e a
    /// seleciona); num do usuário, a mudança vale na hora e o arquivo é gravado logo depois.
    fn edit_theme(&mut self, f: impl FnOnce(&mut Theme)) {
        let (id, before) = active_theme();
        let mut t = before.clone();
        f(&mut t);
        t.clamp();
        if t == before {
            return;
        }
        match theme::user_slug(&id) {
            Some(slug) => {
                theme::stage(slug, t);
                window::theme_edited();
            }
            None => {
                if t.name == before.name {
                    t.name = format!("{} (personalizado)", before.name);
                }
                match theme::create(t) {
                    Ok(new_id) => {
                        window::update_config(|c| c.theme = new_id);
                        self.themes = theme::list();
                        self.notice = Some(("Criada a sua cópia do tema pronto; as próximas mudanças vão nela.".into(), false));
                    }
                    Err(e) => self.notice = Some((format!("Não foi possível criar o tema: {e}"), true)),
                }
            }
        }
    }

    /// Texto digitado num campo do tema (nome ou cor).
    fn theme_text(&mut self, field: Field, text: String) {
        match field {
            Field::ThemeName if !text.is_empty() => self.edit_theme(|t| t.name = text),
            Field::ThemeColor(i) => match Rgba::parse(&text) {
                Some(color) => self.edit_theme(|t| *t.colors.get_mut(i as usize) = color),
                None => self.notice = Some(("Cor inválida: use #RGB, #RRGGBB ou #RRGGBBAA.".into(), true)),
            },
            _ => {}
        }
    }

    /// Usa um tema (id da galeria, importado ou duplicado).
    fn use_theme(&mut self, id: String) {
        window::update_config(|c| c.theme = id);
        self.themes = theme::list();
    }

    fn import_theme_file(&mut self, path: &str) {
        let text = match std::fs::metadata(path) {
            Ok(m) if m.len() > 1 << 20 => Err("o arquivo é grande demais para um tema".to_string()),
            _ => std::fs::read_to_string(path).map_err(|e| e.to_string()),
        };
        self.import_theme_text(text);
    }

    fn import_theme_text(&mut self, text: std::result::Result<String, String>) {
        match text.and_then(|t| theme::import(&t)) {
            Ok((id, name)) => {
                self.use_theme(id);
                self.notice = Some((format!("Tema “{name}” importado e em uso."), false));
            }
            Err(e) => self.notice = Some((format!("Não foi possível importar: {e}"), true)),
        }
    }

    /// Botões do tema. `true` = tratado.
    fn theme_button(&mut self, field: Field) -> bool {
        match field {
            Field::ThemeCard(i) => {
                if let Some(id) = self.themes.get(i as usize).map(|e| e.id.clone()) {
                    self.use_theme(id);
                }
            }
            Field::ThemeCustomize => self.go_to(Page::ThemeEditor),
            Field::ThemeImport => self.request_pick(Pick::ThemeImport),
            Field::ThemeExport => self.request_pick(Pick::ThemeExport),
            Field::ThemeCopy => {
                let t = active_theme().1;
                self.notice = if textedit::set_clipboard(self.hwnd, &t.to_json()) {
                    Some((format!("Tema “{}” copiado como texto.", t.name), false))
                } else {
                    Some(("Não foi possível usar a área de transferência agora.".into(), true))
                };
            }
            Field::ThemePaste => {
                let text = textedit::get_clipboard(self.hwnd).ok_or_else(|| "a área de transferência não tem texto".to_string());
                self.import_theme_text(text);
            }
            Field::ThemeDuplicate => {
                let mut t = active_theme().1;
                t.name = format!("{} (cópia)", t.name);
                match theme::create(t) {
                    Ok(id) => {
                        self.use_theme(id);
                        self.notice = Some(("Cópia criada e em uso.".into(), false));
                    }
                    Err(e) => self.notice = Some((format!("Não foi possível duplicar: {e}"), true)),
                }
            }
            Field::ThemeDelete => {
                if self.confirm_remove != Some(field) {
                    self.confirm_remove = Some(field);
                    return true;
                }
                self.confirm_remove = None;
                let (id, t) = active_theme();
                let Some(slug) = theme::user_slug(&id).map(String::from) else { return true };
                window::update_config(|c| c.theme = theme::DEFAULT_ID.to_string());
                match theme::delete(&slug) {
                    Ok(()) => {
                        self.go_to(Page::Appearance);
                        self.notice = Some((format!("Tema “{}” excluído; a ilha voltou ao Escuro.", t.name), false));
                    }
                    Err(e) => self.notice = Some((format!("Não foi possível excluir: {e}"), true)),
                }
                self.themes = theme::list();
            }
            _ => return false,
        }
        true
    }

    // --- Plugins ----------------------------------------------------------------------------

    fn plugins_rows(&self) -> Vec<Row> {
        let mut rows = vec![Row {
            field: Field::InstallPlugin,
            title: "Instalar plugin".into(),
            desc: "Escolha o .zip de um plugin (ou o plugin.json dele): ele é copiado para a pasta de plugins e ligado.".into(),
            warn: false,
            control: Control::Buttons(vec![
                ("\u{E896} Instalar…".into(), Field::InstallPlugin),
                ("\u{E838} Abrir pasta".into(), Field::OpenPluginsFolder),
                ("\u{E72C} Reiniciar todos".into(), Field::RestartPlugins),
            ]),
            enabled: true,
        }];
        for (i, info) in plugin_infos().into_iter().enumerate() {
            let i = i as u16;
            // Engrenagem (Segoe Fluent E713): a linha inteira também abre o plugin.
            let mut buttons = vec![("\u{E713}".to_string(), Field::PluginOpen(i))];
            if !info.bundled {
                buttons.insert(0, (L_REMOVE.to_string(), Field::PluginRemove(i)));
            }
            let (state, warn) = info.state_line();
            rows.push(Row {
                field: Field::PluginToggle(i),
                title: info.name.clone(),
                desc: format!("{state}  ·  {}", info.description),
                warn,
                control: Control::ToggleButtons(info.enabled, buttons),
                enabled: true,
            });
        }
        rows
    }

    fn plugin_rows(&self, pi: u16) -> Vec<Row> {
        let infos = plugin_infos();
        let Some(info) = infos.get(pi as usize) else { return Vec::new() };
        let (state, warn) = info.state_line();
        let version = if info.version.is_empty() { String::new() } else { format!("  ·  versão {}", info.version) };
        let mut rows = vec![Row {
            field: Field::PluginToggle(pi),
            title: if info.enabled { "Ligado".into() } else { "Desligado".into() },
            desc: format!("{state}{version}"),
            warn,
            control: Control::ToggleButtons(
                info.enabled,
                vec![("\u{E8A5} Ver log".into(), Field::PluginLog(pi)), ("\u{E72C} Reiniciar".into(), Field::PluginRestart(pi))],
            ),
            enabled: true,
        }];
        for (si, def) in info.defs.iter().enumerate() {
            let si = si as u16;
            let value = info.values.get(&def.key).cloned().unwrap_or_else(|| def.default_value());
            if let SettingKind::List { item_title, item_subtitle, add_label, fields, .. } = &def.kind {
                rows.push(Row {
                    field: Field::ListAdd(si),
                    title: def.title.clone(),
                    desc: def.description.clone(),
                    warn: false,
                    control: Control::Buttons(vec![(add_label.clone(), Field::ListAdd(si))]),
                    enabled: true,
                });
                let items = value.as_array().cloned().unwrap_or_default();
                if items.is_empty() {
                    rows.push(Row {
                        field: Field::ItemOpen(si, u16::MAX),
                        title: "Nenhum item ainda".into(),
                        desc: format!("Use \"{add_label}\"."),
                        warn: false,
                        control: Control::None,
                        enabled: false,
                    });
                }
                for (ii, item) in items.iter().enumerate() {
                    let ii = ii as u16;
                    let mut buttons = vec![
                        ("Editar".to_string(), Field::ItemOpen(si, ii)),
                        ("Remover".to_string(), Field::ItemRemove(si, ii)),
                    ];
                    if ii > 0 {
                        buttons.push(("Subir".to_string(), Field::ItemUp(si, ii)));
                    }
                    let item = &with_labels(item, fields);
                    let title = fill_template(item_title, item);
                    rows.push(Row {
                        field: Field::ItemOpen(si, ii),
                        title: if title.trim().is_empty() { "(sem nome)".into() } else { format!("›  {title}") },
                        desc: item_subtitle.as_deref().map(|t| fill_template(t, item)).unwrap_or_default(),
                        warn: false,
                        control: Control::Buttons(buttons),
                        enabled: true,
                    });
                }
                continue;
            }
            if let SettingKind::Hotkey { .. } = &def.kind {
                let found = window::plugin_hotkeys().into_iter().enumerate().find(|(_, (d, _))| d.plugin == info.id && d.key == def.key);
                rows.push(match found {
                    Some((i, (_, registered))) => {
                        let kind = HotkeyKind::Plugin(i as u16);
                        let (desc, warn) = self.hotkey_desc(kind, registered, &def.description);
                        Row { field: Field::Setting(si), title: def.title.clone(), desc, warn, control: Control::Hotkey(kind), enabled: true }
                    }
                    None => Row {
                        field: Field::Setting(si),
                        title: def.title.clone(),
                        desc: "Ligue o plugin para definir o atalho.".into(),
                        warn: false,
                        control: Control::None,
                        enabled: false,
                    },
                });
                continue;
            }
            let siblings = Value::Object(info.values.clone());
            rows.push(setting_row(Field::Setting(si), &scoped(def, &siblings), &value));
        }
        rows
    }

    fn item_rows(&self, pi: u16, si: u16, ii: u16) -> Vec<Row> {
        let infos = plugin_infos();
        let Some(info) = infos.get(pi as usize) else { return Vec::new() };
        let Some(SettingKind::List { fields, .. }) = info.defs.get(si as usize).map(|d| &d.kind) else { return Vec::new() };
        let item = info.list_item(si, ii).unwrap_or(Value::Null);
        fields
            .iter()
            .enumerate()
            .map(|(fi, def)| {
                let value = item.get(&def.key).cloned().unwrap_or_else(|| def.default_value());
                setting_row(Field::ItemField(fi as u16), &scoped(def, &item), &value)
            })
            .collect()
    }

    /// Plugin da página atual (índice e informações).
    fn page_plugin(&self) -> Option<(u16, PluginInfo)> {
        let pi = match self.page {
            Page::Plugin(pi) | Page::PluginItem(pi, ..) => pi,
            _ => return None,
        };
        plugin_infos().into_iter().nth(pi as usize).map(|info| (pi, info))
    }

    /// Definição e valor atual do campo (configuração do plugin ou campo do item).
    fn field_def(&self, field: Field) -> Option<(SettingDef, Value)> {
        let (_, info) = self.page_plugin()?;
        match (field, self.page) {
            (Field::Setting(si), Page::Plugin(_)) => {
                let def = info.defs.get(si as usize)?.clone();
                let value = info.values.get(&def.key).cloned().unwrap_or_else(|| def.default_value());
                Some((def, value))
            }
            (Field::ItemField(fi), Page::PluginItem(_, si, ii)) => {
                let SettingKind::List { fields, .. } = &info.defs.get(si as usize)?.kind else { return None };
                let def = fields.get(fi as usize)?.clone();
                let value = info
                    .list_item(si, ii)
                    .and_then(|item| item.get(&def.key).cloned())
                    .unwrap_or_else(|| def.default_value());
                Some((def, value))
            }
            _ => None,
        }
    }

    /// Os outros valores ao lado do campo (do plugin ou do item), para o `filter_by`.
    fn field_siblings(&self, field: Field) -> Value {
        let Some((_, info)) = self.page_plugin() else { return Value::Null };
        match (field, self.page) {
            (Field::ItemField(_), Page::PluginItem(_, si, ii)) => info.list_item(si, ii).unwrap_or(Value::Null),
            _ => Value::Object(info.values),
        }
    }

    /// Grava o valor do campo (no plugin ou no item da lista).
    fn write_field(&mut self, field: Field, value: Value) {
        let Some((pi, info)) = self.page_plugin() else { return };
        match (field, self.page) {
            (Field::Setting(si), Page::Plugin(_)) => {
                let Some(def) = info.defs.get(si as usize) else { return };
                let key = def.key.clone();
                window::with_host(|h| h.set_setting(&info.id, &key, value));
            }
            (Field::ItemField(fi), Page::PluginItem(_, si, ii)) => {
                let Some(SettingKind::List { fields, .. }) = info.defs.get(si as usize).map(|d| &d.kind) else { return };
                let Some(key) = fields.get(fi as usize).map(|f| f.key.clone()) else { return };
                self.write_list(pi, si, |list| {
                    if let Some(Value::Object(item)) = list.get_mut(ii as usize) {
                        item.insert(key, value);
                    }
                });
            }
            _ => {}
        }
    }

    fn write_list(&mut self, pi: u16, si: u16, f: impl FnOnce(&mut Vec<Value>)) {
        let Some(info) = plugin_infos().into_iter().nth(pi as usize) else { return };
        let Some(def) = info.defs.get(si as usize) else { return };
        let mut list = info.values.get(&def.key).and_then(|v| v.as_array().cloned()).unwrap_or_default();
        f(&mut list);
        let key = def.key.clone();
        window::with_host(|h| h.set_setting(&info.id, &key, Value::Array(list)));
    }

    /// Ação num campo de plugin (chave, segmento, ciclo, chip).
    fn plugin_control(&mut self, field: Field, hit: Hit) {
        let Some((def, value)) = self.field_def(field) else { return };
        let new = match (&def.kind, hit) {
            (SettingKind::Toggle { .. }, Hit::Toggle(_)) => json!(!value.as_bool().unwrap_or(false)),
            (SettingKind::Choice { options, .. }, Hit::Segment(_, i)) => match options.get(i) {
                Some(o) => json!(o.value),
                None => return,
            },
            (SettingKind::Choice { options, .. }, Hit::Cycle(_, dir)) => {
                let current =
                    options.iter().position(|o| Some(o.value.as_str()) == value.as_str()).unwrap_or(0) as i32;
                let next = (current + dir).rem_euclid(options.len().max(1) as i32) as usize;
                match options.get(next) {
                    Some(o) => json!(o.value),
                    None => return,
                }
            }
            (SettingKind::Multi { options, .. }, Hit::Chip(_, i)) => {
                let Some(option) = options.get(i) else { return };
                let mut selected: Vec<String> = value
                    .as_array()
                    .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
                    .unwrap_or_default();
                if let Some(pos) = selected.iter().position(|v| *v == option.value) {
                    selected.remove(pos);
                } else {
                    selected.push(option.value.clone());
                    selected.sort_by_key(|v| options.iter().position(|o| o.value == *v).unwrap_or(usize::MAX));
                }
                json!(selected)
            }
            _ => return,
        };
        self.write_field(field, new);
    }

    // --- Monitores --------------------------------------------------------------------------

    fn monitor_options(&self) -> Vec<MonitorChoice> {
        let mut options = vec![MonitorChoice::Primary, MonitorChoice::Mouse];
        options.extend(self.monitors.iter().map(|m| MonitorChoice::Device(m.device.clone())));
        options
    }

    fn monitor_label(&self, choice: &MonitorChoice) -> String {
        match choice {
            MonitorChoice::Primary => "Principal".to_string(),
            MonitorChoice::Mouse => "Seguir o mouse".to_string(),
            MonitorChoice::Device(name) => match self.monitors.iter().position(|m| m.device.eq_ignore_ascii_case(name)) {
                Some(i) => {
                    let m = &self.monitors[i];
                    let (w, h) = (m.rect.right - m.rect.left, m.rect.bottom - m.rect.top);
                    let primary = if m.primary { " · principal" } else { "" };
                    format!("Tela {} · {w}×{h}{primary}", i + 1)
                }
                None => "Desconectada (usando a principal)".to_string(),
            },
        }
    }

    // --- Ações ------------------------------------------------------------------------------

    fn activate(&mut self, hit: Hit) {
        // Clicar fora do campo em edição grava o que foi digitado.
        if !matches!(hit, Hit::Text(_)) {
            self.commit_edit();
        }
        if !matches!(hit, Hit::Button(Field::PluginRemove(_) | Field::ItemRemove(..) | Field::ThemeDelete)) {
            self.confirm_remove = None;
        }
        match hit {
            Hit::Nav(page) => self.go_to(page),
            Hit::Back => match self.page {
                Page::PluginItem(pi, ..) => self.go_to(Page::Plugin(pi)),
                Page::ThemeEditor => self.go_to(Page::Appearance),
                _ => self.go_to(Page::Plugins),
            },
            Hit::Toggle(Field::PluginToggle(i)) => {
                if let Some(info) = plugin_infos().into_iter().nth(i as usize) {
                    window::set_plugin_enabled(&info.id, !info.enabled);
                }
            }
            Hit::Toggle(field @ (Field::Setting(_) | Field::ItemField(_)))
            | Hit::Segment(field @ (Field::Setting(_) | Field::ItemField(_)), _)
            | Hit::Cycle(field @ (Field::Setting(_) | Field::ItemField(_)), _)
            | Hit::Chip(field, _) => self.plugin_control(field, hit),
            Hit::Dropdown(Field::ThemeFont) => self.request_pick(Pick::ThemeFont),
            Hit::Swatch(Field::ThemeColor(i)) => self.request_pick(Pick::ThemeColor(i)),
            Hit::Swatch(_) => {}
            Hit::Button(field) if self.theme_button(field) => {}
            Hit::Dropdown(field) => {
                let found = self.field_def(field).map(|(def, value)| (scoped(&def, &self.field_siblings(field)), value));
                if let Some((SettingDef { kind: SettingKind::Select { options, .. }, .. }, value)) = found {
                    if !options.is_empty() {
                        let current = value.as_str().unwrap_or("").to_string();
                        self.request_pick(Pick::Select { field, options, current });
                    }
                }
            }
            Hit::Text(field) => self.start_edit(field),
            Hit::Browse(field) => {
                if let Some((def, _)) = self.field_def(field) {
                    if let SettingKind::Path { folder, filter, .. } = def.kind {
                        self.request_pick(Pick::Path { field, folder, filter });
                    }
                }
            }
            Hit::Button(field) if self.plugin_button(field) => {}
            Hit::Toggle(field) => self.toggle(field),
            Hit::Segment(field, index) => self.choose(field, index),
            Hit::Cycle(Field::Monitor, dir) => {
                self.monitors = window::monitors();
                let options = self.monitor_options();
                let current = window::config().map(|c| c.monitor).unwrap_or(MonitorChoice::Primary);
                let i = options.iter().position(|o| *o == current).unwrap_or(0) as i32;
                let next = options[(i + dir).rem_euclid(options.len() as i32) as usize].clone();
                window::update_config(|c| c.monitor = next);
            }
            Hit::Cycle(..) => {}
            Hit::Button(Field::OpenFolder) => open_config_folder(),
            Hit::Button(Field::OpenPluginsFolder) => {
                let dir = crate::plugins::plugins_folder();
                let _ = std::fs::create_dir_all(&dir);
                shell_open(&dir.display().to_string());
            }
            Hit::Button(Field::Reset) => {
                if self.confirm_reset {
                    self.confirm_reset = false;
                    self.hotkey_error = None;
                    let defaults = Config::default();
                    window::try_set_hotkey(defaults.toggle_hotkey);
                    window::try_set_palette_hotkey(defaults.palette_hotkey);
                    window::try_set_pin_hotkey(defaults.pin_hotkey);
                    window::update_config(|c| {
                        *c = Config {
                            toggle_hotkey: c.toggle_hotkey,
                            palette_hotkey: c.palette_hotkey,
                            pin_hotkey: c.pin_hotkey,
                            plugins_disabled: c.plugins_disabled.clone(),
                            ..defaults
                        }
                    });
                } else {
                    self.confirm_reset = true;
                    unsafe {
                        SetTimer(Some(self.hwnd), TIMER_RESET_CONFIRM, 3000, None);
                    }
                }
            }
            Hit::Button(Field::Center) => window::update_config(|c| c.position = 0.5),
            Hit::Button(_) => {}
            Hit::HotkeyChange(kind) => {
                if self.recording {
                    let same = self.rec_kind == kind;
                    self.stop_recording(true);
                    if !same {
                        self.start_recording(kind);
                    }
                } else {
                    self.start_recording(kind);
                }
            }
            Hit::HotkeyClear(kind) => {
                self.hotkey_error = None;
                match kind {
                    HotkeyKind::Toggle => {
                        window::try_set_hotkey(None);
                    }
                    HotkeyKind::Palette => {
                        window::try_set_palette_hotkey(None);
                    }
                    HotkeyKind::Pin => {
                        window::try_set_pin_hotkey(None);
                    }
                    HotkeyKind::Plugin(i) => {
                        if let Err(e) = window::try_set_plugin_hotkey(i as usize, None) {
                            self.hotkey_error = Some((kind, e));
                        }
                    }
                }
            }
            Hit::Slider(_) => {}
        }
        self.redraw();
    }

    /// Botões das páginas de plugins. `true` = tratado.
    fn plugin_button(&mut self, field: Field) -> bool {
        let info_at = |i: u16| plugin_infos().into_iter().nth(i as usize);
        match field {
            Field::InstallPlugin => self.request_pick(Pick::Install),
            Field::RestartPlugins => {
                window::restart_plugins();
                self.notice = Some(("Plugins reiniciados.".into(), false));
            }
            Field::PluginOpen(i) => self.go_to(Page::Plugin(i)),
            Field::PluginRestart(i) => {
                if let Some(info) = info_at(i) {
                    if info.enabled {
                        window::with_host(|h| h.restart(&info.id));
                        self.notice = Some((format!("{} reiniciado.", info.name), false));
                    } else {
                        window::set_plugin_enabled(&info.id, true);
                    }
                }
            }
            Field::PluginLog(i) => {
                if let Some(info) = info_at(i) {
                    let log = crate::plugins::log_file(&info.id);
                    if log.exists() {
                        shell_open(&log.display().to_string());
                    } else {
                        self.notice = Some(("Este plugin ainda não escreveu nada no log.".into(), false));
                    }
                }
            }
            Field::PluginRemove(i) => {
                if self.confirm_remove != Some(field) {
                    self.confirm_remove = Some(field);
                    return true;
                }
                self.confirm_remove = None;
                if let Some(info) = info_at(i) {
                    let config = window::config().unwrap_or_default();
                    match window::with_host(|h| h.uninstall(&info.id, &config)) {
                        Some(Ok(())) => self.notice = Some((format!("{} foi removido.", info.name), false)),
                        Some(Err(e)) => self.notice = Some((e, true)),
                        None => {}
                    }
                    window::rescan_plugins();
                }
            }
            Field::Setting(si) => {
                // Botão definido pelo plugin (com ou sem seletor).
                let Some((_, info)) = self.page_plugin() else { return true };
                let Some(def) = info.defs.get(si as usize) else { return true };
                if let SettingKind::Button { pick, .. } = &def.kind {
                    match pick.as_deref() {
                        Some(kind @ ("folder" | "file")) => self.request_pick(Pick::Action {
                            plugin: info.id.clone(),
                            key: def.key.clone(),
                            folder: kind == "folder",
                        }),
                        _ => {
                            window::dispatch_action(&info.id, &def.key, Value::Null);
                            self.notice = Some((format!("{}: feito.", def.title), false));
                        }
                    }
                }
            }
            Field::ListAdd(si) => {
                let Some((pi, info)) = self.page_plugin() else { return true };
                let Some(SettingKind::List { add_pick, fields, .. }) = info.defs.get(si as usize).map(|d| d.kind.clone())
                else {
                    return true;
                };
                // `add_pick` = campo de caminho que o seletor preenche no item novo.
                let pick_field = add_pick.as_deref().and_then(|key| fields.iter().find(|f| f.key == key));
                match pick_field.map(|f| &f.kind) {
                    Some(SettingKind::Path { folder, filter, .. }) => {
                        let key = pick_field.map(|f| f.key.clone()).unwrap_or_default();
                        self.request_pick(Pick::ListAdd { plugin: pi, setting: si, key, folder: *folder, filter: filter.clone() });
                    }
                    _ => {
                        let item = new_item(&fields, None);
                        let mut index = 0;
                        self.write_list(pi, si, |list| {
                            list.push(item);
                            index = list.len() - 1;
                        });
                        self.go_to(Page::PluginItem(pi, si, index as u16));
                    }
                }
            }
            Field::ItemOpen(si, ii) if ii != u16::MAX => {
                if let Some((pi, _)) = self.page_plugin() {
                    self.go_to(Page::PluginItem(pi, si, ii));
                }
            }
            Field::ItemUp(si, ii) => {
                if let Some((pi, _)) = self.page_plugin() {
                    self.write_list(pi, si, |list| {
                        if (ii as usize) < list.len() && ii > 0 {
                            list.swap(ii as usize, ii as usize - 1);
                        }
                    });
                }
            }
            Field::ItemRemove(si, ii) => {
                if self.confirm_remove != Some(field) {
                    self.confirm_remove = Some(field);
                    return true;
                }
                self.confirm_remove = None;
                if let Some((pi, _)) = self.page_plugin() {
                    self.write_list(pi, si, |list| {
                        if (ii as usize) < list.len() {
                            list.remove(ii as usize);
                        }
                    });
                }
            }
            _ => return false,
        }
        true
    }

    // --- Campos de texto --------------------------------------------------------------------

    fn start_edit(&mut self, field: Field) {
        if self.editing.as_ref().is_some_and(|(f, _)| *f == field) {
            return;
        }
        self.commit_edit();
        let value = self.text_value(field);
        let mut edit = TextEdit::new(&value);
        edit.select_all();
        self.editing = Some((field, edit));
    }

    /// Grava o texto em edição (se mudou).
    fn commit_edit(&mut self) {
        let Some((field, edit)) = self.editing.take() else { return };
        let old = self.text_value(field);
        let new = edit.text.trim().to_string();
        if new != old {
            if field.is_theme_text() {
                self.theme_text(field, new);
            } else {
                self.write_field(field, json!(new));
            }
        }
    }

    /// Texto atual de um campo (do plugin ou do tema).
    fn text_value(&self, field: Field) -> String {
        match field {
            Field::ThemeName => active_theme().1.name,
            Field::ThemeColor(i) => active_theme().1.colors.get(i as usize).hex(),
            _ => self.field_def(field).and_then(|(_, v)| v.as_str().map(String::from)).unwrap_or_default(),
        }
    }

    // --- Seletores de arquivo ---------------------------------------------------------------

    fn request_pick(&mut self, pick: Pick) {
        self.pick = Some(pick);
        unsafe {
            let _ = PostMessageW(Some(self.hwnd), WM_SETTINGS_PICK, WPARAM(0), LPARAM(0));
        }
    }

    /// Resultado do seletor (já fora do diálogo modal).
    fn picked(&mut self, pick: Pick, path: String) {
        match pick {
            Pick::Install => {
                let config = window::config().unwrap_or_default();
                let result = window::with_host(|h| h.install_package(std::path::Path::new(&path), &config));
                match result {
                    Some(Ok(id)) => {
                        window::rescan_plugins();
                        window::set_plugin_enabled(&id, true);
                        self.notice = Some((format!("Plugin \"{id}\" instalado e ligado."), false));
                    }
                    Some(Err(e)) => self.notice = Some((e, true)),
                    None => {}
                }
            }
            Pick::Path { field, .. } => self.write_field(field, json!(path)),
            Pick::Action { plugin, key, .. } => {
                window::dispatch_action(&plugin, &key, json!(path));
                self.notice = Some(("Feito. Veja o resultado na lista.".into(), false));
            }
            Pick::Select { field, .. } => self.write_field(field, json!(path)),
            Pick::ThemeImport => self.import_theme_file(&path),
            Pick::ThemeExport => {
                let t = active_theme().1;
                match theme::export(&t, std::path::Path::new(&path)) {
                    Ok(()) => self.notice = Some((format!("Tema “{}” exportado para {path}.", t.name), false)),
                    Err(e) => self.notice = Some((format!("Não foi possível exportar: {e}"), true)),
                }
            }
            Pick::ThemeColor(_) | Pick::ThemeFont => {}
            Pick::ListAdd { plugin, setting, key, .. } => {
                let Some(info) = plugin_infos().into_iter().nth(plugin as usize) else { return };
                let Some(SettingKind::List { fields, .. }) = info.defs.get(setting as usize).map(|d| d.kind.clone()) else {
                    return;
                };
                let item = new_item(&fields, Some((&key, &path)));
                let mut index = 0;
                self.write_list(plugin, setting, |list| {
                    list.push(item);
                    index = list.len() - 1;
                });
                self.go_to(Page::PluginItem(plugin, setting, index as u16));
            }
        }
        self.redraw();
    }

    /// Teclas com um campo de texto em edição. `true` = consumida.
    fn edit_key(&mut self, vk: VIRTUAL_KEY) -> bool {
        let Some((_, edit)) = self.editing.as_mut() else { return false };
        match vk {
            VK_RETURN | VK_TAB => {
                self.commit_edit();
            }
            VK_ESCAPE => {
                self.editing = None;
            }
            _ => {
                if edit.on_key(vk, self.hwnd) == Key::NotHandled {
                    return true;
                }
            }
        }
        self.redraw();
        true
    }

    fn edit_char(&mut self, unit: u16) -> bool {
        let Some((_, edit)) = self.editing.as_mut() else { return false };
        // Enter/Tab/Esc chegam aqui também (já tratados no WM_KEYDOWN).
        if unit < 0x20 {
            return true;
        }
        edit.on_char(unit);
        self.redraw();
        true
    }

    fn scroll_by(&mut self, delta: f32) {
        let target = (self.scroll + delta).clamp(0.0, self.max_scroll);
        if target != self.scroll {
            self.scroll = target;
            self.redraw();
        }
    }

    fn toggle(&mut self, field: Field) {
        match field {
            Field::Autostart => {
                tray::set_autostart(!self.autostart);
                self.autostart = tray::autostart_enabled();
            }
            Field::HideFullscreen => window::update_config(|c| c.hide_in_fullscreen = !c.hide_in_fullscreen),
            Field::RevealOnHover => window::update_config(|c| c.reveal_on_hover = !c.reveal_on_hover),
            Field::ExpandOnHover => window::update_config(|c| c.expand_on_hover = !c.expand_on_hover),
            Field::AlwaysVisible => window::update_config(|c| c.always_visible = !c.always_visible),
            Field::VisibleWhilePlaying => window::update_config(|c| c.visible_while_playing = !c.visible_while_playing),
            Field::ThemeSystemAccent => self.edit_theme(|t| t.system_accent = !t.system_accent),
            Field::ThemeEars => self.edit_theme(|t| t.ears = !t.ears),
            Field::ThemeAdapt => self.edit_theme(|t| t.adapt_plugin_colors = !t.adapt_plugin_colors),
            Field::Blur => window::update_config(|c| {
                c.blur = !c.blur;
                // Com o preto opaco o blur não apareceria.
                if c.blur && c.opacity > 0.95 {
                    c.opacity = 0.85;
                }
            }),
            _ => {}
        }
    }

    fn choose(&mut self, field: Field, index: usize) {
        match field {
            Field::TriggerZone => {
                let zone = TriggerZone::ALL[index.min(TriggerZone::ALL.len() - 1)];
                window::update_config(|c| c.trigger_zone = zone);
            }
            Field::CompactClick => {
                let click = CompactClick::ALL[index.min(CompactClick::ALL.len() - 1)];
                window::update_config(|c| c.compact_click = click);
            }
            Field::HotkeyAction => {
                let action = HotkeyAction::ALL[index.min(HotkeyAction::ALL.len() - 1)];
                window::update_config(|c| c.hotkey_action = action);
            }
            Field::HotkeyOpens => {
                let target = OpenTarget::ALL[index.min(OpenTarget::ALL.len() - 1)];
                window::update_config(|c| c.hotkey_opens = target);
            }
            Field::Animation => {
                let speed = AnimationSpeed::ALL[index.min(AnimationSpeed::ALL.len() - 1)];
                window::update_config(|c| c.animation = speed);
            }
            Field::ThemeGradient => {
                let gradient = Gradient::ALL[index.min(Gradient::ALL.len() - 1)];
                self.edit_theme(|t| t.gradient = gradient);
            }
            _ => {}
        }
    }

    fn set_slider(&mut self, field: Field, value: f32) {
        let ms = value.round().max(0.0) as u32;
        match field {
            Field::RevealDelay => window::update_config(|c| c.reveal_delay_ms = ms),
            Field::HideDelay => window::update_config(|c| c.hide_delay_ms = ms),
            Field::ExpandDelay => window::update_config(|c| c.expand_delay_ms = ms),
            Field::TriggerWidth => window::update_config(|c| c.trigger_width = ms),
            Field::AutoClose => window::update_config(|c| c.hotkey_auto_close_s = ms),
            Field::Position => window::update_config(|c| c.position = value / 100.0),
            Field::Size => window::update_config(|c| c.size = value / 100.0),
            Field::CompactMaxWidth => window::update_config(|c| c.compact_max_width = value.round() as u32),
            Field::ExpandedWidth => window::update_config(|c| c.expanded_width = value.round() as u32),
            Field::Opacity => window::update_config(|c| c.opacity = value / 100.0),
            Field::ThemeCompactRadius => self.edit_theme(|t| t.compact_radius = value),
            Field::ThemeExpandedRadius => self.edit_theme(|t| t.expanded_radius = value),
            Field::ThemeBorder => self.edit_theme(|t| t.border_width = value),
            Field::Setting(_) | Field::ItemField(_) => self.write_field(field, json!(value)),
            _ => {}
        }
    }

    fn slider_from_x(&mut self, field: Field, x: f32) {
        let Some(&(_, tx, width, spec)) = self.sliders.iter().find(|(f, ..)| *f == field) else { return };
        let frac = ((x - tx) / width).clamp(0.0, 1.0);
        let raw = spec.min + frac * (spec.max - spec.min);
        let value = ((raw - spec.min) / spec.step).round() * spec.step + spec.min;
        self.set_slider(field, value.clamp(spec.min, spec.max));
        self.redraw();
    }

    /// Setas do teclado no último slider usado.
    fn nudge(&mut self, steps: f32) {
        let Some(field) = self.focus else { return };
        let Some(&(_, _, _, spec)) = self.sliders.iter().find(|(f, ..)| *f == field) else { return };
        let value = (spec.value + steps * spec.step).clamp(spec.min, spec.max);
        self.set_slider(field, value);
        self.redraw();
    }

    // --- Gravação do atalho -----------------------------------------------------------------

    fn start_recording(&mut self, kind: HotkeyKind) {
        self.rec_kind = kind;
        // Sem isto, pressionar o atalho atual o dispararia em vez de gravá-lo.
        suspend_all_hotkeys(true);
        REC_MODS.with(|m| m.set(0));
        REC_DONE.with(|d| d.set(false));
        let hook = unsafe {
            SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook), GetModuleHandleW(None).ok().map(|m| m.into()), 0)
        };
        match hook {
            Ok(hook) => {
                HOOK.with(|h| h.set(Some(hook)));
                self.recording = true;
                self.hotkey_error = None;
            }
            Err(_) => {
                suspend_all_hotkeys(false);
                self.hotkey_error = Some((kind, "Não foi possível gravar o teclado agora.".to_string()));
            }
        }
    }

    /// Para de gravar. `cancel`: devolve o atalho anterior.
    fn stop_recording(&mut self, cancel: bool) {
        if !self.recording {
            return;
        }
        self.recording = false;
        // Com teclas ainda pressionadas, o gancho continua engolindo as soltas (senão o Win
        // solto sozinho abriria o menu Iniciar) e se desliga sozinho depois.
        if REC_MODS.with(Cell::get) == 0 {
            unhook_keyboard();
        } else {
            REC_DONE.with(|d| d.set(true));
        }
        if cancel {
            suspend_all_hotkeys(false);
        }
    }

    fn on_recorded(&mut self, mods: u32, vk: u16) {
        if !self.recording {
            return;
        }
        let key = VIRTUAL_KEY(vk);
        if key == VK_ESCAPE && mods == 0 {
            self.stop_recording(true);
            return;
        }
        if mods & (REC_CTRL | REC_ALT | REC_WIN) == 0 {
            // Sem modificador (ou só Shift) atrapalharia a digitação: continua gravando.
            self.hotkey_error = Some((self.rec_kind, "Inclua Ctrl, Alt ou Win na combinação.".to_string()));
            REC_DONE.with(|d| d.set(false));
            return;
        }
        let mut modifiers = HOT_KEY_MODIFIERS(0);
        for (bit, flag) in [(REC_CTRL, MOD_CONTROL), (REC_ALT, MOD_ALT), (REC_SHIFT, MOD_SHIFT), (REC_WIN, MOD_WIN)] {
            if mods & bit != 0 {
                modifiers |= flag;
            }
        }
        let hotkey = Hotkey { modifiers, key };
        let kind = self.rec_kind;
        self.stop_recording(false);
        // Só o atalho gravado muda; o outro volta como estava.
        // Devolve os outros atalhos antes de gravar este (o conflito com eles é conferido).
        if !matches!(kind, HotkeyKind::Toggle) {
            window::suspend_hotkey(false);
        }
        if !matches!(kind, HotkeyKind::Palette) {
            window::suspend_palette_hotkey(false);
        }
        if !matches!(kind, HotkeyKind::Pin) {
            window::suspend_pin_hotkey(false);
        }
        window::suspend_plugin_hotkeys(false);
        let in_use = |owner: &str| format!("{hotkey} já é {owner}. Tente outra.");
        let island_owner = |c: &crate::config::Config| -> Option<&'static str> {
            [
                (HotkeyKind::Toggle, c.toggle_hotkey, "o atalho da ilha"),
                (HotkeyKind::Palette, c.palette_hotkey, "o atalho da paleta"),
                (HotkeyKind::Pin, c.pin_hotkey, "o atalho de fixar"),
            ]
            .into_iter()
            .find(|(k, h, _)| *k != kind && *h == Some(hotkey))
            .map(|(_, _, name)| name)
        };
        let plugin_owner = window::plugin_hotkeys()
            .into_iter()
            .enumerate()
            .find(|(i, (d, _))| HotkeyKind::Plugin(*i as u16) != kind && Hotkey::parse(&d.value) == Some(hotkey))
            .map(|(_, (d, _))| format!("“{}” ({})", d.title, d.plugin_name));
        let config = window::config().unwrap_or_default();
        let conflict = island_owner(&config).map(str::to_string).or(plugin_owner);
        let result = match (kind, conflict) {
            (_, Some(owner)) => Err(in_use(&owner)),
            (HotkeyKind::Plugin(i), None) => window::try_set_plugin_hotkey(i as usize, Some(hotkey)),
            (k, None) => {
                let ok = match k {
                    HotkeyKind::Toggle => window::try_set_hotkey(Some(hotkey)),
                    HotkeyKind::Palette => window::try_set_palette_hotkey(Some(hotkey)),
                    _ => window::try_set_pin_hotkey(Some(hotkey)),
                };
                if ok { Ok(()) } else { Err(format!("{hotkey} já é usado pelo Windows ou por outro programa. Tente outra.")) }
            }
        };
        self.hotkey_error = result.err().map(|e| (kind, e));
    }

    fn set_scale(&mut self, scale: f32) {
        self.scale = scale;
        let (pw, ph) = (CLIENT_W * scale, CLIENT_H * scale);
        if let Ok(surface) = self.graphics.surface(pw, ph) {
            let _ = self.brush.SetSurface(&surface);
            self.surface = surface;
        }
        let _ = self.sprite.SetSize(Vector2 { X: pw.round(), Y: ph.round() });
        self.redraw();
    }
}

fn slider_label(field: Field, value: f32) -> String {
    match field {
        Field::RevealDelay => ms_label(value, "Imediato"),
        Field::HideDelay | Field::ExpandDelay => ms_label(value, "Imediato"),
        Field::TriggerWidth | Field::CompactMaxWidth | Field::ExpandedWidth => format!("{} px", value.round()),
        Field::AutoClose if value < 0.5 => "Nunca".to_string(),
        Field::AutoClose => format!("{} s", value.round()),
        Field::Position => format!("{value:.1}%").replace('.', ","),
        Field::ThemeCompactRadius | Field::ThemeExpandedRadius => format!("{} px", value.round()),
        Field::ThemeBorder if value < 0.05 => "Sem borda".to_string(),
        Field::ThemeBorder => format!("{value:.1} px").replace('.', ","),
        _ => format!("{}%", value.round()),
    }
}

fn open_config_folder() {
    let Some(path) = Config::path() else { return };
    let Some(dir) = path.parent() else { return };
    let _ = std::fs::create_dir_all(dir);
    if !path.exists() {
        if let Some(config) = window::config() {
            let _ = config.save();
        }
    }
    unsafe {
        ShellExecuteW(None, w!("open"), &HSTRING::from(dir.as_os_str()), None, None, SW_SHOWNORMAL);
    }
}

// --- Gancho de teclado (só enquanto grava o atalho) -----------------------------------------

const REC_CTRL: u32 = 1;
const REC_ALT: u32 = 2;
const REC_SHIFT: u32 = 4;
const REC_WIN: u32 = 8;

fn unhook_keyboard() {
    if let Some(hook) = HOOK.with(|h| h.take()) {
        unsafe {
            let _ = UnhookWindowsHookEx(hook);
        }
    }
    REC_MODS.with(|m| m.set(0));
}

/// Engole todas as teclas enquanto grava: assim o Win não abre o menu Iniciar e a
/// combinação não chega a outros apps. A primeira tecla que não é modificadora fecha a
/// combinação e é postada para a janela.
unsafe extern "system" fn keyboard_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code != HC_ACTION as i32 {
        return unsafe { CallNextHookEx(None, code, wparam, lparam) };
    }
    let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
    let vk = VIRTUAL_KEY(info.vkCode as u16);
    let down = matches!(wparam.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
    let bit = match vk {
        VK_LCONTROL | VK_RCONTROL | VK_CONTROL => REC_CTRL,
        VK_LMENU | VK_RMENU | VK_MENU => REC_ALT,
        VK_LSHIFT | VK_RSHIFT | VK_SHIFT => REC_SHIFT,
        VK_LWIN | VK_RWIN => REC_WIN,
        _ => 0,
    };
    let mods = REC_MODS.with(Cell::get);
    // Win apertada e solta sem mais nada no meio: grava "Win" sozinha.
    if down && bit == REC_WIN && mods & REC_WIN == 0 {
        REC_WIN_ALONE.with(|w| w.set(mods == 0));
    } else if down && bit != REC_WIN {
        REC_WIN_ALONE.with(|w| w.set(false));
    }
    if !down && bit == REC_WIN && REC_WIN_ALONE.with(|w| w.replace(false)) && !REC_DONE.with(Cell::get) {
        REC_DONE.with(|d| d.set(true));
        if let Some(hwnd) = SETTINGS_HWND.with(Cell::get) {
            let _ = unsafe { PostMessageW(Some(hwnd), WM_RECORDED, WPARAM(REC_WIN as usize), LPARAM(VK_LWIN.0 as isize)) };
        }
    }
    if bit != 0 {
        REC_MODS.with(|m| m.set(if down { mods | bit } else { mods & !bit }));
    } else if down && !REC_DONE.with(Cell::get) {
        REC_DONE.with(|d| d.set(true));
        if let Some(hwnd) = SETTINGS_HWND.with(Cell::get) {
            let _ = unsafe { PostMessageW(Some(hwnd), WM_RECORDED, WPARAM(mods as usize), LPARAM(vk.0 as isize)) };
        }
    }
    // Combinação feita e todas as teclas soltas: desliga o gancho.
    let recording = SETTINGS.with(|s| s.try_borrow().map(|s| s.as_ref().is_some_and(|s| s.recording)).unwrap_or(true));
    if !down && REC_DONE.with(Cell::get) && REC_MODS.with(Cell::get) == 0 && !recording {
        unhook_keyboard();
    }
    LRESULT(1)
}

// --- Mensagens ------------------------------------------------------------------------------

fn point_dips(lparam: LPARAM, scale: f32) -> (f32, f32) {
    let x = (lparam.0 & 0xFFFF) as i16 as f32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
    (x / scale, y / scale)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEMOVE => {
            let first = with_settings(|s| {
                let (x, y) = point_dips(lparam, s.scale);
                if let Some(field) = s.dragging {
                    s.slider_from_x(field, x);
                    return false;
                }
                let hover = s.hits.iter().rev().find(|(r, _)| contains(r, x, y)).map(|(_, h)| *h);
                if hover != s.hover {
                    s.hover = hover;
                    s.redraw();
                }
                !std::mem::replace(&mut s.tracking_mouse, true)
            });
            if first == Some(true) {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                let _ = TrackMouseEvent(&mut tme);
            }
            LRESULT(0)
        }

        WM_MOUSELEAVE => {
            with_settings(|s| {
                s.tracking_mouse = false;
                if s.dragging.is_none() && s.hover.take().is_some() {
                    s.redraw();
                }
            });
            LRESULT(0)
        }

        WM_LBUTTONDOWN => {
            let drag = with_settings(|s| {
                let (x, y) = point_dips(lparam, s.scale);
                let hit = s.hits.iter().rev().find(|(r, _)| contains(r, x, y)).map(|(_, h)| *h);
                s.pressed = hit;
                if let Some(Hit::Slider(field)) = hit {
                    s.dragging = Some(field);
                    s.focus = Some(field);
                    s.slider_from_x(field, x);
                    true
                } else {
                    s.redraw();
                    false
                }
            });
            if drag == Some(true) {
                SetCapture(hwnd);
            }
            LRESULT(0)
        }

        WM_LBUTTONUP => {
            let release = with_settings(|s| {
                let (x, y) = point_dips(lparam, s.scale);
                if s.dragging.take().is_some() {
                    s.pressed = None;
                    s.redraw();
                    return true;
                }
                let hit = s.hits.iter().rev().find(|(r, _)| contains(r, x, y)).map(|(_, h)| *h);
                let pressed = s.pressed.take();
                match (pressed, hit) {
                    (Some(a), Some(b)) if a == b => s.activate(a),
                    _ => s.redraw(),
                }
                false
            });
            if release == Some(true) {
                let _ = ReleaseCapture();
            }
            LRESULT(0)
        }

        WM_CAPTURECHANGED => {
            with_settings(|s| s.dragging = None);
            LRESULT(0)
        }

        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as f32;
            with_settings(|s| s.scroll_by(-delta / 120.0 * 72.0));
            LRESULT(0)
        }

        WM_CHAR => {
            let unit = wparam.0 as u16;
            if with_settings(|s| s.edit_char(unit)) == Some(true) {
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }

        WM_SETTINGS_PICK => {
            // O diálogo é modal: roda fora do empréstimo do estado.
            let pick = with_settings(|s| s.pick.take()).flatten();
            match pick {
                Some(Pick::ThemeColor(i)) => {
                    let current = active_theme().1.colors.get(i as usize);
                    if let Some(color) = choose_color(hwnd, current) {
                        with_settings(|s| {
                            s.edit_theme(|t| *t.colors.get_mut(i as usize) = color);
                            s.redraw();
                        });
                    }
                    return LRESULT(0);
                }
                Some(Pick::ThemeFont) => {
                    let families = with_settings(|s| s.graphics.font_families()).unwrap_or_default();
                    let current = active_theme().1.font;
                    if let Some(font) = pick_option(hwnd, &font_options(&families), &current) {
                        with_settings(|s| {
                            s.edit_theme(|t| t.font = font);
                            s.redraw();
                        });
                    }
                    return LRESULT(0);
                }
                Some(Pick::ThemeExport) => {
                    let name = format!("{}.json", theme::slugify(&active_theme().1.name));
                    if let Some(path) = save_path(hwnd, &name, "Tema da ilha (.json)|*.json") {
                        with_settings(|s| s.picked(Pick::ThemeExport, path));
                    }
                    return LRESULT(0);
                }
                _ => {}
            }
            if let Some(Pick::Select { field, options, current }) = pick {
                if let Some(value) = pick_option(hwnd, &options, &current) {
                    with_settings(|s| s.write_field(field, json!(value)));
                }
                return LRESULT(0);
            }
            if let Some(pick) = pick {
                let (folder, filter) = match &pick {
                    Pick::Install => (false, Some("Plugin (.zip ou plugin.json)|*.zip;plugin.json".to_string())),
                    Pick::Path { folder, filter, .. } => (*folder, filter.clone()),
                    Pick::Action { folder, .. } => (*folder, None),
                    Pick::ListAdd { folder, filter, .. } => (*folder, filter.clone()),
                    Pick::ThemeImport => (false, Some("Tema da ilha (.json)|*.json".to_string())),
                    Pick::Select { .. } | Pick::ThemeExport | Pick::ThemeColor(_) | Pick::ThemeFont => return LRESULT(0),
                };
                if let Some(path) = pick_path(hwnd, folder, filter.as_deref()) {
                    with_settings(|s| s.picked(pick, path));
                }
            }
            LRESULT(0)
        }

        WM_KEYDOWN => {
            let key = VIRTUAL_KEY(wparam.0 as u16);
            if with_settings(|s| s.edit_key(key)) == Some(true) {
                return LRESULT(0);
            }
            let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
            let fine = if shift { 10.0 } else { 1.0 };
            match key {
                VK_ESCAPE => {
                    let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
                VK_LEFT | VK_DOWN => {
                    with_settings(|s| s.nudge(-fine));
                }
                VK_RIGHT | VK_UP => {
                    with_settings(|s| s.nudge(fine));
                }
                _ => {}
            }
            LRESULT(0)
        }

        WM_TIMER => {
            match wparam.0 {
                TIMER_FRAME => {
                    with_settings(|s| s.redraw());
                }
                TIMER_RESET_CONFIRM => {
                    let _ = KillTimer(Some(hwnd), TIMER_RESET_CONFIRM);
                    with_settings(|s| {
                        s.confirm_reset = false;
                        s.redraw();
                    });
                }
                _ => {}
            }
            LRESULT(0)
        }

        WM_SETTINGS_REFRESH => {
            with_settings(|s| {
                if matches!(s.page, Page::Appearance | Page::ThemeEditor) {
                    s.themes = theme::list();
                }
                s.redraw()
            });
            LRESULT(0)
        }

        WM_RECORDED => {
            with_settings(|s| {
                s.on_recorded(wparam.0 as u32, lparam.0 as u16);
                s.redraw();
            });
            LRESULT(0)
        }

        // Perdeu o foco no meio da gravação: cancela (o gancho é global).
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE {
                with_settings(|s| {
                    if s.recording {
                        s.stop_recording(true);
                        s.redraw();
                    }
                });
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }

        WM_DISPLAYCHANGE => {
            with_settings(|s| {
                s.monitors = window::monitors();
                s.redraw();
            });
            LRESULT(0)
        }

        WM_DPICHANGED => {
            let suggested = &*(lparam.0 as *const RECT);
            let _ = SetWindowPos(
                hwnd,
                None,
                suggested.left,
                suggested.top,
                suggested.right - suggested.left,
                suggested.bottom - suggested.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            let dpi = (wparam.0 & 0xFFFF) as f32;
            with_settings(|s| s.set_scale(dpi.max(48.0) / 96.0));
            LRESULT(0)
        }

        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }

        WM_DESTROY => {
            teardown();
            window::update_settings_cover();
            LRESULT(0)
        }

        // Moveu, mudou de tamanho, minimizou ou maximizou: a ilha confere se está por cima dela.
        WM_EXITSIZEMOVE | WM_SIZE => {
            window::update_settings_cover();
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }

        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn select(filter_by: Option<&str>, options: Vec<SettingOption>) -> SettingDef {
        SettingDef {
            key: "field1".into(),
            title: "Campo".into(),
            description: String::new(),
            kind: SettingKind::Select { options, default: String::new(), placeholder: String::new(), filter_by: filter_by.map(String::from) },
        }
    }

    #[test]
    fn opcoes_pelo_campo_ao_lado() {
        let def = select(
            Some("db"),
            vec![
                SettingOption::new("", "Nenhum"),
                SettingOption::new("Status", "Status · status").scope("a").group("Tarefas"),
                SettingOption::new("Tags", "Tags · multisseleção").scope("b").group("Cards"),
            ],
        );
        let values = |d: &SettingDef| match &d.kind {
            SettingKind::Select { options, .. } => options.iter().map(|o| o.value.clone()).collect::<Vec<_>>(),
            _ => Vec::new(),
        };
        assert_eq!(values(&scoped(&def, &json!({ "db": "a" }))), ["", "Status"]);
        assert_eq!(values(&scoped(&def, &json!({ "db": "" }))), ["", "Status", "Tags"]);
        // Sem filter_by: nada muda.
        assert_eq!(values(&scoped(&select(None, vec![SettingOption::new("x", "X").scope("z")]), &json!({}))), ["x"]);
        // No título da lista: o nome sem o tipo.
        let item = with_labels(&json!({ "db": "a", "field1": "Status" }), std::slice::from_ref(&def));
        assert_eq!(item["field1"], "Status");
    }

    #[test]
    fn modelo_sem_partes_vazias() {
        let t = "{field1} = {value1} · {field2} = {value2}";
        assert_eq!(fill_template(t, &json!({ "field1": "Status", "value1": "Feito", "field2": "" })), "Status = Feito");
        assert_eq!(fill_template(t, &json!({})), "");
        assert_eq!(fill_template("db", &json!({ "db": "Cards" })), "Cards");
        assert_eq!(fill_template("{property} = {value}", &json!({ "property": "A" })), "A = ");
    }

    #[test]
    fn menu_com_grupos() {
        let options = vec![
            SettingOption::new("1", "To-dos").detail("Casa"),
            SettingOption::new("2", "Cards").group("Projeto A"),
            SettingOption::new("3", "Ideias").group("Projeto A"),
            SettingOption::new("4", "Cards").group("Projeto B"),
        ];
        let (flat, groups) = menu_layout(&options);
        assert_eq!(flat, [0]);
        assert_eq!(groups, [("Projeto A".to_string(), vec![1, 2]), ("Projeto B".to_string(), vec![3])]);
        assert_eq!(options[0].full_label(), "To-dos · Casa");
        let (flat, groups) = menu_layout(&options[..3]);
        assert_eq!((flat, groups.len()), (vec![0, 1, 2], 0));
    }
}
