//! Paleta de comandos.
//!
//! Desce do topo no lugar da ilha (mesmo preto, cantos de baixo arredondados e orelhas).
//! Uma busca só junta:
//! - comandos da ilha e atalhos para cada opção das configurações;
//! - comandos dos plugins (mídia, scripts, favoritos, Claude...);
//! - apps instalados (a pasta `shell:AppsFolder`, a mesma do menu Iniciar), com ícone;
//! - páginas das Configurações do Windows e ações do sistema (bloquear, desligar...);
//! - calculadora, abrir caminho/URL e pesquisar na web.
//!
//! A ordem usa busca aproximada (iniciais, subsequência, sem acentos) e o histórico de uso.
//! A janela é criada ao abrir e destruída ao fechar (a memória volta).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use windows::core::{w, Interface, Result, HSTRING, PCWSTR};
use windows::UI::Color;
use windows::UI::Composition::{
    AnimationIterationBehavior, CompositionDrawingSurface, CompositionObject, CompositionRoundedRectangleGeometry,
    CompositionStretch, Compositor, ContainerVisual, SpriteVisual,
};
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Direct2D::{ID2D1DeviceContext, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC};
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Gdi::{
    DeleteObject, GetDIBits, GetObjectW, BITMAP, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
    HBITMAP, HGDIOBJ, GetDC, ReleaseDC,
};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Shutdown::{ExitWindowsEx, LockWorkStation, EWX_LOGOFF, SHUTDOWN_REASON};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::{
    BHID_EnumItems, IEnumShellItems, IShellItem, IShellItemImageFactory, SHCreateItemFromParsingName,
    SHEmptyRecycleBinW, ShellExecuteW, SHERB_NOCONFIRMATION, SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING,
    SIIGBF_ICONONLY, SIIGBF_BIGGERSIZEOK,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_numerics::{Vector2, Vector3};

use crate::compositor::{animation_factor, create_window_target, spring_to, stop, tween_to, Spring, Value};
use crate::render::{rect, rgba, Graphics};
use crate::textedit::{self, Key, TextEdit};
use crate::theme::{self, Gradient, Rgba};
use crate::window;

// --- Medidas (DIPs) -------------------------------------------------------------------------

const W: f32 = 640.0;
const INPUT_H: f32 = 58.0;
const ROW_H: f32 = 50.0;
const LIST_PAD: f32 = 6.0;
const FOOTER_H: f32 = 34.0;
const MAX_ROWS: usize = 8;
/// Painel da imagem do item selecionado (abaixo da lista).
const PREVIEW_H: f32 = 200.0;
const RADIUS: f32 = 26.0;
const EAR: f32 = 12.0;
/// Folga em volta da forma (a mola passa um pouco do tamanho final).
const MARGIN: f32 = 10.0;
const INPUT_X: f32 = 54.0;
/// Espaço entre o chip do modo argumento e o texto.
const CHIP_GAP: f32 = 10.0;
const ROW_X: f32 = 10.0;

const SPRING_OPEN: Spring = Spring { response_s: 0.42, damping: 0.8 };
const SPRING_CLOSE: Spring = Spring { response_s: 0.26, damping: 1.0 };
const SPRING_SIZE: Spring = Spring { response_s: 0.36, damping: 0.86 };
const SPRING_HIGHLIGHT: Spring = Spring { response_s: 0.22, damping: 0.9 };

const TIMER_CLOSE: usize = 1;
const WM_PALETTE_ICON: u32 = WM_APP + 40;
const WM_PALETTE_APPS: u32 = WM_APP + 41;
/// Esc na paleta aberta pela ilha: volta para a ilha (fora do empréstimo do estado).
const WM_PALETTE_BACK: u32 = WM_APP + 42;

// --- Itens ----------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
enum Icon {
    Glyph(String),
    /// Ícone de um app de `shell:AppsFolder` (pelo nome de análise).
    App(String),
    /// Miniatura de uma imagem (caminho).
    Image(String),
    /// Amostra de cor (r, g, b, a).
    Color([u8; 4]),
}

#[derive(Clone, Debug)]
enum Act {
    Plugin { plugin: String, command: String },
    /// Comando de plugin com o texto digitado no modo argumento.
    PluginArg { plugin: String, command: String, text: String, choice: Option<String> },
    Core(&'static str),
    Settings(String),
    App(String),
    Open(String),
    Copy(String),
    System(&'static str),
}

#[derive(Clone, Debug)]
struct Item {
    /// Chave estável (histórico de uso).
    id: String,
    title: String,
    subtitle: String,
    /// Rótulo à direita ("App", "Comando", nome do plugin...).
    kind: String,
    icon: Icon,
    keywords: Vec<String>,
    act: Act,
    confirm: bool,
    /// Itens gerados pela própria busca (calculadora, URL, web) não entram no histórico.
    dynamic: bool,
    /// Marcado como importante pelo plugin (script/favorito fixado).
    pinned: bool,
    /// Recebe um texto: o Enter abre o modo argumento com este placeholder.
    input: Option<String>,
    /// Destinos do texto (valor, rótulo).
    choices: Vec<(String, String)>,
    /// Sublista (ex.: histórico da área de transferência).
    children: Vec<Item>,
    /// Imagem grande abaixo da lista quando selecionado.
    preview: Option<String>,
    /// Texto no painel de prévia (sem imagem).
    preview_text: Option<String>,
    /// Arquivo arrastável (caminho, nome da cópia).
    file: Option<(String, Option<String>)>,
}

/// Modo argumento: a paleta pede o texto de um comando ("Inserir TODO rápido").
#[derive(Clone, Debug)]
struct ArgMode {
    plugin: String,
    command: String,
    title: String,
    glyph: String,
    placeholder: String,
    choices: Vec<(String, String)>,
    /// Modo sublista: o texto filtra os itens do comando em vez de ser enviado.
    list: bool,
    /// Aberto direto pelo atalho do comando: o Esc fecha a paleta (não volta à busca).
    direct: bool,
    /// Id do item que abriu o modo (para pegar a sublista atualizada).
    source: String,
    /// Busca de antes, para o Esc voltar a ela.
    query: String,
}

/// "Copiar como…": as variações de um item da sublista, abertas com →.
#[derive(Clone, Debug)]
struct SubList {
    children: Vec<Item>,
    /// Sublista de onde veio (o Esc volta para ela, no mesmo item e com o mesmo filtro).
    prev_arg: ArgMode,
    prev_query: String,
    prev_selected: usize,
}

impl ArgMode {
    /// Linhas da lista no modo argumento: uma só, ou uma por destino.
    fn items(&self, text: &str) -> Vec<Item> {
        let text = text.trim();
        let make = |choice: Option<&(String, String)>| {
            let mut item = Item::new(
                format!("arg:{}:{}:{}", self.plugin, self.command, choice.map(|c| c.0.as_str()).unwrap_or("")),
                if text.is_empty() { self.title.clone() } else { text.to_string() },
                choice.map(|c| c.1.as_str()).unwrap_or(""),
                &self.glyph,
                Act::PluginArg {
                    plugin: self.plugin.clone(),
                    command: self.command.clone(),
                    text: text.to_string(),
                    choice: choice.map(|c| c.0.clone()),
                },
            );
            item.subtitle = match (text.is_empty(), choice) {
                (true, _) => "Digite o texto e pressione Enter".into(),
                (false, Some(c)) => format!("{} em {}", self.title, c.1),
                (false, None) => self.title.clone(),
            };
            item.dynamic = true;
            item
        };
        if self.choices.is_empty() {
            vec![make(None)]
        } else {
            self.choices.iter().map(|c| make(Some(c))).collect()
        }
    }
}

impl Item {
    fn new(id: impl Into<String>, title: impl Into<String>, kind: &str, glyph: &str, act: Act) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            subtitle: String::new(),
            kind: kind.into(),
            icon: Icon::Glyph(glyph.into()),
            keywords: Vec::new(),
            act,
            confirm: false,
            dynamic: false,
            pinned: false,
            input: None,
            choices: Vec::new(),
            children: Vec::new(),
            preview: None,
            preview_text: None,
            file: None,
        }
    }
    fn sub(mut self, s: impl Into<String>) -> Self {
        self.subtitle = s.into();
        self
    }
    fn kw(mut self, k: &[&str]) -> Self {
        self.keywords.extend(k.iter().map(|s| s.to_string()));
        self
    }
    fn confirm(mut self) -> Self {
        self.confirm = true;
        self
    }
}

/// Páginas das Configurações do Windows (`ms-settings:`), em português.
const WINDOWS_SETTINGS: &[(&str, &str, &str)] = &[
    ("Wi-Fi", "network-wifi", "rede internet wireless"),
    ("Rede e Internet", "network-status", "ethernet conexão"),
    ("VPN", "network-vpn", ""),
    ("Proxy", "network-proxy", ""),
    ("Bluetooth e dispositivos", "bluetooth", "fone mouse teclado parear"),
    ("Impressoras e scanners", "printers", "imprimir"),
    ("Mouse", "mousetouchpad", "touchpad cursor"),
    ("Som", "sound", "áudio volume microfone alto-falante"),
    ("Tela", "display", "monitor resolução escala brilho hdr"),
    ("Luz noturna", "nightlight", "tela azul"),
    ("Energia e bateria", "powersleep", "suspensão economia bateria"),
    ("Armazenamento", "storagesense", "disco espaço limpeza"),
    ("Notificações", "notifications", "não perturbe foco"),
    ("Área de transferência", "clipboard", "copiar colar histórico"),
    ("Multitarefa", "multitasking", "snap janelas alt tab"),
    ("Sobre o sistema", "about", "pc nome especificações versão"),
    ("Personalização", "personalization", "aparência"),
    ("Plano de fundo", "personalization-background", "papel de parede wallpaper"),
    ("Cores", "colors", "tema escuro claro destaque"),
    ("Temas", "themes", ""),
    ("Tela de bloqueio", "lockscreen", ""),
    ("Iniciar", "personalization-start", "menu iniciar"),
    ("Barra de tarefas", "taskbar", ""),
    ("Fontes", "fonts", ""),
    ("Aplicativos instalados", "appsfeatures", "programas desinstalar remover"),
    ("Aplicativos padrão", "defaultapps", "navegador padrão abrir com"),
    ("Aplicativos de inicialização", "startupapps", "iniciar com o windows startup"),
    ("Contas", "yourinfo", "usuário perfil"),
    ("Opções de entrada", "signinoptions", "senha pin windows hello"),
    ("Data e hora", "dateandtime", "relógio fuso horário"),
    ("Idioma e região", "regionlanguage", "teclado idioma"),
    ("Digitação", "typing", "teclado corretor"),
    ("Jogos", "gaming-gamebar", "xbox game bar"),
    ("Modo de jogo", "gaming-gamemode", ""),
    ("Acessibilidade", "easeofaccess", "lupa contraste narrador"),
    ("Privacidade e segurança", "privacy", "permissões"),
    ("Câmera (privacidade)", "privacy-webcam", "webcam"),
    ("Microfone (privacidade)", "privacy-microphone", ""),
    ("Localização", "privacy-location", "gps"),
    ("Segurança do Windows", "windowsdefender", "antivírus defender firewall"),
    ("Windows Update", "windowsupdate", "atualizar atualizações"),
    ("Recuperação", "recovery", "restaurar redefinir"),
    ("Ativação", "activation", "licença chave"),
    ("Para desenvolvedores", "developers", "modo desenvolvedor"),
    ("Projetar para esta tela", "project", "miracast"),
    ("Hotspot móvel", "network-mobilehotspot", "compartilhar internet"),
    ("Modo avião", "network-airplanemode", ""),
    ("Foco", "focus", "concentração"),
];

fn core_items() -> Vec<Item> {
    let mut items = vec![
        Item::new("core:toggle", "Abrir ou fechar a ilha", "Ilha", "E7C4", Act::Core("toggle")).kw(&["mostrar", "esconder", "island"]),
        Item::new("core:settings", "Configurações da ilha", "Ilha", "E713", Act::Settings(String::new())).kw(&["opções", "preferências", "settings"]),
        Item::new("core:plugins", "Gerenciar plugins", "Ilha", "EA86", Act::Settings("plugins".into())).kw(&["extensões", "instalar", "remover", "desinstalar"]),
        Item::new("core:install", "Instalar plugin…", "Ilha", "E710", Act::Core("install")).kw(&["extensão", "adicionar"]),
        Item::new("core:restart-plugins", "Reiniciar plugins", "Ilha", "E72C", Act::Core("restart-plugins")).kw(&["recarregar", "reload"]),
        Item::new("core:pin", "Fixar ou soltar a ilha (sempre visível)", "Ilha", "E718", Act::Core("pin")).kw(&["fixar", "soltar", "pin", "sempre visível", "travar"]),
        Item::new("core:autostart", "Iniciar com o Windows: ligar ou desligar", "Ilha", "E7E8", Act::Core("autostart")).kw(&["startup", "inicialização"]),
        Item::new("core:quit", "Sair da Dynamic Island", "Ilha", "E8BB", Act::Core("quit")).kw(&["fechar", "encerrar", "quit"]).confirm(),
    ];
    for (page, title, keywords) in crate::settings::search_entries() {
        let id = format!("core:settings:{page}");
        let mut item = Item::new(id, format!("Configurações › {title}"), "Ilha", "E713", Act::Settings(page.clone()));
        item.keywords = keywords;
        items.push(item);
    }
    items
}

fn system_items() -> Vec<Item> {
    let mut items = vec![
        Item::new("sys:lock", "Bloquear o computador", "Sistema", "E72E", Act::System("lock")).kw(&["lock", "travar"]),
        Item::new("sys:sleep", "Suspender", "Sistema", "E708", Act::System("sleep")).kw(&["sleep", "dormir", "repouso"]).confirm(),
        Item::new("sys:shutdown", "Desligar o computador", "Sistema", "E7E8", Act::System("shutdown")).kw(&["shutdown", "power off"]).confirm(),
        Item::new("sys:restart", "Reiniciar o computador", "Sistema", "E777", Act::System("restart")).kw(&["reboot", "restart"]).confirm(),
        Item::new("sys:logoff", "Sair da conta", "Sistema", "F3B1", Act::System("logoff")).kw(&["logoff", "sign out", "desconectar"]).confirm(),
        Item::new("sys:recycle", "Esvaziar a Lixeira", "Sistema", "E74D", Act::System("recycle")).kw(&["lixo", "recycle bin"]).confirm(),
        Item::new("sys:taskmgr", "Gerenciador de Tarefas", "Sistema", "E9D9", Act::Open("taskmgr.exe".into())).kw(&["processos", "task manager"]),
        Item::new("sys:explorer", "Explorador de Arquivos", "Sistema", "EC50", Act::Open("explorer.exe".into())).kw(&["pastas", "arquivos"]),
        Item::new("sys:terminal", "Terminal", "Sistema", "E756", Act::Open("wt.exe".into())).kw(&["cmd", "powershell", "console"]),
        Item::new("sys:snip", "Capturar tela", "Sistema", "F7ED", Act::Open("ms-screenclip:".into())).kw(&["print", "screenshot", "recorte"]),
        Item::new("sys:control", "Painel de Controle", "Sistema", "E713", Act::Open("control.exe".into())).kw(&["control panel"]),
        Item::new("sys:winsettings", "Configurações do Windows", "Sistema", "E713", Act::Open("ms-settings:".into())).kw(&["settings"]),
    ];
    for (title, page, keywords) in WINDOWS_SETTINGS {
        let mut item = Item::new(format!("ms:{page}"), *title, "Config. do Windows", "E713", Act::Open(format!("ms-settings:{page}")));
        item.keywords = keywords.split_whitespace().map(String::from).collect();
        items.push(item);
    }
    items
}

// --- Busca ----------------------------------------------------------------------------------

/// Minúsculas e sem acentos.
fn fold(s: &str) -> String {
    s.chars()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            'á' | 'à' | 'â' | 'ã' | 'ä' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'í' | 'ì' | 'î' | 'ï' => 'i',
            'ó' | 'ò' | 'ô' | 'õ' | 'ö' => 'o',
            'ú' | 'ù' | 'û' | 'ü' => 'u',
            'ç' => 'c',
            'ñ' => 'n',
            c => c,
        })
        .collect()
}

