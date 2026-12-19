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
    CompositionLinearGradientBrush, CompositionMappingMode, CompositionRoundedRectangleGeometry,
    CompositionSpriteShape, CompositionStretch, Compositor, ContainerVisual, LayerVisual,
    ShapeVisual, SpriteVisual,
};
use windows::Win32::Foundation::HWND;
use windows_numerics::{Vector2, Vector3};

use island_sdk::Alert;

use crate::compositor::{create_window_target, spring_to, stop, tween_to, Spring, Value};
use crate::plugins::Content;
use crate::render::{rect, rgba, Graphics};

fn rgba_of(c: Rgba) -> windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F {
    rgba(c.r, c.g, c.b, c.alpha())
}
use crate::scene::{Layout, Scene, COMPACT_H, IDLE_W, MAX_EXPANDED_H};
use crate::theme::{self, Gradient, Rgba};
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

/// Geometria da janela. O HWND ocupa a largura inteira do monitor (só a região clicável
/// acompanha a ilha), então mudar a posição horizontal é só mudar `center`.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Metrics {
    /// Escala de DPI × tamanho escolhido pelo usuário.
    pub scale: f32,
    /// Largura do monitor (e da janela), em px.
    pub width: f32,
    /// Centro horizontal da ilha, em px da janela.
    pub center: f32,
    /// Largura da ilha expandida (DIPs).
    pub expanded_w: f32,
    /// Largura máxima da ilha compacta (DIPs).
    pub compact_max: f32,
}

impl Metrics {
    /// `position`: 0 = o mais à esquerda possível, 1 = o mais à direita. A ilha expandida
    /// (com as orelhas e a folga da mola) fica sempre inteira dentro do monitor.
    pub fn new(scale: f32, width: f32, position: f32, expanded_w: f32, compact_max: f32) -> Self {
        let mut m = Self { scale, width, center: width / 2.0, expanded_w, compact_max };
        m.center = m.center_for(position);
        m
    }

    /// Meia largura que precisa caber dentro do monitor, em px: a da maior forma possível
    /// (expandida ou compacta no limite).
    fn half_extent(&self) -> f32 {
        (self.expanded_w.max(self.compact_max) / 2.0 + EAR + PAD) * self.scale
    }

    pub fn center_for(&self, position: f32) -> f32 {
        let half = self.half_extent();
        let free = self.width - half * 2.0;
        if free <= 0.0 {
            return (self.width / 2.0).round();
        }
        (half + position.clamp(0.0, 1.0) * free).round()
    }

    /// Inverso de `center_for`: a fração para um centro (px) desejado.
    pub fn position_for(&self, center: f32) -> f32 {
        let half = self.half_extent();
        let free = self.width - half * 2.0;
        if free <= 0.0 {
            return 0.5;
        }
        ((center - half) / free).clamp(0.0, 1.0)
    }

    /// Tamanho do HWND em pixels: o monitor inteiro de largura, a maior altura possível da
    /// ilha expandida + folga.
    pub fn window_size(&self) -> (i32, i32) {
        let h = (MAX_EXPANDED_H + PAD) * self.scale;
        (self.width.ceil() as i32, h.ceil() as i32)
    }

    pub fn shape(&self, w: f32, h: f32, radius: f32) -> Shape {
        let (w, h) = (w * self.scale, h * self.scale);
        Shape {
            x: (self.center - w / 2.0).round(),
            y: 0.0,
            w: w.round(),
            h: h.round(),
            radius: radius * self.scale,
        }
    }

    /// Forma compacta para uma largura em DIPs (usada para a zona de gatilho).
    pub fn compact_shape(&self, w: f32) -> Shape {
        self.shape(w, COMPACT_H, theme::with(|t| t.compact_radius))
    }

    /// Retângulo (px) que cobre a ilha expandida, as orelhas e o overshoot da mola.
    pub fn expanded_bounds(&self, expanded_h: f32) -> (i32, i32, i32, i32) {
        let s = self.shape(self.expanded_w, expanded_h, theme::with(|t| t.expanded_radius));
        let extra = (EAR + PAD) * self.scale;
        (
            (s.x - extra).floor() as i32,
            0,
            (s.x + s.w + extra).ceil() as i32,
            (s.h + PAD * self.scale).ceil() as i32,
        )
    }
}

