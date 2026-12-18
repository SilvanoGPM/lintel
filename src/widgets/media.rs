//! Widget "tocando agora" via GlobalSystemMediaTransportControls (Spotify, navegadores, players).
//!
//! - Uma thread de fundo escuta os eventos de mídia do Windows e publica um `Snapshot`.
//! - A thread de UI desenha capa/texto/controles em superfícies D2D e anima tudo no compositor.

use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows::core::{Interface, Result, HSTRING};
use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as Session,
    GlobalSystemMediaTransportControlsSessionManager as SessionManager,
    GlobalSystemMediaTransportControlsSessionMediaProperties as MediaProperties,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as PlaybackStatus,
};
use windows::Storage::Streams::DataReader;
use windows::UI::Color;
use windows::UI::Composition::{
    AnimationIterationBehavior, CompositionColorBrush, CompositionDrawingSurface,
    CompositionRoundedRectangleGeometry, CompositionStretch, ContainerVisual, SpriteVisual,
};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Direct2D::{ID2D1DeviceContext, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC};
use windows::Win32::Graphics::DirectWrite::{
    IDWriteTextFormat, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
};
use windows::Win32::Graphics::Imaging::IWICBitmap;
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
use windows_numerics::{Vector2, Vector3};

use super::{Layout, Widget, WidgetContext, WM_WIDGET};
use crate::compositor::{spring_to, stop, tween_to, Spring, Value};
use crate::render::{rect, rgba, Graphics};

// ---------------------------------------------------------------------------------------------
// Layout (DIPs, relativo à forma da ilha)
// ---------------------------------------------------------------------------------------------

const COMPACT_ACTIVE_W: f32 = 456.0;
const COMPACT_IDLE_W: f32 = crate::island::IDLE_W;
const EXPANDED_W: f32 = crate::island::EXPANDED_W;

/// (x, y, lado, raio)
const ART_COMPACT: (f32, f32, f32, f32) = (10.0, 6.0, 22.0, 6.0);
const ART_EXPANDED: (f32, f32, f32, f32) = (18.0, 18.0, 64.0, 14.0);
/// (x, y, w, h) — as larguras acompanham a largura da ilha expandida.
const TEXT_RECT: (f32, f32, f32, f32) = (96.0, 22.0, EXPANDED_W - 96.0 - 18.0, 46.0);
const PROGRESS_RECT: (f32, f32, f32, f32) = (18.0, 100.0, EXPANDED_W - 36.0, 4.0);
const CONTROLS_RECT: (f32, f32, f32, f32) = (18.0, 114.0, EXPANDED_W - 36.0, 34.0);
const BUTTON_SPACING: f32 = 64.0;
const BUTTON_HALF_W: f32 = 28.0;

const BAR_COUNT: usize = 4;
const BAR_W: f32 = 3.0;
const BAR_GAP: f32 = 3.0;
const BAR_H: f32 = 14.0;
const BAR_RIGHT_MARGIN: f32 = 14.0;

// Glifos da Segoe Fluent Icons / Segoe MDL2 Assets.
const GLYPH_PREV: &str = "\u{E892}";
const GLYPH_NEXT: &str = "\u{E893}";
const GLYPH_PLAY: &str = "\u{E768}";
const GLYPH_PAUSE: &str = "\u{E769}";
const GLYPH_MUSIC: &str = "\u{E8D6}";

// ---------------------------------------------------------------------------------------------
// Estado de mídia (produzido pela thread de fundo)
// ---------------------------------------------------------------------------------------------

#[derive(Clone)]
struct Snapshot {
    title: String,
    artist: String,
    playing: bool,
    /// Posição (s) no instante `captured`.
    position_s: f64,
    duration_s: f64,
    captured: Instant,
    thumbnail: Option<Arc<Vec<u8>>>,
}

impl Snapshot {
    fn progress_now(&self) -> f32 {
        if self.duration_s <= 0.0 {
            return 0.0;
        }
        let elapsed = if self.playing {
            self.captured.elapsed().as_secs_f64()
        } else {
            0.0
        };
        ((self.position_s + elapsed) / self.duration_s).clamp(0.0, 1.0) as f32
    }
}

#[derive(Default)]
struct Shared {
    snapshot: Option<Snapshot>,
    session: Option<Session>,
}