/// Pontua `token` em `text` (já normalizados): substring > iniciais > subsequência
/// (esta só com `loose`, e com as letras próximas umas das outras).
fn score_token(token: &str, text: &str, loose: bool) -> Option<i32> {
    if token.is_empty() {
        return Some(0);
    }
    if let Some(pos) = text.find(token) {
        let word_start = pos == 0 || !text[..pos].chars().next_back().is_some_and(char::is_alphanumeric);
        let mut score = 1000 - (pos as i32).min(200) * 2;
        if pos == 0 {
            score += 600;
        } else if word_start {
            score += 350;
        }
        if text.len() == token.len() {
            score += 300;
        }
        return Some(score);
    }
    // Iniciais das palavras ("cdi" → "configurações da ilha").
    let initials: String = text
        .split(|c: char| !c.is_alphanumeric())
        .filter_map(|w| w.chars().next())
        .collect();
    if token.len() >= 2 && initials.starts_with(token) {
        return Some(700);
    }
    if !loose || token.chars().count() < 2 {
        return None;
    }
    // Subsequência "por partes": cada letra vem logo depois da anterior ou começa uma
    // palavra ("vsc" → Visual Studio Code; "spoti" não casa com "dispositivos").
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let word_start = |k: usize| k == 0 || !chars[k - 1].1.is_alphanumeric();
    let mut k = 0usize;
    let mut score = 0;
    let mut prev: Option<usize> = None;
    for t in token.chars() {
        let found = (k..chars.len()).find(|&m| {
            chars[m].1 == t && (prev.is_some_and(|p| m == p + 1) || word_start(m))
        })?;
        score += if prev.is_some_and(|p| found == p + 1) { 20 } else { 30 };
        prev = Some(found);
        k = found + 1;
    }
    Some(200 + score - (text.len() as i32 / 4))
}

fn score_item(tokens: &[String], item: &Item, folded: &(String, String, String)) -> Option<i32> {
    let (title, keywords, subtitle) = folded;
    let mut total = 0;
    for token in tokens {
        let best = [
            score_token(token, title, true).map(|s| s + 100),
            score_token(token, keywords, false).map(|s| s * 7 / 10),
            score_token(token, subtitle, false).map(|s| s / 2),
        ]
        .into_iter()
        .flatten()
        .max()?;
        total += best;
    }
    // Apps e comandos de plugins um pouco à frente de páginas de configuração.
    total += match item.act {
        Act::App(_) => 40,
        Act::Plugin { .. } => 60,
        _ => 0,
    };
    Some(total)
}

// --- Calculadora ----------------------------------------------------------------------------

struct Calc<'a> {
    s: &'a [u8],
    i: usize,
}

impl Calc<'_> {
    fn ws(&mut self) {
        while self.i < self.s.len() && self.s[self.i] == b' ' {
            self.i += 1;
        }
    }
    fn peek(&mut self) -> Option<u8> {
        self.ws();
        self.s.get(self.i).copied()
    }
    fn expr(&mut self) -> Option<f64> {
        let mut v = self.term()?;
        while let Some(op) = self.peek() {
            match op {
                b'+' => {
                    self.i += 1;
                    v += self.term()?;
                }
                b'-' => {
                    self.i += 1;
                    v -= self.term()?;
                }
                _ => break,
            }
        }
        Some(v)
    }
    fn term(&mut self) -> Option<f64> {
        let mut v = self.power()?;
        while let Some(op) = self.peek() {
            match op {
                b'*' | b'x' => {
                    self.i += 1;
                    v *= self.power()?;
                }
                b'/' => {
                    self.i += 1;
                    v /= self.power()?;
                }
                b'%' => {
                    self.i += 1;
                    v %= self.power()?;
                }
                _ => break,
            }
        }
        Some(v)
    }
    fn power(&mut self) -> Option<f64> {
        let base = self.unary()?;
        if self.peek() == Some(b'^') {
            self.i += 1;
            let exp = self.power()?;
            return Some(base.powf(exp));
        }
        Some(base)
    }
    fn unary(&mut self) -> Option<f64> {
        match self.peek()? {
            b'-' => {
                self.i += 1;
                Some(-self.unary()?)
            }
            b'+' => {
                self.i += 1;
                self.unary()
            }
            b'(' => {
                self.i += 1;
                let v = self.expr()?;
                (self.peek() == Some(b')')).then(|| self.i += 1)?;
                Some(v)
            }
            _ => self.number(),
        }
    }
    fn number(&mut self) -> Option<f64> {
        self.ws();
        let start = self.i;
        while self.i < self.s.len() && (self.s[self.i].is_ascii_digit() || self.s[self.i] == b'.') {
            self.i += 1;
        }
        std::str::from_utf8(&self.s[start..self.i]).ok()?.parse().ok()
    }
}

/// "2+2", "(3,5 * 2) / 7", "2^10". Só aceita se tiver um operador.
fn calculate(query: &str) -> Option<String> {
    let q = query.trim().trim_start_matches('=').replace(',', ".").replace('×', "*").replace('÷', "/");
    let q = q.to_ascii_lowercase();
    if !q.chars().any(|c| c.is_ascii_digit()) || !q.chars().any(|c| "+-*/%^x".contains(c)) {
        return None;
    }
    if !q.chars().all(|c| c.is_ascii_digit() || " .+-*/%^()x".contains(c)) {
        return None;
    }
    let mut calc = Calc { s: q.as_bytes(), i: 0 };
    let v = calc.expr()?;
    calc.ws();
    if calc.i != q.len() || !v.is_finite() {
        return None;
    }
    let mut text = format!("{:.10}", v);
    if text.contains('.') {
        text = text.trim_end_matches('0').trim_end_matches('.').to_string();
    }
    Some(text.replace('.', ","))
}

fn expand_env(s: &str) -> String {
    let s = if let Some(rest) = s.strip_prefix('~') {
        format!("{}{}", std::env::var("USERPROFILE").unwrap_or_default(), rest)
    } else {
        s.to_string()
    };
    if !s.contains('%') {
        return s;
    }
    let wide = HSTRING::from(s.as_str());
    let mut buf = vec![0u16; 2048];
    let n = unsafe { ExpandEnvironmentStringsW(&wide, Some(&mut buf)) } as usize;
    if n == 0 || n > buf.len() {
        return s;
    }
    String::from_utf16_lossy(&buf[..n.saturating_sub(1)])
}

fn looks_like_url(q: &str) -> Option<String> {
    let q = q.trim();
    if q.contains(' ') || q.len() < 4 {
        return None;
    }
    if q.starts_with("http://") || q.starts_with("https://") {
        return Some(q.to_string());
    }
    let host = q.split('/').next().unwrap_or(q);
    let tld = host.rsplit('.').next().unwrap_or("");
    let valid = host.contains('.')
        && !host.starts_with('.')
        && host.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == ':')
        && tld.len() >= 2
        && tld.chars().all(|c| c.is_ascii_alphabetic());
    valid.then(|| format!("https://{q}"))
}

fn url_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn dynamic_items(query: &str) -> (Vec<Item>, Vec<Item>) {
    let q = query.trim();
    let mut top = Vec::new();
    let mut bottom = Vec::new();
    if q.is_empty() {
        return (top, bottom);
    }
    if let Some(result) = calculate(q) {
        let mut item = Item::new("calc", format!("= {result}"), "Calculadora", "E8EF", Act::Copy(result.clone()))
            .sub("Enter copia o resultado");
        item.dynamic = true;
        top.push(item);
    }
    let path = expand_env(q.trim_matches('"'));
    let is_path = path.len() >= 3
        && (path.as_bytes()[1] == b':' && path.as_bytes().get(2).is_some_and(|c| *c == b'\\' || *c == b'/')
            || path.starts_with("\\\\"));
    if is_path && std::path::Path::new(&path).exists() {
        let folder = std::path::Path::new(&path).is_dir();
        let mut item = Item::new(
            "path",
            format!("Abrir {}", path),
            if folder { "Pasta" } else { "Arquivo" },
            if folder { "E8B7" } else { "E8A5" },
            Act::Open(path.clone()),
        );
        item.dynamic = true;
        top.push(item);
    }
    if let Some(url) = looks_like_url(q) {
        let mut item = Item::new("url", format!("Abrir {q}"), "Navegador", "E774", Act::Open(url)).sub("No navegador padrão");
        item.dynamic = true;
        top.push(item);
    }
    let mut web = Item::new(
        "web",
        format!("Pesquisar na web: {q}"),
        "Web",
        "F6FA",
        Act::Open(format!("https://www.google.com/search?q={}", url_encode(q))),
    );
    web.dynamic = true;
    bottom.push(web);
    (top, bottom)
}

// --- Histórico de uso -----------------------------------------------------------------------

fn now_s() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn mru_path() -> PathBuf {
    crate::config::Config::data_dir().join("palette.json")
}

fn load_mru() -> HashMap<String, (u32, u64)> {
    std::fs::read_to_string(mru_path())
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn save_mru(mru: &HashMap<String, (u32, u64)>) {
    let mut entries: Vec<_> = mru.iter().collect();
    // Guarda só os 200 mais recentes.
    entries.sort_by_key(|(_, (_, t))| std::cmp::Reverse(*t));
    let kept: HashMap<_, _> = entries.into_iter().take(200).map(|(k, v)| (k.clone(), *v)).collect();
    if let Ok(text) = serde_json::to_string(&kept) {
        let _ = std::fs::create_dir_all(crate::config::Config::data_dir());
        let _ = std::fs::write(mru_path(), text);
    }
}

fn mru_boost(entry: Option<&(u32, u64)>) -> i32 {
    let Some((count, last)) = entry else { return 0 };
    let age_h = now_s().saturating_sub(*last) as f32 / 3600.0;
    let recency = (300.0 / (1.0 + age_h / 24.0)) as i32;
    (*count).min(20) as i32 * 25 + recency
}

// --- Apps (shell:AppsFolder) e ícones -------------------------------------------------------

#[derive(Clone)]
struct App {
    name: String,
    parsing: String,
}

static APPS: OnceLock<Mutex<(Vec<App>, u64)>> = OnceLock::new();
type IconCache = HashMap<String, Option<(Vec<u8>, u32)>>;
static ICONS: OnceLock<Mutex<IconCache>> = OnceLock::new();
static ICON_TX: OnceLock<Mutex<Option<mpsc::Sender<(String, u32)>>>> = OnceLock::new();

fn apps() -> Vec<App> {
    APPS.get_or_init(Default::default).lock().map(|a| a.0.clone()).unwrap_or_default()
}

/// Relê a lista de apps numa thread (no máximo a cada 2 min).
fn refresh_apps(notify: HWND) {
    let cell = APPS.get_or_init(Default::default);
    {
        let Ok(mut guard) = cell.lock() else { return };
        if now_s().saturating_sub(guard.1) < 120 && !guard.0.is_empty() {
            return;
        }
        guard.1 = now_s();
    }
    let notify = notify.0 as isize;
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let list = enumerate_apps().unwrap_or_default();
        if let Ok(mut guard) = cell.lock() {
            guard.0 = list;
        }
        let _ = PostMessageW(Some(HWND(notify as *mut _)), WM_PALETTE_APPS, WPARAM(0), LPARAM(0));
    });
}

