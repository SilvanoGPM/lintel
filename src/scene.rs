//! Cena: desenha dentro da ilha a interface declarativa ([`Node`]) que os plugins mandam.
//!
//! Três camadas, como antes no widget de mídia: compacta, alerta e expandida (cada uma com
//! fade próprio). Um nó com a mesma `key` na compacta e na expandida vira um visual só, que
//! "morfa" entre as duas posições com a mesma mola da ilha (ex.: a capa do álbum).
//!
//! Cada tipo de nó vira visuals da Composition: texto/ícones/SVG em superfícies D2D;
//! medidores, progresso, equalizer, spinner e bolinhas com shapes e animações que rodam no
//! compositor (o app não redesenha nada a cada quadro).

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};

use island_sdk::{Alert, Align, ButtonStyle, Node, NodeKind, TextStyle};
use windows::core::{Interface, Result, HSTRING};
use windows::Foundation::TimeSpan;
use windows::UI::Color;
use windows::UI::Composition::{
    AnimationIterationBehavior, CompositionColorBrush, CompositionDrawingSurface, CompositionEllipseGeometry,
    CompositionLineGeometry, CompositionObject, CompositionRoundedRectangleGeometry, CompositionSpriteShape,
    CompositionStretch, CompositionStrokeCap, Compositor, ContainerVisual, ShapeVisual, SpriteVisual,
};
/// Altura da área de toque de uma barra arrastável (a barra em si continua fina).
const SEEK_HIT_H: f32 = 16.0;
/// Diâmetro do marcador da barra arrastável.
const SEEK_KNOB: f32 = 12.0;
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::DirectWrite::{
    IDWriteTextFormat, DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING,
};
use windows::Win32::Graphics::Imaging::IWICBitmap;
use windows_numerics::{Vector2, Vector3};

use crate::compositor::{animation_factor, spring_to, stop, tween_to, Spring, Value};
use crate::island::Shape;
use crate::plugins::{Content, Placed};
use crate::render::{rect, rgba, Graphics};
use crate::theme::{self, Rgba};

// Medidas (DIPs).
pub const COMPACT_H: f32 = 34.0;
pub const IDLE_W: f32 = 248.0;
/// Largura padrão da expandida (a real vem da configuração).
pub const EXPANDED_W: f32 = 520.0;
/// Largura máxima padrão da compacta (a real vem da configuração).
pub const COMPACT_MAX_W: f32 = 760.0;
/// Menor espaço livre no meio da compacta quando a largura máxima aperta.
const MIN_CENTER_GAP: f32 = 48.0;
/// Espaço mínimo entre os lados quando eles deixam de ser simétricos (largura bem apertada).
const TIGHT_GAP: f32 = 18.0;
/// Menor largura a que um texto da compacta (ex.: título da mídia) encolhe antes de sair.
const MIN_TEXT_W: f32 = 48.0;
pub const MIN_EXPANDED_H: f32 = 132.0;
pub const MAX_EXPANDED_H: f32 = 520.0;
const SIDE_PAD: f32 = 11.0;
/// Espaço livre no meio da ilha compacta (a área "da câmera").
const CENTER_GAP: f32 = 390.0;
const ITEM_GAP: f32 = 8.0;
/// Folga extra de cada lado quando o conteúdo de um lado só fica centralizado.
const CENTERED_PAD: f32 = 14.0;
const ALERT_MIN_W: f32 = 330.0;
const ALERT_MAX_W: f32 = 580.0;
const ALERT_PAD: f32 = 16.0;
const EXP_PAD_X: f32 = 20.0;
const EXP_PAD_TOP: f32 = 14.0;
const EXP_PAD_BOTTOM: f32 = 18.0;
const SECTION_GAP: f32 = 16.0;

/// Mudanças de posição dos itens dentro de uma camada visível.
const SPRING_ITEM: Spring = Spring { response_s: 0.45, damping: 0.86 };

const PLAIN_HOVER: f32 = 0.14;
/// Ícone ao lado da legenda de um anel com valor (DIPs).
const CAPTION_ICON: f32 = 12.0;
const SUBTLE_BG: f32 = 0.10;
const SUBTLE_HOVER: f32 = 0.2;

/// Estado de layout da ilha passado à cena.
#[derive(Clone, Copy)]
pub struct Layout {
    pub expanded: bool,
    pub compact: Shape,
    pub expanded_shape: Shape,
    /// `None` = aplicar sem animação (início, mudança de DPI).
    pub spring: Option<Spring>,
}

#[derive(Clone, Copy, Debug, PartialEq, Default)]
struct R {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl R {
    fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x <= self.x + self.w && y >= self.y && y <= self.y + self.h
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
enum LayerId {
    Compact,
    Alert,
    Expanded,
    /// Elemento compartilhado entre compacta e expandida (coordenadas da janela).
    Shared,
}

/// Um nó folha já posicionado (DIPs, relativo à camada).
struct Leaf {
    key: String,
    kind: NodeKind,
    action: Option<(String, String)>,
    tooltip: Option<String>,
    r: R,
}

/// Área com dica (px locais da camada).
struct Tip {
    layer: LayerId,
    r: R,
    text: String,
}

struct Hit {
    layer: LayerId,
    r: R,
    plugin: String,
    action: String,
    key: Option<String>,
    /// Barra arrastável (o clique vira posição).
    seek: bool,
}

enum Body {
    Drawn { sprite: SpriteVisual, surface: CompositionDrawingSurface },
    Image { sprite: SpriteVisual, surface: CompositionDrawingSurface, geo: CompositionRoundedRectangleGeometry },
    Ring { shape: ShapeVisual, track: CompositionEllipseGeometry, arc: CompositionEllipseGeometry, brush: CompositionColorBrush, overlay: SpriteVisual, surface: CompositionDrawingSurface, value: f32 },
    /// `track` é a raiz (sem cor); `rail` é a barra fina centralizada; `knob`, o marcador
    /// (barras arrastáveis), segue o fim do preenchimento por expressão no compositor.
    Progress {
        track: SpriteVisual,
        rail: SpriteVisual,
        geo: CompositionRoundedRectangleGeometry,
        fill: SpriteVisual,
        brush: CompositionColorBrush,
        knob: Option<(SpriteVisual, CompositionRoundedRectangleGeometry)>,
        bar_h: f32,
    },
    Equalizer { bars: Vec<(SpriteVisual, CompositionRoundedRectangleGeometry)>, brush: CompositionColorBrush, playing: Option<bool> },
    Button { bg: SpriteVisual, geo: CompositionRoundedRectangleGeometry, bg_brush: CompositionColorBrush, sprite: SpriteVisual, surface: CompositionDrawingSurface, style: ButtonStyle },
    Spinner { shape: ShapeVisual, brush: CompositionColorBrush },
    Burst {
        shape: ShapeVisual,
        rays: Vec<(CompositionSpriteShape, CompositionLineGeometry)>,
        brush: CompositionColorBrush,
        animated: Option<bool>,
        blink: Option<bool>,
    },
    Dot { sprite: SpriteVisual, geo: CompositionRoundedRectangleGeometry, brush: CompositionColorBrush, pulse: Option<bool> },
}

struct Elem {
    tag: &'static str,
    layer: LayerId,
    visual: ContainerVisual,
    body: Body,
    /// Assinatura do conteúdo desenhado (para não redesenhar à toa).
    sig: u64,
    /// Tamanho (px) das superfícies.
    px: (f32, f32),
    /// Retângulos por camada (DIPs, relativos à camada). Compartilhados têm os dois.
    rc: Option<R>,
    re: Option<R>,
    seen: bool,
}

struct Fonts {
    styles: HashMap<TextStyle, IDWriteTextFormat>,
    icons: HashMap<u32, IDWriteTextFormat>,
    icon_family: &'static str,
}

pub struct Scene {
    c: Compositor,
    g: Graphics,
    scale: f32,
    fonts: Fonts,
    _root: ContainerVisual,
    layers: HashMap<LayerId, ContainerVisual>,
    elems: HashMap<String, Elem>,
    images: HashMap<u64, IWICBitmap>,
    content: Content,
    alert: Option<(String, Alert)>,
    /// Rótulo do atalho da paleta (dica na ilha expandida vazia).
    pub palette_hint: String,
    compact: (f32, f32, f32),
    expanded_h: f32,
    /// Largura da expandida e máxima da compacta (DIPs), da configuração.
    expanded_w: f32,
    compact_max: f32,
    hits: Vec<Hit>,
    tips: Vec<Tip>,
    hovered: Option<String>,
    expanded: bool,
    /// Item com o foco do teclado na expandida: (plugin, ação).
    focus: Option<(String, String)>,
    /// Anel de foco (criado na primeira vez que o teclado é usado).
    focus_ring: Option<(ShapeVisual, CompositionRoundedRectangleGeometry)>,
    /// Barra arrastável sendo arrastada (chave): as atualizações do plugin esperam soltar.
    seeking: Option<String>,
    /// Última geometria recebida (para converter cliques em coordenadas da camada).
    shapes: Option<(Shape, Shape)>,
}

fn hash<T: Hash>(value: T) -> u64 {
    let mut h = DefaultHasher::new();
    value.hash(&mut h);
    h.finish()
}

fn hash_f(values: &[f32]) -> u64 {
    hash(values.iter().map(|v| (v * 100.0).round() as i64).collect::<Vec<_>>())
}

/// "E768" (código hex de um glifo) vira o caractere; o resto (emoji, texto) fica igual.
fn glyph(s: &str) -> String {
    if (4..=5).contains(&s.len()) && s.chars().all(|c| c.is_ascii_hexdigit()) {
        if let Some(ch) = u32::from_str_radix(s, 16).ok().and_then(char::from_u32) {
            return ch.to_string();
        }
    }
    s.to_string()
}

/// Cor mandada por um plugin: `#RRGGBB`, `#RRGGBBAA` ou um token do tema (`text`, `dim`,
/// `accent`, `green`…, ver `Theme::token`). As literais são adaptadas ao tema, se ligado.
/// `default` já vem nas cores do tema.
pub fn parse_color(s: Option<&str>, default: (u8, u8, u8, f32)) -> (u8, u8, u8, f32) {
    let Some(s) = s.map(str::trim) else { return default };
    theme::with(|t| match t.token(s) {
        Some(c) => c.tuple(),
        None => Rgba::parse(s).map_or(default, |c| t.adapt(c).tuple()),
    })
}

/// Cor neutra da própria ilha (pensada em branco sobre preto), nas cores do tema.
fn neutral(r: u8, g: u8, b: u8, a: f32) -> (u8, u8, u8, f32) {
    theme::with(|t| t.neutral(Rgba::from_tuple((r, g, b, a))).tuple())
}

/// Cor de um papel do tema (ex.: `|c| c.track`).
fn role(f: impl FnOnce(&theme::Colors) -> Rgba) -> (u8, u8, u8, f32) {
    theme::with(|t| f(&t.colors).tuple())
}

fn d2d(c: (u8, u8, u8, f32)) -> D2D1_COLOR_F {
    rgba(c.0, c.1, c.2, c.3)
}

fn ui_color(c: (u8, u8, u8, f32)) -> Color {
    Color { A: (c.3.clamp(0.0, 1.0) * 255.0).round() as u8, R: c.0, G: c.1, B: c.2 }
}

/// Cor de um medidor pelo nível: verde → amarelo → laranja → vermelho (do tema).
fn level_color(v: f32) -> (u8, u8, u8, f32) {
    role(|c| match v {
        v if v < 0.6 => c.green,
        v if v < 0.8 => c.yellow,
        v if v < 0.9 => c.orange,
        _ => c.red,
    })
}

fn text_default(style: TextStyle) -> (u8, u8, u8, f32) {
    theme::with(|t| {
        match style {
            TextStyle::Title | TextStyle::Big => t.text(0.96),
            TextStyle::Body => t.text(0.86),
            TextStyle::Label => t.text(0.9),
            TextStyle::Caption => t.colors.text_secondary,
            TextStyle::Mono => t.text(0.8),
        }
        .tuple()
    })
}

/// Ícone sem cor própria.
fn icon_default() -> (u8, u8, u8, f32) {
    role(|c| c.icon)
}

/// Fontes (títulos, texto) do tema; sem fonte escolhida ou não instalada, Segoe UI Variable.
pub fn theme_fonts(g: &Graphics) -> (String, String) {
    let font = theme::with(|t| t.font.clone());
    if !font.is_empty() && g.has_font(&font) {
        return (font.clone(), font);
    }
    ("Segoe UI Variable Display".into(), "Segoe UI Variable Text".into())
}

fn ticks(seconds: f32) -> TimeSpan {
    TimeSpan { Duration: (seconds * 1e7) as i64 }
}

fn color_to(c: &Compositor, brush: &CompositionColorBrush, color: Color, ms: u32) -> Result<()> {
    match animation_factor() {
        None => {
            stop(brush, "Color")?;
            brush.SetColor(color)
        }
        Some(f) => {
            let anim = c.CreateColorKeyFrameAnimation()?;
            anim.InsertKeyFrame(1.0, color)?;
            anim.SetDuration(ticks(ms as f32 / 1000.0 * f))?;
            let object: CompositionObject = brush.cast()?;
            object.StartAnimation(&HSTRING::from("Color"), &anim)
        }
    }
}

/// Animação infinita por keyframes (`values` distribuídos no tempo).
fn forever(c: &Compositor, object: &impl Interface, property: &str, values: &[f32], seconds: f32, linear: bool) -> Result<()> {
    let anim = c.CreateScalarKeyFrameAnimation()?;
    let easing = c.CreateLinearEasingFunction()?;
    for (i, v) in values.iter().enumerate() {
        let t = i as f32 / (values.len() - 1).max(1) as f32;
        if linear {
            anim.InsertKeyFrameWithEasingFunction(t, *v, &easing)?;
        } else {
            anim.InsertKeyFrame(t, *v)?;
        }
    }
    anim.SetDuration(ticks(seconds))?;
    anim.SetIterationBehavior(AnimationIterationBehavior::Forever)?;
    let object: CompositionObject = object.cast()?;
    object.StartAnimation(&HSTRING::from(property), &anim)
}

fn image_bytes(src: &str) -> Option<Vec<u8>> {
    if src.starts_with("data:") || (src.len() > 260 && !src.contains('\\')) {
        return island_sdk::unbase64(src);
    }
    std::fs::read(src).ok()
}

impl Scene {
    pub fn new(c: &Compositor, g: &Graphics, root: &ContainerVisual, scale: f32) -> Result<Self> {
        let mut layers = HashMap::new();
        for id in [LayerId::Compact, LayerId::Alert, LayerId::Expanded, LayerId::Shared] {
            let layer = c.CreateContainerVisual()?;
            if id != LayerId::Shared {
                layer.SetOpacity(0.0)?;
            }
            root.Children()?.InsertAtTop(&layer)?;
            layers.insert(id, layer);
        }
        let icon_family = if g.has_font("Segoe Fluent Icons") { "Segoe Fluent Icons" } else { "Segoe MDL2 Assets" };
        let mut scene = Self {
            c: c.clone(),
            g: g.clone(),
            scale,
            fonts: Fonts { styles: HashMap::new(), icons: HashMap::new(), icon_family },
            _root: root.clone(),
            layers,
            elems: HashMap::new(),
            images: HashMap::new(),
            content: Content::default(),
            alert: None,
            palette_hint: String::new(),
            compact: (IDLE_W, COMPACT_H, theme::with(|t| t.compact_radius)),
            expanded_h: MIN_EXPANDED_H,
            expanded_w: EXPANDED_W,
            compact_max: COMPACT_MAX_W,
            hits: Vec::new(),
            tips: Vec::new(),
            hovered: None,
            expanded: false,
            focus: None,
            focus_ring: None,
            seeking: None,
            shapes: None,
        };
        scene.make_fonts()?;
        scene.rebuild(false)?;
        Ok(scene)
    }

