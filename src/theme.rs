//! Temas da ilha (ilha, paleta e dicas): cores, fundo com gradiente, borda, cantos, orelhas
//! e fonte.
//!
//! - **Prontos**: compilados aqui, só leitura (Escuro, Claro, Dracula, Monokai…). O Escuro
//!   reproduz o visual de sempre.
//! - **Do usuário**: `%APPDATA%\Lintel\themes\<slug>.json`, no mesmo formato de
//!   importar/exportar. Editar um tema pronto cria uma cópia do usuário.
//! - O tema ativo fica num `thread_local` (tudo que desenha roda na thread de UI).
//!
//! As cores que os plugins mandam podem ser adaptadas ao tema (`adapt_plugin_colors`): os
//! neutros (branco, cinzas, preto) viram uma mistura entre o fundo e o texto do tema, e as
//! cores "de sistema" conhecidas (verde, vermelho, laranja…) viram as do tema. No Escuro as
//! duas coisas são identidade.

use std::cell::RefCell;
use std::path::PathBuf;

use serde_json::{json, Map, Value};

use crate::config::Config;

// --- Cor ------------------------------------------------------------------------------------

/// Cor RGBA de 8 bits por canal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    /// `#RGB`, `#RRGGBB` ou `#RRGGBBAA` (o `#` é opcional).
    pub fn parse(text: &str) -> Option<Self> {
        let hex = text.trim().trim_start_matches('#');
        if !hex.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        let byte = |i: usize| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok();
        match hex.len() {
            3 => {
                let n = |i: usize| u8::from_str_radix(hex.get(i..i + 1)?, 16).ok().map(|v| v * 17);
                Some(Self::rgb(n(0)?, n(1)?, n(2)?))
            }
            6 => Some(Self::rgb(byte(0)?, byte(2)?, byte(4)?)),
            8 => Some(Self::new(byte(0)?, byte(2)?, byte(4)?, byte(6)?)),
            _ => None,
        }
    }

    /// `#RRGGBB`, ou `#RRGGBBAA` quando não é opaca.
    pub fn hex(self) -> String {
        if self.a == 255 {
            format!("#{:02X}{:02X}{:02X}", self.r, self.g, self.b)
        } else {
            format!("#{:02X}{:02X}{:02X}{:02X}", self.r, self.g, self.b, self.a)
        }
    }

    pub fn alpha(self) -> f32 {
        self.a as f32 / 255.0
    }

    /// A mesma cor com o alfa multiplicado por `f`.
    pub fn times(self, f: f32) -> Self {
        Self { a: (self.a as f32 * f).round().clamp(0.0, 255.0) as u8, ..self }
    }

    /// A mesma cor, opaca.
    pub fn opaque(self) -> Self {
        Self { a: 255, ..self }
    }

    /// Tupla usada pela cena: (r, g, b, alfa 0..1).
    pub fn tuple(self) -> (u8, u8, u8, f32) {
        (self.r, self.g, self.b, self.alpha())
    }

    pub fn from_tuple(c: (u8, u8, u8, f32)) -> Self {
        Self::new(c.0, c.1, c.2, (c.3.clamp(0.0, 1.0) * 255.0).round() as u8)
    }

    /// Luminância relativa (0 = preto, 1 = branco).
    pub fn luminance(self) -> f32 {
        let lin = |c: u8| {
            let c = c as f32 / 255.0;
            if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * lin(self.r) + 0.7152 * lin(self.g) + 0.0722 * lin(self.b)
    }

    /// Mistura `a` → `b` (o alfa também).
    pub fn mix(a: Rgba, b: Rgba, t: f32) -> Rgba {
        let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round().clamp(0.0, 255.0) as u8;
        Rgba::new(l(a.r, b.r), l(a.g, b.g), l(a.b, b.b), l(a.a, b.a))
    }

    /// Canais quase iguais: branco, cinzas, preto.
    fn is_neutral(self) -> bool {
        let (max, min) = (self.r.max(self.g).max(self.b), self.r.min(self.g).min(self.b));
        max - min <= 12
    }
}

// --- Tema -----------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gradient {
    Solid,
    /// De cima (fundo) para baixo (fundo final).
    Vertical,
    /// Da esquerda (fundo) para a direita (fundo final).
    Horizontal,
}

impl Gradient {
    pub const ALL: [Gradient; 3] = [Gradient::Solid, Gradient::Vertical, Gradient::Horizontal];

    pub fn key(self) -> &'static str {
        match self {
            Gradient::Solid => "solid",
            Gradient::Vertical => "vertical",
            Gradient::Horizontal => "horizontal",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Gradient::Solid => "Sólido",
            Gradient::Vertical => "Vertical",
            Gradient::Horizontal => "Horizontal",
        }
    }

    pub fn from_key(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|g| g.key().eq_ignore_ascii_case(text.trim()))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Colors {
    pub background: Rgba,
    pub background_end: Rgba,
    pub text: Rgba,
    pub text_secondary: Rgba,
    pub icon: Rgba,
    pub accent: Rgba,
    pub surface: Rgba,
    pub track: Rgba,
    pub border: Rgba,
    pub green: Rgba,
    pub yellow: Rgba,
    pub orange: Rgba,
    pub red: Rgba,
    pub blue: Rgba,
    pub purple: Rgba,
}

