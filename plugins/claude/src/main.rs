//! Plugin "Claude Code": a ilha avisa quando o Claude pede permissão, espera você ou termina
//! uma tarefa, e mostra as sessões e os processos `claude` ativos.
//!
//! Os avisos chegam pelos hooks do Claude Code: cada evento roda
//! `lintel.exe --send claude`, que repassa o JSON do hook (mais o PID do `claude` e a
//! janela do terminal dele) a este plugin. "Instalar" acrescenta esses hooks ao
//! `settings.json` do Claude Code (com backup) sem mexer no resto do arquivo, no Windows e
//! nas distros do WSL que têm o Claude Code (lá o hook chama o `.exe` da ilha pelo interop e
//! passa o PID do `claude` do Linux).
//!
//! Com a ilha à vista, o cabeçalho também mostra o uso semanal do plano (ver [`usage`]).

#![windows_subsystem = "windows"]

mod tabs;
mod usage;
mod wsl;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant, SystemTime};

use island_sdk::ui::*;
use island_sdk::{
    ellipsize, json, run, setting, Alert, Command, Compact, Ctx, Event, HostMsg, IslandState, Map, Node, NodeKind,
    TextStyle, Value, View,
};
use windows::Win32::Foundation::{CloseHandle, HWND};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::WindowsAndMessaging::{
    IsIconic, IsWindow, SetForegroundWindow, ShowWindow, MB_ICONASTERISK, SW_RESTORE,
};

const ORANGE: &str = "#D97757";
const GREEN: &str = "#34D399";
/// Por quanto tempo o logo fica verde ("pronto") se você não abrir a ilha.
const DONE_FOR: Duration = Duration::from_secs(10 * 60);
/// Marca dos hooks da ilha no settings.json (para atualizar e remover só os nossos).
const MARK: &str = "--send claude";
const HOOK_EVENTS: &[&str] = &["SessionStart", "UserPromptSubmit", "Notification", "PostToolUse", "Stop", "SessionEnd"];

/// Ícone do Claude (raios em volta de um centro), desenhado em SVG.
fn claude_svg(color: &str) -> String {
    let mut lines = String::new();
    for i in 0..12 {
        let angle = (i as f32) * std::f32::consts::PI / 6.0 + 0.13;
        let (inner, outer) = (2.6, if i % 2 == 0 { 11.0 } else { 8.6 });
        let (s, c) = angle.sin_cos();
        lines.push_str(&format!(
            "<line x1=\"{:.2}\" y1=\"{:.2}\" x2=\"{:.2}\" y2=\"{:.2}\"/>",
            12.0 + c * inner,
            12.0 + s * inner,
            12.0 + c * outer,
            12.0 + s * outer
        ));
    }
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 24 24\"><g stroke=\"{color}\" stroke-width=\"2.3\" stroke-linecap=\"round\">{lines}</g></svg>"
    )
}

fn spark(size: f32) -> Node {
    svg(claude_svg(ORANGE), size, size)
}

// --- Configurações ----------------------------------------------------------------------------

struct Settings {
    alert_permission: bool,
    alert_idle: bool,
    alert_stop: bool,
    min_turn: Duration,
    keep_visible: bool,
    show_compact: bool,
    sound: bool,
    /// Mostra (e consulta) o uso semanal do plano.
    show_usage: bool,
    settings_path: PathBuf,
}

impl Settings {
    fn from(v: &Value) -> Self {
        let custom: String = setting(v, "settings_path", String::new());
        let settings_path = if custom.trim().is_empty() {
            let home = std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default();
            home.join(".claude").join("settings.json")
        } else {
            PathBuf::from(custom.trim())
        };
        Self {
            alert_permission: setting(v, "alert_permission", true),
            alert_idle: setting(v, "alert_idle", true),
            alert_stop: setting(v, "alert_stop", true),
            min_turn: Duration::from_secs_f64(setting(v, "min_turn_s", 10.0f64).max(0.0)),
            keep_visible: setting(v, "keep_visible", true),
            show_compact: setting(v, "show_compact", true),
            sound: setting(v, "sound", false),
            show_usage: setting(v, "show_usage", true),
            settings_path,
        }
    }
}

// --- Sessões ----------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Idle,
    Working,
    Permission,
    Waiting,
}

struct Session {
    id: String,
    project: String,
    cwd: String,
    state: State,
    turn_start: Option<Instant>,
    pid: Option<u32>,
    /// Sessão dentro do WSL: (distro, PID do `claude` no Linux).
    wsl: Option<(String, u32)>,
    hwnd: Option<isize>,
    /// Processo dono do console da sessão e o título dele (o nome da aba no Windows Terminal).
    console_pid: Option<u32>,
    title: Option<String>,
    message: String,
    updated: Instant,
    /// Terminou (Stop) e você ainda não viu: o logo da compacta fica verde.
    done_at: Option<Instant>,
}

impl Session {
    fn status(&self) -> String {
        match self.state {
            State::Working => match self.turn_start {
                Some(t) => format!("Trabalhando · {}", duration_label(t.elapsed())),
                None => "Trabalhando".into(),
            },
            State::Permission => "Pedindo permissão".into(),
            State::Waiting => "Esperando você".into(),
            State::Idle => {
                if self.message.is_empty() {
                    "Pronto".into()
                } else {
                    ellipsize(&self.message.replace(['\n', '\r'], " "), 70)
                }
            }
        }
    }
}

fn duration_label(d: Duration) -> String {
    let s = d.as_secs();
    if s < 60 {
        format!("{s} s")
    } else if s < 3600 {
        format!("{} min {:02} s", s / 60, s % 60)
    } else {
        format!("{} h {:02} min", s / 3600, (s % 3600) / 60)
    }
}

fn project_name(cwd: &str) -> String {
    let trimmed = cwd.trim_end_matches(['\\', '/']);
    trimmed.rsplit(['\\', '/']).next().filter(|s| !s.is_empty()).unwrap_or("Claude Code").to_string()
}