    fn make_fonts(&mut self) -> Result<()> {
        let g = &self.g;
        let (display, text) = theme_fonts(g);
        let (display, text) = (display.as_str(), text.as_str());
        let mono = if g.has_font("Cascadia Mono") { "Cascadia Mono" } else { "Consolas" };
        let spec: [(TextStyle, &str, f32, DWRITE_FONT_WEIGHT); 6] = [
            (TextStyle::Title, display, 15.0, DWRITE_FONT_WEIGHT_SEMI_BOLD),
            (TextStyle::Body, text, 13.0, DWRITE_FONT_WEIGHT_NORMAL),
            (TextStyle::Caption, text, 11.5, DWRITE_FONT_WEIGHT_NORMAL),
            (TextStyle::Label, display, 12.0, DWRITE_FONT_WEIGHT_SEMI_BOLD),
            (TextStyle::Big, display, 22.0, DWRITE_FONT_WEIGHT_SEMI_BOLD),
            (TextStyle::Mono, mono, 12.0, DWRITE_FONT_WEIGHT_NORMAL),
        ];
        for (style, family, size, weight) in spec {
            let format = g.text_format(family, size, weight, DWRITE_TEXT_ALIGNMENT_LEADING)?;
            self.fonts.styles.insert(style, format);
        }
        Ok(())
    }

    fn icon_format(&mut self, size: f32) -> Result<IDWriteTextFormat> {
        let key = (size * 10.0).round() as u32;
        if let Some(f) = self.fonts.icons.get(&key) {
            return Ok(f.clone());
        }
        let f = self.g.text_format(self.fonts.icon_family, size, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_CENTER)?;
        self.fonts.icons.insert(key, f.clone());
        Ok(f)
    }

    /// Fonte para um glifo: ícones da Segoe Fluent, ou texto normal para emoji/letras.
    fn glyph_format(&mut self, g: &str, size: f32) -> Result<IDWriteTextFormat> {
        let private_use = g.chars().next().is_some_and(|c| ('\u{E000}'..='\u{F8FF}').contains(&c));
        if private_use {
            self.icon_format(size)
        } else {
            self.g.text_format("Segoe UI Emoji", size * 0.92, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_CENTER)
        }
    }

    // --- Medidas ------------------------------------------------------------------------------

    pub fn compact_dims(&self) -> (f32, f32, f32) {
        self.compact
    }

    pub fn expanded_height(&self) -> f32 {
        self.expanded_h
    }

    pub fn wants_visible(&self) -> bool {
        self.content.wants_visible
    }

    pub fn alert_active(&self) -> bool {
        self.alert.is_some()
    }

    pub fn alert_is(&self, plugin: &str, id: &str) -> bool {
        self.alert.as_ref().is_some_and(|(p, a)| p == plugin && a.id == id)
    }

    fn text_size(&self, text: &str, style: TextStyle, max_w: f32, lines: u8) -> (f32, f32) {
        let format = &self.fonts.styles[&style];
        let lines = lines.max(1);
        let line_h = match style {
            TextStyle::Title => 20.0,
            TextStyle::Big => 28.0,
            TextStyle::Caption => 15.0,
            TextStyle::Label => 16.0,
            _ => 17.0,
        };
        if lines == 1 {
            let w = self.g.measure(format, text);
            return (w.min(max_w).ceil(), line_h);
        }
        match self.g.text_layout(format, text, max_w, line_h * lines as f32, true) {
            Ok(layout) => {
                let (w, h, _) = Graphics::layout_metrics(&layout);
                (w.min(max_w).ceil(), h.min(line_h * lines as f32).max(line_h).ceil())
            }
            Err(_) => (max_w, line_h),
        }
    }

    fn measure(&self, node: &Node, max_w: f32) -> (f32, f32) {
        match &node.kind {
            NodeKind::Row { children, gap } => {
                let mut w = 0.0f32;
                let mut h = 0.0f32;
                let mut flex = false;
                for (i, child) in children.iter().enumerate() {
                    if i > 0 {
                        w += gap;
                    }
                    if is_flex(child) {
                        flex = true;
                        let (_, ch) = self.measure(child, (max_w - w).max(0.0));
                        h = h.max(ch);
                        continue;
                    }
                    let (cw, ch) = self.measure(child, (max_w - w).max(0.0));
                    w += cw;
                    h = h.max(ch);
                }
                (if flex { max_w } else { w.min(max_w) }, h)
            }
            NodeKind::Column { children, gap, .. } => {
                let mut w = 0.0f32;
                let mut h = 0.0f32;
                for (i, child) in children.iter().enumerate() {
                    if i > 0 {
                        h += gap;
                    }
                    let (cw, ch) = self.measure(child, max_w);
                    w = w.max(cw);
                    h += ch;
                }
                (w.min(max_w), h)
            }
            NodeKind::Spacer { size } => (*size, *size),
            NodeKind::Text { text, style, max_width, lines, .. } => {
                let limit = max_width.map_or(max_w, |m| m.min(max_w));
                self.text_size(text, *style, limit, lines.unwrap_or(1))
            }
            NodeKind::Icon { size, .. } => (size + 4.0, size + 4.0),
            NodeKind::Image { width, height, .. } | NodeKind::Svg { width, height, .. } => (*width, *height),
            NodeKind::Ring { size, caption, icon, label, .. } => {
                let cap_w = caption.as_deref().map_or(0.0, |c| self.text_size(c, TextStyle::Caption, 200.0, 1).0);
                // Com valor no miolo, o ícone vai ao lado da legenda.
                let cap_w = if icon.is_some() && label.is_some() && caption.is_some() { cap_w + CAPTION_ICON + 4.0 } else { cap_w };
                (size.max(cap_w), size + if caption.is_some() { 18.0 } else { 0.0 })
            }
            NodeKind::Progress { height, seekable, .. } => (max_w, if *seekable { height.max(SEEK_HIT_H) } else { *height }),
            NodeKind::Equalizer { height, .. } => (21.0, *height),
            NodeKind::Button { icon, text, size, .. } => match text {
                Some(text) => {
                    let tw = self.text_size(text, TextStyle::Label, 400.0, 1).0;
                    let iw = if icon.is_some() { size * 0.5 + 6.0 } else { 0.0 };
                    ((24.0 + iw + tw).min(max_w), *size)
                }
                None => (*size, *size),
            },
            NodeKind::Spinner { size, .. } | NodeKind::Dot { size, .. } | NodeKind::Burst { size, .. } => (*size, *size),
        }
    }