unsafe fn enumerate_apps() -> Result<Vec<App>> {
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
        let name = item.GetDisplayName(SIGDN_NORMALDISPLAY).ok().map(|p| {
            let s = p.to_string().unwrap_or_default();
            windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as _));
            s
        });
        let parsing = item.GetDisplayName(SIGDN_PARENTRELATIVEPARSING).ok().map(|p| {
            let s = p.to_string().unwrap_or_default();
            windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as _));
            s
        });
        let (Some(name), Some(parsing)) = (name, parsing) else { continue };
        let lower = name.to_lowercase();
        // Desinstaladores, leia-me e links de site poluem a busca.
        if lower.contains("uninstall") || lower.contains("desinstalar") || lower.contains("readme")
            || parsing.to_lowercase().ends_with(".url") || parsing.to_lowercase().ends_with(".chm")
            || parsing.to_lowercase().ends_with(".txt") || parsing.to_lowercase().ends_with(".html")
        {
            continue;
        }
        out.push(App { name, parsing });
    }
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    out.dedup_by(|a, b| a.name == b.name && a.parsing == b.parsing);
    Ok(out)
}

/// Pede o ícone de um app (carregado numa thread; avisa a paleta quando chegar).
/// `None` = ainda carregando (ou o app não tem ícone).
fn request_icon(parsing: &str, px: u32, notify: HWND) -> Option<(Vec<u8>, u32)> {
    let cache = ICONS.get_or_init(Default::default);
    {
        let mut guard = cache.lock().ok()?;
        if let Some(entry) = guard.get(parsing) {
            return entry.clone();
        }
        // Pendente até a thread responder.
        guard.insert(parsing.to_string(), None);
    }
    let mut tx_guard = ICON_TX.get_or_init(Default::default).lock().ok()?;
    if tx_guard.is_none() {
        let (tx, rx) = mpsc::channel::<(String, u32)>();
        let notify = notify.0 as isize;
        std::thread::spawn(move || unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            for (parsing, px) in rx {
                let icon = load_icon(&parsing, px);
                if let Ok(mut guard) = ICONS.get_or_init(Default::default).lock() {
                    guard.insert(parsing, icon);
                }
                let _ = PostMessageW(Some(HWND(notify as *mut _)), WM_PALETTE_ICON, WPARAM(0), LPARAM(0));
            }
        });
        *tx_guard = Some(tx);
    }
    let _ = tx_guard.as_ref()?.send((parsing.to_string(), px));
    None
}

/// Deixa os pixels BGRA de um ícone do shell prontos para o D2D (alfa pré-multiplicado).
/// O shell costuma devolver alfa "direto" (cor cheia mesmo onde o pixel é quase
/// transparente): desenhado como pré-multiplicado, isso vira franjas claras e saturadas nas
/// bordas. Se algum canal passa do alfa, a imagem não está pré-multiplicada e é convertida.
/// Sem alfa nenhum (ícones antigos), fica opaca.
fn premultiply(pixels: &mut [u8]) {
    if pixels.chunks_exact(4).all(|p| p[3] == 0) {
        for p in pixels.chunks_exact_mut(4) {
            p[3] = 255;
        }
        return;
    }
    let straight = pixels.chunks_exact(4).any(|p| p[0] > p[3] || p[1] > p[3] || p[2] > p[3]);
    if straight {
        for p in pixels.chunks_exact_mut(4) {
            let a = p[3] as u32;
            for c in &mut p[..3] {
                *c = ((*c as u32 * a + 127) / 255) as u8;
            }
        }
    }
}

/// Pixels BGRA pré-multiplicados do ícone (`px`×`px`).
unsafe fn load_icon(parsing: &str, px: u32) -> Option<(Vec<u8>, u32)> {
    let path = HSTRING::from(format!("shell:AppsFolder\\{parsing}"));
    let item: IShellItemImageFactory = SHCreateItemFromParsingName(&path, None).ok()?;
    let bitmap: HBITMAP = item.GetImage(SIZE { cx: px as i32, cy: px as i32 }, SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK).ok()?;
    let result = (|| {
        let mut info = BITMAP::default();
        if GetObjectW(HGDIOBJ(bitmap.0), std::mem::size_of::<BITMAP>() as i32, Some(&mut info as *mut _ as _)) == 0 {
            return None;
        }
        let (w, h) = (info.bmWidth.max(1) as u32, info.bmHeight.unsigned_abs().max(1));
        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut pixels = vec![0u8; (w * h * 4) as usize];
        let dc = GetDC(None);
        let lines = GetDIBits(dc, bitmap, 0, h, Some(pixels.as_mut_ptr() as _), &mut bmi, DIB_RGB_COLORS);
        ReleaseDC(None, dc);
        if lines == 0 || w != h {
            return None;
        }
        premultiply(&mut pixels);
        Some((pixels, w))
    })();
    let _ = DeleteObject(HGDIOBJ(bitmap.0));
    result
}

// --- Estado ---------------------------------------------------------------------------------

struct Fonts {
    input: IDWriteTextFormat,
    title: IDWriteTextFormat,
    subtitle: IDWriteTextFormat,
    kind: IDWriteTextFormat,
    icon: IDWriteTextFormat,
    search_icon: IDWriteTextFormat,
    chip_icon: IDWriteTextFormat,
    footer: IDWriteTextFormat,
    /// Texto do painel de prévia (quebra linhas).
    body: IDWriteTextFormat,
}

struct Palette {
    hwnd: HWND,
    c: Compositor,
    g: Graphics,
    _target: DesktopWindowTarget,
    scale: f32,
    fonts: Fonts,
    root: ContainerVisual,
    body_geo: CompositionRoundedRectangleGeometry,
    /// Contorno (o corpo inflado pela espessura, atrás dele) e a espessura em px.
    border_geo: CompositionRoundedRectangleGeometry,
    border_px: f32,
    /// Gradiente vertical do fundo: a ponta de baixo acompanha a altura.
    gradient: Option<windows::UI::Composition::CompositionLinearGradientBrush>,
    /// Mantém as orelhas vivas junto com a paleta.
    _ears: [SpriteVisual; 2],
    content: SpriteVisual,
    surface: CompositionDrawingSurface,
    highlight: SpriteVisual,
    caret: SpriteVisual,
    edit: TextEdit,
    items: Vec<Item>,
    folded: Vec<(String, String, String)>,
    results: Vec<Item>,
    selected: usize,
    top: usize,
    confirm: Option<String>,
    mru: HashMap<String, (u32, u64)>,
    input_scroll: f32,
    /// Modo argumento (comando que recebe texto).
    arg: Option<ArgMode>,
    closing: bool,
    height: f32,
    last_mouse: (i32, i32),
    /// Variações abertas ("Copiar como…").
    sub: Option<SubList>,
}

thread_local! {
    static PALETTE: RefCell<Option<Palette>> = const { RefCell::new(None) };
    static HWND_CELL: Cell<Option<HWND>> = const { Cell::new(None) };
    static CLASS: Cell<bool> = const { Cell::new(false) };
    static PENDING_QUERY: RefCell<Option<String>> = const { RefCell::new(None) };
    /// Comando a abrir (sublista/texto) assim que a paleta for criada.
    static PENDING_COMMAND: RefCell<Option<String>> = const { RefCell::new(None) };
    /// Imagens decodificadas (miniaturas e prévias), por caminho e tamanho em px.
    static IMAGES: RefCell<HashMap<(String, u32), Option<windows::Win32::Graphics::Imaging::IWICBitmap>>> =
        RefCell::new(HashMap::new());
    /// Aberta pela lupa da ilha expandida: o Esc volta para ela em vez de fechar tudo.
    static FROM_ISLAND: Cell<bool> = const { Cell::new(false) };
    /// Janela que estava na frente antes da paleta (para onde o foco volta no fim).
    static PREV_FOREGROUND: Cell<isize> = const { Cell::new(0) };
    /// Arrastando um arquivo: a paleta (escondida) só fecha quando o arrasto termina.
    static DRAGGING: Cell<bool> = const { Cell::new(false) };
}

/// Testes automatizados: mostra sem ativar (não rouba o foco de quem usa o PC).
fn test_noactivate() -> bool {
    std::env::var_os("ISLAND_TEST_NOACTIVATE").is_some()
}

fn with_palette<R>(f: impl FnOnce(&mut Palette) -> R) -> Option<R> {
    PALETTE.with(|cell| cell.try_borrow_mut().ok()?.as_mut().map(f))
}

// --- API ------------------------------------------------------------------------------------

pub fn open() {
    open_with(None);
}

/// Abre pela ilha expandida (lupa): Esc com a busca vazia volta para a ilha.
pub fn open_from_island() {
    open_with(None);
    FROM_ISLAND.with(|f| f.set(true));
}

/// Janela de fora deste processo que está na frente (0 = nenhuma).
fn foreign_foreground() -> isize {
    unsafe {
        let fg = GetForegroundWindow();
        let mut pid = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut pid));
        if fg.0.is_null() || pid == std::process::id() {
            0
        } else {
            fg.0 as isize
        }
    }
}

/// Abre já com uma busca (`--palette=consulta`).
pub fn open_with(query: Option<&str>) {
    FROM_ISLAND.with(|f| f.set(false));
    if HWND_CELL.with(Cell::get).is_none() {
        PREV_FOREGROUND.with(|p| p.set(foreign_foreground()));
    }
    if let Some(query) = query {
        PENDING_QUERY.with(|q| *q.borrow_mut() = Some(query.to_string()));
    }
    if let Some(hwnd) = HWND_CELL.with(Cell::get) {
        if let Some(query) = PENDING_QUERY.with(|q| q.borrow_mut().take()) {
            with_palette(|p| {
                p.edit.set(&query);
                p.search();
            });
        }
        // Já aberta (ou fechando): volta e traz o foco.
        with_palette(|p| p.reopen());
        unsafe {
            let _ = SetForegroundWindow(hwnd);
        }
        return;
    }
    window::set_palette_open(true);
    if let Err(e) = create() {
        window::set_palette_open(false);
        eprintln!("não foi possível abrir a paleta: {e:?}");
    }
}

/// Abre a paleta já dentro do comando `command` do plugin (sublista ou texto), como pelo
/// atalho do comando; aberta nele, fecha. `false` se o comando não abre nada na paleta (o
/// chamador o executa direto).
pub fn open_command(plugin: &str, command: &str) -> bool {
    let id = format!("plugin:{plugin}:{command}");
    let Some(item) = plugin_items().into_iter().find(|i| i.id == id) else { return false };
    if item.children.is_empty() && item.input.is_none() {
        return false;
    }
    let already = with_palette(|p| !p.closing && p.arg.as_ref().is_some_and(|a| a.source == id)).unwrap_or(false);
    if already {
        with_palette(|p| p.begin_close());
        return true;
    }
    if HWND_CELL.with(Cell::get).is_some() {
        with_palette(|p| {
            p.arg = None;
            p.edit.clear();
            p.enter_arg(&item);
            if let Some(arg) = &mut p.arg {
                arg.direct = true;
                arg.query.clear();
            }
            p.redraw();
        });
        open_with(None);
    } else {
        PENDING_COMMAND.with(|c| *c.borrow_mut() = Some(id));
        open_with(None);
    }
    true
}