fn span_s(t: TimeSpan) -> f64 {
    t.Duration as f64 / 1e7
}

/// Agora em ticks de 100 ns desde 1601 (formato do `DateTime` do WinRT).
fn now_filetime() -> i64 {
    const UNIX_TO_1601: i64 = 116_444_736_000_000_000;
    let since_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    UNIX_TO_1601 + (since_unix.as_nanos() / 100) as i64
}

fn read_thumbnail(props: &MediaProperties) -> Option<Vec<u8>> {
    let stream = props.Thumbnail().ok()?.OpenReadAsync().ok()?.get().ok()?;
    let size = stream.Size().ok()?;
    if size == 0 || size > 16 * 1024 * 1024 {
        return None;
    }
    let reader = DataReader::CreateDataReader(&stream).ok()?;
    reader.LoadAsync(size as u32).ok()?.get().ok()?;
    let mut buf = vec![0u8; size as usize];
    reader.ReadBytes(&mut buf).ok()?;
    Some(buf)
}

fn read_snapshot(
    session: &Session,
    thumb_cache: &mut Option<(String, Arc<Vec<u8>>)>,
) -> Result<Snapshot> {
    let props = session.TryGetMediaPropertiesAsync()?.get()?;
    let title = props.Title()?.to_string();
    let artist = props.Artist()?.to_string();
    let playing = session.GetPlaybackInfo()?.PlaybackStatus()? == PlaybackStatus::Playing;

    let timeline = session.GetTimelineProperties()?;
    let duration_s = (span_s(timeline.EndTime()?) - span_s(timeline.StartTime()?)).max(0.0);
    let mut position_s = span_s(timeline.Position()?);
    if playing {
        // `Position` vale para `LastUpdatedTime`; avança até agora.
        let elapsed = (now_filetime() - timeline.LastUpdatedTime()?.UniversalTime) as f64 / 1e7;
        if (0.0..3600.0).contains(&elapsed) {
            position_s += elapsed;
        }
    }

    // A capa só é relida quando a faixa muda.
    let key = format!("{title}\u{1}{artist}");
    let thumbnail = match thumb_cache {
        Some((k, bytes)) if *k == key => Some(bytes.clone()),
        _ => {
            let fresh = read_thumbnail(&props).map(Arc::new);
            if let Some(bytes) = &fresh {
                *thumb_cache = Some((key, bytes.clone()));
            }
            fresh
        }
    };

    Ok(Snapshot {
        title,
        artist,
        playing,
        position_s: position_s.clamp(0.0, duration_s.max(position_s)),
        duration_s,
        captured: Instant::now(),
        thumbnail,
    })
}

/// Handlers inscritos na sessão atual.
struct Subscription {
    session: Session,
    tokens: [i64; 3],
}

impl Subscription {
    fn new(session: Session, tx: &mpsc::Sender<()>) -> Result<Self> {
        let notify = || {
            let tx = tx.clone();
            move || {
                let _ = tx.send(());
            }
        };
        let (a, b, c) = (notify(), notify(), notify());
        let t1 = session.MediaPropertiesChanged(&TypedEventHandler::new(move |_, _| {
            a();
            Ok(())
        }))?;
        let t2 = session.PlaybackInfoChanged(&TypedEventHandler::new(move |_, _| {
            b();
            Ok(())
        }))?;
        let t3 = session.TimelinePropertiesChanged(&TypedEventHandler::new(move |_, _| {
            c();
            Ok(())
        }))?;
        Ok(Self {
            session,
            tokens: [t1, t2, t3],
        })
    }

    fn unsubscribe(self) {
        let _ = self.session.RemoveMediaPropertiesChanged(self.tokens[0]);
        let _ = self.session.RemovePlaybackInfoChanged(self.tokens[1]);
        let _ = self.session.RemoveTimelinePropertiesChanged(self.tokens[2]);
    }
}