/// Cada cor editável: chave no JSON, rótulo e descrição na tela.
pub const COLOR_FIELDS: [(&str, &str, &str); 15] = [
    ("background", "Fundo", "Cor da ilha, da paleta e das orelhas."),
    ("background_end", "Fundo final", "Fim do gradiente (com fundo vertical ou horizontal)."),
    ("text", "Texto", "Títulos e textos principais."),
    ("text_secondary", "Texto secundário", "Legendas, datas e textos apagados."),
    ("icon", "Ícones", "Ícones e botões sem cor própria."),
    ("accent", "Destaque", "Foco do teclado, chips e realces."),
    ("surface", "Superfície", "Fundo de botões, imagens que carregam e dicas."),
    ("track", "Trilhos", "Parte vazia dos anéis e das barras de progresso."),
    ("border", "Borda", "Contorno da ilha (com espessura maior que zero)."),
    ("green", "Verde", "Sucesso, medidores baixos, \"em dia\"."),
    ("yellow", "Amarelo", "Atenção leve, medidores médios."),
    ("orange", "Laranja", "Avisos, branches, medidores altos."),
    ("red", "Vermelho", "Erros, gravação, medidores no limite."),
    ("blue", "Azul", "Informação e links."),
    ("purple", "Roxo", "Detalhes e categorias."),
];

impl Colors {
    pub fn get(&self, i: usize) -> Rgba {
        match i {
            0 => self.background,
            1 => self.background_end,
            2 => self.text,
            3 => self.text_secondary,
            4 => self.icon,
            5 => self.accent,
            6 => self.surface,
            7 => self.track,
            8 => self.border,
            9 => self.green,
            10 => self.yellow,
            11 => self.orange,
            12 => self.red,
            13 => self.blue,
            _ => self.purple,
        }
    }