/// PIDs dos processos `claude.exe` rodando.
fn claude_processes() -> Vec<u32> {
    let mut pids = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return pids };
        let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(snap, &mut entry).is_ok();
        while ok {
            let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..len]).to_lowercase();
            if name == "claude.exe" {
                pids.push(entry.th32ProcessID);
            }
            ok = Process32NextW(snap, &mut entry).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    pids
}

/// Eventos das threads de consulta.
enum Custom {
    Wsl(Vec<wsl::Scan>),
    Usage(Result<usage::Usage, usage::Error>),
}

/// Consultas ao WSL e ao uso do plano: só com a ilha à vista e com estes intervalos.
const WSL_EVERY: Duration = Duration::from_secs(10);
const USAGE_EVERY: Duration = Duration::from_secs(5 * 60);

#[derive(Default)]
struct App {
    cfg: Settings,
    sessions: BTreeMap<String, Session>,
    processes: Vec<u32>,
    host_exe: String,
    installed: bool,
    /// Última vez que a ilha foi expandida (você viu as sessões).
    seen_at: Option<Instant>,
    /// Distros do WSL rodando, da última leitura.
    wsl: Vec<wsl::Scan>,
    /// Quando a última leitura *começou* (o que ela viu vale até ali).
    wsl_at: Option<Instant>,
    wsl_busy: bool,
    wsl_started: Option<Instant>,
    /// Uso do plano (último lido) e quando.
    usage: Option<usage::Usage>,
    usage_at: Option<Instant>,
    usage_busy: bool,
    /// Depois de um 429 ou de um token recusado: não consulta antes disto.
    usage_wait: Option<Instant>,
    /// Onde o último uso fica guardado (para aparecer logo ao abrir).
    usage_cache: Option<PathBuf>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings::from(&Value::Null)
    }
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

impl App {
    fn session(&mut self, data: &Value) -> Option<&mut Session> {
        let id = data.get("session_id").and_then(Value::as_str)?.to_string();
        let cwd = data.get("cwd").and_then(Value::as_str).unwrap_or("").to_string();
        let pid = data.get("_claude_pid").and_then(Value::as_u64).map(|p| p as u32);
        let hwnd = data.get("_hwnd").and_then(Value::as_i64).map(|h| h as isize);
        let console_pid = data.get("_console_pid").and_then(Value::as_u64).map(|p| p as u32);
        let title = data.get("_title").and_then(Value::as_str).map(str::to_string).filter(|t| !t.is_empty());
        let wsl = data.get("_wsl_distro").and_then(Value::as_str).and_then(|d| {
            data.get("_wsl_pid").and_then(Value::as_u64).map(|p| (d.to_string(), p as u32))
        });
        let session = self.sessions.entry(id.clone()).or_insert_with(|| Session {
            id,
            project: project_name(&cwd),
            cwd: cwd.clone(),
            state: State::Idle,
            turn_start: None,
            pid,
            wsl: wsl.clone(),
            hwnd,
            console_pid,
            title: title.clone(),
            message: String::new(),
            updated: Instant::now(),
            done_at: None,
        });
        if !cwd.is_empty() && session.cwd != cwd {
            session.project = project_name(&cwd);
            session.cwd = cwd;
        }
        if pid.is_some() {
            session.pid = pid;
        }
        if wsl.is_some() {
            session.wsl = wsl;
        }
        if console_pid.is_some() {
            session.console_pid = console_pid;
        }
        if title.is_some() {
            session.title = title;
        }
        if hwnd.is_some() {
            session.hwnd = hwnd;
        }
        session.updated = Instant::now();
        Some(session)
    }

    /// Um evento de hook. Retorna o aviso a mostrar, se houver.
    fn on_hook(&mut self, data: &Value) -> Option<Alert> {
        let event = data.get("hook_event_name").and_then(Value::as_str).unwrap_or("").to_string();
        let (alert_permission, alert_idle, alert_stop, min_turn) =
            (self.cfg.alert_permission, self.cfg.alert_idle, self.cfg.alert_stop, self.cfg.min_turn);
        if event == "SessionEnd" {
            if let Some(id) = data.get("session_id").and_then(Value::as_str) {
                self.sessions.remove(id);
            }
            return None;
        }
        let session = self.session(data)?;
        let sid = session.id.clone();
        let project = session.project.clone();
        match event.as_str() {
            "SessionStart" => {
                session.state = State::Idle;
                None
            }
            "UserPromptSubmit" => {
                session.done_at = None;
                session.state = State::Working;
                session.turn_start = Some(Instant::now());
                session.message.clear();
                None
            }
            "PostToolUse" => {
                // Depois de uma permissão concedida, voltou a trabalhar. Mas outra ferramenta
                // rodando em paralelo (já aprovada) também gera PostToolUse enquanto o pedido
                // continua aberto: só conta a ferramenta que foi pedida (do agente principal ou
                // de um subagente; a mensagem do pedido cita o nome dela).
                let tool = data.get("tool_name").and_then(Value::as_str).unwrap_or("");
                let still_asking = session.state == State::Permission
                    && !session.message.is_empty()
                    && !tool.is_empty()
                    && !session.message.contains(tool);
                if still_asking {
                    return None;
                }
                if session.state != State::Working {
                    session.state = State::Working;
                    session.turn_start.get_or_insert_with(Instant::now);
                }
                None
            }
            "Notification" => {
                let kind = data.get("notification_type").and_then(Value::as_str).unwrap_or("");
                let message = data.get("message").and_then(Value::as_str).unwrap_or("").to_string();
                // `notification_type` diz o tipo; sem ele, o texto (em inglês ou português).
                let lower = message.to_lowercase();
                let permission = kind == "permission_prompt" || lower.contains("permission") || lower.contains("permiss");
                if permission {
                    session.state = State::Permission;
                    session.message = message.clone();
                    alert_permission.then(|| {
                        alert(&sid, "Claude precisa de permissão", &body(&project, &message), "E72E", 0)
                    })
                } else if kind == "idle_prompt" || ["waiting", "esperando", "aguardando"].iter().any(|w| lower.contains(w)) {
                    session.state = State::Waiting;
                    session.turn_start = None;
                    alert_idle.then(|| alert(&sid, "Claude está esperando você", &body(&project, &message), "E8BD", 10000))
                } else if !message.is_empty() {
                    Some(alert(&sid, "Claude Code", &body(&project, &message), "E7E7", 6000))
                } else {
                    None
                }
            }
            "Stop" => {
                let took = session.turn_start.take().map(|t| t.elapsed());
                session.state = State::Idle;
                session.done_at = Some(Instant::now());
                let last = data.get("last_assistant_message").and_then(Value::as_str).unwrap_or("").trim().to_string();
                session.message = last.clone();
                let long_enough = took.is_none_or(|d| d >= min_turn);
                (alert_stop && long_enough).then(|| {
                    let title = match took {
                        Some(d) => format!("Claude terminou · {}", duration_label(d)),
                        None => "Claude terminou".into(),
                    };
                    let text = if last.is_empty() { "Pronto para a próxima.".to_string() } else { last.replace(['\n', '\r'], " ") };
                    alert(&sid, &title, &body(&project, &text), "E73E", 8000)
                })
            }
            _ => None,
        }
    }

