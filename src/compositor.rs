//! Helpers da Visual Layer (Windows.UI.Composition) para apps Win32.

use windows::core::{Interface, Result, HSTRING};
use windows::Foundation::TimeSpan;
use windows::System::DispatcherQueueController;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::{CompositionObject, Compositor, KeyFrameAnimation};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::WinRT::Composition::ICompositorDesktopInterop;
use windows::Win32::System::WinRT::{
    CreateDispatcherQueueController, DispatcherQueueOptions, DQTAT_COM_NONE,
    DQTYPE_THREAD_CURRENT,
};
use windows_numerics::{Vector2, Vector3};

use std::sync::atomic::{AtomicU32, Ordering};

/// Multiplicador global de duração das animações (bits de um f32). 0 = sem animação.
static SPEED: AtomicU32 = AtomicU32::new(0x3F80_0000); // 1.0

/// Define a velocidade de todas as animações: `Some(fator)` multiplica todas as durações
/// (molas, fades e atrasos) pelo mesmo fator, para as sequências continuarem sincronizadas;
/// `None` = sem animação (os valores finais são aplicados na hora).
pub fn set_animation_speed(factor: Option<f32>) {
    SPEED.store(factor.unwrap_or(0.0).to_bits(), Ordering::Relaxed);
}

/// Fator atual; `None` = animações desligadas.
pub fn animation_factor() -> Option<f32> {
    let f = f32::from_bits(SPEED.load(Ordering::Relaxed));
    (f > 0.0).then_some(f)
}

/// Converte uma duração "nominal" em segundos para a velocidade atual.
pub fn scaled_s(seconds: f32) -> f32 {
    animation_factor().map_or(0.0, |f| seconds * f)
}

/// Duração mínima usada quando as animações estão desligadas (o valor final "pula").
const INSTANT_S: f32 = 0.001;

/// Cria um DispatcherQueue na thread atual (que já fez RoInitialize STA).
pub fn create_dispatcher_queue() -> Result<DispatcherQueueController> {
    let options = DispatcherQueueOptions {
        dwSize: std::mem::size_of::<DispatcherQueueOptions>() as u32,
        threadType: DQTYPE_THREAD_CURRENT,
        apartmentType: DQTAT_COM_NONE,
    };
    unsafe { CreateDispatcherQueueController(options) }
}

/// Liga uma árvore de visuals a um HWND. `topmost` = visuals acima de qualquer conteúdo GDI.
pub fn create_window_target(compositor: &Compositor, hwnd: HWND) -> Result<DesktopWindowTarget> {
    let interop: ICompositorDesktopInterop = compositor.cast()?;
    unsafe { interop.CreateDesktopWindowTarget(hwnd, true) }
}

/// Mola amortecida no estilo SwiftUI.
/// - `response_s`: período da oscilação sem amortecimento (menor = mais rápida).
/// - `damping`: < 1 dá overshoot ("bounce"); 1 = criticamente amortecida.
#[derive(Clone, Copy)]
pub struct Spring {
    pub response_s: f32,
    pub damping: f32,
}

/// Quantos keyframes usamos para amostrar a curva da mola.
const SPRING_SAMPLES: usize = 32;

impl Spring {
    /// Progresso normalizado (0 → 1, com overshoot) no instante `t` em segundos.
    fn progress(&self, t: f32) -> f32 {
        let w0 = std::f32::consts::TAU / self.response_s;
        let z = self.damping;
        if z < 1.0 {
            let wd = w0 * (1.0 - z * z).sqrt();
            let env = (-z * w0 * t).exp();
            1.0 - env * ((wd * t).cos() + (z * w0 / wd) * (wd * t).sin())
        } else {
            // Criticamente amortecida.
            1.0 - (-w0 * t).exp() * (1.0 + w0 * t)
        }
    }

    /// Tempo até a mola assentar (envelope < 0,2%).
    pub fn settle_s(&self) -> f32 {
        let w0 = std::f32::consts::TAU / self.response_s;
        (500.0f32).ln() / (self.damping.min(1.0) * w0)
    }
}

/// Valor-alvo de uma animação.
#[derive(Clone, Copy)]
pub enum Value {
    Scalar(f32),
    Vec2(Vector2),
    Vec3(Vector3),
}