    pub fn get_mut(&mut self, i: usize) -> &mut Rgba {
        match i {
            0 => &mut self.background,
            1 => &mut self.background_end,
            2 => &mut self.text,
            3 => &mut self.text_secondary,
            4 => &mut self.icon,
            5 => &mut self.accent,
            6 => &mut self.surface,
            7 => &mut self.track,
            8 => &mut self.border,
            9 => &mut self.green,
            10 => &mut self.yellow,
            11 => &mut self.orange,
            12 => &mut self.red,
            13 => &mut self.blue,
            _ => &mut self.purple,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Theme {
    pub name: String,
    pub author: String,
    pub colors: Colors,
    pub gradient: Gradient,
    /// Espessura do contorno (DIPs); 0 = sem contorno.
    pub border_width: f32,
    pub compact_radius: f32,
    pub expanded_radius: f32,
    /// Orelhas côncavas ligando o topo da tela às laterais.
    pub ears: bool,
    /// Família da fonte; vazio = Segoe UI Variable.
    pub font: String,
    /// Destaque = cor de destaque do Windows.
    pub system_accent: bool,
    /// Adapta as cores que os plugins mandam.
    pub adapt_plugin_colors: bool,
}

// Limites (também usados pelos controles da tela de configurações).
pub const BORDER_RANGE: (f32, f32) = (0.0, 3.0);
pub const COMPACT_RADIUS_RANGE: (f32, f32) = (4.0, 20.0);
pub const EXPANDED_RADIUS_RANGE: (f32, f32) = (8.0, 40.0);

impl Default for Theme {
    fn default() -> Self {
        preset("escuro").unwrap()
    }
}

impl Theme {
    pub fn clamp(&mut self) {
        let fin = |v: f32, (lo, hi): (f32, f32), d: f32| if v.is_finite() { v.clamp(lo, hi) } else { d };
        self.border_width = fin(self.border_width, BORDER_RANGE, 0.0);
        self.compact_radius = fin(self.compact_radius, COMPACT_RADIUS_RANGE, 14.0);
        self.expanded_radius = fin(self.expanded_radius, EXPANDED_RADIUS_RANGE, 28.0);
        self.name = self.name.trim().chars().take(60).collect();
        if self.name.is_empty() {
            self.name = "Sem nome".into();
        }
        self.font = self.font.trim().to_string();
    }

    /// Fundo claro (texto escuro)?
    pub fn is_light(&self) -> bool {
        self.colors.background.luminance() > 0.4
    }

    /// Cor de destaque efetiva (a do Windows, se escolhida).
    pub fn accent(&self) -> Rgba {
        if self.system_accent {
            let (r, g, b) = system_accent_rgb(self.is_light());
            Rgba::rgb(r, g, b)
        } else {
            self.colors.accent
        }
    }

    /// Raio dos cantos de um alerta (um pouco maior que o da compacta, como sempre foi).
    pub fn alert_radius(&self) -> f32 {
        self.compact_radius + 8.0
    }

    /// Cor neutra desenhada pela própria ilha, pensada para fundo preto: vira a mistura entre
    /// o fundo e o texto do tema, canal a canal (no Escuro, a própria cor).
    pub fn neutral(&self, c: Rgba) -> Rgba {
        let (bg, fg) = (self.colors.background, self.colors.text);
        let ch = |v: u8, b: u8, f: u8| (b as f32 + (f as f32 - b as f32) * v as f32 / 255.0).round().clamp(0.0, 255.0) as u8;
        Rgba::new(ch(c.r, bg.r, fg.r), ch(c.g, bg.g, fg.g), ch(c.b, bg.b, fg.b), c.a)
    }

    /// Texto principal com o alfa multiplicado.
    pub fn text(&self, alpha: f32) -> Rgba {
        self.colors.text.times(alpha)
    }

    /// Cor mandada por um plugin, adaptada ao tema (se ligado).
    pub fn adapt(&self, c: Rgba) -> Rgba {
        if !self.adapt_plugin_colors {
            return c;
        }
        if c.is_neutral() {
            return self.neutral(c);
        }
        let opaque = c.opaque();
        let reference = reference_colors();
        for (role, literals) in SEMANTIC {
            if literals.iter().any(|l| *l == opaque) {
                let mine = self.colors.get(*role);
                // Papel igual ao do Escuro: a cor do plugin fica como está.
                if mine == reference.get(*role) {
                    return c;
                }
                return Rgba { a: c.a, ..mine.opaque() }.times(mine.alpha());
            }
        }
        c
    }

    /// Destaque desenhado pela própria ilha: num tema escuro com o destaque do Escuro, a cor de
    /// sempre (`literal`); senão, o destaque do tema (com o alfa de `literal`).
    pub fn accent_or(&self, literal: Rgba) -> Rgba {
        let reference = preset(DEFAULT_ID).unwrap();
        if !self.is_light() && !self.system_accent && self.colors.accent == reference.colors.accent {
            literal
        } else {
            self.accent().times(literal.alpha())
        }
    }

    /// Cor de sistema desenhada pela própria ilha (ex.: laranja de confirmação): a do tema,
    /// se o papel dela mudou em relação ao Escuro (como `adapt`, mas sempre ligado).
    pub fn semantic(&self, literal: Rgba) -> Rgba {
        Theme { adapt_plugin_colors: true, ..self.clone() }.adapt(literal)
    }

    /// Tokens de cor (`text`, `dim`, `accent`, `green`…), com alfa opcional depois de `:`
    /// (`text:0.7`): `None` = não é um token.
    pub fn token(&self, name: &str) -> Option<Rgba> {
        let (name, alpha) = match name.split_once(':') {
            Some((n, a)) => (n, a.trim().parse::<f32>().ok().filter(|a| a.is_finite())?),
            None => (name, 1.0),
        };
        self.base_token(name).map(|c| c.times(alpha.clamp(0.0, 1.0)))
    }

    fn base_token(&self, name: &str) -> Option<Rgba> {
        let c = &self.colors;
        Some(match name.trim().to_ascii_lowercase().as_str() {
            "text" | "fg" | "foreground" => c.text,
            "white" => c.text.times(0.95),
            "dim" | "muted" | "secondary" => c.text_secondary,
            "icon" => c.icon,
            "accent" => self.accent(),
            "surface" => c.surface,
            "track" => c.track,
            "background" | "bg" => c.background,
            "border" => c.border,
            "green" | "success" => c.green,
            "yellow" => c.yellow,
            "orange" | "warning" => c.orange,
            "red" | "danger" | "error" => c.red,
            "blue" | "info" => c.blue,
            "purple" => c.purple,
            _ => return None,
        })
    }

    /// Adapta as cores neutras de um SVG (`fill="#…"`, `stroke="#…"`) ao tema.
    pub fn adapt_svg<'a>(&self, svg: &'a str) -> std::borrow::Cow<'a, str> {
        if !self.adapt_plugin_colors || self.neutral(Rgba::rgb(255, 255, 255)) == Rgba::rgb(255, 255, 255) && self.neutral(Rgba::rgb(0, 0, 0)) == Rgba::rgb(0, 0, 0) {
            return std::borrow::Cow::Borrowed(svg);
        }
        let mut out = String::with_capacity(svg.len());
        let mut rest = svg;
        let mut changed = false;
        while let Some(i) = rest.find('#') {
            let (before, after) = rest.split_at(i);
            out.push_str(before);
            // Só valores de atributos de cor: `fill="#`, `stroke='#`, `stop-color="#`, `color:#`.
            let attr = before.trim_end_matches(['"', '\'', ' ', ':']).to_ascii_lowercase();
            let is_color_attr = ["fill=", "stroke=", "stop-color=", "fill", "stroke", "color"].iter().any(|a| attr.ends_with(a));
            let len = after[1..].chars().take_while(|c| c.is_ascii_hexdigit()).count();
            match (is_color_attr && matches!(len, 3 | 6 | 8)).then(|| Rgba::parse(&after[..=len])).flatten() {
                Some(color) if color.is_neutral() => {
                    out.push_str(&self.neutral(color).hex());
                    changed = true;
                    rest = &after[len + 1..];
                }
                _ => {
                    out.push('#');
                    rest = &after[1..];
                }
            }
        }
        out.push_str(rest);
        if changed {
            std::borrow::Cow::Owned(out)
        } else {
            std::borrow::Cow::Borrowed(svg)
        }
    }

    // --- JSON (importar/exportar) -----------------------------------------------------------

    pub fn to_json(&self) -> String {
        let mut colors = Map::new();
        for (i, (key, ..)) in COLOR_FIELDS.iter().enumerate() {
            colors.insert(key.to_string(), json!(self.colors.get(i).hex()));
        }
        let round = |v: f32| (v * 10.0).round() / 10.0;
        let value = json!({
            "format": FORMAT,
            "version": 1,
            "name": self.name,
            "author": self.author,
            "colors": colors,
            "gradient": self.gradient.key(),
            "border_width": round(self.border_width),
            "shape": {
                "compact_radius": round(self.compact_radius),
                "expanded_radius": round(self.expanded_radius),
                "ears": self.ears,
            },
            "font": self.font,
            "system_accent": self.system_accent,
            "adapt_plugin_colors": self.adapt_plugin_colors,
        });
        serde_json::to_string_pretty(&value).unwrap_or_default()
    }

    /// Lê um tema. Campos ausentes vêm do Escuro; cores inválidas também (e são contadas no
    /// erro só se nada for aproveitável).
    pub fn from_json(text: &str) -> Result<Theme, String> {
        let text = text.trim_start_matches('\u{FEFF}');
        let value: Value = serde_json::from_str(text).map_err(|e| format!("não é um JSON válido ({e})"))?;
        let Value::Object(obj) = value else { return Err("o arquivo não descreve um tema".into()) };
        if let Some(format) = obj.get("format").and_then(Value::as_str) {
            if format != FORMAT && format != LEGACY_FORMAT {
                return Err(format!("formato desconhecido: {format}"));
            }
        }
        let colors = obj.get("colors").and_then(Value::as_object);
        if colors.is_none() && !obj.contains_key("name") {
            return Err("o arquivo não descreve um tema (faltam \"colors\" e \"name\")".into());
        }
        let mut theme = Theme::default();
        theme.name = String::new();
        if let Some(name) = obj.get("name").and_then(Value::as_str) {
            theme.name = name.to_string();
        }
        if let Some(author) = obj.get("author").and_then(Value::as_str) {
            theme.author = author.to_string();
        }
        if let Some(colors) = colors {
            for (i, (key, ..)) in COLOR_FIELDS.iter().enumerate() {
                if let Some(c) = colors.get(*key).and_then(Value::as_str).and_then(Rgba::parse) {
                    *theme.colors.get_mut(i) = c;
                }
            }
        }
        if let Some(g) = obj.get("gradient").and_then(Value::as_str).and_then(Gradient::from_key) {
            theme.gradient = g;
        }
        let num = |v: Option<&Value>| v.and_then(Value::as_f64).map(|n| n as f32);
        if let Some(v) = num(obj.get("border_width")) {
            theme.border_width = v;
        }
        if let Some(shape) = obj.get("shape").and_then(Value::as_object) {
            if let Some(v) = num(shape.get("compact_radius")) {
                theme.compact_radius = v;
            }
            if let Some(v) = num(shape.get("expanded_radius")) {
                theme.expanded_radius = v;
            }
            if let Some(v) = shape.get("ears").and_then(Value::as_bool) {
                theme.ears = v;
            }
        }
        if let Some(font) = obj.get("font").and_then(Value::as_str) {
            theme.font = font.to_string();
        }
        if let Some(v) = obj.get("system_accent").and_then(Value::as_bool) {
            theme.system_accent = v;
        }
        if let Some(v) = obj.get("adapt_plugin_colors").and_then(Value::as_bool) {
            theme.adapt_plugin_colors = v;
        }
        theme.clamp();
        Ok(theme)
    }
}

const FORMAT: &str = "lintel-theme";
/// Formato dos arquivos de antes do nome Lintel (ainda importados).
const LEGACY_FORMAT: &str = "dynamic-island-theme";

/// Cores de sistema que os plugins costumam mandar, por papel (índice em `COLOR_FIELDS`).
const SEMANTIC: &[(usize, &[Rgba])] = &[
    (9, &[Rgba::rgb(0x30, 0xD1, 0x58), Rgba::rgb(0x34, 0xD3, 0x99), Rgba::rgb(0x34, 0xC7, 0x59), Rgba::rgb(0x22, 0xC5, 0x5E)]),
    (10, &[Rgba::rgb(0xFF, 0xD6, 0x0A), Rgba::rgb(0xFB, 0xBF, 0x24), Rgba::rgb(0xFA, 0xCC, 0x15), Rgba::rgb(0xFF, 0xCC, 0x00)]),
    (11, &[Rgba::rgb(0xFF, 0x9F, 0x0A), Rgba::rgb(0xFB, 0x92, 0x3C), Rgba::rgb(0xFF, 0x95, 0x00), Rgba::rgb(0xFF, 0xB4, 0x6B)]),
    (12, &[Rgba::rgb(0xFF, 0x45, 0x3A), Rgba::rgb(0xF8, 0x71, 0x71), Rgba::rgb(0xFF, 0x3B, 0x30), Rgba::rgb(0xEF, 0x44, 0x44)]),
    (13, &[Rgba::rgb(0x0A, 0x84, 0xFF), Rgba::rgb(0x64, 0xD2, 0xFF), Rgba::rgb(0x00, 0x7A, 0xFF), Rgba::rgb(0x60, 0xA5, 0xFA)]),
    (14, &[Rgba::rgb(0xBF, 0x5A, 0xF2), Rgba::rgb(0xAF, 0x52, 0xDE), Rgba::rgb(0xA7, 0x8B, 0xFA), Rgba::rgb(0x5E, 0x5C, 0xE6)]),
];

// --- Prontos --------------------------------------------------------------------------------

/// (id, nome, cores em hex na ordem de `COLOR_FIELDS`).
type PresetSpec = (&'static str, &'static str, [&'static str; 15]);

#[rustfmt::skip]
const PRESETS: &[PresetSpec] = &[
    ("escuro", "Escuro", ["#000000", "#1C1C1E", "#FFFFFF", "#FFFFFF8F", "#FFFFFFEB", "#60CDFF", "#2A2A32", "#FFFFFF2E", "#FFFFFF40", "#34D399", "#FBBF24", "#FB923C", "#F87171", "#64D2FF", "#BF5AF2"]),
    ("claro", "Claro", ["#F5F5F7", "#E5E5EA", "#1C1C1E", "#1C1C1E8C", "#1C1C1EE0", "#0A64D6", "#E3E3E8", "#1C1C1E24", "#00000026", "#1F9D55", "#B7791F", "#DD6B20", "#D93025", "#0A64D6", "#8E44AD"]),
    ("dracula", "Dracula", ["#282A36", "#1E1F29", "#F8F8F2", "#A4ACCC", "#F8F8F2", "#BD93F9", "#44475A", "#44475A", "#6272A4", "#50FA7B", "#F1FA8C", "#FFB86C", "#FF5555", "#8BE9FD", "#FF79C6"]),
    ("monokai", "Monokai", ["#272822", "#1E1F1C", "#F8F8F2", "#A59F85", "#F8F8F2", "#66D9EF", "#3E3D32", "#49483E", "#75715E", "#A6E22E", "#E6DB74", "#FD971F", "#F92672", "#66D9EF", "#AE81FF"]),
    ("sublime", "Sublime (Mariana)", ["#303841", "#262C33", "#D8DEE9", "#A6ACB9", "#D8DEE9", "#6699CC", "#3B4550", "#4F5B66", "#65737E", "#99C794", "#FAC863", "#F99157", "#EC5F67", "#6699CC", "#C594C5"]),
    ("one-dark", "One Dark", ["#282C34", "#21252B", "#ABB2BF", "#7F848E", "#ABB2BF", "#61AFEF", "#3E4451", "#3E4451", "#4B5263", "#98C379", "#E5C07B", "#D19A66", "#E06C75", "#61AFEF", "#C678DD"]),
    ("nord", "Nord", ["#2E3440", "#3B4252", "#ECEFF4", "#9AA5B8", "#E5E9F0", "#88C0D0", "#3B4252", "#434C5E", "#4C566A", "#A3BE8C", "#EBCB8B", "#D08770", "#BF616A", "#81A1C1", "#B48EAD"]),
    ("solarized-dark", "Solarized Dark", ["#002B36", "#073642", "#EEE8D5", "#93A1A1", "#EEE8D5", "#268BD2", "#073642", "#0E4452", "#586E75", "#859900", "#B58900", "#CB4B16", "#DC322F", "#268BD2", "#6C71C4"]),
    ("solarized-light", "Solarized Light", ["#FDF6E3", "#EEE8D5", "#073642", "#657B83", "#073642", "#268BD2", "#EEE8D5", "#E4DDC8", "#93A1A1", "#859900", "#B58900", "#CB4B16", "#DC322F", "#268BD2", "#6C71C4"]),
    ("gruvbox-dark", "Gruvbox Dark", ["#282828", "#1D2021", "#EBDBB2", "#A89984", "#EBDBB2", "#83A598", "#3C3836", "#504945", "#665C54", "#B8BB26", "#FABD2F", "#FE8019", "#FB4934", "#83A598", "#D3869B"]),
    ("tokyo-night", "Tokyo Night", ["#1A1B26", "#16161E", "#C0CAF5", "#9AA5CE", "#C0CAF5", "#7AA2F7", "#292E42", "#3B4261", "#414868", "#9ECE6A", "#E0AF68", "#FF9E64", "#F7768E", "#7AA2F7", "#BB9AF7"]),
    ("catppuccin-mocha", "Catppuccin Mocha", ["#1E1E2E", "#181825", "#CDD6F4", "#A6ADC8", "#CDD6F4", "#CBA6F7", "#313244", "#45475A", "#585B70", "#A6E3A1", "#F9E2AF", "#FAB387", "#F38BA8", "#89B4FA", "#CBA6F7"]),
    ("catppuccin-latte", "Catppuccin Latte", ["#EFF1F5", "#E6E9EF", "#4C4F69", "#6C6F85", "#4C4F69", "#8839EF", "#CCD0DA", "#BCC0CC", "#ACB0BE", "#40A02B", "#DF8E1D", "#FE640B", "#D20F39", "#1E66F5", "#8839EF"]),
    ("github-dark", "GitHub Dark", ["#0D1117", "#161B22", "#E6EDF3", "#8D96A0", "#E6EDF3", "#2F81F7", "#21262D", "#30363D", "#30363D", "#3FB950", "#D29922", "#DB6D28", "#F85149", "#58A6FF", "#BC8CFF"]),
    ("github-light", "GitHub Light", ["#FFFFFF", "#F6F8FA", "#1F2328", "#656D76", "#1F2328", "#0969DA", "#EAEEF2", "#D0D7DE", "#D0D7DE", "#1A7F37", "#9A6700", "#BC4C00", "#CF222E", "#0969DA", "#8250DF"]),
    ("rose-pine", "Rosé Pine", ["#191724", "#1F1D2E", "#E0DEF4", "#908CAA", "#E0DEF4", "#C4A7E7", "#26233A", "#403D52", "#524F67", "#9CCFD8", "#F6C177", "#EBBCBA", "#EB6F92", "#3E8FB0", "#C4A7E7"]),
    ("night-owl", "Night Owl", ["#011627", "#0B2942", "#D6DEEB", "#8BA3BA", "#D6DEEB", "#82AAFF", "#1D3B53", "#1D3B53", "#5F7E97", "#ADDB67", "#ECC48D", "#F78C6C", "#EF5350", "#82AAFF", "#C792EA"]),
    ("ayu-mirage", "Ayu Mirage", ["#1F2430", "#171B24", "#CBCCC6", "#8A9199", "#CBCCC6", "#FFCC66", "#33415E", "#343F4C", "#707A8C", "#BAE67E", "#FFD580", "#FFA759", "#F28779", "#5CCFE6", "#D4BFFF"]),
    ("alto-contraste", "Alto contraste", ["#000000", "#000000", "#FFFFFF", "#FFFFFF", "#FFFFFF", "#FFFF00", "#1A1A1A", "#FFFFFF80", "#FFFFFF", "#3FF23F", "#FFFF00", "#FFA500", "#FF4040", "#00BFFF", "#FF80FF"]),
];

pub const DEFAULT_ID: &str = "escuro";

fn build_preset(spec: &PresetSpec) -> Theme {
    let (id, name, hex) = spec;
    let parse = |i: usize| Rgba::parse(hex[i]).unwrap_or(Rgba::rgb(255, 0, 255));
    let colors = Colors {
        background: parse(0),
        background_end: parse(1),
        text: parse(2),
        text_secondary: parse(3),
        icon: parse(4),
        accent: parse(5),
        surface: parse(6),
        track: parse(7),
        border: parse(8),
        green: parse(9),
        yellow: parse(10),
        orange: parse(11),
        red: parse(12),
        blue: parse(13),
        purple: parse(14),
    };
    let mut theme = Theme {
        name: name.to_string(),
        author: String::new(),
        colors,
        gradient: Gradient::Solid,
        border_width: 0.0,
        compact_radius: 14.0,
        expanded_radius: 28.0,
        ears: true,
        font: String::new(),
        // O Escuro e o Claro seguem o Windows; os outros têm o destaque da paleta deles.
        system_accent: *id == "claro",
        adapt_plugin_colors: true,
    };
    if *id == "alto-contraste" {
        theme.border_width = 1.5;
    }
    theme
}

/// Tema pronto pelo id.
pub fn preset(id: &str) -> Option<Theme> {
    PRESETS.iter().find(|(pid, ..)| *pid == id).map(build_preset)
}

/// Cores do Escuro (referência para saber se um papel mudou).
fn reference_colors() -> Colors {
    thread_local! {
        static REFERENCE: Colors = build_preset(&PRESETS[0]).colors;
    }
    REFERENCE.with(|c| *c)
}

/// Cor de destaque do Windows: tom claro em fundo escuro, tom escuro em fundo claro.
pub fn system_accent_rgb(light_background: bool) -> (u8, u8, u8) {
    use windows::UI::ViewManagement::{UIColorType, UISettings};
    let (kind, fallback) = if light_background {
        (UIColorType::AccentDark1, (0x00, 0x5F, 0xB8))
    } else {
        (UIColorType::AccentLight2, (0x99, 0xEB, 0xFF))
    };
    UISettings::new().and_then(|ui| ui.GetColorValue(kind)).map(|c| (c.R, c.G, c.B)).unwrap_or(fallback)
}

// --- Tema ativo -----------------------------------------------------------------------------

thread_local! {
    static CURRENT: RefCell<Theme> = RefCell::new(Theme::default());
    /// Tema do usuário com mudanças ainda não gravadas: (slug, tema).
    static PENDING: RefCell<Option<(String, Theme)>> = const { RefCell::new(None) };
}

/// Cópia do tema ativo.
pub fn current() -> Theme {
    CURRENT.with(|c| c.borrow().clone())
}

/// Lê algo do tema ativo sem copiá-lo.
pub fn with<R>(f: impl FnOnce(&Theme) -> R) -> R {
    CURRENT.with(|c| f(&c.borrow()))
}

/// Troca o tema ativo. `true` = mudou.
pub fn set(theme: Theme) -> bool {
    CURRENT.with(|c| {
        let mut cur = c.borrow_mut();
        if *cur == theme {
            return false;
        }
        *cur = theme;
        true
    })
}

// --- Temas guardados ------------------------------------------------------------------------

/// Um tema disponível: id (`dracula` ou `user:<slug>`), o tema e se é pronto.
#[derive(Clone, Debug)]
pub struct Entry {
    pub id: String,
    pub theme: Theme,
    pub builtin: bool,
}

/// Pasta dos temas do usuário.
pub fn dir() -> PathBuf {
    Config::data_dir().join("themes")
}

fn user_path(slug: &str) -> PathBuf {
    dir().join(format!("{slug}.json"))
}

pub fn user_id(slug: &str) -> String {
    format!("user:{slug}")
}

/// Slug de um id do usuário (`user:<slug>`).
pub fn user_slug(id: &str) -> Option<&str> {
    id.strip_prefix("user:").filter(|s| !s.is_empty())
}

/// Nome de arquivo a partir do nome do tema: minúsculas, sem acentos, com hífens.
pub fn slugify(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        let c = match c {
            'á' | 'à' | 'â' | 'ã' | 'ä' | 'Á' | 'À' | 'Â' | 'Ã' | 'Ä' => 'a',
            'é' | 'ê' | 'è' | 'ë' | 'É' | 'Ê' | 'È' | 'Ë' => 'e',
            'í' | 'î' | 'ì' | 'ï' | 'Í' | 'Î' | 'Ì' | 'Ï' => 'i',
            'ó' | 'ô' | 'õ' | 'ò' | 'ö' | 'Ó' | 'Ô' | 'Õ' | 'Ò' | 'Ö' => 'o',
            'ú' | 'û' | 'ù' | 'ü' | 'Ú' | 'Û' | 'Ù' | 'Ü' => 'u',
            'ç' | 'Ç' => 'c',
            'ñ' | 'Ñ' => 'n',
            c => c,
        };
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let out = out.trim_end_matches('-').chars().take(48).collect::<String>();
    if out.is_empty() { "tema".into() } else { out }
}

/// Todos os temas: os prontos, depois os do usuário (por nome).
pub fn list() -> Vec<Entry> {
    let mut out: Vec<Entry> =
        PRESETS.iter().map(|spec| Entry { id: spec.0.to_string(), theme: build_preset(spec), builtin: true }).collect();
    out.extend(user_themes());
    out
}

fn user_themes() -> Vec<Entry> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir()) else { return out };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Some(slug) = path.file_stem().and_then(|s| s.to_str()).map(String::from) else { continue };
        if let Some(theme) = read_user(&slug) {
            out.push(Entry { id: user_id(&slug), theme, builtin: false });
        }
    }
    out.sort_by_key(|e| e.theme.name.to_lowercase());
    out
}