    /// Posiciona `node` em `r`, gerando as folhas.
    fn place(&self, node: &Node, r: R, plugin: &str, layer: char, path: &str, out: &mut Vec<Leaf>) {
        // Linhas/colunas com ação: a área inteira é clicável. Entra ANTES dos filhos: o clique
        // procura do último para o primeiro, então um botão dentro da linha ganha da linha.
        if matches!(node.kind, NodeKind::Row { .. } | NodeKind::Column { .. }) && (node.action.is_some() || node.tooltip.is_some()) {
            out.push(Leaf {
                key: format!("{plugin}/{layer}{path}!hit"),
                kind: NodeKind::Spacer { size: 0.0 },
                action: node.action.as_ref().map(|a| (plugin.to_string(), a.clone())),
                tooltip: node.tooltip.clone(),
                r,
            });
        }
        match &node.kind {
            NodeKind::Row { children, gap } => {
                let n = children.len();
                let mut widths = vec![0.0f32; n];
                let mut grow_sum = 0.0f32;
                let mut fixed = gap * n.saturating_sub(1) as f32;
                for (i, child) in children.iter().enumerate() {
                    if is_flex(child) {
                        grow_sum += child.grow.max(1.0);
                    } else {
                        widths[i] = self.measure(child, (r.w - fixed).max(0.0)).0;
                        fixed += widths[i];
                    }
                }
                let free = (r.w - fixed).max(0.0);
                for (i, child) in children.iter().enumerate() {
                    if is_flex(child) {
                        widths[i] = free * child.grow.max(1.0) / grow_sum.max(1.0);
                    }
                }
                let mut x = r.x;
                for (i, child) in children.iter().enumerate() {
                    let ch = self.measure(child, widths[i]).1.min(r.h.max(1.0));
                    let cr = R { x, y: r.y + (r.h - ch) / 2.0, w: widths[i], h: ch };
                    self.place(child, cr, plugin, layer, &format!("{path}.{i}"), out);
                    x += widths[i] + gap;
                }
            }
            NodeKind::Column { children, gap, align } => {
                let mut y = r.y;
                for (i, child) in children.iter().enumerate() {
                    let (cw, ch) = self.measure(child, r.w);
                    let stretch = matches!(
                        child.kind,
                        NodeKind::Text { .. } | NodeKind::Progress { .. } | NodeKind::Row { .. } | NodeKind::Column { .. }
                    ) && *align == Align::Start;
                    let (x, w) = if stretch {
                        (r.x, r.w)
                    } else {
                        match align {
                            Align::Start => (r.x, cw),
                            Align::Center => (r.x + (r.w - cw) / 2.0, cw),
                            Align::End => (r.x + r.w - cw, cw),
                        }
                    };
                    self.place(child, R { x, y, w, h: ch }, plugin, layer, &format!("{path}.{i}"), out);
                    y += ch + gap;
                }
            }
            NodeKind::Spacer { .. } => {}
            kind => {
                let key = match &node.key {
                    Some(k) => format!("{plugin}#{k}"),
                    None => format!("{plugin}/{layer}{path}"),
                };
                out.push(Leaf {
                    key,
                    kind: kind.clone(),
                    action: node.action.as_ref().map(|a| (plugin.to_string(), a.clone())),
                    tooltip: node.tooltip.clone(),
                    r,
                });
            }
        }
    }

    // --- Conteúdo -----------------------------------------------------------------------------

    /// Troca o conteúdo. Retorna `true` se o tamanho da ilha mudou.
    pub fn set_content(&mut self, content: Content, animate: bool) -> Result<bool> {
        self.content = content;
        self.rebuild(animate)
    }

    pub fn set_alert(&mut self, alert: Option<(String, Alert)>, animate: bool) -> Result<bool> {
        self.alert = alert;
        self.rebuild(animate)
    }

    /// O relógio do cabeçalho mudou de minuto.
    pub fn refresh_clock(&mut self, animate: bool) -> Result<bool> {
        self.rebuild(animate)
    }

    /// Larguras escolhidas nas configurações (DIPs): refaz o layout.
    pub fn set_widths(&mut self, expanded_w: f32, compact_max: f32) -> Result<()> {
        if expanded_w == self.expanded_w && compact_max == self.compact_max {
            return Ok(());
        }
        self.expanded_w = expanded_w;
        self.compact_max = compact_max;
        self.rebuild(false)?;
        Ok(())
    }

    pub fn set_scale(&mut self, scale: f32) -> Result<()> {
        if (scale - self.scale).abs() < f32::EPSILON {
            return Ok(());
        }
        self.scale = scale;
        // Superfícies e medidas em px mudam: recria tudo.
        for (_, elem) in self.elems.drain() {
            if let Some(layer) = self.layers.get(&elem.layer) {
                let _ = layer.Children()?.Remove(&elem.visual);
            }
        }
        self.rebuild(false)?;
        Ok(())
    }

    /// O tema mudou: fontes, cores e cantos novos, então recria tudo (sem animação).
    pub fn set_theme(&mut self) -> Result<()> {
        for (_, elem) in self.elems.drain() {
            if let Some(layer) = self.layers.get(&elem.layer) {
                let _ = layer.Children()?.Remove(&elem.visual);
            }
        }
        if let Some((ring, _)) = self.focus_ring.take() {
            let _ = self.layers[&LayerId::Expanded].Children()?.Remove(&ring);
        }
        self.fonts.styles.clear();
        self.make_fonts()?;
        self.rebuild(false)?;
        // O foco (se havia) volta no anel novo.
        if self.focus.is_some() {
            self.update_focus_ring(false)?;
        }
        Ok(())
    }

    fn header(&self) -> Node {
        use island_sdk::ui::*;
        let (time, date) = clock_text();
        row(vec![
            text(time, TextStyle::Title),
            text_color(date, TextStyle::Caption, "dim"),
            spacer(),
            button("E721", 28.0, "core:palette"),
            button("E713", 28.0, "core:settings"),
        ])
    }

    fn empty_hint(&self) -> Node {
        use island_sdk::ui::*;
        let hint = if self.palette_hint.is_empty() {
            "Ligue plugins em Configurações › Plugins.".to_string()
        } else {
            format!("Ligue plugins em Configurações › Plugins, ou abra a paleta com {}.", self.palette_hint)
        };
        let mut caption = text_color(hint, TextStyle::Caption, "dim");
        if let NodeKind::Text { lines, .. } = &mut caption.kind {
            *lines = Some(2);
        }
        column(4.0, vec![text("Nada por aqui ainda", TextStyle::Label), caption])
    }

    fn alert_node(&self, alert: &Alert) -> Node {
        use island_sdk::ui::*;
        let mut texts = vec![text(alert.title.clone(), TextStyle::Label)];
        if !alert.body.is_empty() {
            let mut body = text_color(alert.body.clone(), TextStyle::Caption, "text:0.69");
            if let NodeKind::Text { lines, .. } = &mut body.kind {
                *lines = Some(2);
            }
            texts.push(body);
        }
        let mut children = Vec::new();
        if let Some(leading) = &alert.leading {
            children.push(leading.clone());
        }
        children.push(column(1.0, texts).grow(1.0));
        if let Some(trailing) = &alert.trailing {
            children.push(trailing.clone());
        }
        row_gap(12.0, children)
    }

    /// Recalcula layout, tamanhos e visuals.
    fn rebuild(&mut self, animate: bool) -> Result<bool> {
        let before = (self.compact, self.expanded_h);
        let mut leaves_c = Vec::new();
        let mut leaves_a = Vec::new();
        let mut leaves_e = Vec::new();
        let mut alert_hit = None;

        // --- Compacta: esquerda e direita, simétricas em volta do centro.
        let row_w = |items: &[Placed]| -> f32 {
            items.iter().enumerate().map(|(i, p)| self.measure(&p.node, 200.0).0 + if i > 0 { ITEM_GAP } else { 0.0 }).sum()
        };
        // Largura máxima, em etapas (só passa para a próxima se ainda não couber):
        // 1. encolhe o espaço do meio (lados simétricos);
        // 2. deixa os lados assimétricos, cada um colado na sua borda;
        // 3. encolhe os textos (ex.: título da mídia) e, no limite, tira só o texto;
        // 4. tira itens de menor prioridade do lado mais largo.
        // A esquerda vem da maior para a menor prioridade; a direita, da menor para a maior
        // (a maior fica na borda). Encolher e tirar começam sempre pela menor.
        let max_w = self.compact_max.max(IDLE_W);
        let mut left: Vec<Placed> = self.content.left.clone();
        let mut right: Vec<Placed> = self.content.right.clone();
        let (mut lw, mut rw) = (row_w(&left), row_w(&right));
        let symmetric = |lw: f32, rw: f32| 2.0 * lw.max(rw) + MIN_CENTER_GAP + 2.0 * SIDE_PAD;
        let tight = |lw: f32, rw: f32| lw + rw + TIGHT_GAP + 2.0 * SIDE_PAD;
        for _ in 0..64 {
            if symmetric(lw, rw) <= max_w || tight(lw, rw) <= max_w || (left.is_empty() && right.is_empty()) {
                break;
            }
            let over = tight(lw, rw) - max_w;
            let squeeze_left = |left: &mut Vec<Placed>| left.iter_mut().rev().any(|p| squeeze_text(&mut p.node, over));
            let squeeze_right = |right: &mut Vec<Placed>| right.iter_mut().any(|p| squeeze_text(&mut p.node, over));
            let squeezed = if lw >= rw {
                squeeze_left(&mut left) || squeeze_right(&mut right)
            } else {
                squeeze_right(&mut right) || squeeze_left(&mut left)
            };
            if !squeezed {
                if lw >= rw {
                    left.pop();
                } else {
                    right.remove(0);
                }
            }
            (lw, rw) = (row_w(&left), row_w(&right));
        }
        let mut compact_w = if lw + rw <= 0.0 {
            IDLE_W
        } else if symmetric(lw, rw) <= max_w {
            (2.0 * lw.max(rw) + CENTER_GAP + 2.0 * SIDE_PAD).min(max_w).max(IDLE_W)
        } else {
            tight(lw, rw).max(IDLE_W).min(max_w.max(IDLE_W))
        };
        let mut compact_h = COMPACT_H;
        let mut radius = theme::with(|t| t.compact_radius);
        // Só um lado tem conteúdo (ex.: medidores sem mídia): em vez de deixar o outro lado
        // vazio, centraliza tudo numa ilha do tamanho do conteúdo.
        let one_side = left.is_empty() != right.is_empty();
        if one_side {
            let (items, prefix) = if left.is_empty() { (&right, 'R') } else { (&left, 'L') };
            let total = row_w(items);
            compact_w = (total + 2.0 * (SIDE_PAD + CENTERED_PAD)).max(IDLE_W).min(max_w.max(IDLE_W));
            let mut x = ((compact_w - total) / 2.0).max(SIDE_PAD);
            for (i, p) in items.iter().enumerate() {
                let (w, h) = self.measure(&p.node, 200.0);
                let r = R { x, y: (COMPACT_H - h) / 2.0, w, h };
                self.place(&p.node, r, &p.plugin, 'c', &format!("{prefix}{i}"), &mut leaves_c);
                x += w + ITEM_GAP;
            }
        }
        let (left, right) = if one_side { (Vec::new(), Vec::new()) } else { (left, right) };
        let mut x = SIDE_PAD;
        for (i, p) in left.iter().enumerate() {
            let (w, h) = self.measure(&p.node, 200.0);
            let r = R { x, y: (COMPACT_H - h) / 2.0, w, h };
            self.place(&p.node, r, &p.plugin, 'c', &format!("L{i}"), &mut leaves_c);
            x += w + ITEM_GAP;
        }
        let mut x = compact_w - SIDE_PAD;
        for (i, p) in right.iter().enumerate().rev() {
            let (w, h) = self.measure(&p.node, 200.0);
            x -= w;
            let r = R { x, y: (COMPACT_H - h) / 2.0, w, h };
            self.place(&p.node, r, &p.plugin, 'c', &format!("R{i}"), &mut leaves_c);
            x -= ITEM_GAP;
        }

        // --- Alerta: substitui a compacta enquanto estiver ativo.
        if let Some((plugin, alert)) = &self.alert {
            let node = self.alert_node(alert);
            let natural = self.measure(&node, ALERT_MAX_W - 2.0 * ALERT_PAD).0;
            let w = (natural + 2.0 * ALERT_PAD).clamp(ALERT_MIN_W, ALERT_MAX_W);
            let inner_w = w - 2.0 * ALERT_PAD;
            let (_, h) = self.measure(&node, inner_w);
            let h_total = (h + 22.0).max(46.0);
            self.place(&node, R { x: ALERT_PAD, y: (h_total - h) / 2.0, w: inner_w, h }, plugin, 'a', "", &mut leaves_a);
            alert_hit = alert.action.clone().map(|a| (plugin.clone(), a, R { x: 0.0, y: 0.0, w, h: h_total }));
            compact_w = w;
            compact_h = h_total;
            radius = theme::with(|t| t.alert_radius());
        }

        // --- Expandida: cabeçalho + seções empilhadas.
        let inner_w = self.expanded_w - 2.0 * EXP_PAD_X;
        let mut y = EXP_PAD_TOP;
        let header = self.header();
        let hh = self.measure(&header, inner_w).1;
        self.place(&header, R { x: EXP_PAD_X, y, w: inner_w, h: hh }, "core", 'e', "H", &mut leaves_e);
        y += hh + SECTION_GAP * 0.75;
        let sections: Vec<Placed> = if self.content.sections.is_empty() {
            vec![Placed { plugin: "core".into(), node: self.empty_hint() }]
        } else {
            self.content.sections.clone()
        };
        for (i, p) in sections.iter().enumerate() {
            let h = self.measure(&p.node, inner_w).1;
            if y + h > MAX_EXPANDED_H - EXP_PAD_BOTTOM {
                break; // não cabe: as seções de menor prioridade ficam de fora
            }
            self.place(&p.node, R { x: EXP_PAD_X, y, w: inner_w, h }, &p.plugin, 'e', &format!("S{i}"), &mut leaves_e);
            y += h + SECTION_GAP;
        }
        let expanded_h = (y - SECTION_GAP + EXP_PAD_BOTTOM).clamp(MIN_EXPANDED_H, MAX_EXPANDED_H);

        self.compact = (compact_w.round(), compact_h.round(), radius);
        self.expanded_h = expanded_h.round();

        // --- Visuals.
        let explicit = |l: &Leaf| l.key.contains('#');
        let keys_c: HashSet<String> = leaves_c.iter().filter(|l| explicit(l)).map(|l| l.key.clone()).collect();
        let shared: HashSet<String> =
            leaves_e.iter().filter(|l| explicit(l) && keys_c.contains(&l.key)).map(|l| l.key.clone()).collect();

        for elem in self.elems.values_mut() {
            elem.seen = false;
            elem.rc = None;
            elem.re = None;
        }
        self.hits.clear();
        self.tips.clear();
        if let Some((plugin, action, r)) = alert_hit {
            self.hits.push(Hit { layer: LayerId::Alert, r, plugin, action, key: None, seek: false });
        }
        for (leaves, layer) in [(leaves_c, LayerId::Compact), (leaves_a, LayerId::Alert), (leaves_e, LayerId::Expanded)] {
            for leaf in leaves {
                if let Some(text) = leaf.tooltip.as_ref().filter(|t| !t.is_empty()) {
                    self.tips.push(Tip { layer, r: leaf.r, text: text.clone() });
                }
                if let Some((plugin, action)) = &leaf.action {
                    self.hits.push(Hit {
                        layer,
                        r: leaf.r,
                        plugin: plugin.clone(),
                        action: action.clone(),
                        key: matches!(leaf.kind, NodeKind::Button { .. } | NodeKind::Progress { seekable: true, .. })
                            .then(|| leaf.key.clone()),
                        seek: matches!(leaf.kind, NodeKind::Progress { seekable: true, .. }),
                    });
                }
                if matches!(leaf.kind, NodeKind::Spacer { .. }) {
                    continue;
                }
                let target = if shared.contains(&leaf.key) { LayerId::Shared } else { layer };
                self.sync_leaf(&leaf, layer, target, animate)?;
            }
        }
        // Remove o que sumiu.
        let gone: Vec<String> = self.elems.iter().filter(|(_, e)| !e.seen).map(|(k, _)| k.clone()).collect();
        for key in gone {
            if let Some(elem) = self.elems.remove(&key) {
                if let Some(layer) = self.layers.get(&elem.layer) {
                    let _ = layer.Children()?.Remove(&elem.visual);
                }
            }
        }
        // Posiciona os elementos compartilhados no estado atual.
        if let Some((cs, es)) = self.shapes {
            self.place_shared(cs, es, if animate { Some(SPRING_ITEM) } else { None })?;
        }
        // O conteúdo mudou: o anel segue o mesmo item (ou some, se ele saiu).
        if self.focus.is_some() {
            self.update_focus_ring(animate)?;
        }
        Ok(before != (self.compact, self.expanded_h))
    }

