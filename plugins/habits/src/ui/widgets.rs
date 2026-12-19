//! Tema e controles próprios (no estilo das configurações da ilha: Windows 11 escuro).
//!
//! Desenho em modo imediato: cada redesenho pinta tudo e registra as áreas clicáveis
//! (`Frame::hit`), identificadas por texto ("done:<id>", "nav:overview"…). O mouse acha a
//! área pelo ponto; o clique chega à tela com o id.

use island_ui::textedit::TextEdit;
use windows::Win32::Graphics::DirectWrite::DWRITE_HIT_TEST_METRICS;

use super::gfx::{alpha, mix, r, white, Align, Color, Paint, Weight, R};

// --- Tema ------------------------------------------------------------------------------------

/// Fundo das capturas (sem o Mica) e da janela sem efeito do sistema.
pub const BASE: Color = super::gfx::rgba(0x20, 0x20, 0x22, 1.0);
pub const TEXT: Color = white(0.95);
pub const DIM: Color = white(0.62);
pub const FAINT: Color = white(0.40);
pub const CARD: Color = white(0.055);
pub const CARD_HOVER: Color = white(0.085);
pub const LINE: Color = white(0.08);
pub const EMPTY: Color = white(0.07);
pub const GREEN: Color = super::gfx::rgba(0x30, 0xD1, 0x58, 1.0);
pub const YELLOW: Color = super::gfx::rgba(0xFF, 0xD6, 0x0A, 1.0);
pub const ORANGE: Color = super::gfx::rgba(0xFF, 0x9F, 0x0A, 1.0);
pub const RED: Color = super::gfx::rgba(0xFF, 0x45, 0x3A, 1.0);
pub const BLUE: Color = super::gfx::rgba(0x4C, 0x8D, 0xF6, 1.0);

/// Cor de uma taxa: verde ≥ 80%, amarelo ≥ 50%, vermelho abaixo.
pub fn rate_color(rate: f32) -> Color {
    if rate >= 0.8 {
        GREEN
    } else if rate >= 0.5 {
        YELLOW
    } else {
        RED
    }
}

pub fn pct(v: f32) -> String {
    format!("{}%", (v * 100.0).round() as i32)
}

// --- Quadro ----------------------------------------------------------------------------------

pub struct Frame<'a> {
    pub p: Paint<'a>,
    pub hits: Vec<(R, String)>,
    pub tips: Vec<(R, String)>,
    pub hover: Option<String>,
    pub pressed: Option<String>,
    pub focus: Option<String>,
    pub accent: Color,
    /// Deslocamento vertical atual (rolagem): as áreas ficam em coordenadas da janela.
    pub dy: f32,
    /// Área visível da região rolável (áreas fora dela não são clicáveis).
    pub clip: Option<R>,
}