pub fn close() {
    if DRAGGING.with(Cell::get) {
        return;
    }
    if let Some(hwnd) = HWND_CELL.with(Cell::get) {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
}

pub fn toggle() {
    let open_now = with_palette(|p| !p.closing).unwrap_or(false);
    if open_now {
        with_palette(|p| p.begin_close());
    } else {
        open();
    }
}

/// Os comandos dos plugins mudaram (acontece a toda hora: o plugin do Claude, por exemplo,
/// atualiza os dele a cada mudança das sessões). Refaz a busca sem tirar o usuário do item
/// em que ele está.
pub fn refresh() {
    with_palette(|p| {
        p.items = gather_items();
        p.folded = fold_items(&p.items);
        p.research();
    });
}

fn plugin_items() -> Vec<Item> {
    let commands = window::with_host(|h| h.commands()).unwrap_or_default();
    commands
        .into_iter()
        .map(|(plugin, name, cmd)| {
            let mut item = Item::new(
                format!("plugin:{plugin}:{}", cmd.id),
                cmd.title,
                &name,
                if cmd.icon.is_empty() { "EA86" } else { &cmd.icon },
                Act::Plugin { plugin: plugin.clone(), command: cmd.id },
            );
            item.subtitle = cmd.subtitle;
            item.keywords = cmd.keywords;
            item.confirm = cmd.confirm;
            item.pinned = cmd.pinned;
            item.input = cmd.input;
            item.choices = cmd.choices.into_iter().map(|c| (c.value, c.label)).collect();
            item.children = cmd.children.into_iter().map(|child| child_item(&plugin, &name, child)).collect();
            item
        })
        .collect()
}

/// Item de sublista (ex.: entrada do histórico). Os filhos dele são as variações
/// ("Copiar como…"), abertas com → na paleta.
fn child_item(plugin: &str, name: &str, child: island_sdk::Command) -> Item {
    let plugin = plugin.to_string();
    let mut c = Item::new(
        format!("plugin:{plugin}:{}", child.id),
        child.title,
        &name,
        if child.icon.is_empty() { "EA86" } else { &child.icon },
        Act::Plugin { plugin: plugin.clone(), command: child.id },
    );
    c.subtitle = child.subtitle;
    c.keywords = child.keywords;
    c.confirm = child.confirm;
    if let Some(tag) = child.tag {
        c.kind = tag;
    }
    if let Some(rgba) = child.color.as_deref().and_then(parse_hex_color) {
        c.icon = Icon::Color(rgba);
    } else if let Some(image) = child.image {
        c.icon = Icon::Image(image);
    }
    c.preview = child.preview;
    c.preview_text = child.preview_text;
    c.file = child.file.filter(|f| std::path::Path::new(f).is_file()).map(|f| (f, child.file_name));
    // Itens de sublista mudam sempre: não entram no histórico de uso.
    c.dynamic = true;
    c.children = child.children.into_iter().map(|v| child_item(&plugin, name, v)).collect();
    c
}

fn plugin_page_items() -> Vec<Item> {
    window::with_host(|h| {
        h.slots
            .iter()
            .map(|s| {
                let mut item = Item::new(
                    format!("core:plugin:{}", s.id()),
                    format!("Plugins › {}", s.manifest.name),
                    "Ilha",
                    if s.manifest.icon.is_empty() { "EA86" } else { &s.manifest.icon },
                    Act::Settings(format!("plugin:{}", s.id())),
                );
                item.subtitle = s.manifest.description.clone();
                item.keywords = vec!["configurar".into(), "plugin".into(), s.id().to_string()];
                item
            })
            .collect()
    })
    .unwrap_or_default()
}

fn gather_items() -> Vec<Item> {
    let mut items = plugin_items();
    items.extend(core_items());
    items.extend(plugin_page_items());
    items.extend(system_items());
    for app in apps() {
        let mut item = Item::new(format!("app:{}", app.parsing), app.name.clone(), "App", "", Act::App(app.parsing.clone()));
        item.icon = Icon::App(app.parsing);
        items.push(item);
    }
    items
}

fn fold_items(items: &[Item]) -> Vec<(String, String, String)> {
    items.iter().map(|i| (fold(&i.title), fold(&i.keywords.join(" ")), fold(&i.subtitle))).collect()
}

// --- Janela ---------------------------------------------------------------------------------

fn window_size(scale: f32) -> (i32, i32) {
    let w = (W + 2.0 * EAR + 2.0 * MARGIN) * scale;
    let h = (INPUT_H + 2.0 * LIST_PAD + MAX_ROWS as f32 * ROW_H + PREVIEW_H + FOOTER_H + MARGIN) * scale;
    (w.ceil() as i32, h.ceil() as i32)
}

fn create() -> Result<()> {
    let (c, g) = window::graphics().ok_or_else(windows::core::Error::empty)?;
    let (cx, top, scale) = window::palette_anchor().unwrap_or((
        unsafe { GetSystemMetrics(SM_CXSCREEN) } / 2,
        0,
        1.0,
    ));
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = w!("DynamicIslandPalette");
        if !CLASS.with(Cell::get) {
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(wndproc),
                hInstance: instance.into(),
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                lpszClassName: class,
                ..Default::default()
            };
            if RegisterClassExW(&wc) == 0 {
                return Err(windows::core::Error::from_win32());
            }
            CLASS.with(|c| c.set(true));
        }
        let (w, h) = window_size(scale);
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP,
            class,
            w!("Paleta · Dynamic Island"),
            WS_POPUP,
            cx - w / 2,
            top,
            w,
            h,
            None,
            None,
            Some(instance.into()),
            None,
        )?;

        let target = create_window_target(&c, hwnd)?;
        let root = c.CreateContainerVisual()?;
        target.SetRoot(&root)?;
        let s = scale;
        let body_x = (EAR + MARGIN) * s;
        root.SetCenterPoint(Vector3 { X: w as f32 / 2.0, Y: 0.0, Z: 0.0 })?;

        // Corpo: retângulo arredondado subindo além do topo (os cantos de cima somem).
        let body = c.CreateShapeVisual()?;
        body.SetSize(Vector2 { X: w as f32, Y: h as f32 + RADIUS * s })?;
        body.SetOffset(Vector3 { X: 0.0, Y: -RADIUS * s, Z: 0.0 })?;
        let body_geo = c.CreateRoundedRectangleGeometry()?;
        body_geo.SetCornerRadius(Vector2 { X: RADIUS * s, Y: RADIUS * s })?;
        body_geo.SetOffset(Vector2 { X: body_x, Y: 0.0 })?;
        body_geo.SetSize(Vector2 { X: W * s, Y: (INPUT_H + FOOTER_H + RADIUS) * s })?;
        let alpha = window::config().map(|cfg| cfg.opacity.max(0.9)).unwrap_or(0.96);
        let t = theme::current();
        let (bg, bg_end) = (t.colors.background.times(alpha), t.colors.background_end.times(alpha));
        // Contorno: o corpo inflado pela espessura, por baixo dele (as orelhas desenham o arco).
        let border_px = (t.border_width * s).max(0.0);
        let border_geo = c.CreateRoundedRectangleGeometry()?;
        border_geo.SetCornerRadius(Vector2 { X: RADIUS * s + border_px, Y: RADIUS * s + border_px })?;
        border_geo.SetOffset(Vector2 { X: body_x - border_px, Y: 0.0 })?;
        border_geo.SetSize(Vector2 { X: W * s + 2.0 * border_px, Y: (INPUT_H + FOOTER_H + RADIUS) * s + border_px })?;
        if border_px > 0.0 {
            let border = c.CreateSpriteShapeWithGeometry(&border_geo)?;
            border.SetFillBrush(&c.CreateColorBrushWithColor(ui_color(t.colors.border))?)?;
            body.Shapes()?.Append(&border)?;
        }
        let shape = c.CreateSpriteShapeWithGeometry(&body_geo)?;
        let mut gradient = None;
        match t.gradient {
            Gradient::Solid => shape.SetFillBrush(&c.CreateColorBrushWithColor(ui_color(bg))?)?,
            kind => {
                // Pontas em px do corpo (que começa RADIUS acima da tela).
                let brush = c.CreateLinearGradientBrush()?;
                brush.SetMappingMode(windows::UI::Composition::CompositionMappingMode::Absolute)?;
                let stops = brush.ColorStops()?;
                stops.Append(&c.CreateColorGradientStopWithOffsetAndColor(0.0, ui_color(bg))?)?;
                stops.Append(&c.CreateColorGradientStopWithOffsetAndColor(1.0, ui_color(bg_end))?)?;
                if kind == Gradient::Horizontal {
                    brush.SetStartPoint(Vector2 { X: body_x, Y: 0.0 })?;
                    brush.SetEndPoint(Vector2 { X: body_x + W * s, Y: 0.0 })?;
                } else {
                    let top = if t.ears { EAR * s } else { 0.0 } + RADIUS * s;
                    brush.SetStartPoint(Vector2 { X: 0.0, Y: top })?;
                    brush.SetEndPoint(Vector2 { X: 0.0, Y: (INPUT_H + FOOTER_H + RADIUS) * s })?;
                    gradient = Some(brush.clone());
                }
                shape.SetFillBrush(&brush)?;
            }
        }
        body.Shapes()?.Append(&shape)?;
        root.Children()?.InsertAtTop(&body)?;

        // Orelhas (cada uma da cor do fundo onde encosta; a direita é a esquerda espelhada).
        let ear_px = (EAR * s).round();
        let ear_colors = if t.gradient == Gradient::Horizontal { [bg, bg_end] } else { [bg, bg] };
        let ears = [c.CreateSpriteVisual()?, c.CreateSpriteVisual()?];
        for (i, ear) in ears.iter().enumerate() {
            let ear_surface = g.surface(ear_px, ear_px)?;
            let color = d2d_of(ear_colors[i]);
            let stroke = (t.border_width > 0.0).then(|| (d2d_of(t.colors.border), t.border_width));
            g.draw(&ear_surface, s, |dc, _, _| {
                Graphics::fill_ear(dc, 0.0, 0.0, EAR, color)?;
                if let Some((color, width)) = stroke {
                    Graphics::stroke_ear(dc, 0.0, 0.0, EAR, width, color)?;
                }
                Ok(())
            })?;
            let ear_brush = c.CreateSurfaceBrushWithSurface(&ear_surface)?;
            ear_brush.SetStretch(CompositionStretch::Fill)?;
            ear.SetIsVisible(t.ears)?;
            ear.SetBrush(&ear_brush)?;
            ear.SetSize(Vector2 { X: ear_px, Y: ear_px })?;
            let x = if i == 0 { body_x - ear_px + 0.5 } else { body_x + W * s - 0.5 };
            ear.SetOffset(Vector3 { X: x, Y: 0.0, Z: 0.0 })?;
            if i == 1 {
                // Espelhada: a curva olha para o outro lado.
                ear.SetCenterPoint(Vector3 { X: ear_px / 2.0, Y: 0.0, Z: 0.0 })?;
                ear.SetScale(Vector3 { X: -1.0, Y: 1.0, Z: 1.0 })?;
            }
            root.Children()?.InsertAtTop(ear)?;
        }

        // Destaque do item selecionado (desliza com mola).
        let highlight = c.CreateSpriteVisual()?;
        highlight.SetBrush(&c.CreateColorBrushWithColor(ui_color(t.neutral(Rgba::new(255, 255, 255, 0x1C))))?)?;
        let hl_geo = c.CreateRoundedRectangleGeometry()?;
        hl_geo.SetCornerRadius(Vector2 { X: 12.0 * s, Y: 12.0 * s })?;
        hl_geo.SetSize(Vector2 { X: (W - 2.0 * ROW_X) * s, Y: ROW_H * s })?;
        highlight.SetClip(&c.CreateGeometricClipWithGeometry(&hl_geo)?)?;
        highlight.SetSize(Vector2 { X: (W - 2.0 * ROW_X) * s, Y: ROW_H * s })?;
        highlight.SetOpacity(0.0)?;
        root.Children()?.InsertAtTop(&highlight)?;

        // Conteúdo (texto e ícones) numa superfície só.
        let content = c.CreateSpriteVisual()?;
        let cw = W * s;
        let ch = h as f32 - MARGIN * s;
        let surface = g.surface(cw, ch)?;
        let brush = c.CreateSurfaceBrushWithSurface(&surface)?;
        content.SetBrush(&brush)?;
        content.SetSize(Vector2 { X: cw.ceil(), Y: ch.ceil() })?;
        content.SetOffset(Vector3 { X: body_x, Y: 0.0, Z: 0.0 })?;
        root.Children()?.InsertAtTop(&content)?;

        let caret = c.CreateSpriteVisual()?;
        caret.SetBrush(&c.CreateColorBrushWithColor(ui_color(t.neutral(Rgba::new(255, 255, 255, 0xF0))))?)?;
        caret.SetSize(Vector2 { X: (1.5 * s).max(1.0), Y: 22.0 * s })?;
        root.Children()?.InsertAtTop(&caret)?;

        let fonts = make_fonts(&g)?;
        let items = gather_items();
        let folded = fold_items(&items);
        let palette = Palette {
            hwnd,
            c: c.clone(),
            g,
            _target: target,
            scale,
            fonts,
            root,
            body_geo,
            border_geo,
            border_px,
            gradient,
            _ears: ears,
            content,
            surface,
            highlight,
            caret,
            edit: TextEdit::default(),
            items,
            folded,
            results: Vec::new(),
            selected: 0,
            top: 0,
            confirm: None,
            mru: load_mru(),
            input_scroll: 0.0,
            arg: None,
            closing: false,
            height: INPUT_H + FOOTER_H,
            last_mouse: (i32::MIN, i32::MIN),
            sub: None,
        };
        PALETTE.with(|cell| *cell.borrow_mut() = Some(palette));
        HWND_CELL.with(|cell| cell.set(Some(hwnd)));
        refresh_apps(hwnd);
        with_palette(|p| {
            if let Some(query) = PENDING_QUERY.with(|q| q.borrow_mut().take()) {
                p.edit.set(&query);
            }
            p.search();
            if let Some(id) = PENDING_COMMAND.with(|c| c.borrow_mut().take()) {
                if let Some(item) = p.items.iter().find(|i| i.id == id).cloned() {
                    p.enter_arg(&item);
                    if let Some(arg) = &mut p.arg {
                        arg.direct = true;
                    }
                    p.redraw();
                }
            }
            p.animate_open();
        });
        if test_noactivate() {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        } else {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            let _ = SetFocus(Some(hwnd));
        }
    }
    Ok(())
}

fn ui_color(c: Rgba) -> Color {
    Color { A: c.a, R: c.r, G: c.g, B: c.b }
}

fn d2d_of(c: Rgba) -> windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F {
    rgba(c.r, c.g, c.b, c.alpha())
}

/// O tema mudou: a paleta aberta fecha (na próxima vez ela já nasce com o tema novo).
pub fn refresh_theme() {
    close();
}