/// Material da ilha: fundo (cor ou gradiente do tema) com opacidade `alpha`, com ou sem o
/// blur do que está atrás, contorno, cantos e orelhas.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Material {
    pub blur: bool,
    pub alpha: u8,
    pub background: Rgba,
    pub background_end: Rgba,
    pub gradient: Gradient,
    pub border: Rgba,
    /// DIPs; 0 = sem contorno.
    pub border_width: f32,
    pub expanded_radius: f32,
    pub ears: bool,
}

impl Material {
    /// Cor das orelhas (esquerda, direita): a do fundo onde cada uma encosta no corpo.
    fn ear_colors(&self) -> (Rgba, Rgba) {
        match self.gradient {
            Gradient::Horizontal => (self.background, self.background_end),
            _ => (self.background, self.background),
        }
    }
}

fn ui(c: Rgba) -> Color {
    Color { A: c.a, R: c.r, G: c.g, B: c.b }
}

pub struct Island {
    compositor: Compositor,
    graphics: Graphics,
    _target: DesktopWindowTarget,
    root: ContainerVisual,
    /// Contém a ilha inteira. Sua escala vertical, ancorada no topo, faz a ilha aparecer e
    /// sumir sem deformar a forma (corpo e orelhas encolhem juntos, sempre colados na borda).
    scaler: ContainerVisual,
    /// Blur (opcional), recortado na forma do corpo (`fill_geometry`, a mesma do
    /// preenchimento: recortado 1 px para dentro, sobraria um anel sem blur em volta).
    backdrop_box: ContainerVisual,
    content_box: ContainerVisual,
    content: ContainerVisual,
    /// Camada com o preenchimento e as orelhas, opacos; a opacidade da ilha é aplicada nela
    /// inteira. Opacidade em cada um escureceria a faixa onde a orelha passa por baixo do
    /// corpo (uma barra visível com a ilha translúcida).
    shell: LayerVisual,
    /// O preenchimento preto. É uma forma (com antialiasing), não um recorte: é ela que
    /// define o contorno visível da ilha.
    fill: ShapeVisual,
    /// A forma do preenchimento (o pincel troca com o tema: cor ou gradiente).
    fill_shape: CompositionSpriteShape,
    /// Gradiente do fundo, quando há (as pontas acompanham a forma).
    gradient: Option<CompositionLinearGradientBrush>,
    /// Contorno: o corpo inflado pela espessura, atrás do preenchimento. As orelhas cobrem a
    /// parte dele na altura delas e desenham o arco do contorno, então a linha é contínua.
    border_shape: CompositionSpriteShape,
    border_geometry: CompositionRoundedRectangleGeometry,
    /// Blur do que está atrás (HostBackdropBrush), quando ligado.
    blur: Option<SpriteVisual>,
    fill_geometry: CompositionRoundedRectangleGeometry,
    /// Mesma forma, 1 px para dentro. Recortes (clips) não têm antialiasing, então a borda
    /// serrilhada deles fica escondida sob a borda suave do preenchimento.
    clip_geometry: CompositionRoundedRectangleGeometry,
    /// Orelhas esquerda e direita (a direita é a esquerda espelhada).
    ears: [SpriteVisual; 2],
    material: Material,
    metrics: Metrics,
    expanded: bool,
    visible: bool,
    /// Ilha compacta (ou alerta): largura, altura e raio, em DIPs.
    compact: (f32, f32, f32),
    expanded_h: f32,
    scene: Scene,
}

/// Escala do `scaler` em cada estado de visibilidade.
fn visibility_scale(visible: bool) -> Vector3 {
    Vector3 { X: 1.0, Y: if visible { 1.0 } else { 0.0 }, Z: 1.0 }
}