fn read_user(slug: &str) -> Option<Theme> {
    // Mudança ainda não gravada: vale a da memória.
    if let Some(theme) = PENDING.with(|p| p.borrow().as_ref().filter(|(s, _)| s == slug).map(|(_, t)| t.clone())) {
        return Some(theme);
    }
    let text = std::fs::read_to_string(user_path(slug)).ok()?;
    Theme::from_json(&text).ok()
}

/// O tema de um id (`None` = não existe).
pub fn load(id: &str) -> Option<Theme> {
    match user_slug(id) {
        Some(slug) => read_user(slug),
        None => preset(id),
    }
}

/// Um slug livre para o nome (`dracula`, `dracula-2`…).
fn free_slug(name: &str) -> String {
    let base = slugify(name);
    let taken = |s: &str| user_path(s).exists() || PENDING.with(|p| p.borrow().as_ref().is_some_and(|(x, _)| x == s));
    if !taken(&base) {
        return base;
    }
    (2..).map(|n| format!("{base}-{n}")).find(|s| !taken(s)).unwrap()
}

/// Um nome que nenhum tema usa ainda ("Dracula" → "Dracula (2)").
pub fn free_name(name: &str) -> String {
    let names: Vec<String> = list().into_iter().map(|e| e.theme.name.to_lowercase()).collect();
    let name = name.trim();
    if !names.contains(&name.to_lowercase()) {
        return name.to_string();
    }
    (2..).map(|n| format!("{name} ({n})")).find(|s| !names.contains(&s.to_lowercase())).unwrap()
}

