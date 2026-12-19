//! Timer, pomodoro e cronômetro. Um por vez: o tempo vive na ilha compacta (anel + relógio),
//! os controles na expandida e na paleta. O estado vai para o disco a cada mudança, então
//! um reinício da ilha não perde o tempo que estava correndo.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use island_sdk::ui::{self, node};
use island_sdk::{run, Alert, Command, Compact, Ctx, Event, HostMsg, IslandState, NodeKind, TextStyle, View};
use serde_json::{json, Value};
use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::UI::WindowsAndMessaging::MB_ICONASTERISK;

const TICK: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    Focus,
    Break,
    LongBreak,
}

#[derive(Clone, Debug, PartialEq)]
enum Kind {
    Timer { label: String },
    /// `round` = foco atual (1..=ciclos).
    Pomodoro { phase: Phase, round: u32 },
    Stopwatch { laps: Vec<f64> },
}

/// O que está correndo. Tempos em segundos Unix (f64).
#[derive(Clone, Debug, PartialEq)]
struct Run {
    kind: Kind,
    /// Duração total (contagem regressiva); 0 no cronômetro.
    total: f64,
    /// Instante em que começou a contar (descontadas as pausas).
    started: f64,
    /// Pausado em (tempo decorrido congelado).
    paused_at: Option<f64>,
}

impl Run {
    fn elapsed(&self, now: f64) -> f64 {
        (self.paused_at.unwrap_or(now) - self.started).max(0.0)
    }
    fn remaining(&self, now: f64) -> f64 {
        (self.total - self.elapsed(now)).max(0.0)
    }
    fn countdown(&self) -> bool {
        !matches!(self.kind, Kind::Stopwatch { .. })
    }
    fn pause(&mut self, now: f64) {
        if self.paused_at.is_none() {
            self.paused_at = Some(now);
        }
    }
    fn resume(&mut self, now: f64) {
        if let Some(at) = self.paused_at.take() {
            self.started += now - at;
        }
    }
    fn to_json(&self) -> Value {
        let kind = match &self.kind {
            Kind::Timer { label } => json!({ "type": "timer", "label": label }),
            Kind::Pomodoro { phase, round } => json!({ "type": "pomodoro", "phase": phase_key(*phase), "round": round }),
            Kind::Stopwatch { laps } => json!({ "type": "stopwatch", "laps": laps }),
        };
        json!({ "kind": kind, "total": self.total, "started": self.started, "paused_at": self.paused_at })
    }
    fn from_json(v: &Value) -> Option<Self> {
        let k = &v["kind"];
        let kind = match k["type"].as_str()? {
            "timer" => Kind::Timer { label: k["label"].as_str().unwrap_or("").to_string() },
            "pomodoro" => Kind::Pomodoro {
                phase: match k["phase"].as_str()? {
                    "break" => Phase::Break,
                    "long_break" => Phase::LongBreak,
                    _ => Phase::Focus,
                },
                round: k["round"].as_u64().unwrap_or(1) as u32,
            },
            "stopwatch" => Kind::Stopwatch { laps: k["laps"].as_array().map(|a| a.iter().filter_map(Value::as_f64).collect()).unwrap_or_default() },
            _ => return None,
        };
        Some(Self { kind, total: v["total"].as_f64()?, started: v["started"].as_f64()?, paused_at: v["paused_at"].as_f64() })
    }
}

fn phase_key(p: Phase) -> &'static str {
    match p {
        Phase::Focus => "focus",
        Phase::Break => "break",
        Phase::LongBreak => "long_break",
    }
}

#[derive(Clone, Debug)]
struct Settings {
    focus: f64,
    short_break: f64,
    long_break: f64,
    cycles: u32,
    auto_next: bool,
    sound: bool,
    keep_visible: bool,
}