    /// Cria ou atualiza o visual de uma folha.
    fn sync_leaf(&mut self, leaf: &Leaf, layer: LayerId, target: LayerId, animate: bool) -> Result<()> {
        let s = self.scale;
        let tag = kind_tag(&leaf.kind);
        // Mudou de tipo ou de camada: recria.
        let stale = self.elems.get(&leaf.key).is_some_and(|e| e.tag != tag || e.layer != target);
        if stale {
            if let Some(old) = self.elems.remove(&leaf.key) {
                if let Some(parent) = self.layers.get(&old.layer) {
                    let _ = parent.Children()?.Remove(&old.visual);
                }
            }
        }
        let fresh = !self.elems.contains_key(&leaf.key);
        if fresh {
            let visual = self.c.CreateContainerVisual()?;
            let body = self.create_body(&leaf.kind)?;
            if let Some(parent) = self.layers.get(&target) {
                parent.Children()?.InsertAtTop(&visual)?;
            }
            attach_body(&visual, &body)?;
            self.elems.insert(
                leaf.key.clone(),
                Elem { tag, layer: target, visual, body, sig: 0, px: (0.0, 0.0), rc: None, re: None, seen: true },
            );
        }
        {
            let elem = self.elems.get_mut(&leaf.key).unwrap();
            elem.seen = true;
            match layer {
                LayerId::Expanded => elem.re = Some(leaf.r),
                _ => elem.rc = Some(leaf.r),
            }
        }
        // Tamanho de desenho: o maior entre as camadas (compartilhado cresce sem pixelar).
        let (rc, re) = {
            let e = &self.elems[&leaf.key];
            (e.rc, e.re)
        };
        let (w, h) = [rc, re].iter().flatten().fold((leaf.r.w, leaf.r.h), |(w, h), r| (w.max(r.w), h.max(r.h)));
        self.update_body(&leaf.key, &leaf.kind, w, h, animate)?;
        self.shape_geometry(&leaf.key, &leaf.kind, w)?;

        // Posição dentro da camada (compartilhados são posicionados em `place_shared`).
        if target != LayerId::Shared {
            let elem = &self.elems[&leaf.key];
            let offset = Vector3 { X: (leaf.r.x * s).round(), Y: (leaf.r.y * s).round(), Z: 0.0 };
            let size = Vector2 { X: (leaf.r.w * s).round(), Y: (leaf.r.h * s).round() };
            if animate && !fresh {
                spring_to(&self.c, &elem.visual, "Offset", Value::Vec3(offset), SPRING_ITEM)?;
            } else {
                stop(&elem.visual, "Offset")?;
                elem.visual.SetOffset(offset)?;
            }
            elem.visual.SetSize(size)?;
            self.size_body(&leaf.key, leaf.r.w, leaf.r.h, None)?;
        }
        if fresh && animate {
            let elem = &self.elems[&leaf.key];
            elem.visual.SetOpacity(0.0)?;
            tween_to(&self.c, &elem.visual, "Opacity", Value::Scalar(1.0), 200, 60)?;
        }
        Ok(())
    }