fn ticks(seconds: f32) -> TimeSpan {
    TimeSpan {
        Duration: (seconds * 10_000_000.0) as i64,
    }
}

/// Cria a animação de keyframes do tipo certo com o parâmetro `Final` definido.
fn keyframe_animation(compositor: &Compositor, target: Value) -> Result<KeyFrameAnimation> {
    let final_name = HSTRING::from("Final");
    Ok(match target {
        Value::Scalar(v) => {
            let a = compositor.CreateScalarKeyFrameAnimation()?;
            a.SetScalarParameter(&final_name, v)?;
            a.cast()?
        }
        Value::Vec2(v) => {
            let a = compositor.CreateVector2KeyFrameAnimation()?;
            a.SetVector2Parameter(&final_name, v)?;
            a.cast()?
        }
        Value::Vec3(v) => {
            let a = compositor.CreateVector3KeyFrameAnimation()?;
            a.SetVector3Parameter(&final_name, v)?;
            a.cast()?
        }
    })
}

/// Anima uma propriedade com a curva de mola. A animação roda inteira no compositor
/// e parte do valor atual (`this.StartingValue`), então interromper no meio continua suave.
pub fn spring_to(
    compositor: &Compositor,
    object: &impl Interface,
    property: &str,
    target: Value,
    spring: Spring,
) -> Result<()> {
    let Some(factor) = animation_factor() else {
        return instant(compositor, object, property, target);
    };
    let spring = Spring { response_s: spring.response_s * factor, ..spring };
    let duration = spring.settle_s();
    let anim = keyframe_animation(compositor, target)?;
    anim.SetDuration(ticks(duration))?;
    let linear = compositor.CreateLinearEasingFunction()?;
    for i in 1..=SPRING_SAMPLES {
        let f = i as f32 / SPRING_SAMPLES as f32;
        let p = if i == SPRING_SAMPLES { 1.0 } else { spring.progress(f * duration) };
        let expr = format!("this.StartingValue + (Final - this.StartingValue) * {p:.5}");
        anim.InsertExpressionKeyFrameWithEasingFunction(f, &HSTRING::from(expr), &linear)?;
    }
    let object: CompositionObject = object.cast()?;
    object.StartAnimation(&HSTRING::from(property), &anim)
}

/// Transição com easing "ease-out" de duração fixa (fades, por exemplo).
pub fn tween_to(
    compositor: &Compositor,
    object: &impl Interface,
    property: &str,
    target: Value,
    duration_ms: u32,
    delay_ms: u32,
) -> Result<()> {
    let Some(factor) = animation_factor() else {
        return instant(compositor, object, property, target);
    };
    let anim = keyframe_animation(compositor, target)?;
    anim.SetDuration(ticks((duration_ms as f32 / 1000.0 * factor).max(INSTANT_S)))?;
    if delay_ms > 0 {
        anim.SetDelayTime(ticks(delay_ms as f32 / 1000.0 * factor))?;
    }
    let ease = compositor.CreateCubicBezierEasingFunction(
        Vector2 { X: 0.2, Y: 0.0 },
        Vector2 { X: 0.0, Y: 1.0 },
    )?;
    anim.InsertExpressionKeyFrameWithEasingFunction(1.0, &HSTRING::from("Final"), &ease)?;
    let object: CompositionObject = object.cast()?;
    object.StartAnimation(&HSTRING::from(property), &anim)
}

/// Aplica o valor final praticamente na hora (animações desligadas).
fn instant(compositor: &Compositor, object: &impl Interface, property: &str, target: Value) -> Result<()> {
    let anim = keyframe_animation(compositor, target)?;
    anim.SetDuration(ticks(INSTANT_S))?;
    anim.InsertExpressionKeyFrame(1.0, &HSTRING::from("Final"))?;
    let object: CompositionObject = object.cast()?;
    object.StartAnimation(&HSTRING::from(property), &anim)
}

/// Para qualquer animação na propriedade (o valor fica onde estava).
pub fn stop(object: &impl Interface, property: &str) -> Result<()> {
    let object: CompositionObject = object.cast()?;
    object.StopAnimation(&HSTRING::from(property))
}