impl Settings {
    fn from(v: &Value) -> Self {
        let n = |k: &str, d: f64| v.get(k).and_then(Value::as_f64).unwrap_or(d);
        let b = |k: &str, d: bool| v.get(k).and_then(Value::as_bool).unwrap_or(d);
        Self {
            focus: n("focus_min", 25.0).max(1.0) * 60.0,
            short_break: n("break_min", 5.0).max(1.0) * 60.0,
            long_break: n("long_break_min", 15.0).max(1.0) * 60.0,
            cycles: n("cycles", 4.0).clamp(1.0, 12.0) as u32,
            auto_next: b("auto_next", true),
            sound: b("sound", true),
            keep_visible: b("keep_visible", true),
        }
    }
    fn phase_secs(&self, p: Phase) -> f64 {
        match p {
            Phase::Focus => self.focus,
            Phase::Break => self.short_break,
            Phase::LongBreak => self.long_break,
        }
    }
}

// --- Texto ------------------------------------------------------------------------------------

/// "5", "10m", "1h30", "1h 30m", "90s", "2:30" (min:seg), "1:00:00" → segundos. O que vier
/// depois da duração vira o rótulo ("10m chá").
fn parse_duration(input: &str) -> Option<(f64, String)> {
    let input = input.trim();
    let mut words = input.split_whitespace().peekable();
    let mut total = 0.0;
    let mut used = 0;
    while let Some(word) = words.peek() {
        let w = word.to_lowercase();
        let secs = if w.contains(':') {
            let parts: Vec<f64> = w.split(':').map(|p| p.parse::<f64>()).collect::<Result<_, _>>().ok()?;
            match parts.as_slice() {
                [m, s] => m * 60.0 + s,
                [h, m, s] => h * 3600.0 + m * 60.0 + s,
                _ => return None,
            }
        } else if let Some(v) = parse_units(&w) {
            v
        } else {
            break;
        };
        words.next();
        // "25 minutos", "2 h": número solto seguido da unidade por extenso.
        let bare = w.replace(',', ".").parse::<f64>().ok();
        let secs = match (bare, words.peek().and_then(|u| unit_factor(&u.to_lowercase()))) {
            (Some(n), Some(f)) => {
                words.next();
                n * f
            }
            _ => secs,
        };
        total += secs;
        used += 1;
    }
    if used == 0 || total <= 0.0 || total > 24.0 * 3600.0 {
        return None;
    }
    let label: Vec<&str> = words.collect();
    Some((total, label.join(" ")))
}

/// "10" (minutos), "10m", "10min", "1h30", "1h30m", "45s", "1,5h".
fn parse_units(w: &str) -> Option<f64> {
    let w = w.replace(',', ".");
    if let Ok(n) = w.parse::<f64>() {
        return Some(n * 60.0);
    }
    let mut total = 0.0;
    let mut num = String::new();
    let mut chars = w.chars().peekable();
    let mut any = false;
    while let Some(c) = chars.next() {
        if c.is_ascii_digit() || c == '.' {
            num.push(c);
            continue;
        }
        let mut unit = c.to_string();
        while chars.peek().is_some_and(|c| c.is_alphabetic()) {
            unit.push(chars.next().unwrap());
        }
        let n: f64 = num.parse().ok()?;
        num.clear();
        total += n * unit_factor(&unit)?;
        any = true;
    }
    if !num.is_empty() {
        // "1h30": o resto sem unidade são minutos.
        if !any {
            return None;
        }
        total += num.parse::<f64>().ok()? * 60.0;
    }
    any.then_some(total)
}

fn unit_factor(unit: &str) -> Option<f64> {
    Some(match unit {
        "h" | "hr" | "hora" | "horas" => 3600.0,
        "m" | "min" | "mins" | "minuto" | "minutos" => 60.0,
        "s" | "seg" | "segs" | "segundo" | "segundos" => 1.0,
        _ => return None,
    })
}

