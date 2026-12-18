//! Widgets: o conteúdo que a ilha mostra. A ilha cuida da pílula (forma, vidro, molas);
//! cada widget cuida dos próprios visuals dentro dela.

pub mod media;

use windows::core::Result;
use windows::UI::Composition::{Compositor, ContainerVisual};
use windows::Win32::UI::WindowsAndMessaging::WM_APP;

use crate::compositor::Spring;
use crate::island::Shape;
use crate::render::Graphics;

/// Mensagem que threads de widgets postam para acordar a thread de UI.
/// O `wParam` é o índice do widget.
pub const WM_WIDGET: u32 = WM_APP + 1;

/// O que o widget pode usar para montar e atualizar seus visuals.
pub struct WidgetContext<'a> {
    pub compositor: &'a Compositor,
    pub graphics: &'a Graphics,
    /// Container dentro do recorte da ilha, em coordenadas (px) da janela.
    pub root: &'a ContainerVisual,
    pub scale: f32,
}

/// Estado de layout da ilha passado aos widgets.
#[derive(Clone, Copy)]
pub struct Layout {
    pub expanded: bool,
    pub compact: Shape,
    pub expanded_shape: Shape,
    /// `None` = aplicar sem animação (início, mudança de DPI).
    pub spring: Option<Spring>,
}

pub trait Widget {
    /// Cria os visuals. Chamado uma vez, e de novo se a escala (DPI) mudar.
    fn mount(&mut self, ctx: &WidgetContext) -> Result<()>;

    /// Largura do estado compacto em DIPs (o widget decide o quanto precisa).
    fn compact_width(&self) -> f32;

    /// Posiciona o conteúdo para o estado atual.
    fn layout(&mut self, ctx: &WidgetContext, layout: &Layout) -> Result<()>;

    /// Clique (px, coordenadas da janela) com a ilha expandida. `true` = consumido.
    fn click(&mut self, ctx: &WidgetContext, x: f32, y: f32, layout: &Layout) -> Result<bool>;

    /// Chamado na thread de UI quando chega um `WM_WIDGET` deste widget.
    fn update(&mut self, ctx: &WidgetContext) -> Result<()>;

    /// Quer a ilha visível mesmo sem o mouse por perto (ex.: mídia tocando)? Só vale com a
    /// opção "visível enquanto toca mídia".
    fn wants_visible(&self) -> bool {
        false
    }

    /// Ação principal de um clique na ilha compacta (ex.: tocar/pausar). `true` = tratou;
    /// senão, o clique expande a ilha.
    fn primary_action(&mut self, _ctx: &WidgetContext) -> Result<bool> {
        Ok(false)
    }
}