fn watch(hwnd: isize, index: usize, shared: &Mutex<Shared>) -> Result<()> {
    unsafe {
        let _ = RoInitialize(RO_INIT_MULTITHREADED);
    }
    let (tx, rx) = mpsc::channel::<()>();
    let manager = SessionManager::RequestAsync()?.get()?;
    {
        let tx = tx.clone();
        manager.CurrentSessionChanged(&TypedEventHandler::new(move |_, _| {
            let _ = tx.send(());
            Ok(())
        }))?;
    }

    let mut subscription: Option<Subscription> = None;
    let mut thumb_cache = None;
    let _ = tx.send(());

    while rx.recv().is_ok() {
        // Trocar de faixa dispara uma rajada de eventos: junta tudo numa leitura só.
        std::thread::sleep(Duration::from_millis(80));
        while rx.try_recv().is_ok() {}

        let session = manager.GetCurrentSession().ok();
        let same_session = match (&subscription, &session) {
            (Some(sub), Some(s)) => sub.session.as_raw() == s.as_raw(),
            (None, None) => true,
            _ => false,
        };
        if !same_session {
            if let Some(old) = subscription.take() {
                old.unsubscribe();
            }
            if let Some(s) = &session {
                subscription = Subscription::new(s.clone(), &tx).ok();
            }
        }

        let snapshot = session
            .as_ref()
            .and_then(|s| read_snapshot(s, &mut thumb_cache).ok());
        {
            let mut guard = shared.lock().unwrap();
            guard.snapshot = snapshot;
            guard.session = session;
        }
        unsafe {
            let _ = PostMessageW(
                Some(HWND(hwnd as *mut _)),
                WM_WIDGET,
                WPARAM(index),
                LPARAM(0),
            );
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Visuals
// ---------------------------------------------------------------------------------------------

struct Formats {
    title: IDWriteTextFormat,
    artist: IDWriteTextFormat,
    icon: IDWriteTextFormat,
    icon_big: IDWriteTextFormat,
    placeholder: IDWriteTextFormat,
}

struct Visuals {
    container: ContainerVisual,
    art: SpriteVisual,
    art_geometry: CompositionRoundedRectangleGeometry,
    art_surface: CompositionDrawingSurface,
    compact_layer: ContainerVisual,
    bars: Vec<SpriteVisual>,
    bar_brush: CompositionColorBrush,
    expanded_layer: ContainerVisual,
    text_surface: CompositionDrawingSurface,
    controls_surface: CompositionDrawingSurface,
    progress_track: SpriteVisual,
    progress_fill: SpriteVisual,
    formats: Formats,
}

pub struct MediaWidget {
    shared: Arc<Mutex<Shared>>,
    shown: Option<Snapshot>,
    v: Option<Visuals>,
    expanded: bool,
}

impl MediaWidget {
    pub fn new(hwnd: HWND, index: usize) -> Self {
        let shared: Arc<Mutex<Shared>> = Arc::default();
        let worker_shared = shared.clone();
        let hwnd = hwnd.0 as isize;
        std::thread::spawn(move || {
            if let Err(e) = watch(hwnd, index, &worker_shared) {
                eprintln!("media watcher parou: {e:?}");
            }
        });
        Self {
            shared,
            shown: None,
            v: None,
            expanded: false,
        }
    }

    fn session(&self) -> Option<Session> {
        self.shared.lock().ok()?.session.clone()
    }

    fn draw_art(&self, ctx: &WidgetContext, image: Option<&IWICBitmap>) -> Result<()> {
        let Some(v) = &self.v else { return Ok(()) };
        ctx.graphics.draw(&v.art_surface, ctx.scale, |dc, w, h| {
            if let Some(image) = image {
                draw_cover(dc, image, w, h)
            } else {
                unsafe {
                    let bg = dc.CreateSolidColorBrush(&rgba(0x2A, 0x2A, 0x32, 1.0), None)?;
                    dc.FillRectangle(&rect(0.0, 0.0, w, h), &bg);
                }
                Graphics::draw_text(
                    dc,
                    &v.formats.placeholder,
                    GLYPH_MUSIC,
                    rect(0.0, 0.0, w, h),
                    rgba(0xFF, 0xFF, 0xFF, 0.55),
                )
            }
        })
    }

    fn draw_text(&self, ctx: &WidgetContext) -> Result<()> {
        let Some(v) = &self.v else { return Ok(()) };
        let (title, artist) = match &self.shown {
            Some(s) => (
                if s.title.is_empty() { "Sem título" } else { s.title.as_str() },
                s.artist.as_str(),
            ),
            None => ("Nada tocando", "Abra um player para ver a mídia aqui"),
        };
        ctx.graphics.draw(&v.text_surface, ctx.scale, |dc, w, _| {
            Graphics::draw_text(dc, &v.formats.title, title, rect(0.0, 0.0, w, 24.0), rgba(0xFF, 0xFF, 0xFF, 0.96))?;
            Graphics::draw_text(dc, &v.formats.artist, artist, rect(0.0, 24.0, w, 22.0), rgba(0xFF, 0xFF, 0xFF, 0.58))
        })
    }

    fn draw_controls(&self, ctx: &WidgetContext) -> Result<()> {
        let Some(v) = &self.v else { return Ok(()) };
        let active = self.shown.is_some();
        let playing = self.shown.as_ref().is_some_and(|s| s.playing);
        let alpha = if active { 0.95 } else { 0.3 };
        ctx.graphics.draw(&v.controls_surface, ctx.scale, |dc, w, h| {
            let c = w / 2.0;
            let white = rgba(0xFF, 0xFF, 0xFF, alpha);
            let slot = |center: f32| rect(center - BUTTON_HALF_W, 0.0, BUTTON_HALF_W * 2.0, h);
            Graphics::draw_text(dc, &v.formats.icon, GLYPH_PREV, slot(c - BUTTON_SPACING), white)?;
            let main = if playing { GLYPH_PAUSE } else { GLYPH_PLAY };
            Graphics::draw_text(dc, &v.formats.icon_big, main, slot(c), white)?;
            Graphics::draw_text(dc, &v.formats.icon, GLYPH_NEXT, slot(c + BUTTON_SPACING), white)
        })
    }

    /// Decodifica a capa atual, redesenha e atualiza a cor de destaque.
    fn refresh_art(&self, ctx: &WidgetContext) -> Result<()> {
        let art_px = (ART_EXPANDED.2 * ctx.scale).ceil() as u32 * 2;
        let image = self
            .shown
            .as_ref()
            .and_then(|s| s.thumbnail.as_ref())
            .and_then(|bytes| ctx.graphics.decode_image(bytes, art_px).ok());
        self.draw_art(ctx, image.as_ref())?;
        if let Some(v) = &self.v {
            let accent = image
                .as_ref()
                .and_then(|img| accent_color(img).ok())
                .unwrap_or(Color { A: 255, R: 0xF2, G: 0xF2, B: 0xF7 });
            v.bar_brush.SetColor(accent)?;
        }
        Ok(())
    }

    fn update_bars(&self, ctx: &WidgetContext) -> Result<()> {
        let Some(v) = &self.v else { return Ok(()) };
        let playing = self.shown.as_ref().is_some_and(|s| s.playing);
        const PATTERNS: [[f32; 6]; BAR_COUNT] = [
            [0.35, 1.0, 0.5, 0.85, 0.3, 0.35],
            [0.8, 0.4, 1.0, 0.45, 0.9, 0.8],
            [0.5, 0.9, 0.3, 1.0, 0.55, 0.5],
            [0.9, 0.35, 0.75, 0.4, 1.0, 0.9],
        ];
        for (i, bar) in v.bars.iter().enumerate() {
            if playing {
                let anim = ctx.compositor.CreateScalarKeyFrameAnimation()?;
                let pattern = PATTERNS[i % PATTERNS.len()];
                for (k, value) in pattern.iter().enumerate() {
                    anim.InsertKeyFrame(k as f32 / (pattern.len() - 1) as f32, *value)?;
                }
                anim.SetDuration(TimeSpan {
                    Duration: ((1.05 + i as f32 * 0.17) * 1e7) as i64,
                })?;
                anim.SetIterationBehavior(AnimationIterationBehavior::Forever)?;
                bar.StartAnimation(&HSTRING::from("Scale.Y"), &anim)?;
            } else {
                tween_to(ctx.compositor, bar, "Scale.Y", Value::Scalar(0.25), 260, 0)?;
            }
        }
        Ok(())
    }

    /// Barra de progresso: o compositor anima linearmente até o fim da faixa,
    /// então não há nenhum timer na thread de UI.
    fn update_progress(&self, ctx: &WidgetContext) -> Result<()> {
        let Some(v) = &self.v else { return Ok(()) };
        let fill = &v.progress_fill;
        stop(fill, "Scale.X")?;
        let Some(snap) = self.shown.as_ref().filter(|s| s.duration_s > 0.5) else {
            v.progress_track.SetOpacity(0.0)?;
            return Ok(());
        };
        v.progress_track.SetOpacity(1.0)?;
        let p0 = snap.progress_now();
        fill.SetScale(Vector3 { X: p0, Y: 1.0, Z: 1.0 })?;
        if snap.playing && p0 < 1.0 {
            let remaining = (1.0 - p0) as f64 * snap.duration_s;
            let anim = ctx.compositor.CreateScalarKeyFrameAnimation()?;
            anim.InsertKeyFrame(0.0, p0)?;
            anim.InsertKeyFrameWithEasingFunction(1.0, 1.0, &ctx.compositor.CreateLinearEasingFunction()?)?;
            anim.SetDuration(TimeSpan {
                Duration: (remaining * 1e7) as i64,
            })?;
            fill.StartAnimation(&HSTRING::from("Scale.X"), &anim)?;
        }
        Ok(())
    }

    fn toggle_play(&mut self, ctx: &WidgetContext, session: &Session) -> Result<()> {
        let _ = session.TryTogglePlayPauseAsync();
        // Resposta otimista: o ícone e o equalizer mudam na hora.
        if let Some(snap) = &mut self.shown {
            snap.position_s += if snap.playing { snap.captured.elapsed().as_secs_f64() } else { 0.0 };
            snap.captured = Instant::now();
            snap.playing = !snap.playing;
        }
        self.draw_controls(ctx)?;
        self.update_bars(ctx)?;
        self.update_progress(ctx)
    }

    fn redraw_all(&self, ctx: &WidgetContext) -> Result<()> {
        self.refresh_art(ctx)?;
        self.draw_text(ctx)?;
        self.draw_controls(ctx)?;
        self.update_bars(ctx)?;
        self.update_progress(ctx)
    }
}

/// Desenha a imagem cobrindo o quadrado (recorte central, como `object-fit: cover`).
fn draw_cover(dc: &ID2D1DeviceContext, image: &IWICBitmap, w: f32, h: f32) -> Result<()> {
    unsafe {
        let bitmap = dc.CreateBitmapFromWicBitmap(image, None)?;
        let (mut iw, mut ih) = (0u32, 0u32);
        image.GetSize(&mut iw, &mut ih)?;
        let (iw, ih) = (iw as f32, ih as f32);
        let side = iw.min(ih);
        let src = rect((iw - side) / 2.0, (ih - side) / 2.0, side, side);
        dc.DrawBitmap(
            &bitmap,
            Some(&rect(0.0, 0.0, w, h)),
            1.0,
            D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
            Some(&src),
            None,
        );
    }
    Ok(())
}

/// Cor média da capa, clareada para ficar legível sobre o vidro escuro.
fn accent_color(image: &IWICBitmap) -> Result<Color> {
    let (mut w, mut h) = (0u32, 0u32);
    unsafe { image.GetSize(&mut w, &mut h)? };
    let stride = w * 4;
    let mut buf = vec![0u8; (stride * h) as usize];
    unsafe { image.CopyPixels(std::ptr::null(), stride, &mut buf)? };

    // Média ponderada pela saturação: cores vivas pesam mais que cinzas.
    let (mut r, mut g, mut b, mut total) = (0f32, 0f32, 0f32, 0f32);
    for px in buf.chunks_exact(4).step_by(3) {
        let (pb, pg, pr) = (px[0] as f32, px[1] as f32, px[2] as f32);
        let max = pr.max(pg).max(pb);
        let min = pr.min(pg).min(pb);
        let weight = 0.05 + (max - min) / 255.0;
        r += pr * weight;
        g += pg * weight;
        b += pb * weight;
        total += weight;
    }
    if total <= 0.0 {
        return Ok(Color { A: 255, R: 0xF2, G: 0xF2, B: 0xF7 });
    }
    let (mut r, mut g, mut b) = (r / total, g / total, b / total);
    // Garante brilho mínimo.
    let max = r.max(g).max(b).max(1.0);
    if max < 200.0 {
        let k = 200.0 / max;
        r = (r * k).min(255.0);
        g = (g * k).min(255.0);
        b = (b * k).min(255.0);
    }
    Ok(Color { A: 255, R: r as u8, G: g as u8, B: b as u8 })
}

/// Aplica um valor com mola, ou instantaneamente quando `spring` é `None`.
fn apply(ctx: &WidgetContext, object: &impl Interface, property: &str, value: Value, spring: Option<Spring>) -> Result<()> {
    match spring {
        Some(spring) => spring_to(ctx.compositor, object, property, value, spring),
        None => tween_to(ctx.compositor, object, property, value, 1, 0),
    }
}

impl Widget for MediaWidget {
    fn mount(&mut self, ctx: &WidgetContext) -> Result<()> {
        let c = ctx.compositor;
        let s = ctx.scale;

        // Remonte (mudança de DPI): descarta os visuals antigos.
        if let Some(old) = self.v.take() {
            ctx.root.Children()?.Remove(&old.container)?;
        }

        let icon_family = if ctx.graphics.has_font("Segoe Fluent Icons") {
            "Segoe Fluent Icons"
        } else {
            "Segoe MDL2 Assets"
        };
        let g = ctx.graphics;
        let formats = Formats {
            title: g.text_format("Segoe UI Variable Display", 15.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING)?,
            artist: g.text_format("Segoe UI Variable Text", 13.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING)?,
            icon: g.text_format(icon_family, 17.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_CENTER)?,
            icon_big: g.text_format(icon_family, 24.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_CENTER)?,
            placeholder: g.text_format(icon_family, 26.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_CENTER)?,
        };

        let container = c.CreateContainerVisual()?;
        container.SetRelativeSizeAdjustment(Vector2 { X: 1.0, Y: 1.0 })?;

        // --- Camada compacta: equalizer ---------------------------------------------------
        let compact_layer = c.CreateContainerVisual()?;
        let bar_brush = c.CreateColorBrushWithColor(Color { A: 255, R: 0xF2, G: 0xF2, B: 0xF7 })?;
        let mut bars = Vec::with_capacity(BAR_COUNT);
        for _ in 0..BAR_COUNT {
            let bar = c.CreateSpriteVisual()?;
            bar.SetBrush(&bar_brush)?;
            bar.SetSize(Vector2 { X: BAR_W * s, Y: BAR_H * s })?;
            bar.SetCenterPoint(Vector3 { X: BAR_W * s / 2.0, Y: BAR_H * s / 2.0, Z: 0.0 })?;
            bar.SetScale(Vector3 { X: 1.0, Y: 0.25, Z: 1.0 })?;
            let geo = c.CreateRoundedRectangleGeometry()?;
            geo.SetSize(Vector2 { X: BAR_W * s, Y: BAR_H * s })?;
            geo.SetCornerRadius(Vector2 { X: BAR_W * s / 2.0, Y: BAR_W * s / 2.0 })?;
            bar.SetClip(&c.CreateGeometricClipWithGeometry(&geo)?)?;
            compact_layer.Children()?.InsertAtTop(&bar)?;
            bars.push(bar);
        }

        // --- Camada expandida: texto, progresso, controles ------------------------------
        let expanded_layer = c.CreateContainerVisual()?;
        expanded_layer.SetOpacity(0.0)?;

        let sprite_with_surface = |x: f32, y: f32, w: f32, h: f32| -> Result<(SpriteVisual, CompositionDrawingSurface)> {
            let surface = g.surface(w * s, h * s)?;
            let sprite = c.CreateSpriteVisual()?;
            sprite.SetBrush(&c.CreateSurfaceBrushWithSurface(&surface)?)?;
            sprite.SetOffset(Vector3 { X: x * s, Y: y * s, Z: 0.0 })?;
            sprite.SetSize(Vector2 { X: (w * s).ceil(), Y: (h * s).ceil() })?;
            Ok((sprite, surface))
        };

        let (tx, ty, tw, th) = TEXT_RECT;
        let (text_sprite, text_surface) = sprite_with_surface(tx, ty, tw, th)?;
        expanded_layer.Children()?.InsertAtTop(&text_sprite)?;

        let (px, py, pw, ph) = PROGRESS_RECT;
        let progress_track = c.CreateSpriteVisual()?;
        progress_track.SetBrush(&c.CreateColorBrushWithColor(Color { A: 0x30, R: 255, G: 255, B: 255 })?)?;
        progress_track.SetOffset(Vector3 { X: px * s, Y: py * s, Z: 0.0 })?;
        progress_track.SetSize(Vector2 { X: pw * s, Y: ph * s })?;
        let track_geo = c.CreateRoundedRectangleGeometry()?;
        track_geo.SetSize(Vector2 { X: pw * s, Y: ph * s })?;
        track_geo.SetCornerRadius(Vector2 { X: ph * s / 2.0, Y: ph * s / 2.0 })?;
        progress_track.SetClip(&c.CreateGeometricClipWithGeometry(&track_geo)?)?;
        let progress_fill = c.CreateSpriteVisual()?;
        progress_fill.SetBrush(&c.CreateColorBrushWithColor(Color { A: 0xE6, R: 255, G: 255, B: 255 })?)?;
        progress_fill.SetRelativeSizeAdjustment(Vector2 { X: 1.0, Y: 1.0 })?;
        progress_fill.SetScale(Vector3 { X: 0.0, Y: 1.0, Z: 1.0 })?;
        progress_track.Children()?.InsertAtTop(&progress_fill)?;
        expanded_layer.Children()?.InsertAtTop(&progress_track)?;

        let (cx, cy, cw, ch) = CONTROLS_RECT;
        let (controls_sprite, controls_surface) = sprite_with_surface(cx, cy, cw, ch)?;
        expanded_layer.Children()?.InsertAtTop(&controls_sprite)?;

        // --- Capa: elemento compartilhado que "morfa" entre os dois estados -------------
        let art_side = ART_EXPANDED.2 * s;
        let art_surface = g.surface(art_side, art_side)?;
        let art_brush = c.CreateSurfaceBrushWithSurface(&art_surface)?;
        art_brush.SetStretch(CompositionStretch::Fill)?;
        let art = c.CreateSpriteVisual()?;
        art.SetBrush(&art_brush)?;
        art.SetOpacity(0.0)?;
        let art_geometry = c.CreateRoundedRectangleGeometry()?;
        art.SetClip(&c.CreateGeometricClipWithGeometry(&art_geometry)?)?;

        container.Children()?.InsertAtTop(&compact_layer)?;
        container.Children()?.InsertAtTop(&expanded_layer)?;
        container.Children()?.InsertAtTop(&art)?;
        ctx.root.Children()?.InsertAtTop(&container)?;

        self.v = Some(Visuals {
            container,
            art,
            art_geometry,
            art_surface,
            compact_layer,
            bars,
            bar_brush,
            expanded_layer,
            text_surface,
            controls_surface,
            progress_track,
            progress_fill,
            formats,
        });
        self.redraw_all(ctx)
    }

    fn compact_width(&self) -> f32 {
        if self.shown.is_some() {
            COMPACT_ACTIVE_W
        } else {
            COMPACT_IDLE_W
        }
    }

    fn layout(&mut self, ctx: &WidgetContext, layout: &Layout) -> Result<()> {
        let Some(v) = &self.v else { return Ok(()) };
        let s = ctx.scale;
        let spring = layout.spring;
        let was_expanded = self.expanded;
        self.expanded = layout.expanded;
        let active = self.shown.is_some();

        // Capa: mesma mola da ilha, então ela cresce junto com a pílula.
        let ((ax, ay, side, radius), shape) = if layout.expanded {
            (ART_EXPANDED, layout.expanded_shape)
        } else {
            (ART_COMPACT, layout.compact)
        };
        let offset = Vector3 { X: shape.x + ax * s, Y: shape.y + ay * s, Z: 0.0 };
        let size = Vector2 { X: side * s, Y: side * s };
        apply(ctx, &v.art, "Offset", Value::Vec3(offset), spring)?;
        apply(ctx, &v.art, "Size", Value::Vec2(size), spring)?;
        apply(ctx, &v.art_geometry, "Size", Value::Vec2(size), spring)?;
        apply(ctx, &v.art_geometry, "CornerRadius", Value::Vec2(Vector2 { X: radius * s, Y: radius * s }), spring)?;
        let art_visible = layout.expanded || active;
        tween_to(ctx.compositor, &v.art, "Opacity", Value::Scalar(if art_visible { 1.0 } else { 0.0 }), 180, 0)?;

        // Camada compacta acompanha a pílula compacta.
        let cs = layout.compact;
        apply(ctx, &v.compact_layer, "Offset", Value::Vec3(Vector3 { X: cs.x, Y: cs.y, Z: 0.0 }), spring)?;
        let bars_w = BAR_COUNT as f32 * BAR_W + (BAR_COUNT - 1) as f32 * BAR_GAP;
        let bars_x = COMPACT_ACTIVE_W - BAR_RIGHT_MARGIN - bars_w;
        for (i, bar) in v.bars.iter().enumerate() {
            bar.SetOffset(Vector3 {
                X: ((bars_x + i as f32 * (BAR_W + BAR_GAP)) * s).round(),
                Y: ((cs.h / s - BAR_H) / 2.0 * s).round(),
                Z: 0.0,
            })?;
        }
        let compact_opacity = if !layout.expanded && active { 1.0 } else { 0.0 };
        let (fade_ms, delay_ms) = if compact_opacity > 0.0 { (220, 140) } else { (110, 0) };
        tween_to(ctx.compositor, &v.compact_layer, "Opacity", Value::Scalar(compact_opacity), fade_ms, delay_ms)?;

        // Camada expandida: entra com fade + leve zoom, sai rápido.
        let es = layout.expanded_shape;
        v.expanded_layer.SetOffset(Vector3 { X: es.x, Y: es.y, Z: 0.0 })?;
        v.expanded_layer.SetSize(Vector2 { X: es.w, Y: es.h })?;
        v.expanded_layer.SetCenterPoint(Vector3 { X: es.w / 2.0, Y: es.h * 0.25, Z: 0.0 })?;
        if layout.expanded != was_expanded || spring.is_none() {
            let (opacity, scale, fade_ms, delay_ms) = if layout.expanded {
                (1.0, 1.0, 240, 90)
            } else {
                (0.0, 0.9, 110, 0)
            };
            tween_to(ctx.compositor, &v.expanded_layer, "Opacity", Value::Scalar(opacity), fade_ms, delay_ms)?;
            apply(ctx, &v.expanded_layer, "Scale", Value::Vec3(Vector3 { X: scale, Y: scale, Z: 1.0 }), spring)?;
        }
        Ok(())
    }

    fn click(&mut self, ctx: &WidgetContext, x: f32, y: f32, layout: &Layout) -> Result<bool> {
        if !layout.expanded {
            return Ok(false);
        }
        let s = ctx.scale;
        let es = layout.expanded_shape;
        let (lx, ly) = ((x - es.x) / s, (y - es.y) / s);
        let (cx, cy, cw, ch) = CONTROLS_RECT;
        if !(cy..=cy + ch).contains(&ly) {
            return Ok(false);
        }
        let center = cx + cw / 2.0;
        let hit = |offset: f32| (lx - (center + offset)).abs() <= BUTTON_HALF_W;
        let Some(session) = self.session() else { return Ok(false) };

        // Os comandos são assíncronos: dispara e deixa os eventos de mídia confirmarem.
        if hit(-BUTTON_SPACING) {
            let _ = session.TrySkipPreviousAsync();
        } else if hit(0.0) {
            self.toggle_play(ctx, &session)?;
        } else if hit(BUTTON_SPACING) {
            let _ = session.TrySkipNextAsync();
        } else {
            return Ok(false);
        }
        Ok(true)
    }

    fn update(&mut self, ctx: &WidgetContext) -> Result<()> {
        let latest = self.shared.lock().unwrap().snapshot.clone();
        let prev = std::mem::replace(&mut self.shown, latest);
        let now = &self.shown;

        let text_changed = prev.as_ref().map(|p| (&p.title, &p.artist)) != now.as_ref().map(|n| (&n.title, &n.artist));
        let thumb_ptr = |s: &Option<Snapshot>| s.as_ref().and_then(|s| s.thumbnail.as_ref()).map(Arc::as_ptr);
        let art_changed = thumb_ptr(&prev) != thumb_ptr(now);
        let state = |s: &Option<Snapshot>| s.as_ref().map(|s| s.playing);
        let playing_changed = state(&prev) != state(now);

        if art_changed {
            self.refresh_art(ctx)?;
        }
        if text_changed {
            self.draw_text(ctx)?;
        }
        if playing_changed {
            self.draw_controls(ctx)?;
            self.update_bars(ctx)?;
        }
        self.update_progress(ctx)
    }

    fn wants_visible(&self) -> bool {
        self.shown.as_ref().is_some_and(|s| s.playing)
    }

    fn primary_action(&mut self, ctx: &WidgetContext) -> Result<bool> {
        let Some(session) = self.session() else { return Ok(false) };
        self.toggle_play(ctx, &session)?;
        Ok(true)
    }
}