/// "4:05", "1:02:03".
fn clock(secs: f64) -> String {
    let s = secs.max(0.0).floor() as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// Contagem regressiva arredonda para cima (mostra 0:01 até o último instante).
fn countdown_clock(secs: f64) -> String {
    clock(secs.ceil())
}

fn human(secs: f64) -> String {
    let m = (secs / 60.0).round() as u64;
    match m {
        0 => format!("{} s", secs.round() as u64),
        m if m < 60 => format!("{m} min"),
        m if m % 60 == 0 => format!("{} h", m / 60),
        m => format!("{} h {} min", m / 60, m % 60),
    }
}

// --- Plugin -----------------------------------------------------------------------------------

enum Custom {
    Tick,
}

struct Plugin {
    ctx: Ctx,
    cfg: Settings,
    run: Option<Run>,
    store: Option<PathBuf>,
    expanded: bool,
    /// Último texto publicado (só republica quando o segundo muda).
    shown: String,
    /// Liga o tique: sem nada correndo, o processo fica parado.
    ticking: Arc<AtomicBool>,
}

fn now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

impl Plugin {
    fn save(&self) {
        let Some(path) = &self.store else { return };
        match &self.run {
            Some(run) => {
                if let Some(dir) = path.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                let _ = std::fs::write(path, run.to_json().to_string());
            }
            None => {
                let _ = std::fs::remove_file(path);
            }
        }
    }

    fn start(&mut self, kind: Kind, total: f64) {
        self.run = Some(Run { kind, total, started: now(), paused_at: None });
        self.changed();
    }

    fn changed(&mut self) {
        self.ticking.store(self.run.as_ref().is_some_and(|r| r.paused_at.is_none()), Ordering::Relaxed);
        self.save();
        self.shown.clear();
        self.publish();
    }

    fn title(&self, run: &Run) -> String {
        match &run.kind {
            Kind::Timer { label } if !label.is_empty() => label.clone(),
            Kind::Timer { .. } => format!("Timer de {}", human(run.total)),
            Kind::Pomodoro { phase: Phase::Focus, round } => format!("Foco {round}/{}", self.cfg.cycles),
            Kind::Pomodoro { phase: Phase::Break, .. } => "Pausa".into(),
            Kind::Pomodoro { phase: Phase::LongBreak, .. } => "Pausa longa".into(),
            Kind::Stopwatch { .. } => "Cronômetro".into(),
        }
    }

    fn color(run: &Run) -> &'static str {
        match &run.kind {
            Kind::Timer { .. } => "#FF9F0A",
            Kind::Pomodoro { phase: Phase::Focus, .. } => "#FF453A",
            Kind::Pomodoro { .. } => "#30D158",
            Kind::Stopwatch { .. } => "#0A84FF",
        }
    }

    fn publish(&mut self) {
        let t = now();
        let Some(run) = self.run.clone() else {
            self.ctx.view(View::default());
            self.publish_commands();
            return;
        };
        let paused = run.paused_at.is_some();
        let time = if run.countdown() { countdown_clock(run.remaining(t)) } else { clock(run.elapsed(t)) };
        let key = format!("{time}|{paused}|{}|{}", self.expanded, self.title(&run));
        if key == self.shown {
            return;
        }
        self.shown = key;
        let color = Self::color(&run);
        let fraction = if run.countdown() && run.total > 0.0 { (run.remaining(t) / run.total) as f32 } else { 1.0 };
        let text_color = if paused { "#8E8E93" } else { "#FFFFFF" };

        // Compacta: anel (quanto falta) + relógio.
        let ring = node(NodeKind::Ring {
            value: fraction,
            size: 18.0,
            thickness: 3.0,
            color: Some(if paused { "#8E8E93".into() } else { color.into() }),
            label: None,
            icon: None,
            caption: None,
        });
        let compact_row = ui::row_gap(6.0, vec![ring, ui::text_color(time.clone(), TextStyle::Label, text_color)]).key("clock");
        let compact = Compact { left: Vec::new(), right: vec![compact_row] };

        // Expandida: título, relógio grande, barra e controles.
        let mut buttons = vec![if paused {
            ui::text_button("Continuar", Some("E768"), "resume")
        } else {
            ui::text_button("Pausar", Some("E769"), "pause")
        }];
        match &run.kind {
            Kind::Stopwatch { .. } => buttons.push(ui::text_button("Volta", Some("E916"), "lap")),
            Kind::Timer { .. } => buttons.push(ui::text_button("+1 min", Some("E710"), "add")),
            Kind::Pomodoro { .. } => buttons.push(ui::text_button("Pular", Some("E893"), "skip")),
        }
        buttons.push(ui::text_button("Parar", Some("E71A"), "stop"));
        let mut column = vec![
            ui::row_gap(
                8.0,
                vec![
                    ui::icon(if run.countdown() { "E823" } else { "E916" }, 14.0, Some(color)),
                    ui::text(self.title(&run), TextStyle::Label),
                    ui::spacer(),
                    ui::text_color(if paused { "Pausado" } else { "" }, TextStyle::Caption, "#8E8E93"),
                ],
            ),
            ui::text_color(time, TextStyle::Big, text_color),
        ];
        if run.countdown() {
            let rate = if paused || run.total <= 0.0 { 0.0 } else { -(1.0 / run.total) as f32 };
            column.push(node(NodeKind::Progress { value: fraction, rate, height: 4.0, color: Some(color.into()), seekable: false }));
        }
        if let Kind::Stopwatch { laps } = &run.kind {
            if !laps.is_empty() {
                let mut prev = 0.0;
                let list: Vec<String> = laps
                    .iter()
                    .enumerate()
                    .map(|(i, at)| {
                        let s = format!("{}. {} (+{})", i + 1, clock(*at), clock(at - prev));
                        prev = *at;
                        s
                    })
                    .collect();
                let last: Vec<String> = list.iter().rev().take(3).cloned().collect();
                column.push(ui::text_color(last.join("   "), TextStyle::Caption, "#AEAEB2"));
            }
        }
        column.push(ui::row_gap(8.0, buttons));
        self.ctx.view(View {
            compact: Some(compact.clone()),
            compact_shared: Some(compact),
            expanded: Some(ui::column(8.0, column)),
            priority: 40,
            wants_visible: self.cfg.keep_visible && !paused,
            primary: false,
            ambient: false,
        });
        self.publish_commands();
    }

    fn publish_commands(&self) {
        let mut cmds = vec![
            Command::new("timer", "Timer")
                .subtitle("Ex.: 5 · 10m chá · 1h30 · 2:30")
                .icon("E823")
                .keywords(&["temporizador", "contagem", "alarme", "minutos"])
                .input("Quanto tempo? (ex.: 10m chá)"),
            Command::new("pomodoro", "Pomodoro")
                .subtitle(format!("{} de foco, {} de pausa", human(self.cfg.focus), human(self.cfg.short_break)))
                .icon("E7C1")
                .keywords(&["foco", "concentração", "tomate"]),
            Command::new("stopwatch", "Cronômetro").icon("E916").keywords(&["stopwatch", "contar", "tempo"]),
        ];
        if let Some(run) = &self.run {
            let paused = run.paused_at.is_some();
            let title = self.title(run);
            cmds.push(if paused {
                Command::new("resume", format!("Continuar: {title}")).icon("E768").pinned(true)
            } else {
                Command::new("pause", format!("Pausar: {title}")).icon("E769").pinned(true)
            });
            cmds.push(Command::new("stop", format!("Parar: {title}")).icon("E71A").pinned(true));
            match run.kind {
                Kind::Timer { .. } => cmds.push(Command::new("add", "Timer: +1 minuto").icon("E710")),
                Kind::Pomodoro { .. } => cmds.push(Command::new("skip", "Pomodoro: pular etapa").icon("E893")),
                Kind::Stopwatch { .. } => cmds.push(Command::new("lap", "Cronômetro: marcar volta").icon("E916")),
            }
        }
        self.ctx.commands(cmds);
    }

    fn notify(&self, title: String, body: String, color: &str) {
        if self.cfg.sound {
            unsafe {
                let _ = MessageBeep(MB_ICONASTERISK);
            }
        }
        self.ctx.alert(Alert {
            id: "timer".into(),
            title,
            body,
            leading: Some(ui::icon("E823", 22.0, Some(color))),
            trailing: None,
            duration_ms: 10_000,
            action: None,
            accent: Some(color.into()),
        });
    }

    /// Próxima etapa do pomodoro.
    fn next_phase(&self, phase: Phase, round: u32) -> (Phase, u32) {
        match phase {
            Phase::Focus if round >= self.cfg.cycles => (Phase::LongBreak, round),
            Phase::Focus => (Phase::Break, round),
            Phase::Break => (Phase::Focus, round + 1),
            Phase::LongBreak => (Phase::Focus, 1),
        }
    }

    fn advance_pomodoro(&mut self, notify: bool) {
        let Some(Run { kind: Kind::Pomodoro { phase, round }, .. }) = self.run.clone() else { return };
        let (next, next_round) = self.next_phase(phase, round);
        let secs = self.cfg.phase_secs(next);
        if notify {
            let (title, color) = match next {
                Phase::Focus => ("Hora de focar".to_string(), "#FF453A"),
                Phase::Break => ("Hora da pausa".to_string(), "#30D158"),
                Phase::LongBreak => ("Pausa longa".to_string(), "#30D158"),
            };
            self.notify(title, format!("{} · foco {next_round}/{}", human(secs), self.cfg.cycles), color);
        }
        self.run = Some(Run {
            kind: Kind::Pomodoro { phase: next, round: next_round },
            total: secs,
            started: now(),
            paused_at: (!self.cfg.auto_next).then(now),
        });
        self.changed();
    }

    fn on_tick(&mut self) {
        let Some(run) = &self.run else { return };
        if run.countdown() && run.paused_at.is_none() && run.remaining(now()) <= 0.0 {
            match run.kind.clone() {
                Kind::Timer { label } => {
                    let body = if label.is_empty() { format!("Timer de {}", human(run.total)) } else { label };
                    self.run = None;
                    self.notify("Tempo esgotado".into(), body, "#FF9F0A");
                    self.changed();
                }
                Kind::Pomodoro { .. } => self.advance_pomodoro(true),
                Kind::Stopwatch { .. } => {}
            }
            return;
        }
        self.publish();
    }

    fn on_action(&mut self, id: &str, value: &Value) {
        let t = now();
        match id {
            "timer" => {
                let text = value.as_str().unwrap_or("");
                match parse_duration(text) {
                    Some((secs, label)) => self.start(Kind::Timer { label }, secs),
                    None => self.ctx.alert(Alert {
                        id: "timer".into(),
                        title: "Não entendi o tempo".into(),
                        body: "Use, por exemplo: 5 · 10m · 1h30 · 90s · 2:30".into(),
                        leading: Some(ui::icon("E823", 22.0, Some("#FF9F0A"))),
                        trailing: None,
                        duration_ms: 5000,
                        action: None,
                        accent: None,
                    }),
                }
            }
            "pomodoro" => self.start(Kind::Pomodoro { phase: Phase::Focus, round: 1 }, self.cfg.focus),
            "stopwatch" => self.start(Kind::Stopwatch { laps: Vec::new() }, 0.0),
            "pause" => {
                if let Some(r) = &mut self.run {
                    r.pause(t);
                }
                self.changed();
            }
            "resume" => {
                if let Some(r) = &mut self.run {
                    r.resume(t);
                }
                self.changed();
            }
            "stop" => {
                self.run = None;
                self.changed();
            }
            "add" => {
                if let Some(r) = &mut self.run {
                    r.total += 60.0;
                }
                self.changed();
            }
            "skip" => self.advance_pomodoro(false),
            "lap" => {
                if let Some(run) = &mut self.run {
                    let at = run.elapsed(t);
                    if let Kind::Stopwatch { laps } = &mut run.kind {
                        laps.push(at);
                    }
                }
                self.changed();
            }
            _ => {}
        }
    }
}