    fn create_body(&self, kind: &NodeKind) -> Result<Body> {
        let c = &self.c;
        Ok(match kind {
            NodeKind::Image { .. } => {
                let sprite = c.CreateSpriteVisual()?;
                let surface = self.g.surface(1.0, 1.0)?;
                let brush = c.CreateSurfaceBrushWithSurface(&surface)?;
                brush.SetStretch(CompositionStretch::Fill)?;
                sprite.SetBrush(&brush)?;
                let geo = c.CreateRoundedRectangleGeometry()?;
                sprite.SetClip(&c.CreateGeometricClipWithGeometry(&geo)?)?;
                Body::Image { sprite, surface, geo }
            }
            NodeKind::Ring { .. } => {
                let shape = c.CreateShapeVisual()?;
                let track = c.CreateEllipseGeometry()?;
                let arc = c.CreateEllipseGeometry()?;
                let track_shape = c.CreateSpriteShapeWithGeometry(&track)?;
                track_shape.SetStrokeBrush(&c.CreateColorBrushWithColor(ui_color(role(|c| c.track)))?)?;
                let brush = c.CreateColorBrushWithColor(ui_color(level_color(0.0)))?;
                let arc_shape = c.CreateSpriteShapeWithGeometry(&arc)?;
                arc_shape.SetStrokeBrush(&brush)?;
                arc_shape.SetStrokeStartCap(CompositionStrokeCap::Round)?;
                arc_shape.SetStrokeEndCap(CompositionStrokeCap::Round)?;
                shape.Shapes()?.Append(&track_shape)?;
                shape.Shapes()?.Append(&arc_shape)?;
                arc.SetTrimEnd(0.0)?;
                let overlay = c.CreateSpriteVisual()?;
                let surface = self.g.surface(1.0, 1.0)?;
                overlay.SetBrush(&c.CreateSurfaceBrushWithSurface(&surface)?)?;
                Body::Ring { shape, track, arc, brush, overlay, surface, value: -1.0 }
            }
            NodeKind::Progress { height, seekable, .. } => {
                let track = c.CreateSpriteVisual()?;
                let rail = c.CreateSpriteVisual()?;
                rail.SetBrush(&c.CreateColorBrushWithColor(ui_color(role(|c| c.track)))?)?;
                let geo = c.CreateRoundedRectangleGeometry()?;
                rail.SetClip(&c.CreateGeometricClipWithGeometry(&geo)?)?;
                let fill = c.CreateSpriteVisual()?;
                let brush = c.CreateColorBrushWithColor(ui_color(neutral(255, 255, 255, 0.9)))?;
                fill.SetBrush(&brush)?;
                fill.SetRelativeSizeAdjustment(Vector2 { X: 1.0, Y: 1.0 })?;
                fill.SetScale(Vector3 { X: 0.0, Y: 1.0, Z: 1.0 })?;
                rail.Children()?.InsertAtTop(&fill)?;
                track.Children()?.InsertAtTop(&rail)?;
                let knob = if *seekable {
                    let knob = c.CreateSpriteVisual()?;
                    knob.SetBrush(&c.CreateColorBrushWithColor(ui_color(role(|c| c.text.opaque())))?)?;
                    let kgeo = c.CreateRoundedRectangleGeometry()?;
                    knob.SetClip(&c.CreateGeometricClipWithGeometry(&kgeo)?)?;
                    // O marcador acompanha o fim do preenchimento (inclusive enquanto ele anda
                    // sozinho, tocando), sem nenhum timer na ilha.
                    let expr = c.CreateExpressionAnimationWithExpression(&HSTRING::from(
                        "Vector3(f.Scale.X * r.Size.X - k.Size.X / 2, (t.Size.Y - k.Size.Y) / 2, 0)",
                    ))?;
                    expr.SetReferenceParameter(&HSTRING::from("f"), &fill)?;
                    expr.SetReferenceParameter(&HSTRING::from("r"), &rail)?;
                    expr.SetReferenceParameter(&HSTRING::from("k"), &knob)?;
                    expr.SetReferenceParameter(&HSTRING::from("t"), &track)?;
                    knob.StartAnimation(&HSTRING::from("Offset"), &expr)?;
                    track.Children()?.InsertAtTop(&knob)?;
                    Some((knob, kgeo))
                } else {
                    None
                };
                Body::Progress { track, rail, geo, fill, brush, knob, bar_h: *height }
            }
            NodeKind::Equalizer { .. } => {
                let brush = c.CreateColorBrushWithColor(ui_color(neutral(0xF2, 0xF2, 0xF7, 1.0)))?;
                let mut bars = Vec::new();
                for _ in 0..4 {
                    let bar = c.CreateSpriteVisual()?;
                    bar.SetBrush(&brush)?;
                    bar.SetScale(Vector3 { X: 1.0, Y: 0.25, Z: 1.0 })?;
                    let geo = c.CreateRoundedRectangleGeometry()?;
                    bar.SetClip(&c.CreateGeometricClipWithGeometry(&geo)?)?;
                    bars.push((bar, geo));
                }
                Body::Equalizer { bars, brush, playing: None }
            }
            NodeKind::Button { style, .. } => {
                let bg = c.CreateSpriteVisual()?;
                let bg_brush = c.CreateColorBrushWithColor(ui_color(neutral(255, 255, 255, 1.0)))?;
                bg.SetBrush(&bg_brush)?;
                let geo = c.CreateRoundedRectangleGeometry()?;
                bg.SetClip(&c.CreateGeometricClipWithGeometry(&geo)?)?;
                bg.SetOpacity(match style {
                    ButtonStyle::Plain => 0.0,
                    ButtonStyle::Subtle => SUBTLE_BG,
                    ButtonStyle::Filled => 0.92,
                })?;
                let sprite = c.CreateSpriteVisual()?;
                let surface = self.g.surface(1.0, 1.0)?;
                sprite.SetBrush(&c.CreateSurfaceBrushWithSurface(&surface)?)?;
                Body::Button { bg, geo, bg_brush, sprite, surface, style: *style }
            }
            NodeKind::Spinner { .. } => {
                let shape = c.CreateShapeVisual()?;
                let geo = c.CreateEllipseGeometry()?;
                geo.SetTrimEnd(0.28)?;
                let s = c.CreateSpriteShapeWithGeometry(&geo)?;
                let brush = c.CreateColorBrushWithColor(Color { A: 255, R: 0xD9, G: 0x77, B: 0x57 })?;
                s.SetStrokeBrush(&brush)?;
                s.SetStrokeStartCap(CompositionStrokeCap::Round)?;
                s.SetStrokeEndCap(CompositionStrokeCap::Round)?;
                shape.Shapes()?.Append(&s)?;
                Body::Spinner { shape, brush }
            }
            NodeKind::Burst { rays, .. } => {
                let shape = c.CreateShapeVisual()?;
                let brush = c.CreateColorBrushWithColor(Color { A: 255, R: 0xD9, G: 0x77, B: 0x57 })?;
                let mut lines = Vec::new();
                for _ in 0..(*rays).clamp(3, 24) {
                    let geo = c.CreateLineGeometry()?;
                    let ray = c.CreateSpriteShapeWithGeometry(&geo)?;
                    ray.SetStrokeBrush(&brush)?;
                    ray.SetStrokeStartCap(CompositionStrokeCap::Round)?;
                    ray.SetStrokeEndCap(CompositionStrokeCap::Round)?;
                    shape.Shapes()?.Append(&ray)?;
                    lines.push((ray, geo));
                }
                Body::Burst { shape, rays: lines, brush, animated: None, blink: None }
            }
            NodeKind::Dot { .. } => {
                let sprite = c.CreateSpriteVisual()?;
                let brush = c.CreateColorBrushWithColor(ui_color(neutral(255, 255, 255, 0.9)))?;
                sprite.SetBrush(&brush)?;
                let geo = c.CreateRoundedRectangleGeometry()?;
                sprite.SetClip(&c.CreateGeometricClipWithGeometry(&geo)?)?;
                Body::Dot { sprite, geo, brush, pulse: None }
            }
            _ => {
                let sprite = c.CreateSpriteVisual()?;
                let surface = self.g.surface(1.0, 1.0)?;
                let brush = c.CreateSurfaceBrushWithSurface(&surface)?;
                brush.SetStretch(CompositionStretch::Fill)?;
                sprite.SetBrush(&brush)?;
                Body::Drawn { sprite, surface }
            }
        })
    }

    /// Garante que a superfície tenha `w`×`h` DIPs; retorna `true` se foi recriada.
    fn ensure_surface(g: &Graphics, c: &Compositor, sprite: &SpriteVisual, surface: &mut CompositionDrawingSurface, px: &mut (f32, f32), w: f32, h: f32, s: f32, stretch: bool) -> Result<bool> {
        let want = ((w * s).ceil().max(1.0), (h * s).ceil().max(1.0));
        if *px == want {
            return Ok(false);
        }
        *surface = g.surface(want.0, want.1)?;
        let brush = c.CreateSurfaceBrushWithSurface(&*surface)?;
        if stretch {
            brush.SetStretch(CompositionStretch::Fill)?;
        }
        sprite.SetBrush(&brush)?;
        *px = want;
        Ok(true)
    }