impl Island {
    pub fn new(hwnd: HWND, metrics: Metrics, material: Material) -> Result<Self> {
        let compositor = Compositor::new()?;
        let target = create_window_target(&compositor, hwnd)?;
        let graphics = Graphics::new(&compositor)?;

        let root = compositor.CreateContainerVisual()?;
        target.SetRoot(&root)?;
        let scaler = compositor.CreateContainerVisual()?;
        root.Children()?.InsertAtTop(&scaler)?;

        let fill_geometry = compositor.CreateRoundedRectangleGeometry()?;
        let clip_geometry = compositor.CreateRoundedRectangleGeometry()?;
        let border_geometry = compositor.CreateRoundedRectangleGeometry()?;

        // 1) Blur do que está atrás (por baixo do preto), se ligado (ver `set_material`).
        let backdrop_box = compositor.CreateContainerVisual()?;
        backdrop_box.SetClip(&compositor.CreateGeometricClipWithGeometry(&fill_geometry)?)?;
        scaler.Children()?.InsertAtTop(&backdrop_box)?;

        // 2) O preto (se funde à moldura da tela) e as orelhas, numa camada achatada com a
        //    opacidade do material: translúcida, deixa o blur aparecer.
        let shell = compositor.CreateLayerVisual()?;
        shell.SetOpacity(material.alpha as f32 / 255.0)?;
        scaler.Children()?.InsertAtTop(&shell)?;
        let fill = compositor.CreateShapeVisual()?;
        let border_shape = compositor.CreateSpriteShapeWithGeometry(&border_geometry)?;
        fill.Shapes()?.Append(&border_shape)?;
        let fill_shape = compositor.CreateSpriteShapeWithGeometry(&fill_geometry)?;
        fill.Shapes()?.Append(&fill_shape)?;
        shell.Children()?.InsertAtTop(&fill)?;

        // Orelhas: desenhadas com D2D (antialiasing próprio), da cor do preenchimento.
        let ears = [compositor.CreateSpriteVisual()?, compositor.CreateSpriteVisual()?];
        for ear in &ears {
            shell.Children()?.InsertAtTop(ear)?;
        }
        ears[1].SetScale(Vector3 { X: -1.0, Y: 1.0, Z: 1.0 })?;

        // 3) Conteúdo dos plugins.
        let content_box = compositor.CreateContainerVisual()?;
        content_box.SetClip(&compositor.CreateGeometricClipWithGeometry(&clip_geometry)?)?;
        let content = compositor.CreateContainerVisual()?;
        content.SetRelativeSizeAdjustment(Vector2 { X: 1.0, Y: 1.0 })?;
        content.SetOpacity(0.0)?;
        content_box.Children()?.InsertAtTop(&content)?;
        scaler.Children()?.InsertAtTop(&content_box)?;

        let mut scene = Scene::new(&compositor, &graphics, &content, metrics.scale)?;
        scene.set_widths(metrics.expanded_w, metrics.compact_max)?;
        let mut island = Self {
            compositor,
            graphics,
            _target: target,
            root,
            scaler,
            backdrop_box,
            content_box,
            content,
            shell,
            fill,
            fill_shape,
            gradient: None,
            border_shape,
            border_geometry,
            blur: None,
            fill_geometry,
            clip_geometry,
            ears,
            material,
            metrics,
            expanded: false,
            // Começa escondida; a janela decide quando mostrar.
            visible: false,
            compact: (IDLE_W, COMPACT_H, theme::with(|t| t.compact_radius)),
            expanded_h: crate::scene::MIN_EXPANDED_H,
            scene,
        };
        island.set_blur(material.blur)?;
        island.apply_brushes()?;
        island.build_ears()?;
        island.sync_sizes();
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
        let k = self.metrics.scale;
        let m = self.material;
        let border = (m.border_width > 0.0).then(|| (rgba_of(m.border), m.border_width));
        let (left, right) = m.ear_colors();
        // Cada orelha tem a sua superfície (com gradiente horizontal, as cores diferem); a da
        // direita continua sendo a da esquerda espelhada.
        for (ear, color) in self.ears.iter().zip([left, right]) {
            let surface = self.graphics.surface(width, height)?;
            let color = rgba_of(color);
            self.graphics.draw(&surface, k, |dc, _, _| {
                // Coordenadas em DIPs: converte as medidas em px.
                let (pad, r, overlap) = (EAR_PAD / k, side / k, EAR_OVERLAP / k);
                Graphics::fill_ear(dc, pad, pad, r, color)?;
                let brush = unsafe { dc.CreateSolidColorBrush(&color, None)? };
                unsafe { dc.FillRectangle(&rect(pad + r, pad, overlap, r), &brush) };
                if let Some((border, width)) = border {
                    Graphics::stroke_ear(dc, pad, pad, r, width, border)?;
                }
                Ok(())
            })?;
            let brush = self.compositor.CreateSurfaceBrushWithSurface(&surface)?;
            brush.SetStretch(CompositionStretch::Fill)?;
            ear.SetBrush(&brush)?;
            ear.SetSize(Vector2 { X: width, Y: height })?;
            ear.SetIsVisible(m.ears)?;
        }
        Ok(())
    }