fn write_atomic(path: &PathBuf, text: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)
}

/// Cria um tema do usuário (nome sem repetir) e grava na hora. Devolve o id.
pub fn create(mut theme: Theme) -> std::io::Result<String> {
    theme.clamp();
    theme.name = free_name(&theme.name);
    let slug = free_slug(&theme.name);
    write_atomic(&user_path(&slug), &theme.to_json())?;
    Ok(user_id(&slug))
}

/// Guarda mudanças num tema do usuário; o arquivo é gravado por `flush` (com atraso, para
/// arrastar um slider não regravar a cada passo).
pub fn stage(slug: &str, mut theme: Theme) {
    theme.clamp();
    let previous = PENDING.with(|p| p.borrow_mut().replace((slug.to_string(), theme)));
    // Mudou de tema no meio: o anterior é gravado já.
    if let Some((old, t)) = previous.filter(|(old, _)| old != slug) {
        let _ = write_atomic(&user_path(&old), &t.to_json());
    }
}

/// Grava a mudança pendente, se houver.
pub fn flush() {
    if let Some((slug, theme)) = PENDING.with(|p| p.borrow_mut().take()) {
        if let Err(e) = write_atomic(&user_path(&slug), &theme.to_json()) {
            eprintln!("não foi possível salvar o tema {slug}: {e}");
        }
    }
}