fn main() {
    run::<Custom>(|ctx: Ctx, rx, tx| {
        let ticking = Arc::new(AtomicBool::new(false));
        let flag = ticking.clone();
        std::thread::spawn(move || loop {
            if flag.load(Ordering::Relaxed) {
                std::thread::sleep(TICK);
                if tx.send(Event::Custom(Custom::Tick)).is_err() {
                    break;
                }
            } else {
                std::thread::park_timeout(Duration::from_secs(1));
            }
        });
        let mut p = Plugin {
            ctx,
            cfg: Settings::from(&Value::Null),
            run: None,
            store: None,
            expanded: false,
            shown: String::new(),
            ticking,
        };
        for event in rx {
            match event {
                Event::Host(HostMsg::Init { settings, data_dir, .. }) => {
                    p.cfg = Settings::from(&settings);
                    let path = PathBuf::from(data_dir).join("cache").join("timer.json");
                    p.run = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).and_then(|v: Value| Run::from_json(&v));
                    p.store = Some(path);
                    p.ticking.store(p.run.as_ref().is_some_and(|r| r.paused_at.is_none()), Ordering::Relaxed);
                    p.publish();
                }
                Event::Host(HostMsg::Settings { settings }) => {
                    p.cfg = Settings::from(&settings);
                    p.shown.clear();
                    p.publish();
                }
                Event::Host(HostMsg::Island { state }) => {
                    p.expanded = state == IslandState::Expanded;
                }
                Event::Host(HostMsg::Action { id, value }) => p.on_action(&id, &value),
                Event::Host(HostMsg::Shutdown) => break,
                Event::Host(_) => {}
                Event::Custom(Custom::Tick) => p.on_tick(),
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duracoes() {
        assert_eq!(parse_duration("5"), Some((300.0, String::new())));
        assert_eq!(parse_duration("10m chá"), Some((600.0, "chá".into())));
        assert_eq!(parse_duration("1h30"), Some((5400.0, String::new())));
        assert_eq!(parse_duration("1h 30m reunião"), Some((5400.0, "reunião".into())));
        assert_eq!(parse_duration("90s"), Some((90.0, String::new())));
        assert_eq!(parse_duration("2:30"), Some((150.0, String::new())));
        assert_eq!(parse_duration("1:00:00"), Some((3600.0, String::new())));
        assert_eq!(parse_duration("1,5h"), Some((5400.0, String::new())));
        assert_eq!(parse_duration("25 minutos"), Some((1500.0, String::new())));
        assert_eq!(parse_duration("2 horas estudo"), Some((7200.0, "estudo".into())));
        assert_eq!(parse_duration("30 seg"), Some((30.0, String::new())));
        assert_eq!(parse_duration("chá"), None);
        assert_eq!(parse_duration("0"), None);
        assert_eq!(parse_duration("48h"), None);
    }

    #[test]
    fn relogio_e_pausa() {
        assert_eq!(clock(65.9), "1:05");
        assert_eq!(clock(3723.0), "1:02:03");
        assert_eq!(countdown_clock(0.2), "0:01");
        let mut r = Run { kind: Kind::Timer { label: String::new() }, total: 60.0, started: 100.0, paused_at: None };
        assert_eq!(r.remaining(130.0), 30.0);
        r.pause(130.0);
        assert_eq!(r.remaining(500.0), 30.0);
        r.resume(500.0);
        assert_eq!(r.remaining(510.0), 20.0);
        let back = Run::from_json(&r.to_json()).unwrap();
        assert_eq!(back, r);
    }

    #[test]
    fn etapas_do_pomodoro() {
        let ctx_free = Settings::from(&json!({ "cycles": 2 }));
        let next = |p: Phase, r: u32| match p {
            Phase::Focus if r >= ctx_free.cycles => (Phase::LongBreak, r),
            Phase::Focus => (Phase::Break, r),
            Phase::Break => (Phase::Focus, r + 1),
            Phase::LongBreak => (Phase::Focus, 1),
        };
        assert_eq!(next(Phase::Focus, 1), (Phase::Break, 1));
        assert_eq!(next(Phase::Break, 1), (Phase::Focus, 2));
        assert_eq!(next(Phase::Focus, 2), (Phase::LongBreak, 2));
        assert_eq!(next(Phase::LongBreak, 2), (Phase::Focus, 1));
        assert_eq!(human(1500.0), "25 min");
        assert_eq!(human(5400.0), "1 h 30 min");
    }
}
