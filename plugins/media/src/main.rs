#![windows_subsystem = "windows"]

//! Plugin "Mídia": o que está tocando no Windows (Spotify, navegadores, players), via
//! GlobalSystemMediaTransportControls.
//!
//! Uma thread escuta os eventos de mídia e manda um `Snapshot` ao laço principal, que monta
//! a interface declarativa: capa + equalizer na ilha compacta; capa grande, título, artista,
//! progresso e controles na expandida. A capa vai por arquivo de cache (não por base64 a
//! cada atualização) e a cor do equalizer vem da própria capa.

mod focus;

use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use island_sdk::ui::*;
use island_sdk::{
    run, setting, Command, Compact, Ctx, Event, HostMsg, IslandState, Node, NodeKind, TextStyle, Value, View,
};
use windows::core::{Interface, Result};
use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as Session,
    GlobalSystemMediaTransportControlsSessionManager as SessionManager,
    GlobalSystemMediaTransportControlsSessionMediaProperties as MediaProperties,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as PlaybackStatus,
};
use windows::Storage::Streams::DataReader;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppBGRA, IWICImagingFactory, WICBitmapDitherTypeNone,
    WICBitmapInterpolationModeFant, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};

#[derive(Clone, Default)]
struct Snapshot {
    app: String,
    /// AppUserModelId da fonte (para achar a janela do player).
    source: String,
    title: String,
    artist: String,
    playing: bool,
    position_s: f64,
    duration_s: f64,
    /// Início da linha do tempo (a posição pedida ao player é relativa a ele).
    start_s: f64,
    /// Quando a posição foi lida (para os tempos andarem sem reler o player).
    read_at: Option<Instant>,
    /// O player aceita mudar a posição (barra arrastável).
    can_seek: bool,
    /// Arquivo da capa no cache (ou nada).
    cover: Option<String>,
    /// "#RRGGBB" tirado da capa.
    accent: Option<String>,
}

impl Snapshot {
    /// Posição agora (segundos), contando o que andou desde a leitura.
    fn position_now(&self) -> f64 {
        let walked = match (self.playing, self.read_at) {
            (true, Some(t)) => t.elapsed().as_secs_f64(),
            _ => 0.0,
        };
        (self.position_s + walked).clamp(0.0, self.duration_s.max(0.0))
    }
}