impl<'a> Frame<'a> {
    pub fn new(p: Paint<'a>, accent: Color) -> Frame<'a> {
        Frame { p, hits: Vec::new(), tips: Vec::new(), hover: None, pressed: None, focus: None, accent, dy: 0.0, clip: None }
    }

    fn window_rect(&self, rc: R) -> Option<R> {
        let rc = r(rc.x, rc.y + self.dy, rc.w, rc.h);
        match self.clip {
            Some(c) => {
                let top = rc.y.max(c.y);
                let bottom = rc.bottom().min(c.bottom());
                (bottom > top).then(|| r(rc.x, top, rc.w, bottom - top))
            }
            None => Some(rc),
        }
    }

    /// Registra uma área clicável.
    pub fn hit(&mut self, rc: R, id: impl Into<String>) {
        if let Some(w) = self.window_rect(rc) {
            self.hits.push((w, id.into()));
        }
    }

    /// Dica ao parar o mouse em cima.
    pub fn tip(&mut self, rc: R, text: impl Into<String>) {
        if let Some(w) = self.window_rect(rc) {
            self.tips.push((w, text.into()));
        }
    }

    pub fn is_hover(&self, id: &str) -> bool {
        self.hover.as_deref() == Some(id)
    }

    pub fn is_focus(&self, id: &str) -> bool {
        self.focus.as_deref() == Some(id)
    }

    // --- Controles ---

    pub fn card(&self, rc: R) {
        self.p.fill(rc, 8.0, CARD);
        self.p.stroke(rc, 8.0, white(0.045), 1.0);
    }

    /// Botão com texto (e ícone opcional). `style`: aparência.
    pub fn button(&mut self, rc: R, label: &str, icon: Option<&str>, style: Btn, id: &str) {
        let hover = self.is_hover(id);
        let pressed = self.pressed.as_deref() == Some(id);
        let (bg, fg) = match style {
            Btn::Subtle => (if hover { white(0.12) } else { white(0.07) }, TEXT),
            Btn::Plain => (if hover { white(0.08) } else { white(0.0) }, TEXT),
            Btn::Accent => (if hover { mix(self.accent, white(1.0), 0.12) } else { self.accent }, Color { r: 0.0, g: 0.0, b: 0.0, a: 0.9 }),
        };
        let bg = if pressed { alpha(bg, 0.8) } else { bg };
        self.p.fill(rc, 6.0, bg);
        if style == Btn::Subtle {
            self.p.stroke(rc, 6.0, white(0.06), 1.0);
        }
        let tw = self.p.measure(label, 13.0, Weight::Regular);
        let iw = if icon.is_some() { 16.0 + if label.is_empty() { 0.0 } else { 8.0 } } else { 0.0 };
        let x = rc.cx() - (tw + iw) / 2.0;
        if let Some(ic) = icon {
            self.p.icon(ic, x + 8.0, rc.cy(), 13.0, fg);
        }
        if !label.is_empty() {
            self.p.text(label, r(x + iw, rc.y, tw + 2.0, rc.h), 13.0, Weight::Regular, fg, Align::Left);
        }
        self.hit(rc, id);
    }

    /// Botão redondo só com ícone.
    pub fn icon_button(&mut self, cx: f32, cy: f32, size: f32, icon: &str, color: Option<Color>, filled: bool, id: &str, tip: &str) {
        let rc = r(cx - size / 2.0, cy - size / 2.0, size, size);
        let hover = self.is_hover(id);
        let base = color.unwrap_or(white(1.0));
        let bg = if filled {
            if hover {
                alpha(base, 0.32)
            } else {
                alpha(base, 0.18)
            }
        } else if hover {
            white(0.1)
        } else {
            white(0.0)
        };
        self.p.fill(rc, size / 2.0, bg);
        self.p.icon(icon, cx, cy, size * 0.42, color.unwrap_or(TEXT));
        self.hit(rc, id);
        if !tip.is_empty() {
            self.tip(rc, tip);
        }
    }

    /// Chip liga/desliga (dias da semana, motivos rápidos…).
    pub fn chip(&mut self, rc: R, label: &str, on: bool, color: Color, id: &str) {
        let hover = self.is_hover(id);
        let bg = if on {
            alpha(color, if hover { 0.42 } else { 0.3 })
        } else if hover {
            white(0.1)
        } else {
            white(0.055)
        };
        self.p.fill(rc, rc.h / 2.0, bg);
        self.p.stroke(rc, rc.h / 2.0, if on { alpha(color, 0.7) } else { white(0.08) }, 1.0);
        self.p.text(label, rc, 12.5, if on { Weight::Semibold } else { Weight::Regular }, if on { TEXT } else { DIM }, Align::Center);
        self.hit(rc, id);
    }

    /// Chave (toggle) de 40×20 em `(x, y)` (canto superior esquerdo).
    pub fn toggle(&mut self, x: f32, y: f32, on: bool, id: &str) {
        let rc = r(x, y, 40.0, 20.0);
        if on {
            self.p.fill(rc, 10.0, self.accent);
            self.p.circle(x + 30.0, y + 10.0, 6.0, Color { r: 0.0, g: 0.0, b: 0.0, a: 0.85 });
        } else {
            self.p.stroke(rc, 10.0, white(if self.is_hover(id) { 0.75 } else { 0.55 }), 1.0);
            self.p.circle(x + 10.0, y + 10.0, 5.0, white(0.75));
        }
        self.hit(r(x - 4.0, y - 6.0, 48.0, 32.0), id);
    }

    /// Campo de texto de uma linha.
    pub fn field(&mut self, rc: R, edit: &TextEdit, placeholder: &str, id: &str) {
        let focused = self.is_focus(id);
        let hover = self.is_hover(id);
        self.p.fill(rc, 6.0, if focused { white(0.03) } else if hover { white(0.09) } else { white(0.06) });
        self.p.stroke(rc, 6.0, white(0.07), 1.0);
        if focused {
            // Linha de foco embaixo, na cor de destaque (como no Windows 11).
            self.p.fill(r(rc.x + 1.0, rc.bottom() - 2.0, rc.w - 2.0, 2.0), 1.0, self.accent);
        }
        let inner = r(rc.x + 10.0, rc.y, rc.w - 20.0, rc.h);
        let size = 13.0;
        if edit.text.is_empty() {
            if !focused || !placeholder.is_empty() {
                self.p.text(placeholder, inner, size, Weight::Regular, FAINT, Align::Left);
            }
        } else {
            if focused {
                if let Some((a, b)) = edit.selection_utf16() {
                    let (xa, xb) = (self.caret_x(&edit.text, a, size), self.caret_x(&edit.text, b, size));
                    self.p.fill(r(inner.x + xa, rc.y + 6.0, (xb - xa).max(1.0), rc.h - 12.0), 2.0, alpha(self.accent, 0.45));
                }
            }
            self.p.clip(inner);
            self.p.text(&edit.text, r(inner.x, inner.y, 4000.0, inner.h), size, Weight::Regular, TEXT, Align::Left);
            self.p.pop_clip();
        }
        if focused {
            let x = inner.x + self.caret_x(&edit.text, edit.caret_utf16(), size);
            self.p.fill(r(x, rc.y + 7.0, 1.2, rc.h - 14.0), 0.0, TEXT);
        }
        self.hit(rc, id);
    }

    fn caret_x(&self, text: &str, pos: u32, size: f32) -> f32 {
        let gfx = self.p.gfx;
        let Some(format) = gfx.format(&gfx.ui_font, size, Weight::Regular, Align::Left, false) else { return 0.0 };
        let Some(layout) = gfx.layout(text, &format, 4000.0, 40.0) else { return 0.0 };
        let (mut x, mut y) = (0.0f32, 0.0f32);
        let mut m = DWRITE_HIT_TEST_METRICS::default();
        unsafe {
            let _ = layout.HitTestTextPosition(pos, false, &mut x, &mut y, &mut m);
        }
        x
    }

    /// Título de seção.
    pub fn heading(&self, text: &str, x: f32, y: f32, w: f32) {
        self.p.text(text, r(x, y, w, 20.0), 14.0, Weight::Semibold, TEXT, Align::Left);
    }

    /// Rótulo pequeno e apagado.
    pub fn caption(&self, text: &str, rc: R) {
        self.p.text(text, rc, 12.0, Weight::Regular, DIM, Align::Left);
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Btn {
    Subtle,
    Plain,
    Accent,
}