    pub fn scale(&self) -> f32 {
        self.metrics.scale
    }

    pub fn metrics(&self) -> Metrics {
        self.metrics
    }

    /// Compositor e device de desenho, para a janela de configurações reaproveitar.
    pub fn graphics(&self) -> (Compositor, Graphics) {
        (self.compositor.clone(), self.graphics.clone())
    }

    /// Largura compacta atual, em DIPs.
    pub fn compact_width(&self) -> f32 {
        self.compact.0
    }

    pub fn expanded_height(&self) -> f32 {
        self.expanded_h
    }

    fn set_blur(&mut self, on: bool) -> Result<()> {
        match (on, self.blur.take()) {
            (true, None) => {
                let blur = self.compositor.CreateSpriteVisual()?;
                blur.SetBrush(&self.compositor.CreateHostBackdropBrush()?)?;
                blur.SetRelativeSizeAdjustment(Vector2 { X: 1.0, Y: 1.0 })?;
                self.backdrop_box.Children()?.InsertAtTop(&blur)?;
                self.blur = Some(blur);
            }
            (false, Some(old)) => self.backdrop_box.Children()?.Remove(&old)?,
            (_, keep) => self.blur = keep,
        }
        Ok(())
    }

    /// Troca o material ao vivo (tela de configurações, tema).
    pub fn set_material(&mut self, material: Material) -> Result<()> {
        if material == self.material {
            return Ok(());
        }
        let old = self.material;
        self.material = material;
        self.set_blur(material.blur)?;
        if material.alpha != old.alpha {
            self.shell.SetOpacity(material.alpha as f32 / 255.0)?;
        }
        let looks = |m: &Material| (m.background, m.background_end, m.gradient, m.border, m.border_width.to_bits(), m.ears);
        if looks(&material) != looks(&old) {
            self.apply_brushes()?;
            self.build_ears()?;
        }
        if material.expanded_radius != old.expanded_radius || material.border_width != old.border_width {
            self.apply_layout()?;
        } else if looks(&material) != looks(&old) {
            self.place_gradient(None)?;
        }
        Ok(())
    }

    /// O tema mudou: material, cantos, fontes e cores do conteúdo.
    pub fn set_theme(&mut self, material: Material) -> Result<()> {
        self.scene.set_theme()?;
        self.sync_sizes();
        self.material = Material { ears: !material.ears, ..material }; // força redesenhar
        self.set_material(material)?;
        self.apply_layout()
    }

    /// Pincéis do preenchimento e do contorno.
    fn apply_brushes(&mut self) -> Result<()> {
        let c = &self.compositor;
        let m = self.material;
        if m.gradient == Gradient::Solid {
            self.gradient = None;
            self.fill_shape.SetFillBrush(&c.CreateColorBrushWithColor(ui(m.background))?)?;
        } else {
            let brush = c.CreateLinearGradientBrush()?;
            brush.SetMappingMode(CompositionMappingMode::Absolute)?;
            let stops = brush.ColorStops()?;
            stops.Append(&c.CreateColorGradientStopWithOffsetAndColor(0.0, ui(m.background))?)?;
            stops.Append(&c.CreateColorGradientStopWithOffsetAndColor(1.0, ui(m.background_end))?)?;
            self.fill_shape.SetFillBrush(&brush)?;
            self.gradient = Some(brush);
        }
        if m.border_width > 0.0 {
            self.border_shape.SetFillBrush(&c.CreateColorBrushWithColor(ui(m.border))?)?;
        } else {
            self.border_shape.SetFillBrush(None)?;
        }
        Ok(())
    }