    /// Tira sessões cujo processo acabou (ou que estão sem notícias há muito tempo).
    fn prune(&mut self) {
        self.processes = claude_processes();
        let alive = &self.processes;
        let (scans, scanned) = (&self.wsl, self.wsl_at);
        self.sessions.retain(|_, s| match (&s.wsl, s.pid) {
            // No WSL: só com uma leitura feita depois do último evento da sessão (senão uma
            // sessão nova sairia antes de o `ps` a ver).
            (Some((distro, pid)), _) => match scanned.filter(|t| *t > s.updated) {
                Some(_) => scans.iter().any(|x| x.distro.eq_ignore_ascii_case(distro) && x.claude.contains(pid)),
                None => true,
            },
            (None, Some(pid)) => alive.contains(&pid),
            (None, None) => s.updated.elapsed() < Duration::from_secs(6 * 3600),
        });
    }

    fn process_count(&self) -> usize {
        self.processes.len() + self.wsl.iter().map(|s| s.claude.len()).sum::<usize>()
    }

    fn wsl_hooked(&self) -> Vec<&str> {
        self.wsl.iter().filter(|s| s.hooked).map(|s| s.distro.as_str()).collect()
    }

    /// Lê as distros do WSL numa thread (só com a ilha à vista; no máximo a cada 10 s).
    fn request_wsl(&mut self, tx: &Sender<Event<Custom>>) {
        if self.wsl_busy || self.wsl_at.is_some_and(|t| t.elapsed() < WSL_EVERY) {
            return;
        }
        self.wsl_busy = true;
        self.wsl_started = Some(Instant::now());
        let tx = tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(Event::Custom(Custom::Wsl(wsl::scan_running())));
        });
    }

    /// Consulta o uso do plano numa thread (no máximo a cada 5 min; respeita o 429).
    fn request_usage(&mut self, tx: &Sender<Event<Custom>>) {
        let fresh = self.usage_at.is_some_and(|t| t.elapsed() < USAGE_EVERY);
        let waiting = self.usage_wait.is_some_and(|t| Instant::now() < t);
        // `ISLAND_CLAUDE_USAGE_OFFLINE=1`: testes; mostra só o último valor guardado.
        let offline = std::env::var_os("ISLAND_CLAUDE_USAGE_OFFLINE").is_some();
        if !self.cfg.show_usage || offline || self.usage_busy || fresh || waiting {
            return;
        }
        let home = std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default();
        let mut files = vec![home.join(".claude").join(".credentials.json")];
        // O do Windows primeiro; os das distros (já rodando) entram como alternativa.
        files.extend(self.wsl.iter().filter(|s| s.has_claude_dir).filter_map(|s| s.claude_file(".credentials.json")));
        self.usage_busy = true;
        let tx = tx.clone();
        std::thread::spawn(move || {
            let result = match usage::best_token(&files, now_ms()) {
                Some(token) => usage::fetch(&token),
                None => Err(usage::Error::Unauthorized),
            };
            let _ = tx.send(Event::Custom(Custom::Usage(result)));
        });
    }

    fn on_usage(&mut self, result: Result<usage::Usage, usage::Error>) -> Option<String> {
        self.usage_busy = false;
        self.usage_at = Some(Instant::now());
        match result {
            Ok(u) => {
                self.usage_wait = None;
                if let Some(path) = &self.usage_cache {
                    let saved = json!({ "week": u.week, "week_resets": u.week_resets, "session": u.session });
                    if let Some(dir) = path.parent() {
                        let _ = std::fs::create_dir_all(dir);
                    }
                    let _ = std::fs::write(path, saved.to_string());
                }
                self.usage = Some(u);
                None
            }
            Err(usage::Error::RateLimited(secs)) => {
                self.usage_wait = Some(Instant::now() + Duration::from_secs(secs));
                Some(format!("uso do plano: limite de consultas, de novo em {secs} s"))
            }
            Err(usage::Error::Unauthorized) => {
                // Sem token válido (vencido ou recusado): o Claude Code renova quando você
                // usa. Tenta de novo mais tarde; fica o último valor.
                self.usage_wait = Some(Instant::now() + Duration::from_secs(15 * 60));
                Some("uso do plano: sem token válido do Claude Code (fica o último valor)".into())
            }
            Err(usage::Error::Other(e)) => Some(format!("uso do plano: {e}")),
        }
    }

    fn load_usage_cache(&mut self) {
        let Some(path) = &self.usage_cache else { return };
        let Some(v) = std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) else { return };
        if let Some(week) = v.get("week").and_then(Value::as_f64) {
            self.usage = Some(usage::Usage {
                week: week as f32,
                week_resets: v.get("week_resets").and_then(Value::as_str).map(str::to_string),
                session: v.get("session").and_then(Value::as_f64).map(|x| x as f32),
            });
        }
    }

    fn working(&self) -> usize {
        self.sessions.values().filter(|s| s.state == State::Working).count()
    }

    /// Alguma sessão terminou há pouco e você ainda não abriu a ilha para ver.
    fn done_unseen(&self) -> bool {
        self.sessions.values().any(|s| {
            s.state == State::Idle
                && s.done_at.is_some_and(|t| t.elapsed() < DONE_FOR && self.seen_at.is_none_or(|seen| seen < t))
        })
    }

    fn attention(&self) -> usize {
        self.sessions.values().filter(|s| matches!(s.state, State::Permission | State::Waiting)).count()
    }

    fn view(&self) -> View {
        let (working, attention) = (self.working(), self.attention());
        let done = self.done_unseen();
        let compact = (self.cfg.show_compact && (working > 0 || attention > 0 || done)).then(|| {
            // Na compacta o próprio logo conta o estado (quem precisa de você vem primeiro):
            // piscando = esperando você; pontas em onda = trabalhando; verde = pronto.
            let logo = if attention > 0 {
                burst_blink(17.0, ORANGE)
            } else if working > 0 {
                burst(17.0, ORANGE, true)
            } else {
                burst(17.0, GREEN, false)
            };
            Compact { left: Vec::new(), right: vec![logo.key("spark")] }
        });
        let expanded = (!self.sessions.is_empty() || !self.processes.is_empty()).then(|| self.expanded());
        View {
            compact_shared: compact.clone(),
            compact,
            expanded,
            priority: 40,
            wants_visible: self.cfg.keep_visible && attention > 0,
            primary: false,
            ambient: false,
        }
    }

    fn expanded(&self) -> Node {
        let count = self.process_count();
        let mut head = vec![
            // Na expandida o logo do título fica parado: quem gira é a sessão que trabalha.
            // Chave própria: com a mesma da compacta, a ilha trataria os dois como um só
            // elemento e o da compacta herdaria este (parado, sempre laranja).
            burst(17.0, ORANGE, false).key("spark-title"),
            text("Claude Code", TextStyle::Label),
            spacer(),
            text_color(
                match count {
                    0 => "nenhum processo".to_string(),
                    1 => "1 processo".to_string(),
                    n => format!("{n} processos"),
                },
                TextStyle::Caption,
                "dim",
            ),
        ];
        if let Some(u) = self.usage.as_ref().filter(|_| self.cfg.show_usage) {
            // Uso semanal do plano: anel (cor pelo valor) e a porcentagem.
            head.push(gap(4.0));
            let pct = u.week.round().clamp(0.0, 999.0) as u32;
            let mut tip = format!("Uso semanal do plano: {pct}%");
            if let Some(reset) = u.week_resets.as_deref().and_then(usage::reset_label) {
                tip.push_str(&format!("\nReinicia {reset}"));
            }
            if let Some(session) = u.session {
                tip.push_str(&format!("\nSessão atual (5 h): {:.0}%", session));
            }
            head.push(
                node(NodeKind::Ring {
                    value: (u.week / 100.0).clamp(0.0, 1.0),
                    size: 24.0,
                    thickness: 2.5,
                    color: None,
                    // "100%" não cabe no miolo.
                    label: Some(if pct >= 100 { pct.to_string() } else { format!("{pct}%") }),
                    icon: None,
                    caption: None,
                })
                .key("claude-week")
                .tooltip(tip),
            );
        }
        let header = row_gap(8.0, head);
        let mut rows = vec![header];
        let mut sessions: Vec<&Session> = self.sessions.values().collect();
        // Quem precisa de você primeiro; depois os que trabalham; depois os mais recentes.
        sessions.sort_by_key(|s| {
            let rank = match s.state {
                State::Permission => 0,
                State::Waiting => 1,
                State::Working => 2,
                State::Idle => 3,
            };
            (rank, std::cmp::Reverse(s.updated))
        });
        for s in sessions.iter().take(4) {
            let indicator = match s.state {
                State::Working => spinner(14.0, Some(ORANGE)),
                State::Permission => dot(8.0, ORANGE, true),
                State::Waiting => dot(8.0, "#FBBF24", true),
                State::Idle => dot(8.0, "#34D399", false),
            };
            let mut children = vec![
                indicator,
                column(
                    1.0,
                    vec![text(s.project.clone(), TextStyle::Body), text_color(s.status(), TextStyle::Caption, "dim")],
                )
                .grow(1.0),
            ];
            if s.hwnd.is_some() {
                children.push(button("E8A7", 28.0, &format!("focus:{}", s.id)));
            }
            rows.push(row_gap(10.0, children).key(format!("s-{}", s.id)).action(format!("focus:{}", s.id)));
        }
        if self.sessions.is_empty() {
            rows.push(text_color(
                if self.installed {
                    "Nenhuma sessão com eventos ainda. Os avisos aparecem aqui."
                } else {
                    "Integração não instalada: Configurações › Plugins › Claude Code."
                },
                TextStyle::Caption,
                "dim",
            ));
        }
        column(8.0, rows)
    }

    fn commands(&self) -> Vec<Command> {
        let mut items: Vec<Command> = self
            .sessions
            .values()
            .filter(|s| s.hwnd.is_some())
            .map(|s| {
                Command::new(format!("focus:{}", s.id), format!("Ir para o Claude em {}", s.project))
                    .subtitle(s.status())
                    .icon("E8A7")
                    .keywords(&["claude", "terminal", "sessão"])
            })
            .collect();
        items.push(Command::new("test", "Claude Code: testar aviso").icon("E7E7").keywords(&["claude", "notificação"]));
        if self.installed {
            items.push(Command::new("uninstall", "Claude Code: remover integração").icon("E74D").confirm(true));
        } else {
            items.push(Command::new("install", "Claude Code: instalar integração (hooks)").icon("E710").keywords(&["claude", "hooks"]));
        }
        items
    }

    fn status(&self) -> String {
        let integration = if self.installed || !self.wsl_hooked().is_empty() { "Integração instalada" } else { "Integração não instalada" };
        let hooked = self.wsl_hooked();
        let wsl = if hooked.is_empty() { String::new() } else { format!(" (WSL: {})", hooked.join(", ")) };
        let week = self.usage.as_ref().filter(|_| self.cfg.show_usage).map(|u| format!(" · uso semanal {:.0}%", u.week)).unwrap_or_default();
        format!("{integration}{wsl} · {} processo(s) · {} sessão(ões){week}", self.process_count(), self.sessions.len())
    }

    /// Traz o terminal da sessão para a frente e seleciona a aba dela (numa thread: a busca
    /// das abas pode levar um instante).
    fn focus(&self, ctx: &Ctx, session: &str) {
        let Some(s) = self.sessions.get(session) else { return };
        let Some(raw) = s.hwnd else { return };
        unsafe {
            let hwnd = HWND(raw as *mut _);
            if !IsWindow(Some(hwnd)).as_bool() {
                return;
            }
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(hwnd);
        }
        let (console_pid, title, project, ctx) = (s.console_pid, s.title.clone(), s.project.clone(), ctx.clone());
        std::thread::spawn(move || {
            let note = tabs::select_session_tab(HWND(raw as *mut _), console_pid, title.as_deref());
            ctx.log(format!("ir para {project}: {note}"));
        });
    }
}