fn make_fonts(g: &Graphics) -> Result<Fonts> {
    let (display, text) = crate::scene::theme_fonts(g);
    let text = if g.has_font(&text) { text.as_str() } else { "Segoe UI" };
    let display = if g.has_font(&display) { display.as_str() } else { "Segoe UI" };
    let icons = if g.has_font("Segoe Fluent Icons") { "Segoe Fluent Icons" } else { "Segoe MDL2 Assets" };
    let (n, sb) = (DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD);
    let (lead, center, trail) = (DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_TRAILING);
    let fonts = Fonts {
        input: g.text_format(display, 18.0, n, lead)?,
        title: g.text_format(text, 14.0, sb, lead)?,
        subtitle: g.text_format(text, 12.0, n, lead)?,
        kind: g.text_format(text, 12.0, n, trail)?,
        icon: g.text_format(icons, 18.0, n, center)?,
        search_icon: g.text_format(icons, 18.0, n, center)?,
        chip_icon: g.text_format(icons, 14.0, n, center)?,
        footer: g.text_format(text, 11.5, n, lead)?,
        body: g.text_format(if g.has_font("Cascadia Mono") { "Cascadia Mono" } else { "Consolas" }, 12.5, n, lead)?,
    };
    unsafe {
        for f in [&fonts.input, &fonts.title, &fonts.subtitle, &fonts.kind, &fonts.footer] {
            f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        }
        for f in [&fonts.title, &fonts.subtitle] {
            let sign = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, delimiter: 0, delimiterCount: 0 };
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let ellipsis = dwrite.CreateEllipsisTrimmingSign(f)?;
            f.SetTrimming(&sign, &ellipsis)?;
        }
        fonts.icon.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        fonts.search_icon.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        fonts.chip_icon.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        fonts.body.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR)?;
        fonts.body.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP)?;
    }
    Ok(fonts)
}

fn teardown() {
    IMAGES.with(|m| m.borrow_mut().clear());
    let state = PALETTE.with(|cell| cell.try_borrow_mut().ok().and_then(|mut s| s.take()));
    HWND_CELL.with(|c| c.set(None));
    window::set_palette_open(false);
    FROM_ISLAND.with(|f| f.set(false));
    if let Some(state) = state {
        save_mru(&state.mru);
        let g = state.g.clone();
        drop(state);
        g.trim();
    }
    // Os ícones carregados ficam em cache só enquanto a paleta existe.
    if let Some(cache) = ICONS.get() {
        if let Ok(mut guard) = cache.lock() {
            guard.clear();
        }
    }
    if let Some(tx) = ICON_TX.get() {
        if let Ok(mut guard) = tx.lock() {
            *guard = None;
        }
    }
}

impl Palette {
    fn list_rows(&self) -> usize {
        self.results.len().min(MAX_ROWS)
    }

    fn target_height(&self) -> f32 {
        let rows = self.list_rows();
        let list = if rows > 0 { 2.0 * LIST_PAD + rows as f32 * ROW_H } else { 0.0 };
        // Reservado enquanto algum resultado tiver prévia: navegar não muda o tamanho.
        let preview = if self.results.iter().any(|i| i.preview.is_some() || i.preview_text.is_some()) { PREVIEW_H } else { 0.0 };
        INPUT_H + list + preview + FOOTER_H
    }

    /// Imagem do item selecionado, para o painel de prévia.
    fn preview_path(&self) -> Option<&str> {
        self.results.get(self.selected).and_then(|i| i.preview.as_deref())
    }

    fn search(&mut self) {
        if self.arg.as_ref().is_some_and(|a| a.list) {
            let arg = self.arg.as_ref().unwrap();
            let children = match &self.sub {
                Some(sub) => sub.children.clone(),
                None => self.items.iter().find(|i| i.id == arg.source).map(|i| i.children.clone()).unwrap_or_default(),
            };
            let tokens: Vec<String> = fold(self.edit.text.trim()).split_whitespace().map(String::from).collect();
            self.results = if tokens.is_empty() {
                children
            } else {
                let folded = fold_items(&children);
                let mut scored: Vec<(i32, usize)> = children
                    .iter()
                    .enumerate()
                    .filter_map(|(i, c)| score_item(&tokens, c, &folded[i]).map(|s| (s, i)))
                    .collect();
                scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
                scored.into_iter().map(|(_, i)| children[i].clone()).collect()
            };
            self.selected = 0;
            self.top = 0;
            self.confirm = None;
            self.redraw();
            self.animate_size();
            return;
        }
        if let Some(arg) = &self.arg {
            // Mantém o destino escolhido enquanto digita.
            let keep = if self.results.len() > 1 { self.selected.min(arg.choices.len().saturating_sub(1)) } else { 0 };
            self.results = arg.items(&self.edit.text);
            self.selected = keep.min(self.results.len().saturating_sub(1));
            self.top = 0;
            self.confirm = None;
            self.redraw();
            self.animate_size();
            return;
        }
        let query = self.edit.text.trim().to_string();
        let tokens: Vec<String> = fold(&query).split_whitespace().map(String::from).collect();
        let (top, bottom) = dynamic_items(&query);
        let mut scored: Vec<(i32, usize)> = Vec::new();
        if tokens.is_empty() {
            // Sem busca: os usados (recentes e frequentes primeiro), depois os fixados pelos
            // plugins, depois sugestões (comandos dos plugins e da ilha).
            for (i, item) in self.items.iter().enumerate() {
                let boost = mru_boost(self.mru.get(&item.id));
                let base = match (&item.act, boost > 0) {
                    (_, true) => 10_000 + boost,
                    (_, false) if item.pinned => 2_000,
                    (Act::Plugin { .. }, false) => 500,
                    (Act::Core(_) | Act::Settings(_), false) if item.id.matches(':').count() == 1 => 200,
                    _ => continue,
                };
                scored.push((base, i));
            }
        } else {
            for (i, item) in self.items.iter().enumerate() {
                if let Some(score) = score_item(&tokens, item, &self.folded[i]) {
                    // O uso pesa muito quando o texto casa bem (começo de palavra, trecho,
                    // iniciais) e pouco quando casa por letras soltas: quem você sempre abre
                    // sobe, sem que um acerto fraco passe na frente de um bom.
                    let per_token = score / tokens.len() as i32;
                    let boost = mru_boost(self.mru.get(&item.id));
                    let boost = if per_token >= 900 { boost * 2 } else { boost / 2 };
                    // Fixado só ajuda quando a busca casa com o nome (não só com a descrição):
                    // "vsc" não deve pôr um script que cita "VSCode" na frente do próprio app.
                    let in_title = tokens.iter().all(|t| score_token(t, &self.folded[i].0, true).is_some());
                    let pinned = if item.pinned && in_title { 250 } else { 0 };
                    scored.push((score + boost + pinned, i));
                }
            }
        }
        scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        let mut results: Vec<Item> = top;
        results.extend(scored.into_iter().take(60).map(|(_, i)| self.items[i].clone()));
        results.extend(bottom);
        self.results = results;
        self.selected = 0;
        self.top = 0;
        self.confirm = None;
        self.redraw();
        self.animate_size();
    }

    /// Refaz a busca (itens mudaram por fora, sem o usuário digitar) mantendo selecionado o
    /// mesmo item, onde quer que ele tenha ido parar, e a rolagem o mais parecida possível.
    fn research(&mut self) {
        let selected_id = self.results.get(self.selected).map(|i| i.id.clone());
        let (old_selected, old_top) = (self.selected, self.top);
        let confirm = self.confirm.clone();
        self.search();
        let n = self.results.len();
        if n == 0 || (old_selected == 0 && old_top == 0) {
            return;
        }
        let pos = selected_id
            .and_then(|id| self.results.iter().position(|i| i.id == id))
            .unwrap_or_else(|| old_selected.min(n - 1));
        let mut top = old_top.min(n.saturating_sub(MAX_ROWS));
        if pos < top {
            top = pos;
        } else if pos >= top + MAX_ROWS {
            top = pos + 1 - MAX_ROWS;
        }
        self.selected = pos;
        self.top = top;
        if self.results.get(pos).map(|i| &i.id) == confirm.as_ref() {
            self.confirm = confirm;
        }
        self.redraw();
    }

    fn move_selection(&mut self, delta: i32) {
        if self.results.is_empty() {
            return;
        }
        let n = self.results.len() as i32;
        self.selected = (self.selected as i32 + delta).rem_euclid(n) as usize;
        if self.selected < self.top {
            self.top = self.selected;
        } else if self.selected >= self.top + MAX_ROWS {
            self.top = self.selected + 1 - MAX_ROWS;
        }
        self.confirm = None;
        self.redraw();
    }

    fn scroll(&mut self, rows: i32) {
        let max_top = self.results.len().saturating_sub(MAX_ROWS) as i32;
        self.top = (self.top as i32 + rows).clamp(0, max_top) as usize;
        self.selected = self.selected.clamp(self.top, self.top + MAX_ROWS - 1).min(self.results.len().saturating_sub(1));
        self.redraw();
    }

    // --- Animação ---------------------------------------------------------------------------