    /// Pontas do gradiente (px da janela) para a forma: vertical do fim das orelhas até o fundo
    /// da ilha (as orelhas ficam na cor de cima); horizontal de uma lateral à outra.
    fn gradient_points(&self, s: Shape) -> (Vector2, Vector2) {
        match self.material.gradient {
            Gradient::Horizontal => (Vector2 { X: s.x, Y: 0.0 }, Vector2 { X: s.x + s.w, Y: 0.0 }),
            _ => {
                let top = if self.material.ears { self.ear_size() } else { 0.0 };
                (Vector2 { X: 0.0, Y: top }, Vector2 { X: 0.0, Y: (s.y + s.h).max(top + 1.0) })
            }
        }
    }

    /// Leva as pontas do gradiente à forma atual (com mola, ou na hora).
    fn place_gradient(&self, spring: Option<Spring>) -> Result<()> {
        let Some(brush) = &self.gradient else { return Ok(()) };
        let (start, end) = self.gradient_points(self.current_shape());
        for (property, point) in [("StartPoint", start), ("EndPoint", end)] {
            match spring {
                Some(spring) => spring_to(&self.compositor, brush, property, Value::Vec2(point), spring)?,
                None => {
                    stop(brush, property)?;
                    if property == "StartPoint" {
                        brush.SetStartPoint(point)?;
                    } else {
                        brush.SetEndPoint(point)?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Algum plugin quer a ilha visível mesmo sem o mouse (ex.: mídia tocando)?
    pub fn content_wants_visible(&self) -> bool {
        self.scene.wants_visible()
    }

    pub fn alert_active(&self) -> bool {
        self.scene.alert_active()
    }

    pub fn current_alert_is(&self, plugin: &str, id: &str) -> bool {
        self.scene.alert_is(plugin, id)
    }

    /// Lado (px) das orelhas: largura extra de cada lado do corpo e altura a partir do topo.
    pub fn ear_size(&self) -> f32 {
        (EAR * self.metrics.scale).round()
    }

    pub fn shape(&self, expanded: bool) -> Shape {
        if expanded {
            self.metrics.shape(self.metrics.expanded_w, self.expanded_h, self.material.expanded_radius)
        } else {
            self.metrics.shape(self.compact.0, self.compact.1, self.compact.2)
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

    /// (geometria, offset, tamanho, raio) do preenchimento, do recorte 1 px para dentro e do
    /// contorno (o corpo inflado pela espessura, nas laterais e embaixo).
    fn geometry_targets(
        &self,
        s: Shape,
    ) -> [(&CompositionRoundedRectangleGeometry, Vector2, Vector2, f32); 3] {
        let (offset, size) = s.geometry();
        let inset = 1.0;
        let b = (self.material.border_width * self.metrics.scale).max(0.0);
        [
            (
                &self.border_geometry,
                Vector2 { X: offset.X - b, Y: offset.Y },
                Vector2 { X: size.X + b * 2.0, Y: size.Y + b },
                s.radius + b,
            ),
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

    fn layout_scene(&mut self, spring: Option<Spring>) -> Result<()> {
        let layout = self.layout_state(spring);
        self.scene.layout(&layout)
    }

    /// Copia os tamanhos que a cena calculou. `true` = mudou.
    fn sync_sizes(&mut self) -> bool {
        let compact = self.scene.compact_dims();
        let expanded_h = self.scene.expanded_height();
        let changed = compact != self.compact || (expanded_h - self.expanded_h).abs() > 0.5;
        self.compact = compact;
        self.expanded_h = expanded_h;
        changed
    }

    /// Depois de mudar o conteúdo: anima a forma se o tamanho mudou. `true` = mudou.
    fn after_content(&mut self, changed: bool) -> Result<bool> {
        let resized = self.sync_sizes() || changed;
        if resized {
            self.animate_shape(SPRING_RESIZE)?;
        } else {
            self.layout_scene(Some(SPRING_RESIZE))?;
        }
        Ok(resized)
    }

    /// Novo conteúdo composto dos plugins. `true` = o tamanho da ilha mudou.
    pub fn set_content(&mut self, content: Content) -> Result<bool> {
        let changed = self.scene.set_content(content, self.visible)?;
        self.after_content(changed)
    }

    /// Mostra (ou tira) um alerta. `true` = o tamanho da ilha mudou.
    pub fn set_alert(&mut self, alert: Option<(String, Alert)>) -> Result<bool> {
        let changed = self.scene.set_alert(alert, self.visible)?;
        self.after_content(changed)
    }

    pub fn refresh_clock(&mut self) -> Result<()> {
        let changed = self.scene.refresh_clock(self.visible)?;
        self.after_content(changed).map(|_| ())
    }

    pub fn set_palette_hint(&mut self, hint: String) {
        self.scene.palette_hint = hint;
    }

    /// Clique em px da janela: (plugin, ação) do elemento clicado.
    pub fn click(&self, x: f32, y: f32) -> Option<(String, String)> {
        self.scene.click(x, y)
    }

    pub fn seek_at(&self, x: f32, y: f32) -> Option<(String, String, String)> {
        self.scene.seek_at(x, y)
    }

    pub fn seek_fraction(&self, key: &str, x: f32) -> Option<f32> {
        self.scene.seek_fraction(key, x)
    }

    pub fn seek_preview(&mut self, key: &str, fraction: Option<f32>) {
        let _ = self.scene.seek_preview(key, fraction);
    }

    /// Dica sob o ponto (px da janela): texto e área do elemento.
    pub fn tooltip_at(&self, x: f32, y: f32) -> Option<(String, (f32, f32, f32, f32))> {
        self.scene.tooltip_at(x, y)
    }

    pub fn hover(&mut self, point: Option<(f32, f32)>) {
        let _ = self.scene.hover(point);
    }

    pub fn move_focus(&mut self, m: crate::scene::FocusMove) {
        let _ = self.scene.move_focus(m);
    }

    pub fn focus_first(&mut self) {
        let _ = self.scene.focus_first();
    }

    pub fn focused(&self) -> Option<(String, String)> {
        self.scene.focused()
    }

    pub fn clear_focus(&mut self) {
        let _ = self.scene.clear_focus();
    }

    /// Reaplica tudo sem animação (início, mudança de DPI/monitor/tamanho/posição).
    pub fn set_metrics(&mut self, metrics: Metrics) -> Result<()> {
        if metrics == self.metrics {
            return Ok(());
        }
        let rescaled = (metrics.scale - self.metrics.scale).abs() > f32::EPSILON;
        let resized = metrics.expanded_w != self.metrics.expanded_w || metrics.compact_max != self.metrics.compact_max;
        self.metrics = metrics;
        if rescaled {
            self.build_ears()?;
            self.scene.set_scale(metrics.scale)?;
        }
        if resized {
            self.scene.set_widths(metrics.expanded_w, metrics.compact_max)?;
        }
        if rescaled || resized {
            self.sync_sizes();
        }
        self.apply_layout()
    }

    fn apply_layout(&mut self) -> Result<()> {
        let (w, h) = self.metrics.window_size();
        let size = Vector2 { X: w as f32, Y: h as f32 };
        for visual in [&self.root, &self.scaler, &self.backdrop_box, &self.content_box] {
            visual.SetSize(size)?;
        }
        self.shell.SetSize(size)?;
        self.fill.SetSize(size)?;
        // Ancorado no centro do topo: a escala vertical cresce a ilha a partir da borda.
        self.scaler.SetCenterPoint(Vector3 { X: self.metrics.center, Y: 0.0, Z: 0.0 })?;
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
        self.place_gradient(None)?;
        let opacity = if self.visible { 1.0 } else { 0.0 };
        for visual in [&self.content, &self.backdrop_box] {
            stop(visual, "Opacity")?;
            visual.SetOpacity(opacity)?;
        }
        self.layout_scene(None)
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
        self.place_gradient(Some(spring))?;
        self.layout_scene(Some(spring))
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
}