fn body(project: &str, message: &str) -> String {
    let message = message.trim();
    if message.is_empty() {
        project.to_string()
    } else {
        format!("{project} · {message}")
    }
}

fn alert(session: &str, title: &str, body: &str, glyph: &str, duration_ms: u32) -> Alert {
    Alert {
        id: format!("claude-{session}"),
        title: title.to_string(),
        body: ellipsize(body, 160),
        leading: Some(icon(glyph, 18.0, Some(ORANGE))),
        trailing: Some(spark(22.0)),
        duration_ms,
        action: Some(format!("focus:{session}")),
        accent: Some(ORANGE.into()),
    }
}

// --- Hooks no settings.json -------------------------------------------------------------------

/// Comando que o Claude Code roda (Git Bash ou cmd): barras normais e aspas só com espaços.
fn hook_command(host_exe: &str) -> String {
    let exe = host_exe.replace('\\', "/");
    if exe.contains(' ') {
        format!("\"{exe}\" {MARK}")
    } else {
        format!("{exe} {MARK}")
    }
}

/// Sobe de `$PPID` até o processo do `claude` (o primeiro argumento termina em `claude` ou o
/// segundo é o `cli.js` do pacote), para o caso de o hook rodar por um shell intermediário.
/// Não achou em 8 passos: fica o `$PPID`.
const WSL_FIND_CLAUDE: &str = r#"p=$PPID; i=0; while [ $i -lt 8 ] && [ "$p" -gt 1 ] && ! tr '\0' '\n' </proc/$p/cmdline 2>/dev/null | head -2 | grep -Eq '(^|/)claude$|claude-code/'; do p=$(sed 's/.*) //' /proc/$p/stat | cut -d' ' -f2); i=$((i+1)); done; [ "$p" -gt 1 ] || p=$PPID;"#;