/// "1:05" / "1:02:03".
fn clock(secs: f64) -> String {
    let t = secs.max(0.0) as u64;
    let (h, m, s) = (t / 3600, (t / 60) % 60, t % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

enum Custom {
    Media(Option<Snapshot>),
    /// A cada segundo (só republica com a ilha expandida e tocando).
    Tick,
}

#[derive(Default)]
struct Shared {
    session: Option<Session>,
}

fn span_s(t: TimeSpan) -> f64 {
    t.Duration as f64 / 1e7
}

/// Agora em ticks de 100 ns desde 1601 (formato do `DateTime` do WinRT).
fn now_filetime() -> i64 {
    const UNIX_TO_1601: i64 = 116_444_736_000_000_000;
    let since_unix = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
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

/// Cor viva média da capa (ponderada pela saturação), clareada para aparecer no preto.
fn accent_of(bytes: &[u8]) -> Option<String> {
    unsafe {
        let factory: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let stream = factory.CreateStream().ok()?;
        stream.InitializeFromMemory(bytes).ok()?;
        let decoder = factory
            .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
            .ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let scaler = factory.CreateBitmapScaler().ok()?;
        scaler.Initialize(&frame, 32, 32, WICBitmapInterpolationModeFant).ok()?;
        let converter = factory.CreateFormatConverter().ok()?;
        converter
            .Initialize(&scaler, &GUID_WICPixelFormat32bppBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)
            .ok()?;
        let mut buf = vec![0u8; 32 * 32 * 4];
        converter.CopyPixels(std::ptr::null(), 32 * 4, &mut buf).ok()?;
        let (mut r, mut g, mut b, mut total) = (0f32, 0f32, 0f32, 0f32);
        for px in buf.chunks_exact(4) {
            let (pb, pg, pr) = (px[0] as f32, px[1] as f32, px[2] as f32);
            let weight = 0.05 + (pr.max(pg).max(pb) - pr.min(pg).min(pb)) / 255.0;
            r += pr * weight;
            g += pg * weight;
            b += pb * weight;
            total += weight;
        }
        if total <= 0.0 {
            return None;
        }
        let (mut r, mut g, mut b) = (r / total, g / total, b / total);
        let max = r.max(g).max(b).max(1.0);
        if max < 200.0 {
            let k = 200.0 / max;
            r = (r * k).min(255.0);
            g = (g * k).min(255.0);
            b = (b * k).min(255.0);
        }
        Some(format!("#{:02X}{:02X}{:02X}", r as u8, g as u8, b as u8))
    }
}

/// Nome amigável do app a partir do AppUserModelId ("Spotify.exe", "MSEdge"...).
fn app_name(id: &str) -> String {
    let lower = id.to_ascii_lowercase();
    for (needle, name) in [
        ("spotify", "Spotify"),
        ("msedge", "Edge"),
        ("chrome", "Chrome"),
        ("firefox", "Firefox"),
        ("brave", "Brave"),
        ("opera", "Opera"),
        ("zunemusic", "Media Player"),
        ("microsoft.media", "Media Player"),
        ("vlc", "VLC"),
        ("tidal", "TIDAL"),
        ("deezer", "Deezer"),
        ("youtube", "YouTube Music"),
    ] {
        if lower.contains(needle) {
            return name.to_string();
        }
    }
    let base = id.rsplit(['\\', '!']).next().unwrap_or(id);
    base.trim_end_matches(".exe").to_string()
}

struct Reader {
    cache_dir: PathBuf,
    /// Faixa → (arquivo da capa, cor).
    last: Option<(String, Option<String>, Option<String>)>,
}

impl Reader {
    fn snapshot(&mut self, session: &Session) -> Result<Snapshot> {
        let props = session.TryGetMediaPropertiesAsync()?.get()?;
        let title = props.Title()?.to_string();
        let artist = props.Artist()?.to_string();
        let info = session.GetPlaybackInfo()?;
        let playing = info.PlaybackStatus()? == PlaybackStatus::Playing;
        let can_seek = info.Controls().and_then(|c| c.IsPlaybackPositionEnabled()).unwrap_or(false);
        let timeline = session.GetTimelineProperties()?;
        let start_s = span_s(timeline.StartTime()?);
        let duration_s = (span_s(timeline.EndTime()?) - start_s).max(0.0);
        let mut position_s = span_s(timeline.Position()?) - start_s;
        if playing {
            // `Position` vale para `LastUpdatedTime`; avança até agora.
            let elapsed = (now_filetime() - timeline.LastUpdatedTime()?.UniversalTime) as f64 / 1e7;
            if (0.0..3600.0).contains(&elapsed) {
                position_s += elapsed;
            }
        }
        let source = session.SourceAppUserModelId().map(|s| s.to_string()).unwrap_or_default();
        let app = app_name(&source);

        // A capa só é relida quando a faixa muda.
        let key = format!("{app}\u{1}{title}\u{1}{artist}");
        let (cover, accent) = match &self.last {
            Some((k, cover, accent)) if *k == key && cover.is_some() => (cover.clone(), accent.clone()),
            _ => {
                let bytes = read_thumbnail(&props);
                let cover = bytes.as_ref().and_then(|b| self.store(b));
                let accent = bytes.as_ref().and_then(|b| accent_of(b));
                self.last = Some((key, cover.clone(), accent.clone()));
                (cover, accent)
            }
        };
        Ok(Snapshot {
            app,
            source,
            title,
            artist,
            playing,
            position_s: position_s.clamp(0.0, duration_s.max(position_s)),
            duration_s,
            start_s,
            read_at: Some(Instant::now()),
            can_seek,
            cover,
            accent,
        })
    }

    /// Grava a capa no cache e apaga a anterior.
    fn store(&self, bytes: &[u8]) -> Option<String> {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        bytes.hash(&mut h);
        let path = self.cache_dir.join(format!("cover-{:016x}.img", h.finish()));
        if !path.exists() {
            std::fs::create_dir_all(&self.cache_dir).ok()?;
            if let Ok(entries) = std::fs::read_dir(&self.cache_dir) {
                for e in entries.flatten() {
                    if e.file_name().to_string_lossy().starts_with("cover-") {
                        let _ = std::fs::remove_file(e.path());
                    }
                }
            }
            std::fs::write(&path, bytes).ok()?;
        }
        Some(path.to_string_lossy().into_owned())
    }
}

/// Handlers inscritos na sessão atual.
struct Subscription {
    session: Session,
    tokens: [i64; 3],
}

impl Subscription {
    fn new(session: Session, tx: &mpsc::Sender<()>) -> Result<Self> {
        let (a, b, c) = (tx.clone(), tx.clone(), tx.clone());
        let t1 = session.MediaPropertiesChanged(&TypedEventHandler::new(move |_, _| {
            let _ = a.send(());
            Ok(())
        }))?;
        let t2 = session.PlaybackInfoChanged(&TypedEventHandler::new(move |_, _| {
            let _ = b.send(());
            Ok(())
        }))?;
        let t3 = session.TimelinePropertiesChanged(&TypedEventHandler::new(move |_, _| {
            let _ = c.send(());
            Ok(())
        }))?;
        Ok(Self { session, tokens: [t1, t2, t3] })
    }

    fn unsubscribe(self) {
        let _ = self.session.RemoveMediaPropertiesChanged(self.tokens[0]);
        let _ = self.session.RemovePlaybackInfoChanged(self.tokens[1]);
        let _ = self.session.RemoveTimelinePropertiesChanged(self.tokens[2]);
    }
}

fn watch(out: Sender<Event<Custom>>, shared: Arc<Mutex<Shared>>, cache_dir: PathBuf) -> Result<()> {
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
    let mut reader = Reader { cache_dir, last: None };
    let _ = tx.send(());
    while rx.recv().is_ok() {
        // Trocar de faixa dispara uma rajada de eventos: junta tudo numa leitura só.
        std::thread::sleep(Duration::from_millis(80));
        while rx.try_recv().is_ok() {}

        let session = manager.GetCurrentSession().ok();
        let same = match (&subscription, &session) {
            (Some(sub), Some(s)) => sub.session.as_raw() == s.as_raw(),
            (None, None) => true,
            _ => false,
        };
        if !same {
            if let Some(old) = subscription.take() {
                old.unsubscribe();
            }
            if let Some(s) = &session {
                subscription = Subscription::new(s.clone(), &tx).ok();
            }
        }
        let snapshot = session.as_ref().and_then(|s| reader.snapshot(s).ok());
        shared.lock().unwrap().session = session;
        if out.send(Event::Custom(Custom::Media(snapshot))).is_err() {
            break;
        }
    }
    Ok(())
}

struct Settings {
    show_compact: bool,
    compact_title: bool,
    show_progress: bool,
    show_paused: bool,
}

impl Settings {
    fn from(v: &Value) -> Self {
        Self {
            show_compact: setting(v, "show_compact", true),
            compact_title: setting(v, "compact_title", true),
            show_progress: setting(v, "show_progress", true),
            show_paused: setting(v, "show_paused", true),
        }
    }
}

fn cover(s: &Snapshot, size: f32, radius: f32) -> Node {
    match &s.cover {
        Some(path) => image(path.clone(), size, size, radius).key("cover"),
        None => icon("E8D6", size * 0.6, Some("dim")).key("cover-icon"),
    }
}

fn view(s: &Snapshot, cfg: &Settings) -> View {
    let accent = s.accent.clone().unwrap_or_else(|| "#F2F2F7".into());
    let compact = (cfg.show_compact && (s.playing || cfg.show_paused)).then(|| {
        let mut left = vec![cover(s, 22.0, 6.0)];
        if cfg.compact_title && !s.title.is_empty() {
            left.push(node(NodeKind::Text {
                text: s.title.clone(),
                style: TextStyle::Caption,
                color: Some("#FFFFFFB8".into()),
                max_width: Some(150.0),
                lines: Some(1),
                align: Default::default(),
            }));
        }
        Compact {
            left: vec![row_gap(8.0, left)],
            right: vec![node(NodeKind::Equalizer { playing: s.playing, color: Some(accent.clone()), height: 14.0 })],
        }
    });

    let title = if s.title.is_empty() { "Sem título".to_string() } else { s.title.clone() };
    let subtitle = match (s.artist.is_empty(), s.app.is_empty()) {
        (false, _) => s.artist.clone(),
        (true, false) => s.app.clone(),
        _ => String::new(),
    };
    let mut info = vec![text(title, TextStyle::Title)];
    if !subtitle.is_empty() {
        info.push(text_color(subtitle, TextStyle::Body, "dim"));
    }
    if !s.app.is_empty() && !s.artist.is_empty() {
        info.push(text_color(s.app.clone(), TextStyle::Caption, "#FFFFFF66"));
    }
    // Capa e título levam ao player (janela/aba de onde a mídia está tocando).
    let mut rows = vec![row_gap(
        14.0,
        vec![cover(s, 64.0, 14.0).action("focus"), column(2.0, info).grow(1.0).action("focus")],
    )];
    if cfg.show_progress && s.duration_s > 1.0 {
        let now = s.position_now();
        let value = (now / s.duration_s).clamp(0.0, 1.0) as f32;
        let rate = if s.playing { (1.0 / s.duration_s) as f32 } else { 0.0 };
        let bar = node(NodeKind::Progress { value, rate, height: 4.0, color: None, seekable: s.can_seek });
        // Tempo decorrido e total, como nos players (algarismos tabulares: não tremem).
        let times = row(vec![
            text_color(clock(now), TextStyle::Caption, "#FFFFFF8C"),
            spacer(),
            text_color(clock(s.duration_s), TextStyle::Caption, "#FFFFFF8C"),
        ]);
        rows.push(column(
            2.0,
            vec![if s.can_seek { bar.action("seek").key("seek") } else { bar }, times],
        ));
    }
    let play = if s.playing { "E769" } else { "E768" };
    rows.push(row_gap(
        22.0,
        vec![
            spacer(),
            button("E892", 36.0, "prev"),
            button(play, 44.0, "toggle"),
            button("E893", 36.0, "next"),
            spacer(),
        ],
    ));
    View {
        compact,
        compact_shared: None,
        expanded: Some(column(10.0, rows)),
        priority: 50,
        wants_visible: s.playing,
        primary: true,
        ambient: false,
    }
}

fn commands(s: &Snapshot) -> Vec<Command> {
    let now = if s.title.is_empty() { String::new() } else { format!("{} — {}", s.title, s.artist) };
    vec![
        Command::new("toggle", if s.playing { "Pausar música" } else { "Tocar música" })
            .subtitle(now.clone())
            .icon(if s.playing { "E769" } else { "E768" })
            .keywords(&["play", "pause", "mídia", "musica", "tocar", "pausar"]),
        Command::new("focus", "Ir para o player")
            .subtitle(if s.app.is_empty() { now.clone() } else { format!("{} · {now}", s.app) })
            .icon("E8A7")
            .keywords(&["mídia", "player", "aba", "janela", "youtube", "spotify"]),
        Command::new("next", "Próxima faixa").subtitle(now.clone()).icon("E893").keywords(&["next", "skip", "pular"]),
        Command::new("prev", "Faixa anterior").subtitle(now).icon("E892").keywords(&["previous", "voltar"]),
    ]
}

/// Leva a mídia à fração `frac` (0..1) da duração.
fn seek(shared: &Arc<Mutex<Shared>>, snapshot: &Snapshot, frac: f64) {
    let Some(session) = shared.lock().ok().and_then(|s| s.session.clone()) else { return };
    let target = snapshot.start_s + frac.clamp(0.0, 1.0) * snapshot.duration_s;
    let ticks = (target * 1e7) as i64;
    std::thread::spawn(move || {
        let _ = session.TryChangePlaybackPositionAsync(ticks).and_then(|a| a.get());
    });
}

fn control(shared: &Arc<Mutex<Shared>>, action: &str) {
    let Some(session) = shared.lock().ok().and_then(|s| s.session.clone()) else { return };
    let action = action.to_string();
    std::thread::spawn(move || {
        let _ = match action.as_str() {
            "toggle" => session.TryTogglePlayPauseAsync().and_then(|a| a.get()),
            "next" => session.TrySkipNextAsync().and_then(|a| a.get()),
            "prev" => session.TrySkipPreviousAsync().and_then(|a| a.get()),
            _ => Ok(false),
        };
    });
}

fn main() {
    run::<Custom>(|ctx: Ctx, rx, tx| {
        let shared: Arc<Mutex<Shared>> = Arc::default();
        let mut cfg = Settings::from(&Value::Null);
        let mut current: Option<Snapshot> = None;
        let mut expanded = false;
        {
            let tx = tx.clone();
            std::thread::spawn(move || loop {
                std::thread::sleep(Duration::from_secs(1));
                if tx.send(Event::Custom(Custom::Tick)).is_err() {
                    break;
                }
            });
        }
        let publish = |ctx: &Ctx, current: &Option<Snapshot>, cfg: &Settings| match current {
            Some(s) => {
                ctx.view(view(s, cfg));
                ctx.commands(commands(s));
                ctx.status(format!(
                    "{}: {}{}",
                    if s.playing { "Tocando" } else { "Pausado" },
                    s.title,
                    if s.app.is_empty() { String::new() } else { format!(" ({})", s.app) }
                ));
            }
            None => {
                ctx.view(View::default());
                ctx.commands(Vec::new());
                ctx.status("Nada tocando agora.");
            }
        };
        for event in rx {
            match event {
                Event::Host(HostMsg::Init { settings, data_dir, .. }) => {
                    cfg = Settings::from(&settings);
                    let (tx, shared) = (tx.clone(), shared.clone());
                    let cache = PathBuf::from(data_dir).join("cache").join("media");
                    std::thread::spawn(move || {
                        if let Err(e) = watch(tx, shared, cache) {
                            eprintln!("leitor de mídia parou: {e:?}");
                        }
                    });
                    publish(&ctx, &current, &cfg);
                }
                Event::Host(HostMsg::Settings { settings }) => {
                    cfg = Settings::from(&settings);
                    publish(&ctx, &current, &cfg);
                }
                Event::Host(HostMsg::Action { id, .. }) if id == "focus" => {
                    if let Some(s) = &current {
                        let (source, title, ctx) = (s.source.clone(), s.title.clone(), ctx.clone());
                        std::thread::spawn(move || {
                            let done = focus::focus_player(&source, &title);
                            ctx.log(format!("ir para o player: {done}"));
                        });
                    }
                }
                Event::Host(HostMsg::Action { id, value }) if id == "seek" => {
                    if let (Some(s), Some(frac)) = (&mut current, value.as_f64()) {
                        seek(&shared, s, frac);
                        // Mostra já a posição nova (o player confirma em seguida).
                        s.position_s = frac.clamp(0.0, 1.0) * s.duration_s;
                        s.read_at = Some(Instant::now());
                        ctx.log(format!("posição: {}", clock(s.position_s)));
                    }
                    publish(&ctx, &current, &cfg);
                }
                Event::Host(HostMsg::Island { state }) => expanded = state == IslandState::Expanded,
                Event::Host(HostMsg::Action { id, .. }) => control(&shared, &id),
                Event::Host(HostMsg::Primary) => control(&shared, "toggle"),
                Event::Host(HostMsg::Shutdown) => break,
                Event::Host(_) => {}
                Event::Custom(Custom::Tick) => {
                    if expanded && cfg.show_progress && current.as_ref().is_some_and(|s| s.playing && s.duration_s > 1.0) {
                        publish(&ctx, &current, &cfg);
                    }
                }
                Event::Custom(Custom::Media(snapshot)) => {
                    current = snapshot;
                    publish(&ctx, &current, &cfg);
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Só leitura: o que cada sessão de mídia aberta permite.
    /// `cargo test -p island-media -- --ignored --nocapture controles`
    #[test]
    #[ignore]
    fn controles() {
        let manager = SessionManager::RequestAsync().unwrap().get().unwrap();
        for s in manager.GetSessions().unwrap() {
            let info = s.GetPlaybackInfo().unwrap();
            let c = info.Controls().unwrap();
            println!(
                "{}: posição {:.0}s, status {:?}, seek {:?}, play {:?}",
                s.SourceAppUserModelId().unwrap(),
                span_s(s.GetTimelineProperties().unwrap().Position().unwrap()),
                info.PlaybackStatus().unwrap(),
                c.IsPlaybackPositionEnabled(),
                c.IsPlayEnabled()
            );
        }
    }
}