    fn update_body(&mut self, key: &str, kind: &NodeKind, w: f32, h: f32, animate: bool) -> Result<()> {
        let s = self.scale;
        // Formatos e imagens antes de emprestar o elemento.
        let format = match kind {
            NodeKind::Text { style, .. } => Some(self.fonts.styles[style].clone()),
            NodeKind::Icon { glyph: gl, size, .. } => Some(self.glyph_format(&glyph(gl), *size)?),
            NodeKind::Button { icon: Some(icon), size, text, .. } => {
                Some(self.glyph_format(&glyph(icon), if text.is_some() { size * 0.45 } else { size * 0.5 })?)
            }
            // Valor no miolo: o ícone fica pequeno, ao lado da legenda.
            NodeKind::Ring { icon: Some(icon), label: Some(_), caption: Some(_), .. } => {
                Some(self.glyph_format(&glyph(icon), CAPTION_ICON)?)
            }
            // Anel pequeno (ilha compacta): o ícone ocupa mais do miolo, senão fica ilegível.
            NodeKind::Ring { icon: Some(icon), size, .. } => {
                Some(self.glyph_format(&glyph(icon), if *size < 30.0 { size * 0.5 } else { size * 0.42 })?)
            }
            _ => None,
        };
        let image = match kind {
            NodeKind::Image { src, .. } => {
                let k = hash(src);
                if !self.images.contains_key(&k) {
                    if self.images.len() > 24 {
                        self.images.clear();
                    }
                    let max_px = ((w.max(h) * s).ceil() as u32 * 2).clamp(32, 1024);
                    if let Some(img) = image_bytes(src).and_then(|b| self.g.decode_image(&b, max_px).ok()) {
                        self.images.insert(k, img);
                    }
                }
                self.images.get(&k).cloned()
            }
            _ => None,
        };
        let label_format = self.fonts.styles[&TextStyle::Label].clone();
        let caption_format = self.fonts.styles[&TextStyle::Caption].clone();
        let caption_w = match kind {
            NodeKind::Ring { caption: Some(c), .. } => self.text_size(c, TextStyle::Caption, 200.0, 1).0,
            _ => 0.0,
        };
        let ring_value_format = match kind {
            NodeKind::Ring { size, .. } if *size >= 36.0 => Some(self.g.text_format(
                &theme_fonts(&self.g).0,
                (size * 0.26).clamp(10.0, 18.0),
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            )?),
            // Anel pequeno com valor no miolo (ex.: "42%" num anel de 24 px).
            NodeKind::Ring { size, label: Some(_), .. } => Some(self.g.text_format(
                &theme_fonts(&self.g).1,
                (size * 0.34).clamp(7.0, 11.0),
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            )?),
            _ => None,
        };
        let (g, c) = (self.g.clone(), self.c.clone());
        let elem = self.elems.get_mut(key).unwrap();
        let sig = hash((format!("{kind:?}"), hash_f(&[w, h, s])));
        let redraw = sig != elem.sig;
        match (&mut elem.body, kind) {
            (Body::Drawn { sprite, surface }, NodeKind::Text { text, style, color, lines, align, .. }) => {
                let recreated = Self::ensure_surface(&g, &c, sprite, surface, &mut elem.px, w, h, s, true)?;
                if redraw || recreated {
                    let format = format.unwrap();
                    let color = d2d(parse_color(color.as_deref(), text_default(*style)));
                    let wrap = lines.unwrap_or(1) > 1;
                    let layout = g.text_layout(&format, text, w, h, wrap)?;
                    unsafe {
                        let a = match align {
                            Align::Start => DWRITE_TEXT_ALIGNMENT_LEADING,
                            Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                            Align::End => DWRITE_TEXT_ALIGNMENT_TRAILING,
                        };
                        layout.SetTextAlignment(a)?;
                    }
                    g.draw(surface, s, |dc, _, _| Graphics::draw_layout(dc, &layout, 0.0, 0.0, color))?;
                }
            }
            (Body::Drawn { sprite, surface }, NodeKind::Icon { glyph: gl, color, .. }) => {
                let recreated = Self::ensure_surface(&g, &c, sprite, surface, &mut elem.px, w, h, s, true)?;
                if redraw || recreated {
                    let format = format.unwrap();
                    let color = d2d(parse_color(color.as_deref(), icon_default()));
                    let text = glyph(gl);
                    g.draw(surface, s, |dc, w, h| Graphics::draw_text(dc, &format, &text, rect(0.0, 0.0, w, h), color))?;
                }
            }
            (Body::Drawn { sprite, surface }, NodeKind::Svg { data, .. }) => {
                let recreated = Self::ensure_surface(&g, &c, sprite, surface, &mut elem.px, w, h, s, true)?;
                if redraw || recreated {
                    let data = theme::with(|t| t.adapt_svg(data).into_owned());
                    g.draw(surface, s, |dc, w, h| {
                        let _ = Graphics::draw_svg(dc, &data, w, h);
                        Ok(())
                    })?;
                }
            }
            (Body::Image { sprite, surface, .. }, NodeKind::Image { background, .. }) => {
                let recreated = Self::ensure_surface(&g, &c, sprite, surface, &mut elem.px, w, h, s, true)?;
                if redraw || recreated {
                    let background = background.as_deref().map(|b| d2d(parse_color(Some(b), (255, 255, 255, 1.0))));
                    g.draw(surface, s, |dc, w, h| match (&image, background) {
                        (Some(img), Some(bg)) => unsafe {
                            let brush = dc.CreateSolidColorBrush(&bg, None)?;
                            dc.FillRectangle(&rect(0.0, 0.0, w, h), &brush);
                            let inset = (w.min(h) * 0.18).round();
                            let mut saved = windows_numerics::Matrix3x2::default();
                            dc.GetTransform(&mut saved);
                            dc.SetTransform(&(windows_numerics::Matrix3x2::translation(inset, inset) * saved));
                            let result = Graphics::draw_cover(dc, img, w - 2.0 * inset, h - 2.0 * inset);
                            dc.SetTransform(&saved);
                            result
                        },
                        (Some(img), None) => Graphics::draw_cover(dc, img, w, h),
                        (None, _) => unsafe {
                            let bg = dc.CreateSolidColorBrush(&d2d(role(|c| c.surface)), None)?;
                            dc.FillRectangle(&rect(0.0, 0.0, w, h), &bg);
                            Ok(())
                        },
                    })?;
                }
            }
            (Body::Ring { overlay, surface, arc, brush, value: shown, .. }, NodeKind::Ring { value, color, label, icon, caption, size, .. }) => {
                let recreated = Self::ensure_surface(&g, &c, overlay, surface, &mut elem.px, w, h, s, false)?;
                let v = value.clamp(0.0, 1.0);
                if (v - *shown).abs() > 0.0005 {
                    let target = Value::Scalar(v.max(0.002));
                    if animate && *shown >= 0.0 {
                        tween_to(&c, &*arc, "TrimEnd", target, 600, 0)?;
                    } else {
                        stop(&*arc, "TrimEnd")?;
                        arc.SetTrimEnd(v.max(0.002))?;
                    }
                    let col = ui_color(parse_color(color.as_deref(), level_color(v)));
                    if animate && *shown >= 0.0 {
                        color_to(&c, brush, col, 500)?;
                    } else {
                        brush.SetColor(col)?;
                    }
                    *shown = v;
                }
                if redraw || recreated {
                    let size = *size;
                    let icon_text = icon.as_deref().map(glyph);
                    let (value_c, icon_c, caption_c) = (d2d(neutral(255, 255, 255, 0.95)), d2d(neutral(255, 255, 255, 0.85)), d2d(neutral(255, 255, 255, 0.6)));
                    g.draw(surface, s, |dc, w, _| {
                        let ring = rect((w - size) / 2.0, 0.0, size, size);
                        if let Some(label) = label {
                            let f = ring_value_format.as_ref().unwrap_or(&label_format);
                            Graphics::draw_text(dc, f, label, ring, value_c)?;
                        } else if let (Some(text), Some(f)) = (&icon_text, &format) {
                            Graphics::draw_text(dc, f, text, ring, icon_c)?;
                        }
                        if let (Some(caption), Some(text), Some(f), Some(_)) = (caption, &icon_text, &format, label) {
                            // Ícone + legenda, centralizados juntos embaixo do anel.
                            let total = CAPTION_ICON + 4.0 + caption_w;
                            let x0 = ((w - total) / 2.0).max(0.0);
                            Graphics::draw_text(dc, f, text, rect(x0, size + 2.0, CAPTION_ICON, 16.0), caption_c)?;
                            Graphics::draw_text(dc, &caption_format, caption, rect(x0 + CAPTION_ICON + 4.0, size + 2.0, caption_w + 2.0, 16.0), caption_c)?;
                        } else if let Some(caption) = caption {
                            unsafe { caption_format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)? };
                            Graphics::draw_text(dc, &caption_format, caption, rect(0.0, size + 2.0, w, 16.0), caption_c)?;
                            unsafe { caption_format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING)? };
                        }
                        Ok(())
                    })?;
                }
            }
            (Body::Progress { fill, brush, .. }, NodeKind::Progress { value, rate, color, .. }) => {
                // Sendo arrastada: a posição é a do dedo, não a do plugin.
                if redraw && self.seeking.as_deref() != Some(key) {
                    brush.SetColor(ui_color(parse_color(color.as_deref(), neutral(255, 255, 255, 0.9))))?;
                    stop(&*fill, "Scale.X")?;
                    let v = value.clamp(0.0, 1.0);
                    fill.SetScale(Vector3 { X: v, Y: 1.0, Z: 1.0 })?;
                    if *rate > 0.0 && v < 1.0 {
                        // O compositor avança a barra sozinho até o fim (nenhum timer aqui).
                        let anim = c.CreateScalarKeyFrameAnimation()?;
                        anim.InsertKeyFrame(0.0, v)?;
                        anim.InsertKeyFrameWithEasingFunction(1.0, 1.0, &c.CreateLinearEasingFunction()?)?;
                        anim.SetDuration(ticks((1.0 - v) / rate))?;
                        fill.StartAnimation(&HSTRING::from("Scale.X"), &anim)?;
                    }
                }
            }
            (Body::Equalizer { bars, brush, playing: shown }, NodeKind::Equalizer { playing, color, .. }) => {
                brush.SetColor(ui_color(parse_color(color.as_deref(), neutral(0xF2, 0xF2, 0xF7, 1.0))))?;
                if *shown != Some(*playing) {
                    *shown = Some(*playing);
                    const PATTERNS: [[f32; 6]; 4] = [
                        [0.35, 1.0, 0.5, 0.85, 0.3, 0.35],
                        [0.8, 0.4, 1.0, 0.45, 0.9, 0.8],
                        [0.5, 0.9, 0.3, 1.0, 0.55, 0.5],
                        [0.9, 0.35, 0.75, 0.4, 1.0, 0.9],
                    ];
                    for (i, (bar, _)) in bars.iter().enumerate() {
                        if *playing && animation_factor().is_some() {
                            forever(&c, bar, "Scale.Y", &PATTERNS[i], 1.05 + i as f32 * 0.17, false)?;
                        } else {
                            tween_to(&c, bar, "Scale.Y", Value::Scalar(if *playing { 0.7 } else { 0.25 }), 260, 0)?;
                        }
                    }
                }
            }
            (Body::Button { sprite, surface, bg_brush, style: st, .. }, NodeKind::Button { icon, text, color, style, size, .. }) => {
                let recreated = Self::ensure_surface(&g, &c, sprite, surface, &mut elem.px, w, h, s, false)?;
                *st = *style;
                if redraw || recreated {
                    let dark = *style == ButtonStyle::Filled;
                    let fg = d2d(parse_color(color.as_deref(), if dark { neutral(0x10, 0x10, 0x14, 1.0) } else { icon_default() }));
                    bg_brush.SetColor(ui_color(if dark { neutral(0xF2, 0xF2, 0xF5, 1.0) } else { neutral(255, 255, 255, 1.0) }))?;
                    let icon_text = icon.as_deref().map(glyph);
                    let size = *size;
                    g.draw(surface, s, |dc, w, h| {
                        match (text, &icon_text, &format) {
                            (Some(text), icon, f) => {
                                let iw = if icon.is_some() { size * 0.5 + 6.0 } else { 0.0 };
                                let tw = w - 24.0 - iw;
                                if let (Some(icon), Some(f)) = (icon, f) {
                                    Graphics::draw_text(dc, f, icon, rect(12.0, 0.0, size * 0.5, h), fg)?;
                                }
                                Graphics::draw_text(dc, &label_format, text, rect(12.0 + iw, 0.0, tw.max(1.0), h), fg)
                            }
                            (None, Some(icon), Some(f)) => Graphics::draw_text(dc, f, icon, rect(0.0, 0.0, w, h), fg),
                            _ => Ok(()),
                        }
                    })?;
                }
            }
            (Body::Spinner { shape, brush }, NodeKind::Spinner { color, .. }) => {
                brush.SetColor(ui_color(parse_color(color.as_deref(), (0xD9, 0x77, 0x57, 1.0))))?;
                if redraw && animation_factor().is_some() {
                    forever(&c, &*shape, "RotationAngleInDegrees", &[0.0, 360.0], 0.9, true)?;
                }
            }
            (
                Body::Burst { shape, rays, brush, animated: shown, blink: blinking },
                NodeKind::Burst { color, animated, blink, .. },
            ) => {
                brush.SetColor(ui_color(parse_color(color.as_deref(), (0xD9, 0x77, 0x57, 1.0))))?;
                if *blinking != Some(*blink) {
                    *blinking = Some(*blink);
                    if *blink && animation_factor().is_some() {
                        forever(&c, &*shape, "Opacity", &[1.0, 0.2, 1.0], 1.3, false)?;
                    } else {
                        stop(&*shape, "Opacity")?;
                        shape.SetOpacity(1.0)?;
                    }
                }
                if *shown != Some(*animated) {
                    *shown = Some(*animated);
                    let n = rays.len() as f32;
                    for (i, (_, geo)) in rays.iter().enumerate() {
                        if *animated && animation_factor().is_some() {
                            // Onda que gira: cada raio encolhe e volta, um pouco depois do vizinho.
                            let phase = i as f32 / n;
                            let values: Vec<f32> = (0..=12)
                                .map(|k| {
                                    let t = k as f32 / 12.0;
                                    let wave = 0.5 + 0.5 * (std::f32::consts::TAU * (t + phase)).cos();
                                    0.42 + 0.58 * wave
                                })
                                .collect();
                            forever(&c, geo, "TrimEnd", &values, 1.6, true)?;
                        } else {
                            stop(geo, "TrimEnd")?;
                            geo.SetTrimEnd(1.0)?;
                        }
                    }
                }
            }
            (Body::Dot { sprite, brush, pulse: shown, .. }, NodeKind::Dot { color, pulse, .. }) => {
                brush.SetColor(ui_color(parse_color(color.as_deref(), neutral(255, 255, 255, 0.9))))?;
                if *shown != Some(*pulse) {
                    *shown = Some(*pulse);
                    if *pulse && animation_factor().is_some() {
                        forever(&c, &*sprite, "Opacity", &[1.0, 0.3, 1.0], 1.4, false)?;
                    } else {
                        stop(&*sprite, "Opacity")?;
                        sprite.SetOpacity(1.0)?;
                    }
                }
            }
            _ => {}
        }
        elem.sig = sig;
        Ok(())
    }

    /// Ajusta os filhos do corpo ao tamanho do elemento (`w`×`h` DIPs). Com `spring`, anima.
    fn size_body(&self, key: &str, w: f32, h: f32, spring: Option<Spring>) -> Result<()> {
        let s = self.scale;
        let Some(elem) = self.elems.get(key) else { return Ok(()) };
        let size = Vector2 { X: (w * s).round(), Y: (h * s).round() };
        macro_rules! set_size {
            ($obj:expr) => {
                match spring {
                    Some(sp) => spring_to(&self.c, $obj, "Size", Value::Vec2(size), sp)?,
                    None => {
                        stop($obj, "Size")?;
                        $obj.SetSize(size)?;
                    }
                }
            };
        }
        match &elem.body {
            Body::Drawn { sprite, .. } => set_size!(sprite),
            Body::Image { sprite, geo, .. } => {
                set_size!(sprite);
                set_size!(geo);
            }
            Body::Ring { overlay, .. } => overlay.SetSize(size)?,
            Body::Progress { track, rail, geo, knob, bar_h, .. } => {
                track.SetSize(size)?;
                let bh = (bar_h * s).round().min(size.Y).max(1.0);
                let rail_size = Vector2 { X: size.X, Y: bh };
                rail.SetSize(rail_size)?;
                rail.SetOffset(Vector3 { X: 0.0, Y: ((size.Y - bh) / 2.0).round(), Z: 0.0 })?;
                geo.SetSize(rail_size)?;
                geo.SetCornerRadius(Vector2 { X: bh / 2.0, Y: bh / 2.0 })?;
                if let Some((knob, kgeo)) = knob {
                    let d = (SEEK_KNOB * s).round();
                    knob.SetSize(Vector2 { X: d, Y: d })?;
                    kgeo.SetSize(Vector2 { X: d, Y: d })?;
                    kgeo.SetCornerRadius(Vector2 { X: d / 2.0, Y: d / 2.0 })?;
                }
            }
            Body::Equalizer { bars, .. } => {
                let bw = (3.0 * s).round();
                let gap = 3.0 * s;
                for (i, (bar, geo)) in bars.iter().enumerate() {
                    let bar_size = Vector2 { X: bw, Y: size.Y };
                    bar.SetSize(bar_size)?;
                    geo.SetSize(bar_size)?;
                    geo.SetCornerRadius(Vector2 { X: bw / 2.0, Y: bw / 2.0 })?;
                    bar.SetOffset(Vector3 { X: (i as f32 * (bw + gap)).round(), Y: 0.0, Z: 0.0 })?;
                    bar.SetCenterPoint(Vector3 { X: bw / 2.0, Y: size.Y / 2.0, Z: 0.0 })?;
                }
            }
            Body::Button { bg, geo, sprite, .. } => {
                bg.SetSize(size)?;
                geo.SetSize(size)?;
                let r = size.Y.min(size.X) / 2.0;
                geo.SetCornerRadius(Vector2 { X: r, Y: r })?;
                sprite.SetSize(size)?;
            }
            Body::Spinner { shape, .. } | Body::Burst { shape, .. } => {
                shape.SetSize(size)?;
                shape.SetCenterPoint(Vector3 { X: size.X / 2.0, Y: size.Y / 2.0, Z: 0.0 })?;
            }
            Body::Dot { sprite, geo, .. } => {
                sprite.SetSize(size)?;
                geo.SetSize(size)?;
                geo.SetCornerRadius(Vector2 { X: size.X / 2.0, Y: size.Y / 2.0 })?;
            }
        }
        Ok(())
    }