/// Comando do hook dentro do WSL (roda no `sh`): o `.exe` da ilha pelo caminho do Linux, com o
/// PID do `claude` e a distro.
fn wsl_hook_command(exe: &str, distro: &str) -> String {
    let q = |s: &str| format!("'{}'", s.replace('\'', "'\\''"));
    format!("{WSL_FIND_CLAUDE} {} {MARK} --wsl-pid=$p --wsl-distro={}", q(exe), q(distro))
}

fn is_ours(hook: &Value) -> bool {
    hook.get("command").and_then(Value::as_str).is_some_and(|c| c.contains(MARK) && (c.contains("lintel") || c.contains("dynamic-island")))
}

fn read_settings(path: &Path) -> Result<Map<String, Value>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) if text.trim().is_empty() => Ok(Map::new()),
        Ok(text) => match serde_json::from_str::<Value>(&text) {
            Ok(Value::Object(map)) => Ok(map),
            Ok(_) => Err("O settings.json não é um objeto JSON.".into()),
            Err(e) => Err(format!("O settings.json tem um erro de JSON ({e}); nada foi alterado.")),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Map::new()),
        Err(e) => Err(format!("Não foi possível ler {}: {e}", path.display())),
    }
}

fn timestamp() -> String {
    let t = unsafe { GetLocalTime() };
    format!("{:04}{:02}{:02}-{:02}{:02}{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

/// Copia o arquivo atual para `settings.json.island-backup-<data>` antes de mudar.
fn backup(path: &Path) -> Result<Option<PathBuf>, String> {
    if !path.exists() {
        return Ok(None);
    }
    let name = format!("{}.island-backup-{}", path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default(), timestamp());
    let target = path.with_file_name(name);
    std::fs::copy(path, &target).map_err(|e| format!("Não foi possível fazer o backup: {e}"))?;
    Ok(Some(target))
}

fn write_settings(path: &Path, map: Map<String, Value>) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let text = serde_json::to_string_pretty(&Value::Object(map)).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("json.island-tmp");
    std::fs::write(&tmp, text + "\n").map_err(|e| format!("Não foi possível gravar: {e}"))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("Não foi possível gravar: {e}"))
}

/// Tira os hooks da ilha (e grupos/eventos que ficarem vazios). Retorna quantos tirou.
fn strip_ours(hooks: &mut Map<String, Value>) -> usize {
    let mut removed = 0;
    for (_, groups) in hooks.iter_mut() {
        let Some(groups) = groups.as_array_mut() else { continue };
        for group in groups.iter_mut() {
            if let Some(list) = group.get_mut("hooks").and_then(Value::as_array_mut) {
                let before = list.len();
                list.retain(|h| !is_ours(h));
                removed += before - list.len();
            }
        }
        groups.retain(|g| g.get("hooks").and_then(Value::as_array).is_none_or(|l| !l.is_empty()));
    }
    hooks.retain(|_, groups| groups.as_array().is_none_or(|g| !g.is_empty()));
    removed
}