/// Apaga um tema do usuário.
pub fn delete(slug: &str) -> std::io::Result<()> {
    PENDING.with(|p| {
        let mut p = p.borrow_mut();
        if p.as_ref().is_some_and(|(s, _)| s == slug) {
            *p = None;
        }
    });
    std::fs::remove_file(user_path(slug))
}

/// Exporta para um arquivo qualquer.
pub fn export(theme: &Theme, path: &std::path::Path) -> std::io::Result<()> {
    std::fs::write(path, theme.to_json())
}

/// Importa um JSON (de arquivo ou da área de transferência) como tema do usuário. Devolve
/// (id, nome final).
pub fn import(text: &str) -> Result<(String, String), String> {
    let theme = Theme::from_json(text)?;
    let id = create(theme).map_err(|e| format!("não foi possível salvar ({e})"))?;
    let name = load(&id).map(|t| t.name).unwrap_or_default();
    Ok((id, name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cores() {
        assert_eq!(Rgba::parse("#fff"), Some(Rgba::rgb(255, 255, 255)));
        assert_eq!(Rgba::parse("282A36"), Some(Rgba::rgb(0x28, 0x2A, 0x36)));
        assert_eq!(Rgba::parse("#FFFFFF80").unwrap().a, 0x80);
        assert_eq!(Rgba::parse("#12345"), None);
        assert_eq!(Rgba::parse("#GGGGGG"), None);
        assert_eq!(Rgba::rgb(1, 2, 3).hex(), "#010203");
        assert_eq!(Rgba::new(1, 2, 3, 4).hex(), "#01020304");
    }

    #[test]
    fn todos_os_prontos_validos() {
        for spec in PRESETS {
            for hex in spec.2 {
                assert!(Rgba::parse(hex).is_some(), "{} tem cor inválida {hex}", spec.0);
            }
        }
        assert!(!preset("escuro").unwrap().is_light());
        assert!(preset("github-light").unwrap().is_light());
    }

    #[test]
    fn json_ida_e_volta() {
        let mut t = preset("dracula").unwrap();
        t.gradient = Gradient::Horizontal;
        t.border_width = 1.5;
        t.ears = false;
        t.font = "Cascadia Code".into();
        t.colors.text = Rgba::new(1, 2, 3, 200);
        let back = Theme::from_json(&t.to_json()).unwrap();
        assert_eq!(back, t);
    }

    #[test]
    fn json_parcial_e_invalido() {
        let t = Theme::from_json(r##"{"name": "Meu", "colors": {"background": "#123456", "text": "nada"}, "border_width": 99}"##).unwrap();
        assert_eq!(t.name, "Meu");
        assert_eq!(t.colors.background, Rgba::rgb(0x12, 0x34, 0x56));
        // Cor inválida e ausentes: as do Escuro.
        assert_eq!(t.colors.text, Theme::default().colors.text);
        assert_eq!(t.colors.red, Theme::default().colors.red);
        assert_eq!(t.border_width, BORDER_RANGE.1);
        assert!(Theme::from_json("[1, 2]").is_err());
        assert!(Theme::from_json("{\"a\": 1}").is_err());
        assert!(Theme::from_json("isso não é json").is_err());
        assert!(Theme::from_json(r#"{"format": "outro", "name": "x"}"#).is_err());
        // Arquivos de antes do nome Lintel continuam entrando.
        assert_eq!(Theme::from_json(r#"{"format": "dynamic-island-theme", "name": "Antigo"}"#).unwrap().name, "Antigo");
    }

    #[test]
    fn escuro_nao_muda_as_cores_dos_plugins() {
        let t = Theme::default();
        for hex in ["#FFFFFF", "#FFFFFFB0", "#E5E5EA", "#8E8E93", "#1C1C1E", "#30D158", "#F87171", "#F7DF1E"] {
            let c = Rgba::parse(hex).unwrap();
            assert_eq!(t.adapt(c), c, "{hex}");
        }
        let svg = r##"<svg><path fill="#E5E5EA" d="M0 0"/></svg>"##;
        assert_eq!(t.adapt_svg(svg), svg);
    }

    #[test]
    fn tema_claro_adapta() {
        let t = preset("github-light").unwrap();
        // Branco vira o texto (escuro); preto vira o fundo.
        assert_eq!(t.adapt(Rgba::rgb(255, 255, 255)), t.colors.text);
        assert_eq!(t.adapt(Rgba::new(255, 255, 255, 0x80)), Rgba { a: 0x80, ..t.colors.text });
        assert_eq!(t.adapt(Rgba::rgb(0, 0, 0)), t.colors.background);
        // Verde de sistema vira o verde do tema; cor de marca fica.
        assert_eq!(t.adapt(Rgba::rgb(0x30, 0xD1, 0x58)), t.colors.green);
        let brand = Rgba::rgb(0xF7, 0xDF, 0x1E);
        assert_eq!(t.adapt(brand), brand);
        let svg = t.adapt_svg(r##"<svg><path fill="#FFFFFF" d="M0 0"/><path fill="#F7DF1E"/></svg>"##);
        assert!(svg.contains(&t.colors.text.hex()), "{svg}");
        assert!(svg.contains("#F7DF1E"));
        let mut off = t.clone();
        off.adapt_plugin_colors = false;
        assert_eq!(off.adapt(Rgba::rgb(255, 255, 255)), Rgba::rgb(255, 255, 255));
    }

    #[test]
    fn slugs() {
        assert_eq!(slugify("Rosé Pine (personalizado)"), "rose-pine-personalizado");
        assert_eq!(slugify("   "), "tema");
        let t = Theme::default();
        assert_eq!(t.token("text:0.5"), Some(Rgba::new(255, 255, 255, 128)));
        assert_eq!(t.token("nada"), None);
        assert_eq!(t.token("text:x"), None);
        assert_eq!(user_slug("user:abc"), Some("abc"));
        assert_eq!(user_slug("dracula"), None);
    }
}