    /// Geometria dos anéis/spinners (depende do tamanho do nó, não do retângulo).
    fn shape_geometry(&self, key: &str, kind: &NodeKind, w: f32) -> Result<()> {
        let s = self.scale;
        let Some(elem) = self.elems.get(key) else { return Ok(()) };
        match (&elem.body, kind) {
            (Body::Ring { shape, track, arc, .. }, NodeKind::Ring { size, thickness, .. }) => {
                let d = size * s;
                let w = w * s;
                shape.SetSize(Vector2 { X: d, Y: d })?;
                shape.SetOffset(Vector3 { X: ((w - d) / 2.0).round(), Y: 0.0, Z: 0.0 })?;
                let radius = (d - thickness * s) / 2.0;
                for geo in [track, arc] {
                    geo.SetCenter(Vector2 { X: d / 2.0, Y: d / 2.0 })?;
                    geo.SetRadius(Vector2 { X: radius, Y: radius })?;
                }
                let shapes = shape.Shapes()?;
                for i in 0..shapes.Size()? {
                    let sh = shapes.GetAt(i)?;
                    let sprite: windows::UI::Composition::CompositionSpriteShape = sh.cast()?;
                    sprite.SetStrokeThickness(thickness * s)?;
                    sprite.SetCenterPoint(Vector2 { X: d / 2.0, Y: d / 2.0 })?;
                    sprite.SetRotationAngleInDegrees(-90.0)?;
                }
            }
            (Body::Burst { rays, .. }, NodeKind::Burst { size, .. }) => {
                // Mesmas proporções do logo: raios alternando longo/curto saindo de perto do centro.
                let d = size * s;
                let k = d / 24.0;
                let n = rays.len() as f32;
                for (i, (ray, geo)) in rays.iter().enumerate() {
                    let angle = i as f32 * std::f32::consts::TAU / n + 0.13;
                    let (sin, cos) = angle.sin_cos();
                    let outer = if i % 2 == 0 { 10.6 } else { 8.4 };
                    geo.SetStart(Vector2 { X: d / 2.0 + cos * 3.2 * k, Y: d / 2.0 + sin * 3.2 * k })?;
                    geo.SetEnd(Vector2 { X: d / 2.0 + cos * outer * k, Y: d / 2.0 + sin * outer * k })?;
                    ray.SetStrokeThickness((2.0 * k).max(1.2))?;
                }
            }
            (Body::Spinner { shape, .. }, NodeKind::Spinner { size, .. }) => {
                let d = size * s;
                let shapes = shape.Shapes()?;
                for i in 0..shapes.Size()? {
                    let sprite: windows::UI::Composition::CompositionSpriteShape = shapes.GetAt(i)?.cast()?;
                    let geo: CompositionEllipseGeometry = sprite.Geometry()?.cast()?;
                    let t = (d * 0.12).max(1.5);
                    geo.SetCenter(Vector2 { X: d / 2.0, Y: d / 2.0 })?;
                    geo.SetRadius(Vector2 { X: (d - t) / 2.0, Y: (d - t) / 2.0 })?;
                    sprite.SetStrokeThickness(t)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Posiciona os elementos compartilhados entre compacta e expandida.
    fn place_shared(&self, cs: Shape, es: Shape, spring: Option<Spring>) -> Result<()> {
        let s = self.scale;
        for (key, elem) in &self.elems {
            if elem.layer != LayerId::Shared {
                continue;
            }
            let (origin, r) = match (self.expanded, elem.rc, elem.re) {
                (true, _, Some(r)) => (es, r),
                (false, Some(r), _) => (cs, r),
                (_, Some(r), None) | (_, None, Some(r)) => (if self.expanded { es } else { cs }, r),
                _ => continue,
            };
            let offset = Vector3 { X: (origin.x + r.x * s).round(), Y: (origin.y + r.y * s).round(), Z: 0.0 };
            match spring {
                Some(sp) => spring_to(&self.c, &elem.visual, "Offset", Value::Vec3(offset), sp)?,
                None => {
                    stop(&elem.visual, "Offset")?;
                    elem.visual.SetOffset(offset)?;
                }
            }
            elem.visual.SetSize(Vector2 { X: r.w * s, Y: r.h * s })?;
            self.size_body(key, r.w, r.h, spring)?;
            // A raiz do recorte (cantos) acompanha o tamanho.
            if let Body::Image { geo, .. } = &elem.body {
                let radius = image_radius(&self.content, key, self.expanded).unwrap_or(6.0) * s;
                let v = Value::Vec2(Vector2 { X: radius, Y: radius });
                match spring {
                    Some(sp) => spring_to(&self.c, geo, "CornerRadius", v, sp)?,
                    None => geo.SetCornerRadius(Vector2 { X: radius, Y: radius })?,
                }
            }
            // Durante um alerta, os compartilhados somem da compacta.
            let hidden = !self.expanded && self.alert.is_some();
            tween_to(&self.c, &elem.visual, "Opacity", Value::Scalar(if hidden { 0.0 } else { 1.0 }), 160, 0)?;
        }
        Ok(())
    }

    /// Posiciona as camadas para o estado atual da ilha.
    // --- Teclado -----------------------------------------------------------------------------

    /// Itens clicáveis da expandida, na ordem do layout (a ordem do Tab).
    fn focusables(&self) -> Vec<&Hit> {
        let mut out: Vec<&Hit> = Vec::new();
        for h in self.hits.iter().filter(|h| h.layer == LayerId::Expanded && !h.action.is_empty()) {
            if !out.iter().any(|o| o.plugin == h.plugin && o.action == h.action) {
                out.push(h);
            }
        }
        out
    }

    /// Move o foco do teclado. Tab/Shift+Tab seguem a ordem; as setas, a direção na tela.
    pub fn move_focus(&mut self, m: FocusMove) -> Result<()> {
        let items = self.focusables();
        if items.is_empty() || !self.expanded {
            return Ok(());
        }
        let current = self.focus.as_ref().and_then(|(p, a)| items.iter().position(|h| &h.plugin == p && &h.action == a));
        let backwards = matches!(m, FocusMove::Prev | FocusMove::Up | FocusMove::Left);
        let next = match (current, m) {
            (None, _) => Some(if backwards { items.len() - 1 } else { 0 }),
            (Some(i), FocusMove::Next) => Some((i + 1) % items.len()),
            (Some(i), FocusMove::Prev) => Some((i + items.len() - 1) % items.len()),
            (Some(i), dir) => {
                let r = items[i].r;
                let (cx, cy) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
                items
                    .iter()
                    .enumerate()
                    .filter(|(j, _)| *j != i)
                    .filter_map(|(j, h)| {
                        let (ox, oy) = (h.r.x + h.r.w / 2.0, h.r.y + h.r.h / 2.0);
                        let (dx, dy) = (ox - cx, oy - cy);
                        // Distância na direção pedida + desvio lateral (pesa mais).
                        let score = match dir {
                            FocusMove::Down if dy > 2.0 => dy + 2.5 * dx.abs(),
                            FocusMove::Up if dy < -2.0 => -dy + 2.5 * dx.abs(),
                            FocusMove::Right if dx > 2.0 => dx + 3.0 * dy.abs(),
                            FocusMove::Left if dx < -2.0 => -dx + 3.0 * dy.abs(),
                            _ => return None,
                        };
                        Some((score, j))
                    })
                    .min_by(|a, b| a.0.total_cmp(&b.0))
                    .map(|(_, j)| j)
            }
        };
        if let Some(j) = next {
            self.focus = Some((items[j].plugin.clone(), items[j].action.clone()));
            self.update_focus_ring(current.is_some())?;
        }
        Ok(())
    }

    /// Foco no primeiro item da expandida (o botão da paleta, no cabeçalho).
    pub fn focus_first(&mut self) -> Result<()> {
        let first = self.focusables().first().map(|h| (h.plugin.clone(), h.action.clone()));
        if first.is_some() {
            self.focus = first;
            self.update_focus_ring(false)?;
        }
        Ok(())
    }

    /// (plugin, ação) do item com o foco.
    pub fn focused(&self) -> Option<(String, String)> {
        self.focus.clone()
    }

    pub fn clear_focus(&mut self) -> Result<()> {
        self.focus = None;
        if let Some((ring, _)) = &self.focus_ring {
            tween_to(&self.c, ring, "Opacity", Value::Scalar(0.0), 120, 0)?;
        }
        Ok(())
    }

    fn update_focus_ring(&mut self, animate: bool) -> Result<()> {
        let target = self.focus.as_ref().and_then(|(p, a)| {
            self.focusables().into_iter().find(|h| &h.plugin == p && &h.action == a).map(|h| (h.r, h.key.is_some()))
        });
        let Some((r, round)) = target else {
            return self.clear_focus();
        };
        let c = self.c.clone();
        if self.focus_ring.is_none() {
            let shape = c.CreateShapeVisual()?;
            shape.SetSize(Vector2 { X: 4000.0, Y: 4000.0 })?;
            let geo = c.CreateRoundedRectangleGeometry()?;
            let sprite = c.CreateSpriteShapeWithGeometry(&geo)?;
            sprite.SetStrokeBrush(&c.CreateColorBrushWithColor(ui_color(theme::with(|t| t.accent_or(Rgba::new(0x60, 0xCD, 0xFF, 0xD8)).tuple())))?)?;
            sprite.SetStrokeThickness(2.0 * self.scale)?;
            shape.Shapes()?.Append(&sprite)?;
            shape.SetOpacity(0.0)?;
            self.focus_ring = Some((shape, geo));
        }
        let (ring, geo) = self.focus_ring.as_ref().expect("criado acima");
        // Sempre por cima do conteúdo da expandida.
        let layer = &self.layers[&LayerId::Expanded];
        let _ = layer.Children()?.Remove(ring);
        layer.Children()?.InsertAtTop(ring)?;
        let s = self.scale;
        let pad = 3.0;
        let offset = Vector2 { X: (r.x - pad) * s, Y: (r.y - pad) * s };
        let size = Vector2 { X: (r.w + 2.0 * pad) * s, Y: (r.h + 2.0 * pad) * s };
        let radius = if round { size.X.min(size.Y) / 2.0 } else { 10.0 * s };
        geo.SetCornerRadius(Vector2 { X: radius, Y: radius })?;
        if animate {
            spring_to(&c, geo, "Offset", Value::Vec2(offset), SPRING_ITEM)?;
            spring_to(&c, geo, "Size", Value::Vec2(size), SPRING_ITEM)?;
        } else {
            stop(geo, "Offset")?;
            stop(geo, "Size")?;
            geo.SetOffset(offset)?;
            geo.SetSize(size)?;
        }
        tween_to(&c, ring, "Opacity", Value::Scalar(1.0), 120, 0)?;
        Ok(())
    }

    pub fn layout(&mut self, l: &Layout) -> Result<()> {
        let was_expanded = self.expanded;
        self.expanded = l.expanded;
        if !l.expanded && self.focus.is_some() {
            self.clear_focus()?;
        }
        self.shapes = Some((l.compact, l.expanded_shape));
        let c = &self.c;
        let apply = |v: &ContainerVisual, prop: &str, value: Value| -> Result<()> {
            match l.spring {
                Some(sp) => spring_to(c, v, prop, value, sp),
                None => {
                    stop(v, prop)?;
                    tween_to(c, v, prop, value, 1, 0)
                }
            }
        };
        let cs = l.compact;
        let es = l.expanded_shape;
        let alert = self.alert.is_some();
        let has_compact = !self.content.left.is_empty() || !self.content.right.is_empty();

        let compact = &self.layers[&LayerId::Compact];
        apply(compact, "Offset", Value::Vec3(Vector3 { X: cs.x, Y: cs.y, Z: 0.0 }))?;
        let show = !l.expanded && !alert && has_compact;
        let (ms, delay) = if show { (220, 140) } else { (110, 0) };
        tween_to(c, compact, "Opacity", Value::Scalar(if show { 1.0 } else { 0.0 }), ms, delay)?;

        let alert_layer = &self.layers[&LayerId::Alert];
        apply(alert_layer, "Offset", Value::Vec3(Vector3 { X: cs.x, Y: cs.y, Z: 0.0 }))?;
        let show = !l.expanded && alert;
        let (ms, delay) = if show { (240, 120) } else { (110, 0) };
        tween_to(c, alert_layer, "Opacity", Value::Scalar(if show { 1.0 } else { 0.0 }), ms, delay)?;

        let expanded = &self.layers[&LayerId::Expanded];
        expanded.SetOffset(Vector3 { X: es.x, Y: es.y, Z: 0.0 })?;
        expanded.SetSize(Vector2 { X: es.w, Y: es.h })?;
        expanded.SetCenterPoint(Vector3 { X: es.w / 2.0, Y: es.h * 0.2, Z: 0.0 })?;
        if l.expanded != was_expanded || l.spring.is_none() {
            let (opacity, scale, ms, delay) = if l.expanded { (1.0, 1.0, 240, 90) } else { (0.0, 0.92, 110, 0) };
            tween_to(c, expanded, "Opacity", Value::Scalar(opacity), ms, delay)?;
            apply(expanded, "Scale", Value::Vec3(Vector3 { X: scale, Y: scale, Z: 1.0 }))?;
        }
        self.place_shared(cs, es, l.spring)
    }

    // --- Interação ------------------------------------------------------------------------

    fn local(&self, x: f32, y: f32) -> Option<(LayerId, f32, f32)> {
        let (cs, es) = self.shapes?;
        let s = self.scale;
        if self.expanded {
            Some((LayerId::Expanded, (x - es.x) / s, (y - es.y) / s))
        } else if self.alert.is_some() {
            Some((LayerId::Alert, (x - cs.x) / s, (y - cs.y) / s))
        } else {
            Some((LayerId::Compact, (x - cs.x) / s, (y - cs.y) / s))
        }
    }

    fn hit(&self, x: f32, y: f32) -> Option<&Hit> {
        let (layer, lx, ly) = self.local(x, y)?;
        // Os mais específicos (botões) foram adicionados depois das áreas inteiras.
        self.hits.iter().rev().find(|h| h.layer == layer && h.r.contains(lx, ly))
    }

    /// Dica sob o ponto (px da janela): o texto e a área do elemento, em px da janela.
    pub fn tooltip_at(&self, x: f32, y: f32) -> Option<(String, (f32, f32, f32, f32))> {
        let (layer, lx, ly) = self.local(x, y)?;
        let tip = self.tips.iter().rev().find(|t| t.layer == layer && t.r.contains(lx, ly))?;
        // Volta para px da janela: (local × escala) + origem da camada.
        let s = self.scale;
        let (ox, oy) = (x - lx * s, y - ly * s);
        Some((tip.text.clone(), (ox + tip.r.x * s, oy + tip.r.y * s, tip.r.w * s, tip.r.h * s)))
    }

    /// Barra arrastável sob o ponto (px da janela): (plugin, ação, chave).
    pub fn seek_at(&self, x: f32, y: f32) -> Option<(String, String, String)> {
        let h = self.hit(x, y).filter(|h| h.seek)?;
        Some((h.plugin.clone(), h.action.clone(), h.key.clone()?))
    }

    /// Fração (0..1) da barra `key` no x (px da janela).
    pub fn seek_fraction(&self, key: &str, x: f32) -> Option<f32> {
        let (layer, lx, _) = self.local(x, 0.0)?;
        let h = self.hits.iter().find(|h| h.seek && h.layer == layer && h.key.as_deref() == Some(key))?;
        Some(((lx - h.r.x) / h.r.w.max(1.0)).clamp(0.0, 1.0))
    }

    /// Mostra a barra `key` em `fraction` enquanto ela é arrastada (`None` = soltou: o plugin
    /// volta a mandar na posição).
    pub fn seek_preview(&mut self, key: &str, fraction: Option<f32>) -> Result<()> {
        match fraction {
            Some(v) => {
                self.seeking = Some(key.to_string());
                if let Some(Elem { body: Body::Progress { fill, .. }, .. }) = self.elems.get(key) {
                    stop(&*fill, "Scale.X")?;
                    fill.SetScale(Vector3 { X: v, Y: 1.0, Z: 1.0 })?;
                }
            }
            None => {
                self.seeking = None;
                // Força redesenhar com o próximo valor do plugin.
                if let Some(e) = self.elems.get_mut(key) {
                    e.sig = 0;
                }
            }
        }
        Ok(())
    }

    /// Clique em px da janela: (plugin, ação), se acertou algo clicável.
    pub fn click(&self, x: f32, y: f32) -> Option<(String, String)> {
        self.hit(x, y).map(|h| (h.plugin.clone(), h.action.clone()))
    }

    /// Mouse em px da janela (ou `None` = saiu). Realça o botão sob o cursor.
    pub fn hover(&mut self, point: Option<(f32, f32)>) -> Result<()> {
        let key = point.and_then(|(x, y)| self.hit(x, y)).and_then(|h| h.key.clone());
        if key == self.hovered {
            return Ok(());
        }
        let old = std::mem::replace(&mut self.hovered, key.clone());
        for (k, on) in [(old, false), (key, true)] {
            let Some(k) = k else { continue };
            if let Some(Elem { body: Body::Button { bg, style, .. }, .. }) = self.elems.get(&k) {
                let target = match (style, on) {
                    (ButtonStyle::Plain, true) => PLAIN_HOVER,
                    (ButtonStyle::Plain, false) => 0.0,
                    (ButtonStyle::Subtle, true) => SUBTLE_HOVER,
                    (ButtonStyle::Subtle, false) => SUBTLE_BG,
                    (ButtonStyle::Filled, true) => 1.0,
                    (ButtonStyle::Filled, false) => 0.92,
                };
                tween_to(&self.c, bg, "Opacity", Value::Scalar(target), 120, 0)?;
            }
        }
        Ok(())
    }

}

/// Raio de canto de uma imagem compartilhada no estado atual.
fn image_radius(content: &Content, key: &str, expanded: bool) -> Option<f32> {
    let (plugin, k) = key.split_once('#')?;
    let lists: Vec<&Placed> = if expanded {
        content.sections.iter().collect()
    } else {
        content.left.iter().chain(&content.right).collect()
    };
    for p in lists.into_iter().filter(|p| p.plugin == plugin) {
        if let Some(r) = find_image_radius(&p.node, k) {
            return Some(r);
        }
    }
    None
}

fn find_image_radius(node: &Node, key: &str) -> Option<f32> {
    match &node.kind {
        NodeKind::Row { children, .. } | NodeKind::Column { children, .. } => {
            children.iter().find_map(|c| find_image_radius(c, key))
        }
        NodeKind::Image { radius, .. } if node.key.as_deref() == Some(key) => Some(*radius),
        _ => None,
    }
}

fn is_flex(node: &Node) -> bool {
    node.grow > 0.0 || matches!(node.kind, NodeKind::Spacer { size } if size == 0.0) || matches!(node.kind, NodeKind::Progress { .. })
}

/// Encolhe o primeiro texto encolhível (com `max_width`) do nó em `by` DIPs; se ele já
/// está no mínimo, tira o texto. Devolve se mudou algo.
fn squeeze_text(node: &mut Node, by: f32) -> bool {
    match &mut node.kind {
        NodeKind::Row { children, .. } | NodeKind::Column { children, .. } => {
            for i in (0..children.len()).rev() {
                if let NodeKind::Text { max_width: Some(mw), .. } = &mut children[i].kind {
                    if *mw > MIN_TEXT_W {
                        *mw = (*mw - by.max(8.0)).max(MIN_TEXT_W);
                    } else if children.len() > 1 {
                        children.remove(i);
                    } else {
                        continue;
                    }
                    return true;
                }
                if squeeze_text(&mut children[i], by) {
                    return true;
                }
            }
            false
        }
        _ => false,
    }
}

/// Movimento do foco do teclado na ilha expandida.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FocusMove {
    Next,
    Prev,
    Up,
    Down,
    Left,
    Right,
}

fn kind_tag(kind: &NodeKind) -> &'static str {
    match kind {
        NodeKind::Text { .. } => "text",
        NodeKind::Icon { .. } => "icon",
        NodeKind::Svg { .. } => "svg",
        NodeKind::Image { .. } => "image",
        NodeKind::Ring { .. } => "ring",
        NodeKind::Progress { .. } => "progress",
        NodeKind::Equalizer { .. } => "eq",
        NodeKind::Button { .. } => "button",
        NodeKind::Spinner { .. } => "spinner",
        NodeKind::Burst { .. } => "burst",
        NodeKind::Dot { .. } => "dot",
        _ => "other",
    }
}

fn attach_body(visual: &ContainerVisual, body: &Body) -> Result<()> {
    let children = visual.Children()?;
    match body {
        Body::Drawn { sprite, .. } | Body::Image { sprite, .. } | Body::Dot { sprite, .. } => children.InsertAtTop(sprite)?,
        Body::Ring { shape, overlay, .. } => {
            children.InsertAtTop(shape)?;
            children.InsertAtTop(overlay)?;
        }
        Body::Progress { track, .. } => children.InsertAtTop(track)?,
        Body::Equalizer { bars, .. } => {
            for (bar, _) in bars {
                children.InsertAtTop(bar)?;
            }
        }
        Body::Button { bg, sprite, .. } => {
            children.InsertAtTop(bg)?;
            children.InsertAtTop(sprite)?;
        }
        Body::Spinner { shape, .. } | Body::Burst { shape, .. } => children.InsertAtTop(shape)?,
    }
    Ok(())
}

/// "14:32" e "qua., 18 de dez." no fuso local.
fn clock_text() -> (String, String) {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    const DAYS: [&str; 7] = ["dom.", "seg.", "ter.", "qua.", "qui.", "sex.", "sáb."];
    const MONTHS: [&str; 12] = ["jan.", "fev.", "mar.", "abr.", "mai.", "jun.", "jul.", "ago.", "set.", "out.", "nov.", "dez."];
    (
        format!("{:02}:{:02}", t.wHour, t.wMinute),
        format!(
            "{}, {} de {}",
            DAYS[(t.wDayOfWeek as usize) % 7],
            t.wDay,
            MONTHS[(t.wMonth as usize).saturating_sub(1) % 12]
        ),
    )
}

/// Minuto atual (para saber quando o relógio do cabeçalho muda).
pub fn current_minute() -> u32 {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    t.wHour as u32 * 60 + t.wMinute as u32
}