/// Acrescenta (ou atualiza) os hooks da ilha, rodando `command`. O resto do arquivo fica igual.
fn install_hooks(map: &mut Map<String, Value>, command: &str) {
    let hooks = map.entry("hooks").or_insert_with(|| json!({}));
    if !hooks.is_object() {
        *hooks = json!({});
    }
    let hooks = hooks.as_object_mut().expect("objeto");
    strip_ours(hooks);
    for event in HOOK_EVENTS {
        let groups = hooks.entry(event.to_string()).or_insert_with(|| json!([]));
        if !groups.is_array() {
            *groups = json!([]);
        }
        groups.as_array_mut().expect("lista").push(json!({
            "hooks": [ { "type": "command", "command": command, "timeout": 5 } ]
        }));
    }
}

fn hooks_installed(path: &Path) -> bool {
    let Ok(map) = read_settings(path) else { return false };
    map.get("hooks")
        .and_then(Value::as_object)
        .is_some_and(|h| h.values().filter_map(Value::as_array).flatten().any(|g| {
            g.get("hooks").and_then(Value::as_array).is_some_and(|l| l.iter().any(is_ours))
        }))
}

fn install(cfg: &Settings, host_exe: &str) -> Result<String, String> {
    if host_exe.is_empty() {
        return Err("Caminho da ilha desconhecido.".into());
    }
    let mut map = read_settings(&cfg.settings_path)?;
    let saved = backup(&cfg.settings_path)?;
    install_hooks(&mut map, &hook_command(host_exe));
    write_settings(&cfg.settings_path, map)?;
    Ok(match saved {
        Some(b) => format!("Backup em {}", b.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()),
        None => format!("Criado {}", cfg.settings_path.display()),
    })
}

fn uninstall(cfg: &Settings) -> Result<usize, String> {
    uninstall_at(&cfg.settings_path)
}

fn uninstall_at(path: &Path) -> Result<usize, String> {
    let mut map = read_settings(path)?;
    let Some(hooks) = map.get_mut("hooks").and_then(Value::as_object_mut) else { return Ok(0) };
    let removed = strip_ours(hooks);
    if removed == 0 {
        return Ok(0);
    }
    if hooks.is_empty() {
        map.remove("hooks");
    }
    backup(path)?;
    write_settings(path, map)?;
    Ok(removed)
}

/// `settings.json` do Claude Code em cada distro que tem `~/.claude` (pode acordar distros
/// paradas: só ao instalar/remover).
fn wsl_settings() -> Vec<(String, PathBuf)> {
    wsl::installed()
        .into_iter()
        .filter_map(|d| {
            let (home, has_claude) = wsl::home(&d)?;
            has_claude.then(|| {
                let path = wsl::unc(&d, &format!("{}/.claude/settings.json", home.trim_end_matches('/')));
                (d, path)
            })
        })
        .collect()
}

/// Instala nas distros do WSL. Devolve as distros instaladas e os erros.
fn install_wsl(host_exe: &str) -> (Vec<String>, Vec<String>) {
    let (mut done, mut errors) = (Vec::new(), Vec::new());
    for (distro, path) in wsl_settings() {
        let result = (|| {
            let exe = wsl::linux_path(&distro, host_exe).ok_or("não achei a ilha vista do WSL (interop desligado?)")?;
            let mut map = read_settings(&path)?;
            backup(&path)?;
            install_hooks(&mut map, &wsl_hook_command(&exe, &distro));
            write_settings(&path, map)
        })();
        match result {
            Ok(()) => done.push(distro),
            Err(e) => errors.push(format!("{distro}: {e}")),
        }
    }
    (done, errors)
}

fn uninstall_wsl() -> (usize, Vec<String>) {
    let (mut removed, mut errors) = (0, Vec::new());
    for (distro, path) in wsl_settings() {
        match uninstall_at(&path) {
            Ok(n) => removed += n,
            Err(e) => errors.push(format!("{distro}: {e}")),
        }
    }
    (removed, errors)
}

// --- Laço principal ---------------------------------------------------------------------------

fn info_alert(title: &str, body: &str, ok: bool) -> Alert {
    Alert {
        id: "claude-setup".into(),
        title: title.into(),
        body: body.into(),
        leading: Some(icon(if ok { "E73E" } else { "E783" }, 18.0, Some(if ok { "#34D399" } else { "#F87171" }))),
        trailing: Some(spark(22.0)),
        duration_ms: 6000,
        action: None,
        accent: Some(ORANGE.into()),
    }
}

