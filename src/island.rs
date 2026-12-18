//! A ilha: um "notch" colado no topo da tela que hospeda os widgets.
//!
//! Forma = corpo (retângulo com só os cantos de baixo arredondados) + duas "orelhas"
//! côncavas que ligam a borda de cima da tela às laterais do corpo. Para aparecer, a ilha
//! não desliza: o conjunto inteiro cresce verticalmente a partir do topo, então ela está
//! sempre "apoiada" na borda e a forma nunca se deforma de modo desigual.

use windows::core::Result;
use windows::UI::Color;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::{
    CompositionRoundedRectangleGeometry, CompositionStretch, Compositor, ContainerVisual,
    ShapeVisual, SpriteVisual,
};
use windows::Win32::Foundation::HWND;
use windows_numerics::{Vector2, Vector3};

use crate::compositor::{create_window_target, spring_to, stop, tween_to, Spring, Value};
use crate::render::{rect, rgba, Graphics};
use crate::widgets::{Layout, Widget, WidgetContext};

// Medidas lógicas (DIPs, 96 dpi). Multiplicadas pela escala do monitor.
const COMPACT_H: f32 = 34.0;
pub const IDLE_W: f32 = 248.0;
pub const EXPANDED_W: f32 = 520.0;
pub const EXPANDED_H: f32 = 160.0;
/// Raio dos cantos de baixo (os de cima ficam retos, colados no topo da tela).
const COMPACT_RADIUS: f32 = 14.0;
const EXPANDED_RADIUS: f32 = 28.0;
/// Lado das "orelhas" côncavas nos cantos de cima.
const EAR: f32 = 12.0;
/// Quanto (px) cada orelha avança por baixo do corpo, para nunca haver fresta na junção.
const EAR_OVERLAP: f32 = 2.0;
/// Margem transparente (px) em volta da orelha, dentro da própria superfície. A superfície
/// mora num atlas compartilhado com o texto e a capa; esmagada pela animação, a amostragem
/// pode passar da borda dela, e então lê esta margem em vez dos pixels dos vizinhos.
const EAR_PAD: f32 = 2.0;
/// Folga em volta do estado expandido para o overshoot da mola (e para as orelhas).
const PAD: f32 = 24.0;

const SPRING_EXPAND: Spring = Spring { response_s: 0.42, damping: 0.68 };
pub const SPRING_COLLAPSE: Spring = Spring { response_s: 0.34, damping: 0.9 };
/// Quando a largura compacta muda (ex.: começou a tocar música).
pub const SPRING_RESIZE: Spring = Spring { response_s: 0.5, damping: 0.72 };
/// Crescer a partir do topo (quase sem quique) e recolher de volta.
const SPRING_REVEAL: Spring = Spring { response_s: 0.4, damping: 0.85 };
pub const SPRING_HIDE: Spring = Spring { response_s: 0.28, damping: 1.0 };

/// Retângulo da ilha em pixels, relativo à janela.
#[derive(Clone, Copy, Debug)]
pub struct Shape {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub radius: f32,
}

impl Shape {
    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.x + self.w && py >= 0.0 && py <= self.y + self.h
    }

    /// Retângulo da geometria arredondada: estendido para cima por `radius`, para que os
    /// cantos de cima fiquem fora da tela e só os de baixo apareçam arredondados.
    fn geometry(&self) -> (Vector2, Vector2) {
        (
            Vector2 { X: self.x, Y: self.y - self.radius },
            Vector2 { X: self.w, Y: self.h + self.radius },
        )
    }
}

#[derive(Clone, Copy)]
pub struct Metrics {
    pub scale: f32,
}

impl Metrics {
    /// Tamanho fixo do HWND em pixels (comporta o estado expandido + folga).
    pub fn window_size(&self) -> (i32, i32) {
        let w = (EXPANDED_W + PAD * 2.0) * self.scale;
        let h = (EXPANDED_H + PAD) * self.scale;
        (w.ceil() as i32, h.ceil() as i32)
    }