    fn animate_open(&mut self) {
        let _ = (|| -> Result<()> {
            self.closing = false;
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_CLOSE);
            }
            if animation_factor().is_none() {
                self.root.SetScale(Vector3 { X: 1.0, Y: 1.0, Z: 1.0 })?;
                self.root.SetOpacity(1.0)?;
                return Ok(());
            }
            self.root.SetScale(Vector3 { X: 0.92, Y: 0.0, Z: 1.0 })?;
            self.content.SetOpacity(0.0)?;
            spring_to(&self.c, &self.root, "Scale", Value::Vec3(Vector3 { X: 1.0, Y: 1.0, Z: 1.0 }), SPRING_OPEN)?;
            tween_to(&self.c, &self.content, "Opacity", Value::Scalar(1.0), 180, 90)?;
            Ok(())
        })();
    }

    fn reopen(&mut self) {
        if self.closing {
            self.animate_open();
        }
    }

    fn begin_close(&mut self) {
        if self.closing || DRAGGING.with(Cell::get) {
            return;
        }
        self.closing = true;
        let _ = (|| -> Result<()> {
            tween_to(&self.c, &self.content, "Opacity", Value::Scalar(0.0), 90, 0)?;
            tween_to(&self.c, &self.caret, "Opacity", Value::Scalar(0.0), 60, 0)?;
            spring_to(&self.c, &self.root, "Scale", Value::Vec3(Vector3 { X: 0.96, Y: 0.0, Z: 1.0 }), SPRING_CLOSE)?;
            Ok(())
        })();
        let ms = match animation_factor() {
            None => 0,
            Some(_) => (crate::compositor::scaled_s(SPRING_CLOSE.settle_s()) * 1000.0) as u32 + 30,
        };
        unsafe {
            SetTimer(Some(self.hwnd), TIMER_CLOSE, ms.max(1), None);
        }
    }

    fn animate_size(&mut self) {
        let target = self.target_height();
        if (target - self.height).abs() < 0.5 {
            return;
        }
        self.height = target;
        let s = self.scale;
        let size = Vector2 { X: W * s, Y: (target + RADIUS) * s };
        let b = self.border_px;
        let border = Vector2 { X: size.X + 2.0 * b, Y: size.Y + b };
        let end = Vector2 { X: 0.0, Y: size.Y };
        let instant = self.closing || animation_factor().is_none();
        let _ = if instant {
            stop(&self.body_geo, "Size").and_then(|_| self.body_geo.SetSize(size))
        } else {
            spring_to(&self.c, &self.body_geo, "Size", Value::Vec2(size), SPRING_SIZE)
        };
        let _ = if instant {
            stop(&self.border_geo, "Size").and_then(|_| self.border_geo.SetSize(border))
        } else {
            spring_to(&self.c, &self.border_geo, "Size", Value::Vec2(border), SPRING_SIZE)
        };
        if let Some(brush) = &self.gradient {
            let _ = if instant {
                stop(brush, "EndPoint").and_then(|_| brush.SetEndPoint(end))
            } else {
                spring_to(&self.c, brush, "EndPoint", Value::Vec2(end), SPRING_SIZE)
            };
        }
    }

    // --- Desenho ----------------------------------------------------------------------------

    fn row_y(&self, index: usize) -> f32 {
        INPUT_H + LIST_PAD + (index - self.top) as f32 * ROW_H
    }

    fn redraw(&mut self) {
        // O painel de prévia aparece/some com a seleção.
        self.animate_size();
        let (g, surface, s) = (self.g.clone(), self.surface.clone(), self.scale);
        // Ícones de apps visíveis: pede os que faltam; prepara os bitmaps prontos.
        let icon_px = (28.0 * s).round() as u32;
        let mut icons: HashMap<String, windows::Win32::Graphics::Imaging::IWICBitmap> = HashMap::new();
        let visible: Vec<Item> = self.results.iter().skip(self.top).take(MAX_ROWS).cloned().collect();
        for item in &visible {
            if let Icon::App(parsing) = &item.icon {
                if let Some((pixels, size)) = request_icon(parsing, icon_px, self.hwnd) {
                    if let Ok(bitmap) = g.bitmap_from_bgra(&pixels, size, size) {
                        icons.insert(parsing.clone(), bitmap);
                    }
                }
            }
        }
        // Miniaturas e prévia (decodificadas uma vez por paleta aberta).
        let thumb_px = (36.0 * s).round() as u32;
        for item in &visible {
            if let Icon::Image(path) = &item.icon {
                if let Some(bitmap) = load_image(&g, path, thumb_px) {
                    icons.insert(format!("img:{path}"), bitmap);
                }
            }
        }
        if let Some(path) = self.preview_path().map(str::to_string) {
            let px = ((W - 32.0).max(PREVIEW_H) * s).round() as u32;
            if let Some(bitmap) = load_image(&g, &path, px) {
                icons.insert(format!("preview:{path}"), bitmap);
            }
        }
        let caret_x = std::cell::Cell::new(0.0f32);
        let result = g.draw(&surface, s, |dc, _, _| self.paint(dc, &visible, &icons, &caret_x));
        if let Err(e) = result {
            eprintln!("erro ao desenhar a paleta: {e:?}");
        }
        let _ = self.place_caret(caret_x.get());
        let _ = self.place_highlight();
    }

    fn paint(
        &mut self,
        dc: &ID2D1DeviceContext,
        visible: &[Item],
        icons: &HashMap<String, windows::Win32::Graphics::Imaging::IWICBitmap>,
        caret_x: &Cell<f32>,
    ) -> Result<()> {
        let brush = unsafe { dc.CreateSolidColorBrush(&rgba(255, 255, 255, 1.0), None)? };
        let t = theme::current();
        // Branco com alfa (o desenho foi pensado em branco sobre preto) nas cores do tema.
        let n = |a: f32| d2d_of(t.neutral(Rgba::rgb(255, 255, 255)).times(a));
        let accent = |a: f32| d2d_of(t.accent_or(Rgba::rgb(0x4C, 0x8D, 0xFF)).times(a));
        let text = |format: &IDWriteTextFormat, s: &str, r: windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F, color| {
            let wide: Vec<u16> = s.encode_utf16().collect();
            unsafe {
                brush.SetColor(&color);
                dc.DrawText(
                    &wide,
                    format,
                    &r,
                    &brush,
                    windows::Win32::Graphics::Direct2D::D2D1_DRAW_TEXT_OPTIONS_CLIP
                        | windows::Win32::Graphics::Direct2D::D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            }
        };

        // Campo de busca (no modo argumento: chip do comando + o texto dele).
        text(&self.fonts.search_icon, "\u{E721}", rect(16.0, 0.0, 28.0, INPUT_H), n(0.6));
        let input_x = self.input_x();
        if let Some(arg) = &self.arg {
            let chip_w = input_x - INPUT_X - CHIP_GAP;
            let chip = rect(INPUT_X - 6.0, (INPUT_H - 30.0) / 2.0, chip_w, 30.0);
            unsafe {
                brush.SetColor(&accent(0.22));
                dc.FillRoundedRectangle(
                    &windows::Win32::Graphics::Direct2D::D2D1_ROUNDED_RECT { rect: chip, radiusX: 8.0, radiusY: 8.0 },
                    &brush,
                );
            }
            text(&self.fonts.chip_icon, &glyph_text(&arg.glyph), rect(chip.left + 6.0, chip.top, 22.0, 30.0), d2d_of(t.accent_or(Rgba::rgb(0xB8, 0xD0, 0xFF))));
            text(&self.fonts.title, &arg.title, rect(chip.left + 32.0, chip.top, chip_w - 40.0, 30.0), d2d_of(t.accent_or(Rgba::rgb(0xDD, 0xE8, 0xFF))));
        }
        let input_w = W - input_x - 20.0;
        if self.edit.text.is_empty() {
            let placeholder = match &self.arg {
                Some(arg) => arg.placeholder.as_str(),
                None => "Pesquisar apps, comandos, configurações…",
            };
            text(&self.fonts.input, placeholder, rect(input_x, 0.0, input_w, INPUT_H), n(0.38));
            caret_x.set(input_x);
        } else {
            let layout = self.g.text_layout(&self.fonts.input, &self.edit.text, 10_000.0, INPUT_H, false)?;
            let pos = |index: u32| -> f32 {
                let (mut x, mut y) = (0.0f32, 0.0f32);
                let mut m = DWRITE_HIT_TEST_METRICS::default();
                unsafe {
                    let _ = layout.HitTestTextPosition(index, false, &mut x, &mut y, &mut m);
                }
                x
            };
            let cx = pos(self.edit.caret_utf16());
            // Rolagem horizontal: o caret sempre à vista.
            if cx - self.input_scroll > input_w - 4.0 {
                self.input_scroll = cx - input_w + 4.0;
            } else if cx < self.input_scroll {
                self.input_scroll = cx;
            }
            let x0 = input_x - self.input_scroll;
            unsafe {
                dc.PushAxisAlignedClip(&rect(input_x - 2.0, 0.0, input_w + 4.0, INPUT_H), windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_ALIASED);
            }
            if let Some((a, b)) = self.edit.selection_utf16() {
                let (xa, xb) = (pos(a), pos(b));
                unsafe {
                    brush.SetColor(&accent(0.45));
                    dc.FillRectangle(&rect(x0 + xa, INPUT_H / 2.0 - 13.0, xb - xa, 26.0), &brush);
                }
            }
            Graphics::draw_layout(dc, &layout, x0, 0.0, n(0.96))?;
            unsafe { dc.PopAxisAlignedClip() };
            caret_x.set(x0 + cx);
        }

        // Linha separadora.
        if !visible.is_empty() {
            unsafe {
                brush.SetColor(&n(0.08));
                dc.FillRectangle(&rect(16.0, INPUT_H - 0.5, W - 32.0, 1.0), &brush);
            }
        }

        // Resultados.
        for (i, item) in visible.iter().enumerate() {
            let index = self.top + i;
            let y = self.row_y(index);
            let selected = index == self.selected;
            let icon_r = rect(ROW_X + 12.0, y + (ROW_H - 28.0) / 2.0, 28.0, 28.0);
            match &item.icon {
                Icon::App(parsing) => match icons.get(parsing) {
                    Some(bitmap) => unsafe {
                        let b = dc.CreateBitmapFromWicBitmap(bitmap, None)?;
                        dc.DrawBitmap(&b, Some(&icon_r), 1.0, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, None, None);
                    },
                    None => unsafe {
                        brush.SetColor(&n(0.08));
                        dc.FillRoundedRectangle(
                            &windows::Win32::Graphics::Direct2D::D2D1_ROUNDED_RECT { rect: icon_r, radiusX: 7.0, radiusY: 7.0 },
                            &brush,
                        );
                    },
                },
                Icon::Image(path) => {
                    let area = rect(ROW_X + 8.0, y + (ROW_H - 36.0) / 2.0, 36.0, 36.0);
                    unsafe {
                        brush.SetColor(&n(0.06));
                        dc.FillRoundedRectangle(
                            &windows::Win32::Graphics::Direct2D::D2D1_ROUNDED_RECT { rect: area, radiusX: 6.0, radiusY: 6.0 },
                            &brush,
                        );
                    }
                    if let Some(bitmap) = icons.get(&format!("img:{path}")) {
                        draw_fit(dc, bitmap, area)?;
                    }
                }
                Icon::Color([r, g, b, a]) => {
                    let sw = rect(ROW_X + 12.0, y + (ROW_H - 28.0) / 2.0, 28.0, 28.0);
                    let rr = windows::Win32::Graphics::Direct2D::D2D1_ROUNDED_RECT { rect: sw, radiusX: 8.0, radiusY: 8.0 };
                    unsafe {
                        // Base clara por baixo: cores translúcidas aparecem como tal.
                        if *a < 255 {
                            brush.SetColor(&rgba(230, 230, 230, 1.0));
                            dc.FillRoundedRectangle(&rr, &brush);
                        }
                        brush.SetColor(&rgba(*r, *g, *b, *a as f32 / 255.0));
                        dc.FillRoundedRectangle(&rr, &brush);
                        brush.SetColor(&n(0.25));
                        dc.DrawRoundedRectangle(&rr, &brush, 1.0, None);
                    }
                }
                Icon::Glyph(glyph) => {
                    unsafe {
                        brush.SetColor(&n(if selected { 0.12 } else { 0.07 }));
                        dc.FillRoundedRectangle(
                            &windows::Win32::Graphics::Direct2D::D2D1_ROUNDED_RECT { rect: icon_r, radiusX: 8.0, radiusY: 8.0 },
                            &brush,
                        );
                    }
                    let g = glyph_text(glyph);
                    let private = g.chars().next().is_some_and(|c| ('\u{E000}'..='\u{F8FF}').contains(&c));
                    if private {
                        text(&self.fonts.icon, &g, icon_r, n(0.9));
                    } else {
                        text(&self.fonts.title, &g, rect(icon_r.left + 6.0, icon_r.top, 22.0, 28.0), n(0.95));
                    }
                }
            }
            let kind_w = self.g.measure(&self.fonts.kind, &item.kind).min(150.0) + 4.0;
            let tx = ROW_X + 52.0;
            // Variações ("Copiar como…"): seta à direita, que também abre com o clique.
            let chevron = if self.arg.as_ref().is_some_and(|a| a.list) && !item.children.is_empty() { 18.0 } else { 0.0 };
            let tw = W - tx - kind_w - 34.0 - chevron;
            let confirming = self.confirm.as_deref() == Some(item.id.as_str()) && selected;
            if item.subtitle.is_empty() && !confirming {
                text(&self.fonts.title, &item.title, rect(tx, y, tw, ROW_H), n(0.95));
            } else {
                text(&self.fonts.title, &item.title, rect(tx, y + 6.0, tw, 20.0), n(0.95));
                let (sub, color) = if confirming {
                    ("Pressione Enter de novo para confirmar".to_string(), d2d_of(t.semantic(Rgba::rgb(0xFF, 0xB4, 0x6B))))
                } else {
                    (item.subtitle.clone(), n(0.55))
                };
                text(&self.fonts.subtitle, &sub, rect(tx, y + 25.0, tw, 18.0), color);
            }
            if chevron > 0.0 {
                text(&self.fonts.title, "›", rect(W - ROW_X - 22.0, y - 1.0, 14.0, ROW_H), n(if selected { 0.75 } else { 0.4 }));
            }
            text(&self.fonts.kind, &item.kind, rect(W - ROW_X - 16.0 - chevron - kind_w, y, kind_w, ROW_H), n(0.42));
        }

        // Painel de prévia do item selecionado, entre a lista e o rodapé.
        let reserved = self.results.iter().any(|i| i.preview.is_some() || i.preview_text.is_some());
        if reserved {
            let top = self.target_height() - FOOTER_H - PREVIEW_H;
            let area = rect(16.0, top + 4.0, W - 32.0, PREVIEW_H - 12.0);
            let inner = rect(area.left + 12.0, area.top + 10.0, area.right - area.left - 24.0, area.bottom - area.top - 20.0);
            unsafe {
                brush.SetColor(&n(0.05));
                dc.FillRoundedRectangle(
                    &windows::Win32::Graphics::Direct2D::D2D1_ROUNDED_RECT { rect: area, radiusX: 10.0, radiusY: 10.0 },
                    &brush,
                );
            }
            let selected = self.results.get(self.selected);
            if let Some(bitmap) = self.preview_path().and_then(|p| icons.get(&format!("preview:{p}"))) {
                draw_fit(dc, bitmap, inner)?;
            } else if let Some(item) = selected {
                let mut tx = inner.left;
                // Cor: amostra grande ao lado do texto (os formatos).
                if let Icon::Color([r, g, b, a]) = item.icon {
                    let sw = rect(inner.left, inner.top, 120.0, inner.bottom - inner.top);
                    let rr = windows::Win32::Graphics::Direct2D::D2D1_ROUNDED_RECT { rect: sw, radiusX: 8.0, radiusY: 8.0 };
                    unsafe {
                        if a < 255 {
                            brush.SetColor(&rgba(230, 230, 230, 1.0));
                            dc.FillRoundedRectangle(&rr, &brush);
                        }
                        brush.SetColor(&rgba(r, g, b, a as f32 / 255.0));
                        dc.FillRoundedRectangle(&rr, &brush);
                        brush.SetColor(&n(0.25));
                        dc.DrawRoundedRectangle(&rr, &brush, 1.0, None);
                    }
                    tx = sw.right + 16.0;
                }
                let body = item.preview_text.as_deref().unwrap_or("");
                text(&self.fonts.body, body, rect(tx, inner.top, inner.right - tx, inner.bottom - inner.top), n(0.75));
            }
        }

        // Rodapé.
        let fy = self.target_height() - FOOTER_H;
        unsafe {
            brush.SetColor(&n(0.06));
            dc.FillRectangle(&rect(16.0, fy, W - 32.0, 1.0), &brush);
        }
        let draggable = self.results.get(self.selected).is_some_and(|i| i.file.is_some());
        let hint = if self.arg.as_ref().is_some_and(|a| a.list) {
            let esc = if self.arg.as_ref().is_some_and(|a| a.direct) { "Esc fechar" } else { "Esc voltar" };
            if self.results.is_empty() {
                format!("Nada aqui   {esc}")
            } else if self.sub.is_some() {
                "↑↓ navegar   ↵ copiar neste formato   ← voltar".to_string()
            } else if self.results.get(self.selected).is_some_and(|i| !i.children.is_empty()) {
                format!("↑↓ navegar   ↵ copiar   → outros formatos   {esc}")
            } else if draggable {
                format!("↑↓ navegar   ↵ escolher   arraste para soltar como arquivo   {esc}")
            } else {
                format!("↑↓ navegar   ↵ escolher   {esc}")
            }
        } else if let Some(arg) = &self.arg {
            if arg.choices.len() > 1 { "↑↓ escolher destino   ↵ enviar   Esc voltar" } else { "↵ enviar   Esc voltar" }.to_string()
        } else if self.results.is_empty() {
            "Nada encontrado".to_string()
        } else {
            let action = match self.results.get(self.selected).map(|i| &i.act) {
                Some(Act::Copy(_)) => "copiar",
                Some(Act::App(_)) => "abrir app",
                Some(Act::Settings(_)) => "abrir configurações",
                _ => "executar",
            };
            format!("↑↓ navegar   ↵ {action}   Esc fechar")
        };
        text(&self.fonts.footer, &hint, rect(20.0, fy, W - 160.0, FOOTER_H), n(0.45));
        if self.results.len() > 1 {
            let count = format!("{} de {}", self.selected + 1, self.results.len());
            let cw = self.g.measure(&self.fonts.footer, &count) + 4.0;
            text(&self.fonts.footer, &count, rect(W - 20.0 - cw, fy, cw, FOOTER_H), n(0.35));
        }
        Ok(())
    }

    /// Onde o texto digitado começa (depois do chip no modo argumento).
    fn input_x(&self) -> f32 {
        match &self.arg {
            Some(arg) => INPUT_X + (self.g.measure(&self.fonts.title, &arg.title) + 46.0).ceil().min(260.0) + CHIP_GAP,
            None => INPUT_X,
        }
    }

    /// Entra no modo argumento de um comando que recebe texto.
    fn enter_arg(&mut self, item: &Item) {
        let list = !item.children.is_empty();
        let Act::Plugin { plugin, command } = &item.act else { return };
        let placeholder = match (&item.input, list) {
            (Some(p), _) => p.clone(),
            (None, true) => "Filtrar…".to_string(),
            (None, false) => return,
        };
        let glyph = match &item.icon {
            Icon::Glyph(g) => g.clone(),
            _ => "E710".into(),
        };
        self.arg = Some(ArgMode {
            plugin: plugin.clone(),
            command: command.clone(),
            title: item.title.clone(),
            glyph,
            placeholder,
            choices: item.choices.clone(),
            list,
            direct: false,
            source: item.id.clone(),
            query: self.edit.text.clone(),
        });
        self.results.clear();
        self.edit.clear();
        self.input_scroll = 0.0;
        self.search();
    }

    /// O item selecionado tem variações e o → pode abri-las (caret no fim do filtro).
    fn can_enter_sub(&self) -> bool {
        self.sub.is_none()
            && self.arg.as_ref().is_some_and(|a| a.list)
            && self.edit.selection().is_none()
            && self.edit.caret() == self.edit.text.len()
            && self.results.get(self.selected).is_some_and(|i| !i.children.is_empty())
    }

    fn can_enter_sub_at_click(&self) -> bool {
        self.sub.is_none()
            && self.arg.as_ref().is_some_and(|a| a.list)
            && self.results.get(self.selected).is_some_and(|i| !i.children.is_empty())
    }

    /// Abre "Copiar como…" do item selecionado.
    fn enter_sub(&mut self) {
        let Some(item) = self.results.get(self.selected).cloned() else { return };
        let (Some(prev), Act::Plugin { plugin, command }) = (self.arg.clone(), &item.act) else { return };
        if item.children.is_empty() || self.sub.is_some() {
            return;
        }
        self.sub = Some(SubList {
            children: item.children.clone(),
            prev_arg: prev,
            prev_query: self.edit.text.clone(),
            prev_selected: self.selected,
        });
        self.arg = Some(ArgMode {
            plugin: plugin.clone(),
            command: command.clone(),
            title: "Copiar como".into(),
            glyph: "E8C8".into(),
            placeholder: "Filtrar formatos…".into(),
            choices: Vec::new(),
            list: true,
            direct: false,
            source: item.id.clone(),
            query: String::new(),
        });
        self.edit.clear();
        self.input_scroll = 0.0;
        self.search();
    }

    /// Volta das variações para a sublista, no mesmo item.
    fn leave_sub(&mut self) {
        let Some(sub) = self.sub.take() else { return };
        self.arg = Some(sub.prev_arg);
        self.edit.set(&sub.prev_query);
        self.input_scroll = 0.0;
        self.search();
        if !self.results.is_empty() {
            self.selected = sub.prev_selected.min(self.results.len() - 1);
            self.move_selection(0);
        }
    }

    /// Sai do modo argumento e volta à busca de antes.
    fn leave_arg(&mut self) {
        let Some(arg) = self.arg.take() else { return };
        self.edit.clear();
        for unit in arg.query.encode_utf16() {
            self.edit.on_char(unit);
        }
        self.input_scroll = 0.0;
        self.search();
    }

    fn body_x(&self) -> f32 {
        (EAR + MARGIN) * self.scale
    }

    fn place_caret(&mut self, x: f32) -> Result<()> {
        let s = self.scale;
        self.caret.SetOffset(Vector3 { X: self.body_x() + (x * s).round(), Y: ((INPUT_H - 22.0) / 2.0 * s).round(), Z: 0.0 })?;
        let visible = self.edit.selection().is_none() && !self.closing;
        if !visible {
            stop(&self.caret, "Opacity")?;
            self.caret.SetOpacity(0.0)?;
            return Ok(());
        }
        // Pisca no compositor (reinicia a cada mudança: fica aceso enquanto digita).
        let anim = self.c.CreateScalarKeyFrameAnimation()?;
        let step = self.c.CreateStepEasingFunctionWithStepCount(1)?;
        anim.InsertKeyFrame(0.0, 1.0)?;
        anim.InsertKeyFrameWithEasingFunction(0.5, 0.0, &step)?;
        anim.InsertKeyFrameWithEasingFunction(1.0, 1.0, &step)?;
        anim.SetDuration(windows::Foundation::TimeSpan { Duration: 10_600_000 })?;
        anim.SetIterationBehavior(AnimationIterationBehavior::Forever)?;
        let object: CompositionObject = self.caret.cast()?;
        object.StartAnimation(&HSTRING::from("Opacity"), &anim)?;
        Ok(())
    }

    fn place_highlight(&mut self) -> Result<()> {
        let s = self.scale;
        if self.results.is_empty() {
            return tween_to(&self.c, &self.highlight, "Opacity", Value::Scalar(0.0), 100, 0);
        }
        let y = self.row_y(self.selected);
        let offset = Vector3 { X: self.body_x() + ROW_X * s, Y: (y * s).round(), Z: 0.0 };
        let shown = self.highlight.Opacity()? > 0.01;
        if shown && animation_factor().is_some() {
            spring_to(&self.c, &self.highlight, "Offset", Value::Vec3(offset), SPRING_HIGHLIGHT)?;
        } else {
            stop(&self.highlight, "Offset")?;
            self.highlight.SetOffset(offset)?;
        }
        tween_to(&self.c, &self.highlight, "Opacity", Value::Scalar(1.0), 120, 0)
    }

    // --- Executar ---------------------------------------------------------------------------

    fn activate(&mut self) {
        let Some(item) = self.results.get(self.selected).cloned() else { return };
        if item.confirm && self.confirm.as_deref() != Some(item.id.as_str()) {
            self.confirm = Some(item.id.clone());
            self.redraw();
            return;
        }
        if !item.dynamic {
            let entry = self.mru.entry(item.id.clone()).or_insert((0, 0));
            entry.0 += 1;
            entry.1 = now_s();
        }
        if (item.input.is_some() || !item.children.is_empty()) && self.arg.is_none() {
            self.enter_arg(&item);
            return;
        }
        if matches!(&item.act, Act::PluginArg { text, .. } if text.is_empty()) {
            return;
        }
        let hwnd = self.hwnd;
        // Copiar acontece com a paleta ainda dona da área de transferência.
        if let Act::Copy(text) = &item.act {
            textedit::set_clipboard(hwnd, text);
        }
        self.begin_close();
        // Executa depois de devolver o foco (apps abertos vêm para a frente).
        let act = item.act.clone();
        unsafe {
            let _ = AllowSetForegroundWindow(ASFW_ANY);
        }
        run_act(act);
    }
}