/// `island-claude.exe --uninstall-hooks [<settings_path>]`: tira os hooks do Lintel do
/// Windows e das distros do WSL, sem precisar do Lintel rodando (desinstaladores). Sai com 0
/// mesmo se algo falhar: a desinstalação continua de qualquer jeito.
fn uninstall_hooks_cli(args: &[String]) {
    let custom = args.iter().skip_while(|a| *a != "--uninstall-hooks").nth(1).cloned().unwrap_or_default();
    let cfg = Settings::from(&serde_json::json!({ "settings_path": custom }));
    match uninstall(&cfg) {
        Ok(n) => println!("Windows: {n} hook(s) removido(s)"),
        Err(e) => println!("Windows: {e}"),
    }
    let (removed, errors) = uninstall_wsl();
    println!("WSL: {removed} hook(s) removido(s)");
    for e in errors {
        println!("WSL: {e}");
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--uninstall-hooks") {
        uninstall_hooks_cli(&args);
        return;
    }
    run::<Custom>(|ctx: Ctx, rx, tx| {
        let mut app = App::default();
        let publish = |ctx: &Ctx, app: &App| {
            ctx.view(app.view());
            ctx.commands(app.commands());
            ctx.status(app.status());
        };
        let mut visible = false;
        let mut expanded = false;
        let mut next_poll = Instant::now();
        loop {
            // Com sessões trabalhando, atualiza o tempo decorrido; senão, verifica os
            // processos de vez em quando.
            let period = if visible && app.working() > 0 {
                Duration::from_secs(1)
            } else if visible {
                Duration::from_secs(3)
            } else {
                Duration::from_secs(15)
            };
            let timeout = next_poll.saturating_duration_since(Instant::now());
            let event = match rx.recv_timeout(timeout) {
                Ok(e) => Some(e),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
                Err(_) => break,
            };
            match event {
                Some(Event::Host(HostMsg::Init { settings, host_exe, data_dir, .. })) => {
                    app.cfg = Settings::from(&settings);
                    app.host_exe = host_exe;
                    app.usage_cache = Some(PathBuf::from(data_dir).join("cache").join("claude-usage.json"));
                    app.load_usage_cache();
                    app.installed = hooks_installed(&app.cfg.settings_path);
                    app.prune();
                    publish(&ctx, &app);
                }
                Some(Event::Host(HostMsg::Settings { settings })) => {
                    app.cfg = Settings::from(&settings);
                    app.installed = hooks_installed(&app.cfg.settings_path);
                    publish(&ctx, &app);
                }
                Some(Event::Host(HostMsg::Island { state })) => {
                    let was = visible;
                    visible = state != IslandState::Hidden;
                    expanded = state == IslandState::Expanded;
                    // Expandiu: você viu as sessões, o "pronto" verde sai da compacta.
                    if state == IslandState::Expanded {
                        app.seen_at = Some(Instant::now());
                        publish(&ctx, &app);
                    }
                    if visible && !was {
                        app.prune();
                        app.request_wsl(&tx);
                        app.request_usage(&tx);
                        publish(&ctx, &app);
                    }
                }
                Some(Event::Host(HostMsg::External { data })) => {
                    // Saiu de "pedindo permissão"/"esperando você" (aprovou, respondeu,
                    // terminou, fechou): o aviso pendente sai da ilha antes de qualquer outro.
                    let sid = data.get("session_id").and_then(Value::as_str).unwrap_or("").to_string();
                    let before = app.sessions.get(&sid).map(|s| s.state);
                    let alert = app.on_hook(&data);
                    // Terminou com a ilha aberta: você já está vendo, não fica verde depois.
                    if expanded {
                        app.seen_at = Some(Instant::now());
                    }
                    let after = app.sessions.get(&sid).map(|s| s.state);
                    let was_waiting = matches!(before, Some(State::Permission | State::Waiting));
                    // (Com um aviso novo da mesma sessão, a ilha troca um pelo outro no lugar.)
                    if was_waiting && after != before && alert.is_none() {
                        ctx.dismiss(&format!("claude-{sid}"));
                    }
                    if let Some(a) = alert {
                        if app.cfg.sound {
                            unsafe {
                                let _ = MessageBeep(MB_ICONASTERISK);
                            }
                        }
                        ctx.alert(a);
                    }
                    publish(&ctx, &app);
                }
                Some(Event::Host(HostMsg::Action { id, .. })) => {
                    if let Some(session) = id.strip_prefix("focus:") {
                        app.focus(&ctx, session);
                        ctx.dismiss(&format!("claude-{session}"));
                    } else {
                        match id.as_str() {
                            "install" => {
                                let windows = install(&app.cfg, &app.host_exe);
                                let (distros, wsl_errors) = install_wsl(&app.host_exe);
                                let mut notes = Vec::new();
                                match &windows {
                                    Ok(note) => notes.push(format!("Windows ({note})")),
                                    Err(e) => notes.push(format!("Windows: {e}")),
                                }
                                if !distros.is_empty() {
                                    notes.push(format!("WSL: {}", distros.join(", ")));
                                }
                                notes.extend(wsl_errors.iter().map(|e| format!("WSL {e}")));
                                let ok = windows.is_ok() || !distros.is_empty();
                                let title = if ok { "Integração com o Claude Code instalada" } else { "Não foi possível instalar" };
                                ctx.alert(info_alert(title, &notes.join(" · "), ok && wsl_errors.is_empty()));
                                app.wsl_at = None;
                                app.request_wsl(&tx);
                            }
                            "uninstall" => {
                                let windows = uninstall(&app.cfg);
                                let (wsl_removed, wsl_errors) = uninstall_wsl();
                                let removed = windows.as_ref().copied().unwrap_or(0) + wsl_removed;
                                let mut errors: Vec<String> = windows.err().into_iter().collect();
                                errors.extend(wsl_errors);
                                if !errors.is_empty() {
                                    ctx.alert(info_alert("Não foi possível remover tudo", &errors.join(" · "), false));
                                } else if removed == 0 {
                                    ctx.alert(info_alert("Nada para remover", "Os hooks da ilha não estavam instalados.", true));
                                } else {
                                    ctx.alert(info_alert("Integração removida", &format!("{removed} hook(s) da ilha removidos (backup feito)."), true));
                                }
                                app.wsl_at = None;
                                app.request_wsl(&tx);
                            }
                            "test" => ctx.alert(Alert {
                                action: None,
                                ..alert("test", "Claude terminou · 42 s", "meu-projeto · Pronto! Os testes passaram e o PR está aberto.", "E73E", 6000)
                            }),
                            _ => {}
                        }
                        app.installed = hooks_installed(&app.cfg.settings_path);
                    }
                    publish(&ctx, &app);
                }
                Some(Event::Custom(Custom::Wsl(scans))) => {
                    app.wsl_busy = false;
                    app.wsl = scans;
                    app.wsl_at = app.wsl_started.take();
                    app.prune();
                    publish(&ctx, &app);
                }
                Some(Event::Custom(Custom::Usage(result))) => {
                    if let Some(note) = app.on_usage(result) {
                        ctx.log(note);
                    }
                    publish(&ctx, &app);
                }
                Some(Event::Host(HostMsg::Shutdown)) => break,
                Some(_) => {}
                None => {
                    app.prune();
                    if visible {
                        app.request_wsl(&tx);
                        app.request_usage(&tx);
                    }
                    publish(&ctx, &app);
                    next_poll = Instant::now() + period;
                    continue;
                }
            }
            if next_poll <= Instant::now() {
                next_poll = Instant::now() + period;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXE: &str = r"C:\Users\x\dev\lintel.exe";

    #[test]
    fn install_replaces_hooks_from_the_old_name() {
        let mut map: Map<String, Value> = serde_json::from_str(
            r#"{ "hooks": { "Stop": [ { "hooks": [ { "type": "command", "command": "C:/x/dynamic-island.exe --send claude" } ] } ] } }"#,
        )
        .unwrap();
        install_hooks(&mut map, &hook_command(EXE));
        let stop = map["hooks"]["Stop"].as_array().unwrap();
        assert_eq!(stop.len(), 1);
        assert_eq!(stop[0]["hooks"][0]["command"], "C:/Users/x/dev/lintel.exe --send claude");
    }

    #[test]
    fn install_keeps_other_hooks_and_keys() {
        let mut map: Map<String, Value> = serde_json::from_str(
            r#"{ "model": "opus", "hooks": { "Stop": [ { "hooks": [ { "type": "command", "command": "echo hi" } ] } ] }, "theme": "dark" }"#,
        )
        .unwrap();
        install_hooks(&mut map, &hook_command(EXE));
        install_hooks(&mut map, &hook_command(EXE)); // de novo: não duplica
        let keys: Vec<&String> = map.keys().collect();
        assert_eq!(keys, ["model", "hooks", "theme"]);
        let stop = map["hooks"]["Stop"].as_array().unwrap();
        assert_eq!(stop.len(), 2);
        assert_eq!(stop[0]["hooks"][0]["command"], "echo hi");
        assert_eq!(stop[1]["hooks"][0]["command"], "C:/Users/x/dev/lintel.exe --send claude");
        for event in HOOK_EVENTS {
            assert_eq!(map["hooks"][*event].as_array().unwrap().iter().filter(|g| is_ours(&g["hooks"][0])).count(), 1);
        }
        // Remover tira só os da ilha.
        let removed = strip_ours(map["hooks"].as_object_mut().unwrap());
        assert_eq!(removed, HOOK_EVENTS.len());
        assert_eq!(map["hooks"].as_object().unwrap().len(), 1);
        assert_eq!(map["hooks"]["Stop"][0]["hooks"][0]["command"], "echo hi");
    }

    #[test]
    fn sessoes_do_wsl() {
        let mut app = App::default();
        let hook = json!({ "session_id": "w1", "cwd": "/home/me/api", "hook_event_name": "UserPromptSubmit", "_wsl_distro": "Ubuntu", "_wsl_pid": 4321 });
        app.on_hook(&hook);
        assert_eq!(app.sessions["w1"].project, "api");
        assert_eq!(app.sessions["w1"].wsl, Some(("Ubuntu".into(), 4321)));
        // Leitura antiga (antes do evento): não decide nada.
        app.wsl_at = Some(Instant::now() - Duration::from_secs(60));
        app.prune();
        assert!(app.sessions.contains_key("w1"));
        // Leitura nova com o processo vivo: fica; sem ele: sai.
        app.wsl = vec![wsl::Scan { distro: "Ubuntu".into(), claude: vec![4321], ..Default::default() }];
        app.wsl_at = Some(Instant::now() + Duration::from_millis(1));
        app.prune();
        assert!(app.sessions.contains_key("w1"));
        assert_eq!(app.process_count(), app.processes.len() + 1);
        app.wsl[0].claude.clear();
        app.prune();
        assert!(app.sessions.is_empty());
        // Hook do WSL: aspas para o sh e a marca da ilha.
        let cmd = wsl_hook_command("/mnt/c/Users/x/lintel.exe", "Ubuntu");
        assert!(cmd.ends_with("'/mnt/c/Users/x/lintel.exe' --send claude --wsl-pid=$p --wsl-distro='Ubuntu'"));
        assert!(is_ours(&json!({ "command": cmd })));
    }

    #[test]
    fn quotes_paths_with_spaces() {
        assert_eq!(hook_command(r"C:\Program Files\Lintel\lintel.exe"), "\"C:/Program Files/Lintel/lintel.exe\" --send claude");
    }

    #[test]
    fn hook_flow() {
        let mut app = App { cfg: Settings::from(&json!({ "min_turn_s": 0 })), installed: true, ..Default::default() };
        let base = json!({ "session_id": "s1", "cwd": "C:\\proj\\meu-app" });
        let with = |event: &str, extra: Value| {
            let mut v = base.clone();
            v["hook_event_name"] = json!(event);
            if let Value::Object(m) = extra {
                for (k, x) in m {
                    v[k] = x;
                }
            }
            v
        };
        assert!(app.on_hook(&with("UserPromptSubmit", json!({}))).is_none());
        assert_eq!(app.working(), 1);
        let a = app.on_hook(&with("Notification", json!({ "notification_type": "permission_prompt", "message": "Claude needs your permission to use Bash" }))).unwrap();
        assert_eq!(a.title, "Claude precisa de permissão");
        assert!(a.body.starts_with("meu-app · "));
        assert_eq!(app.attention(), 1);
        // Outra ferramenta (em paralelo, do agente ou de um subagente): o pedido continua aberto.
        app.on_hook(&with("PostToolUse", json!({ "tool_name": "Read" })));
        assert_eq!(app.attention(), 1);
        app.on_hook(&with("PostToolUse", json!({ "tool_name": "Grep", "agent_id": "sub-1" })));
        assert_eq!(app.attention(), 1);
        // A ferramenta pedida rodou (aqui num subagente): voltou a trabalhar.
        app.on_hook(&with("PostToolUse", json!({ "tool_name": "Bash", "agent_id": "sub-1" })));
        assert_eq!(app.attention(), 0);
        assert_eq!(app.working(), 1);
        let done = app.on_hook(&with("Stop", json!({ "last_assistant_message": "Tudo pronto." }))).unwrap();
        assert!(done.title.starts_with("Claude terminou"));
        assert!(done.body.contains("Tudo pronto."));
        assert_eq!(app.working(), 0);
        // Terminou e você não viu: logo verde na compacta, até expandir a ilha.
        assert!(app.done_unseen());
        assert!(app.view().compact.is_some());
        app.seen_at = Some(Instant::now());
        assert!(!app.done_unseen());
        // Novo pedido limpa o "pronto"; terminar de novo volta a avisar.
        app.on_hook(&with("UserPromptSubmit", json!({})));
        app.on_hook(&with("Stop", json!({})));
        assert!(app.done_unseen());
        app.on_hook(&with("SessionEnd", json!({})));
        assert!(app.sessions.is_empty());
    }
}