    fn shape(&self, w: f32, h: f32, radius: f32) -> Shape {
        let (win_w, _) = self.window_size();
        let (w, h) = (w * self.scale, h * self.scale);
        Shape {
            x: ((win_w as f32 - w) / 2.0).round(),
            y: 0.0,
            w: w.round(),
            h: h.round(),
            radius: radius * self.scale,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Backdrop {
    /// Blur real do que está atrás da janela (HostBackdropBrush), sob um preto translúcido.
    Host,
    /// Preto sólido, sem blur (padrão: é o visual do notch e não tem nada vazando nas bordas).
    Tint,
}

impl Backdrop {
    pub fn from_env() -> Self {
        match std::env::var("ISLAND_BACKDROP").as_deref() {
            Ok("host") | Ok("blur") => Backdrop::Host,
            _ => Backdrop::Tint,
        }
    }
}

/// Monta o contexto de widget emprestando só os campos necessários
/// (assim `self.widgets` continua livre para empréstimo mutável).
macro_rules! widget_ctx {
    ($island:expr) => {
        WidgetContext {
            compositor: &$island.compositor,
            graphics: &$island.graphics,
            root: &$island.content,
            scale: $island.metrics.scale,
        }
    };
}

pub struct Island {
    compositor: Compositor,
    graphics: Graphics,
    _target: DesktopWindowTarget,
    root: ContainerVisual,
    /// Contém a ilha inteira. Sua escala vertical, ancorada no topo, faz a ilha aparecer e
    /// sumir sem deformar a forma (corpo e orelhas encolhem juntos, sempre colados na borda).
    scaler: ContainerVisual,
    /// Blur (opcional) e conteúdo, recortados por `clip_geometry`.
    backdrop_box: ContainerVisual,
    content_box: ContainerVisual,
    content: ContainerVisual,
    /// O preenchimento preto. É uma forma (com antialiasing), não um recorte: é ela que
    /// define o contorno visível da ilha.
    fill: ShapeVisual,
    fill_geometry: CompositionRoundedRectangleGeometry,
    /// Mesma forma, 1 px para dentro. Recortes (clips) não têm antialiasing, então a borda
    /// serrilhada deles fica escondida sob a borda suave do preenchimento.
    clip_geometry: CompositionRoundedRectangleGeometry,
    /// Orelhas esquerda e direita (a direita é a esquerda espelhada).
    ears: [SpriteVisual; 2],
    tint_alpha: u8,
    metrics: Metrics,
    expanded: bool,
    visible: bool,
    compact_w: f32,
    widgets: Vec<Box<dyn Widget>>,
}

/// Escala do `scaler` em cada estado de visibilidade.
fn visibility_scale(visible: bool) -> Vector3 {
    Vector3 { X: 1.0, Y: if visible { 1.0 } else { 0.0 }, Z: 1.0 }
}

impl Island {
    pub fn new(
        hwnd: HWND,
        metrics: Metrics,
        backdrop: Backdrop,
        widgets: Vec<Box<dyn Widget>>,
    ) -> Result<Self> {
        let compositor = Compositor::new()?;
        let target = create_window_target(&compositor, hwnd)?;
        let graphics = Graphics::new(&compositor)?;

        let root = compositor.CreateContainerVisual()?;
        target.SetRoot(&root)?;
        let scaler = compositor.CreateContainerVisual()?;
        root.Children()?.InsertAtTop(&scaler)?;

        let fill_geometry = compositor.CreateRoundedRectangleGeometry()?;
        let clip_geometry = compositor.CreateRoundedRectangleGeometry()?;

        // 1) Blur do que está atrás (por baixo do preto).
        let backdrop_box = compositor.CreateContainerVisual()?;
        backdrop_box.SetClip(&compositor.CreateGeometricClipWithGeometry(&clip_geometry)?)?;
        if backdrop == Backdrop::Host {
            let blur = compositor.CreateSpriteVisual()?;
            blur.SetBrush(&compositor.CreateHostBackdropBrush()?)?;
            blur.SetRelativeSizeAdjustment(Vector2 { X: 1.0, Y: 1.0 })?;
            backdrop_box.Children()?.InsertAtTop(&blur)?;
        }
        scaler.Children()?.InsertAtTop(&backdrop_box)?;

        // 2) Preto quase opaco (se funde à moldura da tela); o blur ainda aparece de leve.
        // ISLAND_TINT (0–255) ajusta a opacidade sem recompilar.
        let default_alpha = if backdrop == Backdrop::Host { 0xF0 } else { 0xFF };
        let tint_alpha = std::env::var("ISLAND_TINT")
            .ok()
            .and_then(|v| v.parse::<u8>().ok())
            .unwrap_or(default_alpha);
        let fill = compositor.CreateShapeVisual()?;
        let shape = compositor.CreateSpriteShapeWithGeometry(&fill_geometry)?;
        shape.SetFillBrush(&compositor.CreateColorBrushWithColor(Color {
            A: tint_alpha,
            R: 0,
            G: 0,
            B: 0,
        })?)?;
        fill.Shapes()?.Append(&shape)?;
        scaler.Children()?.InsertAtTop(&fill)?;

        // 3) Conteúdo dos widgets.
        let content_box = compositor.CreateContainerVisual()?;
        content_box.SetClip(&compositor.CreateGeometricClipWithGeometry(&clip_geometry)?)?;
        let content = compositor.CreateContainerVisual()?;
        content.SetRelativeSizeAdjustment(Vector2 { X: 1.0, Y: 1.0 })?;
        content.SetOpacity(0.0)?;
        content_box.Children()?.InsertAtTop(&content)?;
        scaler.Children()?.InsertAtTop(&content_box)?;

        // 4) Orelhas: desenhadas com D2D (antialiasing próprio) na mesma cor do preenchimento.
        let ears = [compositor.CreateSpriteVisual()?, compositor.CreateSpriteVisual()?];
        for ear in &ears {
            scaler.Children()?.InsertAtTop(ear)?;
        }
        ears[1].SetScale(Vector3 { X: -1.0, Y: 1.0, Z: 1.0 })?;

        let mut island = Self {
            compositor,
            graphics,
            _target: target,
            root,
            scaler,
            backdrop_box,
            content_box,
            content,
            fill,
            fill_geometry,
            clip_geometry,
            ears,
            tint_alpha,
            metrics,
            expanded: false,
            // Começa escondida; a janela decide quando mostrar.
            visible: false,
            compact_w: IDLE_W,
            widgets,
        };
        island.build_ears()?;
        island.mount_widgets()?;
        island.compact_w = island.wanted_compact_width();
        island.apply_layout()?;
        Ok(island)
    }

    /// (Re)desenha as orelhas na escala atual.
    fn build_ears(&mut self) -> Result<()> {
        // A orelha avança EAR_OVERLAP px por baixo do corpo. Durante as molas, corpo e orelha
        // ficam em posições fracionárias; sem sobreposição, as duas bordas suavizadas se
        // encontram e o fundo vaza entre elas (uma linha clara de 1 px que pisca).
        let side = self.ear_size();
        let (width, height) = (side + EAR_OVERLAP + EAR_PAD * 2.0, side + EAR_PAD * 2.0);
        let surface = self.graphics.surface(width, height)?;
        let color = rgba(0, 0, 0, self.tint_alpha as f32 / 255.0);
        let k = self.metrics.scale;
        self.graphics.draw(&surface, k, |dc, _, _| {
            // Coordenadas em DIPs: converte as medidas em px.
            let (pad, r, overlap) = (EAR_PAD / k, side / k, EAR_OVERLAP / k);
            Graphics::fill_ear(dc, pad, pad, r, color)?;
            let brush = unsafe { dc.CreateSolidColorBrush(&color, None)? };
            unsafe { dc.FillRectangle(&rect(pad + r, pad, overlap, r), &brush) };
            Ok(())
        })?;
        let brush = self.compositor.CreateSurfaceBrushWithSurface(&surface)?;
        brush.SetStretch(CompositionStretch::Fill)?;
        for ear in &self.ears {
            ear.SetBrush(&brush)?;
            ear.SetSize(Vector2 { X: width, Y: height })?;
        }
        Ok(())
    }

    pub fn scale(&self) -> f32 {
        self.metrics.scale
    }

    /// Lado (px) das orelhas: largura extra de cada lado do corpo e altura a partir do topo.
    pub fn ear_size(&self) -> f32 {
        (EAR * self.metrics.scale).round()
    }

    pub fn shape(&self, expanded: bool) -> Shape {
        if expanded {
            self.metrics.shape(EXPANDED_W, EXPANDED_H, EXPANDED_RADIUS)
        } else {
            self.metrics.shape(self.compact_w, COMPACT_H, COMPACT_RADIUS)
        }
    }

    pub fn current_shape(&self) -> Shape {
        self.shape(self.expanded)
    }

    /// Offset de cada orelha para a forma dada (a direita é espelhada em X). A margem
    /// transparente fica para fora: acima dela é fora da tela.
    fn ear_offsets(&self, s: Shape) -> [Vector3; 2] {
        let (e, p) = (self.ear_size(), EAR_PAD);
        [
            Vector3 { X: s.x - e - p, Y: -p, Z: 0.0 },
            Vector3 { X: s.x + s.w + e + p, Y: -p, Z: 0.0 },
        ]
    }

    /// (geometria, offset, tamanho, raio) do preenchimento e do recorte 1 px para dentro.
    fn geometry_targets(
        &self,
        s: Shape,
    ) -> [(&CompositionRoundedRectangleGeometry, Vector2, Vector2, f32); 2] {
        let (offset, size) = s.geometry();
        let inset = 1.0;
        [
            (&self.fill_geometry, offset, size, s.radius),
            (
                &self.clip_geometry,
                Vector2 { X: offset.X + inset, Y: offset.Y },
                Vector2 { X: size.X - inset * 2.0, Y: size.Y - inset },
                (s.radius - inset).max(0.0),
            ),
        ]
    }

    fn layout_state(&self, spring: Option<Spring>) -> Layout {
        Layout {
            expanded: self.expanded,
            compact: self.shape(false),
            expanded_shape: self.shape(true),
            spring,
        }
    }

    fn wanted_compact_width(&self) -> f32 {
        self.widgets
            .iter()
            .map(|w| w.compact_width())
            .fold(IDLE_W, f32::max)
    }

    fn mount_widgets(&mut self) -> Result<()> {
        let ctx = widget_ctx!(self);
        for widget in self.widgets.iter_mut() {
            widget.mount(&ctx)?;
        }
        Ok(())
    }

    fn layout_widgets(&mut self, spring: Option<Spring>) -> Result<()> {
        let layout = self.layout_state(spring);
        let ctx = widget_ctx!(self);
        for widget in self.widgets.iter_mut() {
            widget.layout(&ctx, &layout)?;
        }
        Ok(())
    }

    /// Reaplica tudo sem animação (início, mudança de DPI/monitor).
    pub fn set_metrics(&mut self, metrics: Metrics) -> Result<()> {
        let rescaled = (metrics.scale - self.metrics.scale).abs() > f32::EPSILON;
        self.metrics = metrics;
        if rescaled {
            self.build_ears()?;
            self.mount_widgets()?;
        }
        self.apply_layout()
    }

    fn apply_layout(&mut self) -> Result<()> {
        let (w, h) = self.metrics.window_size();
        let size = Vector2 { X: w as f32, Y: h as f32 };
        for visual in [&self.root, &self.scaler, &self.backdrop_box, &self.content_box] {
            visual.SetSize(size)?;
        }
        self.fill.SetSize(size)?;
        // Ancorado no centro do topo: a escala vertical cresce a ilha a partir da borda.
        self.scaler.SetCenterPoint(Vector3 { X: w as f32 / 2.0, Y: 0.0, Z: 0.0 })?;
        stop(&self.scaler, "Scale")?;
        self.scaler.SetScale(visibility_scale(self.visible))?;
        self.scaler.SetIsVisible(self.visible)?;
        stop(&self.scaler, "Opacity")?;
        self.scaler.SetOpacity(if self.visible { 1.0 } else { 0.0 })?;

        let s = self.current_shape();
        for (geometry, offset, size, radius) in self.geometry_targets(s) {
            for property in ["Offset", "Size", "CornerRadius"] {
                stop(geometry, property)?;
            }
            geometry.SetOffset(offset)?;
            geometry.SetSize(size)?;
            geometry.SetCornerRadius(Vector2 { X: radius, Y: radius })?;
        }
        for (ear, offset) in self.ears.iter().zip(self.ear_offsets(s)) {
            stop(ear, "Offset")?;
            ear.SetOffset(offset)?;
        }
        let opacity = if self.visible { 1.0 } else { 0.0 };
        for visual in [&self.content, &self.backdrop_box] {
            stop(visual, "Opacity")?;
            visual.SetOpacity(opacity)?;
        }
        self.layout_widgets(None)
    }

    /// Anima a forma até o estado atual. Preenchimento, recorte e orelhas usam a mesma
    /// mola, então tudo continua centralizado e encaixado durante o movimento.
    fn animate_shape(&mut self, spring: Spring) -> Result<()> {
        let s = self.current_shape();
        let c = &self.compositor;
        for (geometry, offset, size, radius) in self.geometry_targets(s) {
            spring_to(c, geometry, "Size", Value::Vec2(size), spring)?;
            spring_to(c, geometry, "Offset", Value::Vec2(offset), spring)?;
            spring_to(c, geometry, "CornerRadius", Value::Vec2(Vector2 { X: radius, Y: radius }), spring)?;
        }
        for (ear, offset) in self.ears.iter().zip(self.ear_offsets(s)) {
            spring_to(c, ear, "Offset", Value::Vec3(offset), spring)?;
        }
        self.layout_widgets(Some(spring))
    }

    /// Leva a ilha ao estado pedido: escondida (rente ao topo), compacta ou expandida.
    /// `expanded` é ignorado quando `visible` é falso (escondida é sempre compacta).
    pub fn set_state(&mut self, visible: bool, expanded: bool) -> Result<()> {
        let expanded = visible && expanded;

        if visible != self.visible {
            self.visible = visible;
            if visible {
                self.scaler.SetIsVisible(true)?;
            }
            let spring = if visible { SPRING_REVEAL } else { SPRING_HIDE };
            spring_to(
                &self.compositor,
                &self.scaler,
                "Scale",
                Value::Vec3(visibility_scale(visible)),
                spring,
            )?;
            // A escala nunca é vista perto de zero: ali a GPU amostra texturas fora das
            // superfícies (pixels claros piscando na linha do topo). Ao fechar, a ilha some
            // com um fade quando já tem poucos px de altura; ao abrir, nasce transparente.
            let (opacity, ms, delay) = if visible { (1.0, 60, 0) } else { (0.0, 80, 140) };
            tween_to(&self.compositor, &self.scaler, "Opacity", Value::Scalar(opacity), ms, delay)?;
            // Conteúdo (e o blur, se houver) aparecem enquanto a ilha cresce e somem antes de
            // ela achatar: achatados, viram uma linha clara piscando na borda de baixo.
            let (opacity, ms, delay) = if visible { (1.0, 220, 60) } else { (0.0, 70, 0) };
            for visual in [&self.content, &self.backdrop_box] {
                tween_to(&self.compositor, visual, "Opacity", Value::Scalar(opacity), ms, delay)?;
            }
        }

        if expanded != self.expanded {
            self.expanded = expanded;
            let spring = match (visible, expanded) {
                (false, _) => SPRING_HIDE,
                (_, true) => SPRING_EXPAND,
                (_, false) => SPRING_COLLAPSE,
            };
            self.animate_shape(spring)?;
        }
        Ok(())
    }

    /// As molas assentaram. Escondida, a ilha sai da árvore visual: com escala 0 ela ainda
    /// poderia deixar um fio de antialiasing na borda de cima.
    pub fn on_settled(&mut self) -> Result<()> {
        if !self.visible {
            self.scaler.SetIsVisible(false)?;
        }
        Ok(())
    }

    /// Um widget avisou que tem dados novos. Retorna `true` se a forma compacta mudou
    /// (a janela pode precisar atualizar a região clicável).
    pub fn on_widget_message(&mut self, index: usize) -> Result<bool> {
        {
            let ctx = widget_ctx!(self);
            if let Some(widget) = self.widgets.get_mut(index) {
                widget.update(&ctx)?;
            }
        }
        let wanted = self.wanted_compact_width();
        if (wanted - self.compact_w).abs() < 0.5 {
            return Ok(false);
        }
        self.compact_w = wanted;
        self.animate_shape(SPRING_RESIZE)?;
        Ok(true)
    }

    /// Clique em pixels da janela. `true` = algum widget tratou.
    pub fn click(&mut self, x: f32, y: f32) -> Result<bool> {
        let layout = self.layout_state(None);
        let ctx = widget_ctx!(self);
        for widget in self.widgets.iter_mut() {
            if widget.click(&ctx, x, y, &layout)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