fn glyph_text(s: &str) -> String {
    if (4..=5).contains(&s.len()) && s.chars().all(|c| c.is_ascii_hexdigit()) {
        if let Some(ch) = u32::from_str_radix(s, 16).ok().and_then(char::from_u32) {
            return ch.to_string();
        }
    }
    s.to_string()
}

fn shell_open(target: &str) {
    unsafe {
        ShellExecuteW(None, w!("open"), &HSTRING::from(target), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
    }
}

fn run_hidden(exe: &str, args: &[&str]) {
    use std::os::windows::process::CommandExt;
    let _ = std::process::Command::new(exe).args(args).creation_flags(0x0800_0000).spawn();
}

fn run_act(act: Act) {
    match act {
        Act::Plugin { plugin, command } => window::dispatch_action(&plugin, &command, serde_json::Value::Null),
        Act::PluginArg { plugin, command, text, choice } => {
            let value = match choice {
                Some(choice) => serde_json::json!({ "text": text, "choice": choice }),
                None => serde_json::Value::String(text),
            };
            window::dispatch_action(&plugin, &command, value)
        }
        Act::Core(cmd) => match cmd {
            "toggle" => window::toggle_island(),
            "install" => crate::settings::install_plugin_dialog(),
            "restart-plugins" => window::restart_plugins(),
            "autostart" => crate::tray::set_autostart(!crate::tray::autostart_enabled()),
            "pin" => window::toggle_pin(),
            "quit" => unsafe { PostQuitMessage(0) },
            _ => {}
        },
        Act::Settings(page) => crate::settings::open_page((!page.is_empty()).then_some(page.as_str())),
        Act::App(parsing) => shell_open(&format!("shell:AppsFolder\\{parsing}")),
        Act::Open(target) => shell_open(&target),
        Act::Copy(_) => {}
        Act::System(cmd) => unsafe {
            match cmd {
                "lock" => {
                    let _ = LockWorkStation();
                }
                "sleep" => run_hidden("rundll32.exe", &["powrprof.dll,SetSuspendState", "0,1,0"]),
                "shutdown" => run_hidden("shutdown.exe", &["/s", "/t", "0"]),
                "restart" => run_hidden("shutdown.exe", &["/r", "/t", "0"]),
                "logoff" => {
                    let _ = ExitWindowsEx(EWX_LOGOFF, SHUTDOWN_REASON(0));
                }
                "recycle" => {
                    let _ = SHEmptyRecycleBinW(None, PCWSTR::null(), SHERB_NOCONFIRMATION);
                }
                _ => {}
            }
        },
    }
}

// --- Mensagens ------------------------------------------------------------------------------

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_ACTIVATE as isize),
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE {
                with_palette(|p| p.begin_close());
            }
            LRESULT(0)
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let vk = VIRTUAL_KEY(wparam.0 as u16);
            let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
            let handled = with_palette(|p| {
                if p.closing {
                    return true;
                }
                match vk {
                    VK_ESCAPE if p.sub.is_some() => p.leave_sub(),
                    VK_BACK if p.sub.is_some() && p.edit.text.is_empty() => p.leave_sub(),
                    VK_LEFT if p.sub.is_some() && p.edit.caret() == 0 && p.edit.selection().is_none() => p.leave_sub(),
                    VK_RIGHT if p.can_enter_sub() => p.enter_sub(),
                    VK_ESCAPE if p.arg.as_ref().is_some_and(|a| a.direct) => {
                        if p.edit.text.is_empty() {
                            p.begin_close();
                        } else {
                            p.edit.clear();
                            p.input_scroll = 0.0;
                            p.search();
                        }
                    }
                    VK_ESCAPE if p.arg.is_some() => p.leave_arg(),
                    VK_BACK if p.arg.is_some() && p.edit.text.is_empty() => p.leave_arg(),
                    VK_ESCAPE => {
                        if p.edit.text.is_empty() {
                            // Aberta pela ilha: a ilha volta já (pega o foco enquanto a
                            // paleta ainda existe, senão o Windows dá o foco a outro app e a
                            // ilha fecharia achando que o usuário saiu).
                            if FROM_ISLAND.with(|f| f.replace(false)) {
                                let _ = PostMessageW(Some(p.hwnd), WM_PALETTE_BACK, WPARAM(0), LPARAM(0));
                            }
                            p.begin_close();
                        } else {
                            p.edit.clear();
                            p.input_scroll = 0.0;
                            p.search();
                        }
                    }
                    VK_RETURN => p.activate(),
                    VK_UP => p.move_selection(-1),
                    VK_DOWN => p.move_selection(1),
                    VK_TAB => p.move_selection(if GetKeyState(VK_SHIFT.0 as i32) < 0 { -1 } else { 1 }),
                    VK_PRIOR => p.move_selection(-(MAX_ROWS as i32)),
                    VK_NEXT => p.move_selection(MAX_ROWS as i32),
                    VK_N if ctrl => p.move_selection(1),
                    VK_P if ctrl => p.move_selection(-1),
                    _ => match p.edit.on_key(vk, hwnd) {
                        Key::Handled(true) => p.search(),
                        Key::Handled(false) => p.redraw(),
                        Key::NotHandled => return msg == WM_KEYDOWN,
                    },
                }
                true
            });
            if handled == Some(true) {
                LRESULT(0)
            } else {
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
        }
        WM_CHAR => {
            with_palette(|p| {
                if !p.closing && p.edit.on_char(wparam.0 as u16) {
                    p.search();
                }
            });
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let (x, y) = ((lparam.0 & 0xFFFF) as i16 as i32, ((lparam.0 >> 16) & 0xFFFF) as i16 as i32);
            with_palette(|p| {
                // Testes automatizados: o mouse de quem usa o PC não mexe na seleção.
                if test_noactivate() {
                    return;
                }
                // Só segue o mouse se ele mexeu de verdade (não quando a lista rola sob ele).
                if std::mem::replace(&mut p.last_mouse, (x, y)) == (x, y) {
                    return;
                }
                if let Some(index) = p.row_at(x, y) {
                    if index != p.selected {
                        p.selected = index;
                        p.confirm = None;
                        p.redraw();
                    }
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let (x, y) = ((lparam.0 & 0xFFFF) as i16 as i32, ((lparam.0 >> 16) & 0xFFFF) as i16 as i32);
            // Item com arquivo (imagem do histórico): arrastar leva o arquivo para outro app;
            // um clique simples continua escolhendo o item.
            let draggable = with_palette(|p| {
                if p.closing {
                    return None;
                }
                let index = p.row_at(x, y).or_else(|| p.in_preview(x, y).then_some(p.selected))?;
                Some((index, p.results.get(index)?.file.clone()?))
            })
            .flatten();
            if let Some((index, (path, name))) = draggable {
                // Testes automatizados: sem o botão de verdade, não há arrasto.
                let mut pt = POINT { x, y };
                let _ = windows::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut pt);
                if !test_noactivate() && DragDetect(hwnd, pt).as_bool() {
                    with_palette(|p| {
                        p.selected = index;
                        p.redraw();
                    });
                    drag_file(hwnd, &path, name.as_deref());
                    return LRESULT(0);
                }
            }
            with_palette(|p| {
                if let Some(index) = p.row_at(x, y) {
                    p.selected = index;
                    // Clique na seta › abre as variações; no resto da linha, escolhe.
                    let on_chevron = p.local(x, y).0 >= W - ROW_X - 44.0;
                    if on_chevron && p.can_enter_sub_at_click() {
                        p.enter_sub();
                    } else {
                        p.activate();
                    }
                } else if !p.inside_body(x, y) {
                    p.begin_close();
                }
            });
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as i32;
            with_palette(|p| p.scroll(if delta > 0 { -1 } else { 1 }));
            LRESULT(0)
        }
        WM_PALETTE_BACK => {
            window::return_to_island(PREV_FOREGROUND.with(|p| p.replace(0)));
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_CLOSE => {
            let _ = KillTimer(Some(hwnd), TIMER_CLOSE);
            if with_palette(|p| p.closing) == Some(true) {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_PALETTE_ICON => {
            with_palette(|p| p.redraw());
            LRESULT(0)
        }
        WM_PALETTE_APPS => {
            with_palette(|p| {
                p.items = gather_items();
                p.folded = fold_items(&p.items);
                // Mantém a seleção do usuário se ele já estiver navegando.
                p.research();
            });
            LRESULT(0)
        }
        WM_DESTROY => {
            teardown();
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

impl Palette {
    fn local(&self, x: i32, y: i32) -> (f32, f32) {
        ((x as f32 - self.body_x()) / self.scale, y as f32 / self.scale)
    }

    fn inside_body(&self, x: i32, y: i32) -> bool {
        let (lx, ly) = self.local(x, y);
        (0.0..=W).contains(&lx) && ly <= self.height
    }

    /// Dentro do painel de prévia (imagem do item selecionado).
    fn in_preview(&self, x: i32, y: i32) -> bool {
        let (lx, ly) = self.local(x, y);
        let has = self.results.get(self.selected).is_some_and(|i| i.preview.is_some() || i.preview_text.is_some());
        let top = self.target_height() - FOOTER_H - PREVIEW_H;
        has && (16.0..=W - 16.0).contains(&lx) && (top..top + PREVIEW_H).contains(&ly)
    }

    fn row_at(&self, x: i32, y: i32) -> Option<usize> {
        let (lx, ly) = self.local(x, y);
        if !(0.0..=W).contains(&lx) || ly < INPUT_H + LIST_PAD {
            return None;
        }
        let i = ((ly - INPUT_H - LIST_PAD) / ROW_H).floor() as usize;
        (i < self.list_rows()).then_some(self.top + i).filter(|i| *i < self.results.len())
    }
}

#[allow(dead_code)]
fn _unused(_: Arc<()>, _: POINT, _: RECT) {}


/// Imagem de `path` decodificada até `px` (cache por paleta aberta; falha também fica
/// guardada, para não tentar de novo a cada quadro).
fn load_image(g: &Graphics, path: &str, px: u32) -> Option<windows::Win32::Graphics::Imaging::IWICBitmap> {
    let key = (path.to_string(), px);
    if let Some(hit) = IMAGES.with(|m| m.borrow().get(&key).cloned()) {
        return hit;
    }
    let bitmap = std::fs::read(path).ok().and_then(|bytes| g.decode_image(&bytes, px).ok());
    IMAGES.with(|m| m.borrow_mut().insert(key, bitmap.clone()));
    bitmap
}

/// Desenha o bitmap inteiro dentro de `area`, centralizado e sem distorcer.
fn draw_fit(
    dc: &ID2D1DeviceContext,
    bitmap: &windows::Win32::Graphics::Imaging::IWICBitmap,
    area: windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F,
) -> Result<()> {
    unsafe {
        let (mut w, mut h) = (0u32, 0u32);
        bitmap.GetSize(&mut w, &mut h)?;
        if w == 0 || h == 0 {
            return Ok(());
        }
        let (aw, ah) = (area.right - area.left, area.bottom - area.top);
        // Em DIPs: o bitmap tem px do tamanho pedido; cabe na área mantendo a proporção.
        let k = (aw / w as f32).min(ah / h as f32);
        let (dw, dh) = (w as f32 * k, h as f32 * k);
        let r = rect(area.left + (aw - dw) / 2.0, area.top + (ah - dh) / 2.0, dw, dh);
        let b = dc.CreateBitmapFromWicBitmap(bitmap, None)?;
        dc.DrawBitmap(&b, Some(&r), 1.0, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, None, None);
    }
    Ok(())
}

/// "#RGB", "#RGBA", "#RRGGBB" ou "#RRGGBBAA".
fn parse_hex_color(text: &str) -> Option<[u8; 4]> {
    let hex = text.trim().strip_prefix('#')?;
    let nib = |c: char| c.to_digit(16).map(|d| d as u8);
    let chars: Vec<char> = hex.chars().collect();
    let v: Vec<u8> = match chars.len() {
        3 | 4 => chars.iter().map(|c| nib(*c).map(|d| d * 17)).collect::<Option<_>>()?,
        6 | 8 => chars.chunks(2).map(|p| Some(nib(p[0])? * 16 + nib(p[1])?)).collect::<Option<_>>()?,
        _ => return None,
    };
    Some([v[0], v[1], v[2], *v.get(3).unwrap_or(&255)])
}

// --- Arrastar arquivos -----------------------------------------------------------------------

/// Cópias arrastadas: o destino recebe uma cópia com nome amigável, nunca o arquivo do plugin
/// (soltar na mesma unidade moveria o original). A pasta é limpa ao abrir e ao fechar a ilha.
fn drag_dir() -> PathBuf {
    crate::config::Config::data_dir().join("cache").join("drag")
}

pub fn clear_drag_dir() {
    let _ = std::fs::remove_dir_all(drag_dir());
}

/// Nome válido no Windows (sem `\ / : * ? " < > |` nem ponto/espaço no fim).
fn safe_file_name(name: &str) -> String {
    let clean: String =
        name.chars().map(|c| if (c as u32) < 32 || "\\/:*?\"<>|".contains(c) { '-' } else { c }).collect();
    clean.trim().trim_end_matches(['.', ' ']).to_string()
}

fn drag_copy(src: &std::path::Path, name: Option<&str>) -> Option<PathBuf> {
    let dir = drag_dir();
    // Cópias de arrastos antigos (o destino já leu): não acumulam.
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for e in entries.flatten() {
            let _ = std::fs::remove_file(e.path());
        }
    }
    std::fs::create_dir_all(&dir).ok()?;
    let name = name
        .map(safe_file_name)
        .filter(|n| !n.is_empty())
        .or_else(|| src.file_name().map(|n| n.to_string_lossy().into_owned()))?;
    let dst = dir.join(name);
    std::fs::copy(src, &dst).ok()?;
    Some(dst)
}

/// Objeto de dados do Shell para um arquivo (CF_HDROP e afins, com a miniatura do arrasto).
unsafe fn file_data_object(path: &std::path::Path) -> Result<windows::Win32::System::Com::IDataObject> {
    let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None)?;
    item.BindToHandler(None, &windows::Win32::UI::Shell::BHID_DataObject)
}

/// Arrasta (uma cópia de) `path`. A paleta some durante o arrasto, para não cobrir o destino,
/// e fecha no fim.
unsafe fn drag_file(hwnd: HWND, path: &str, name: Option<&str>) {
    let Some(copy) = drag_copy(std::path::Path::new(path), name) else {
        eprintln!("paleta: não deu para preparar o arquivo do arrasto");
        return;
    };
    let data = match file_data_object(&copy) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("paleta: arrasto indisponível: {e:?}");
            return;
        }
    };
    DRAGGING.with(|d| d.set(true));
    let _ = ShowWindow(hwnd, SW_HIDE);
    let result = windows::Win32::UI::Shell::SHDoDragDrop(
        Some(hwnd),
        &data,
        None::<&windows::Win32::System::Ole::IDropSource>,
        windows::Win32::System::Ole::DROPEFFECT_COPY,
    );
    DRAGGING.with(|d| d.set(false));
    match result {
        Ok(effect) => eprintln!("paleta: arrasto terminou (efeito {})", effect.0),
        Err(e) => eprintln!("paleta: arrasto falhou: {e:?}"),
    }
    let _ = DestroyWindow(hwnd);
}

#[cfg(test)]
mod tests {
    #[test]
    fn nomes_de_arquivo_arrastado() {
        assert_eq!(super::safe_file_name("Imagem 2026-12-19 14.32.05.png"), "Imagem 2026-12-19 14.32.05.png");
        assert_eq!(super::safe_file_name("a/b:c*?.png"), "a-b-c--.png");
        assert_eq!(super::safe_file_name(" nome. "), "nome");
    }

    #[test]
    fn objeto_de_dados_tem_o_arquivo() {
        use windows::Win32::System::Com::*;
        use windows::Win32::System::Ole::CF_HDROP;
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let dir = std::env::temp_dir().join(format!("island-drag-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("teste.png");
        std::fs::write(&file, b"\x89PNG\r\n\x1a\n").unwrap();
        let data = unsafe { super::file_data_object(&file) }.expect("objeto de dados");
        let fmt = FORMATETC {
            cfFormat: CF_HDROP.0,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
        };
        assert!(unsafe { data.QueryGetData(&fmt) }.is_ok(), "o destino recebe a lista de arquivos (CF_HDROP)");
        drop(data);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn premultiply_straight_alpha() {
        // Azul cheio com alfa 64 (borda): vira azul ~64.
        let mut px = vec![255, 0, 0, 64, 10, 20, 30, 255];
        super::premultiply(&mut px);
        assert_eq!(px, vec![64, 0, 0, 64, 10, 20, 30, 255]);
        // Já pré-multiplicado: fica como está.
        let mut ok = vec![60, 0, 0, 64, 10, 20, 30, 255];
        super::premultiply(&mut ok);
        assert_eq!(ok, vec![60, 0, 0, 64, 10, 20, 30, 255]);
        // Sem alfa: opaco.
        let mut old = vec![1, 2, 3, 0];
        super::premultiply(&mut old);
        assert_eq!(old, vec![1, 2, 3, 255]);
    }

    #[test]
    fn modo_argumento() {
        let mut arg = super::ArgMode {
            plugin: "notion".into(),
            command: "todo".into(),
            title: "Inserir TODO rápido".into(),
            glyph: "E710".into(),
            placeholder: "O que precisa fazer?".into(),
            choices: Vec::new(),
            list: false,
            direct: false,
            source: String::new(),
            query: "todo".into(),
        };
        // Sem texto: uma linha de instrução, que não envia nada.
        let items = arg.items("  ");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, "Inserir TODO rápido");
        assert!(matches!(&items[0].act, super::Act::PluginArg { text, choice: None, .. } if text.is_empty()));
        // Com texto e destinos: uma linha por banco, na ordem (o padrão primeiro).
        arg.choices = vec![("geral".into(), "To-dos".into()), ("dev".into(), "Dev Dynamic Island".into())];
        let items = arg.items(" pagar conta ");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].title, "pagar conta");
        assert_eq!(items[1].subtitle, "Inserir TODO rápido em Dev Dynamic Island");
        assert!(items.iter().all(|i| i.dynamic));
        assert!(matches!(&items[1].act, super::Act::PluginArg { text, choice: Some(c), .. } if text == "pagar conta" && c == "dev"));
    }

    use super::*;

    #[test]
    fn calculator() {
        assert_eq!(calculate("2+2").as_deref(), Some("4"));
        assert_eq!(calculate("(3,5 * 2) / 7").as_deref(), Some("1"));
        assert_eq!(calculate("2^10").as_deref(), Some("1024"));
        assert_eq!(calculate("10/4").as_deref(), Some("2,5"));
        assert_eq!(calculate("abc"), None);
        assert_eq!(calculate("42"), None);
    }

    #[test]
    fn fuzzy() {
        let t = fold("Configurações da ilha");
        assert!(score_token("config", &t, true).unwrap() > score_token("ilha", &t, true).unwrap());
        assert!(score_token("cdi", &t, true).is_some());
        assert!(score_token("configuracoes", &t, true).is_some());
        assert!(score_token("zz", &t, true).is_none());
        assert!(score_token("spoti", &fold("Bluetooth e dispositivos"), true).is_none());
        assert!(score_token("vscd", &fold("Visual Studio Code"), true).is_none());
        assert!(score_token("vsc", &fold("Visual Studio Code"), true).is_some());
    }

    #[test]
    fn urls() {
        assert_eq!(looks_like_url("github.com").as_deref(), Some("https://github.com"));
        assert_eq!(looks_like_url("hello world"), None);
        assert_eq!(looks_like_url("v1.2"), None);
    }
}
