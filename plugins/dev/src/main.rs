//! Plugin "Desenvolvimento": acompanha o projeto em foco (VS Code, Cursor, Zed ou Explorer;
//! Windows e WSL) e mostra na ilha as techs, o estado do git e as portas/processos dele.
//!
//! - **Compacta (esquerda, só sem mídia):** logos das techs, branch e contadores
//!   (↑ahead ↓behind +staged ~modificados ?novos). A view é `ambient`: cede a esquerda para
//!   a música e não tira os outros plugins do conjunto "sozinho".
//! - **Expandida:** projeto, git (mudanças, commits sem push, stash), botões para abrir no
//!   editor/Explorer/Terminal/remoto e os serviços do projeto com encerrar (dois cliques).
//! - **Paleta:** "Portas e processos", com todas as portas em escuta e os processos de dev.
//!
//! `ISLAND_DEV_FOCUS=<pasta>` fixa o projeto (testes, sem depender do foco).

#![windows_subsystem = "windows"]

mod apps;
mod focus;
mod git;
mod icons;
mod paths;
mod ports;
mod resolve;
mod shell;
mod tech;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use island_sdk::ui::*;
use island_sdk::{run, setting, Alert, Align, Command, Compact, Ctx, Event, HostMsg, IslandState, Node, NodeKind, TextStyle, Value, View};

use apps::App;
use focus::FocusConfig;
use git::GitInfo;
use paths::{locate, Location};
use ports::{Host, Service, Table};
use resolve::{Project, Resolver, Source};
use tech::Tech;

const ORANGE: &str = "#F0883E";
const GREEN: &str = "#30D158";
const YELLOW: &str = "#FFD60A";
const RED: &str = "#FF453A";
const BLUE: &str = "#64D2FF";
const GRAY: &str = "#8E8E93";
const DIM: &str = "dim";

/// Atualizações com a ilha à vista (git e portas) e com a paleta aberta (portas).
const VISIBLE_EVERY: Duration = Duration::from_secs(5);
const PALETTE_EVERY: Duration = Duration::from_secs(2);
/// Tempo para o segundo clique confirmar "encerrar" na ilha.
const ARM_FOR: Duration = Duration::from_secs(3);

// --- Configurações ----------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct Settings {
    sources: Vec<String>,
    keep_on_terminal: bool,
    show_compact: bool,
    compact: Vec<String>,
    roots: Vec<String>,
    fetch_minutes: u64,
    show_system: bool,
}

impl Settings {
    fn from(v: &Value) -> Self {
        let all = |k: &str, d: &[&str]| -> Vec<String> {
            v.get(k)
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
                .unwrap_or_else(|| d.iter().map(|s| s.to_string()).collect())
        };
        let roots = v
            .get("roots")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|r| r.get("path").and_then(Value::as_str).or_else(|| r.as_str()))
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        Settings {
            sources: all("sources", &["vscode", "cursor", "zed", "explorer"]),
            keep_on_terminal: setting(v, "keep_on_terminal", true),
            show_compact: setting(v, "show_compact", true),
            compact: all("compact", &["techs", "branch", "changes"]),
            roots,
            fetch_minutes: setting::<f64>(v, "fetch_minutes", 0.0).max(0.0) as u64,
            show_system: setting(v, "show_system", false),
        }
    }

    fn focus(&self) -> FocusConfig {
        let on = |s: &str| self.sources.iter().any(|x| x == s);
        FocusConfig {
            vscode: on("vscode"),
            cursor: on("cursor"),
            zed: on("zed"),
            explorer: on("explorer"),
            keep_on_terminal: self.keep_on_terminal,
            roots: self.roots.clone(),
        }
    }

    fn compact_has(&self, item: &str) -> bool {
        self.compact.iter().any(|x| x == item)
    }
}

// --- Eventos ----------------------------------------------------------------------------------

enum Custom {
    Focus(Option<Project>),
    Scanned { key: String, techs: Option<Vec<Tech>>, git: Result<Option<GitInfo>, String> },
    Ports { windows: Table, wsl: Vec<(String, Table)> },
    Fetched { key: String, manual: bool, result: Result<(), String> },
    Killed { result: Result<usize, String>, label: String, ports: Vec<u16> },
    Disarm(String),
}

type Tx = Sender<Event<Custom>>;

// --- Interface (puro) -------------------------------------------------------------------------

fn short_text(s: &str, style: TextStyle, color: Option<&str>, max: f32) -> Node {
    node(NodeKind::Text {
        text: s.to_string(),
        style,
        color: color.map(str::to_string),
        max_width: Some(max),
        lines: Some(1),
        align: Align::Start,
    })
}

/// Ícone de branch do git, em SVG.
fn branch_svg(color: &str) -> String {
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 24 24\"><g fill=\"none\" stroke=\"{color}\" stroke-width=\"2.4\" stroke-linecap=\"round\"><circle cx=\"6\" cy=\"5\" r=\"2.6\"/><circle cx=\"6\" cy=\"19\" r=\"2.6\"/><circle cx=\"18\" cy=\"6.5\" r=\"2.6\"/><path d=\"M6 7.6v8.8M18 9.1c0 5.4-8.6 3.8-11.2 7.6\"/></g></svg>"
    )
}

/// Contadores do git (↑ ↓ ! + ~ − ?).
fn counters(g: &GitInfo, style: TextStyle, with_stash: bool) -> Vec<Node> {
    let mut v = Vec::new();
    let mut push = |n: u32, prefix: &str, color: &str| {
        if n > 0 {
            v.push(text_color(format!("{prefix}{n}"), style, color));
        }
    };
    push(g.ahead, "↑", BLUE);
    push(g.behind, "↓", BLUE);
    push(g.conflicts, "!", RED);
    push(g.staged, "+", GREEN);
    push(g.modified, "~", YELLOW);
    push(g.deleted, "−", RED);
    push(g.untracked, "?", GRAY);
    if with_stash && g.stash > 0 {
        v.push(text_color(format!("stash {}", g.stash), style, GRAY));
    }
    v
}

fn service_id(s: &Service) -> String {
    format!("{}:{}:{}", s.root, s.pid, s.host.code())
}

fn parse_service_id(id: &str) -> Option<(u32, u32, Host)> {
    let mut it = id.splitn(3, ':');
    let root = it.next()?.parse().ok()?;
    let pid = it.next()?.parse().ok()?;
    let host = Host::parse(it.next()?)?;
    Some((root, pid, host))
}

fn ports_text(ports: &[u16]) -> String {
    if ports.is_empty() {
        "sem porta".into()
    } else {
        ports.iter().map(|p| format!(":{p}")).collect::<Vec<_>>().join(" ")
    }
}

fn now_secs() -> i64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// Um commit numa linha; `unpushed` > 0 põe "N sem push" na frente (o mais recente deles).
fn commit_row(c: &git::Commit, unpushed: u32) -> Node {
    let mut r = Vec::new();
    if unpushed > 0 {
        r.push(text_color(format!("{unpushed} sem push"), TextStyle::Caption, BLUE));
    }
    r.push(text_color(c.hash.clone(), TextStyle::Mono, DIM));
    r.push(short_text(&c.subject, TextStyle::Caption, None, 300.0).grow(1.0));
    r.push(text_color(git::ago(c.time, now_secs()), TextStyle::Caption, DIM));
    row_gap(8.0, r)
}

/// Serviços do projeto mostrados na expandida (o resto fica na paleta). A expandida tem
/// altura limitada e o dev vem depois da música: a seção precisa ser curta.
const MAX_SERVICES: usize = 3;

fn alert(id: &str, title: String, body: String, color: &str, glyph: &str) -> Alert {
    Alert {
        id: id.into(),
        title,
        body,
        leading: Some(icon(glyph, 18.0, Some(color))),
        trailing: None,
        duration_ms: 3500,
        action: None,
        accent: Some(color.into()),
    }
}

// --- Plugin -----------------------------------------------------------------------------------

struct Dev {
    ctx: Ctx,
    tx: Tx,
    cfg: Settings,
    apps: Vec<App>,
    project: Option<Project>,
    /// Projeto novo esperando a primeira leitura (techs + git).
    pending: Option<Project>,
    techs: Vec<Tech>,
    git: Option<GitInfo>,
    git_error: Option<String>,
    windows: Table,
    wsl: Vec<(String, Table)>,
    scanner: Arc<Mutex<ports::Scanner>>,
    island: IslandState,
    palette: bool,
    armed: Option<String>,
    scan_busy: bool,
    scan_again: bool,
    ports_busy: bool,
    ports_again: bool,
    fetch_busy: bool,
    next_git: Option<Instant>,
    next_ports: Option<Instant>,
    next_fetch: Option<Instant>,
    last_view: Option<View>,
    last_commands: Option<Vec<Command>>,
    last_status: String,
    focus_cfg: Arc<Mutex<FocusConfig>>,
    focus_thread: u32,
}

impl Dev {
    fn new(ctx: Ctx, tx: Tx) -> Self {
        let cfg = Settings::from(&Value::Null);
        Dev {
            ctx,
            tx,
            focus_cfg: Arc::new(Mutex::new(cfg.focus())),
            cfg,
            apps: [App::VsCode, App::Cursor, App::Zed, App::Explorer, App::Terminal]
                .into_iter()
                .filter(|a| apps::app_exe(*a).is_some())
                .collect(),
            project: None,
            pending: None,
            techs: Vec::new(),
            git: None,
            git_error: None,
            windows: Table::default(),
            wsl: Vec::new(),
            scanner: Arc::new(Mutex::new(ports::Scanner::default())),
            island: IslandState::Hidden,
            palette: false,
            armed: None,
            scan_busy: false,
            scan_again: false,
            ports_busy: false,
            ports_again: false,
            fetch_busy: false,
            next_git: None,
            next_ports: None,
            next_fetch: None,
            last_view: None,
            last_commands: None,
            last_status: String::new(),
            focus_thread: 0,
        }
    }

    fn visible(&self) -> bool {
        self.island != IslandState::Hidden
    }

    fn target(&self) -> Option<&Project> {
        self.pending.as_ref().or(self.project.as_ref())
    }

    // --- Projeto ------------------------------------------------------------------------------

    fn set_project(&mut self, p: Option<Project>) {
        match p {
            None => {
                if self.project.is_none() && self.pending.is_none() {
                    return;
                }
                self.ctx.log("sem projeto em foco");
                self.project = None;
                self.pending = None;
                self.techs.clear();
                self.git = None;
                self.git_error = None;
                self.armed = None;
                self.next_fetch = None;
                self.publish();
            }
            Some(p) => {
                if self.project.as_ref().is_some_and(|c| c.root == p.root) {
                    self.pending = None;
                    return;
                }
                self.ctx.log(format!("projeto em foco: {} ({}) em {}", p.name, p.source.label(), p.root.windows_path()));
                self.pending = Some(p);
                self.request_scan(true);
                self.request_ports();
                if self.cfg.fetch_minutes > 0 {
                    self.next_fetch = Some(Instant::now() + Duration::from_secs(self.cfg.fetch_minutes * 60));
                }
            }
        }
    }

    fn request_scan(&mut self, with_techs: bool) {
        let Some(p) = self.target().cloned() else { return };
        if self.scan_busy {
            self.scan_again = true;
            return;
        }
        self.scan_busy = true;
        let with_techs = with_techs || self.pending.is_some();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let techs = with_techs.then(|| tech::detect(Path::new(&p.root.windows_path())));
            let git = git::read(&p.root);
            let _ = tx.send(Event::Custom(Custom::Scanned { key: p.root.key(), techs, git }));
        });
    }

    fn request_ports(&mut self) {
        if self.ports_busy {
            self.ports_again = true;
            return;
        }
        self.ports_busy = true;
        let all = self.palette;
        let distro = self.target().and_then(|p| p.root.distro().map(str::to_string));
        let (tx, scanner) = (self.tx.clone(), self.scanner.clone());
        std::thread::spawn(move || {
            let windows = scanner.lock().map(|mut s| s.windows()).unwrap_or_default();
            let mut wsl = Vec::new();
            if all || distro.is_some() {
                for d in shell::running_distros() {
                    let wanted = all || distro.as_deref().is_some_and(|x| x.eq_ignore_ascii_case(&d));
                    if wanted {
                        if let Some(t) = ports::wsl(&d) {
                            wsl.push((d, t));
                        }
                    }
                }
            }
            let _ = tx.send(Event::Custom(Custom::Ports { windows, wsl }));
        });
    }

    fn request_fetch(&mut self, manual: bool) {
        let Some(p) = self.project.clone() else { return };
        if self.fetch_busy || self.git.is_none() {
            return;
        }
        self.fetch_busy = true;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let result = git::fetch(&p.root);
            let _ = tx.send(Event::Custom(Custom::Fetched { key: p.root.key(), manual, result }));
        });
    }

    // --- Serviços -----------------------------------------------------------------------------

    fn table(&self, host: &Host) -> Option<&Table> {
        match host {
            Host::Windows => Some(&self.windows),
            Host::Wsl(d) => self.wsl.iter().find(|(x, _)| x.eq_ignore_ascii_case(d)).map(|(_, t)| t),
        }
    }

    fn project_host(&self, p: &Project) -> Host {
        match p.root.distro() {
            Some(d) => Host::Wsl(self.wsl.iter().find(|(x, _)| x.eq_ignore_ascii_case(d)).map_or(d.to_string(), |(x, _)| x.clone())),
            None => Host::Windows,
        }
    }

    fn project_services(&self) -> Vec<Service> {
        let Some(p) = &self.project else { return Vec::new() };
        let host = self.project_host(p);
        match self.table(&host) {
            Some(t) => ports::services(t, &host, Some(&p.root)),
            None => Vec::new(),
        }
    }

    fn all_services(&self) -> Vec<Service> {
        let mut list = ports::services(&self.windows, &Host::Windows, None);
        let wsl_ports: HashSet<u16> = self.wsl.iter().flat_map(|(_, t)| t.listeners.iter().map(|l| l.port)).collect();
        // O wslrelay só repassa as portas do WSL: fica a linha de dentro da distro.
        list.retain(|s| !(s.exe == "wslrelay" && s.ports.iter().all(|p| wsl_ports.contains(p))));
        for (d, t) in &self.wsl {
            list.extend(ports::services(t, &Host::Wsl(d.clone()), None));
        }
        if !self.cfg.show_system {
            list.retain(|s| !s.system);
        }
        list
    }

    fn find_service(&self, root: u32, pid: u32, host: &Host) -> Option<Service> {
        self.all_services().into_iter().find(|s| s.root == root && s.pid == pid && &s.host == host)
    }

    // --- Saída --------------------------------------------------------------------------------

    fn editor(&self) -> Option<App> {
        let preferred = match self.project.as_ref().map(|p| p.source) {
            Some(Source::VsCode) => Some(App::VsCode),
            Some(Source::Cursor) => Some(App::Cursor),
            Some(Source::Zed) => Some(App::Zed),
            _ => None,
        };
        preferred
            .filter(|a| self.apps.contains(a))
            .or_else(|| [App::VsCode, App::Cursor, App::Zed].into_iter().find(|a| self.apps.contains(a)))
    }

    fn compact(&self, p: &Project) -> Vec<Node> {
        let mut left = Vec::new();
        if self.cfg.compact_has("techs") && !self.techs.is_empty() {
            let logos = self.techs.iter().take(3).map(|t| svg(t.svg(None), 15.0, 15.0).key(format!("dev-tech-{}", t.id))).collect();
            left.push(row_gap(5.0, logos));
        }
        if self.cfg.compact_has("branch") {
            match &self.git {
                Some(g) => left.push(row_gap(
                    4.0,
                    vec![svg(branch_svg(ORANGE), 13.0, 13.0), short_text(&g.branch, TextStyle::Label, None, 160.0)],
                )),
                None => left.push(short_text(&p.name, TextStyle::Label, Some(DIM), 140.0)),
            }
        }
        if self.cfg.compact_has("changes") {
            if let Some(g) = &self.git {
                let c = counters(g, TextStyle::Label, false);
                if !c.is_empty() {
                    left.push(row_gap(5.0, c));
                }
            }
        }
        left
    }

    fn service_row(&self, s: &Service) -> Node {
        let mut r = vec![
            dot(7.0, if s.ports.is_empty() { GRAY } else { GREEN }, false),
            short_text(&ports_text(&s.ports), TextStyle::Label, None, 130.0),
            short_text(&s.label, TextStyle::Body, None, 220.0).grow(1.0),
            text_color(format!("PID {}", s.pid), TextStyle::Caption, DIM),
        ];
        if let Some(port) = s.ports.first() {
            r.push(button("E774", 26.0, &format!("browse:{port}")));
        }
        if !s.protected {
            let id = service_id(s);
            if self.armed.as_deref() == Some(id.as_str()) {
                let mut b = text_button("Encerrar?", None, &format!("btnkill:{id}"));
                if let NodeKind::Button { color, size, .. } = &mut b.kind {
                    *color = Some(RED.into());
                    *size = 26.0;
                }
                r.push(b);
            } else {
                r.push(button("E711", 26.0, &format!("btnkill:{id}")));
            }
        }
        row_gap(8.0, r).key(format!("svc-{}-{}", s.host.code(), s.pid))
    }

    fn expanded(&self, p: &Project, services: &[Service]) -> Node {
        let mut rows = Vec::new();
        // 1. Projeto.
        let mut head = Vec::new();
        if !self.techs.is_empty() {
            let logos = self.techs.iter().take(4).map(|t| svg(t.svg(None), 18.0, 18.0).key(format!("dev-tech-{}", t.id))).collect();
            head.push(row_gap(5.0, logos));
        }
        head.push(
            column(
                0.0,
                vec![
                    short_text(&p.name, TextStyle::Title, None, 230.0),
                    short_text(&p.root.display(), TextStyle::Caption, Some(DIM), 250.0),
                ],
            )
            .grow(1.0),
        );
        if let Some(ed) = self.editor() {
            head.push(button(ed.glyph(), 28.0, &format!("open:{}", ed.key())));
        }
        head.push(button(App::Explorer.glyph(), 28.0, "open:explorer"));
        if self.apps.contains(&App::Terminal) {
            head.push(button(App::Terminal.glyph(), 28.0, "open:terminal"));
        }
        if let Some(url) = self.git.as_ref().and_then(|g| g.remote.as_deref()).and_then(git::web_url) {
            if let Some(logo) = Tech::by_id(git::remote_kind(&url)) {
                head.push(row_gap(0.0, vec![gap(6.0), svg(logo.svg(Some("#E5E5EA")), 16.0, 16.0), gap(6.0)]).action("open:remote"));
            }
        }
        rows.push(row_gap(10.0, head));
        // 2. Git.
        match (&self.git, &self.git_error) {
            (Some(g), _) => {
                let upstream = match (&g.upstream, &g.remote) {
                    (Some(u), _) => u.clone(),
                    (None, Some(_)) => "sem upstream".into(),
                    (None, None) => "sem remoto".into(),
                };
                let mut r = vec![
                    svg(branch_svg(ORANGE), 14.0, 14.0),
                    short_text(&g.branch, TextStyle::Label, None, 190.0),
                    short_text(&upstream, TextStyle::Caption, Some(DIM), 150.0),
                    spacer(),
                ];
                let c = counters(g, TextStyle::Caption, true);
                if c.is_empty() {
                    r.push(text_color("✓ em dia", TextStyle::Caption, GREEN));
                } else {
                    r.extend(c);
                }
                rows.push(row_gap(6.0, r));
                // 3. Commits: o mais recente sem push (com a contagem) ou o último.
                if let Some(c) = g.unpushed.first() {
                    rows.push(commit_row(c, g.unpushed_total.max(g.unpushed.len() as u32)));
                } else if let Some(c) = &g.last {
                    rows.push(commit_row(c, 0));
                }
            }
            (None, Some(e)) => rows.push(text_color(format!("git: {e}"), TextStyle::Caption, DIM)),
            (None, None) => rows.push(text_color("Sem repositório git", TextStyle::Caption, DIM)),
        }
        // 4. Serviços.
        for s in services.iter().take(MAX_SERVICES) {
            rows.push(self.service_row(s));
        }
        if services.len() > MAX_SERVICES {
            rows.push(text_color(format!("+{} em \"Portas e processos\" (paleta)", services.len() - MAX_SERVICES), TextStyle::Caption, DIM));
        }
        column(6.0, rows)
    }

    fn view(&self) -> View {
        let Some(p) = &self.project else { return View::default() };
        let services = self.project_services();
        let left = if self.cfg.show_compact { self.compact(p) } else { Vec::new() };
        View {
            compact: (!left.is_empty()).then(|| Compact { left, right: Vec::new() }),
            compact_shared: None,
            expanded: Some(self.expanded(p, &services)),
            priority: 30,
            wants_visible: false,
            primary: false,
            ambient: true,
        }
    }

    fn port_children(&self) -> Vec<Command> {
        let mine: HashSet<(Host, u32)> = self.project_services().into_iter().map(|s| (s.host, s.pid)).collect();
        let project_name = self.project.as_ref().map(|p| p.name.clone());
        let mut items = Vec::new();
        for s in self.all_services() {
            let id = service_id(&s);
            let tag = if mine.contains(&(s.host.clone(), s.pid)) {
                project_name.clone()
            } else if s.system {
                Some("Sistema".to_string())
            } else if s.protected {
                Some("Protegido".to_string())
            } else if let Host::Wsl(d) = &s.host {
                Some(format!("WSL · {d}"))
            } else {
                None
            };
            let name = if s.label.eq_ignore_ascii_case(&s.exe) { s.exe.clone() } else { format!("{} · {}", s.exe, s.label) };
            let place = if s.cwd.is_empty() { String::new() } else { format!(" · {}", s.cwd) };
            let access = if s.denied { " · sem acesso (administrador)" } else { "" };
            let extra = |port: Option<u16>| -> Vec<Command> {
                let mut v = Vec::new();
                if let Some(p) = port {
                    v.push(Command::new(format!("browse:{p}"), format!("Abrir http://localhost:{p}")).icon("E774"));
                }
                if !s.protected && s.root != s.pid {
                    v.push(
                        Command::new(format!("killone:{}:{}:{}", s.pid, s.pid, s.host.code()), format!("Encerrar só o {} (PID {})", s.exe, s.pid))
                            .icon("E711")
                            .confirm(true),
                    );
                }
                v.push(Command::new(format!("copy:{}", s.pid), format!("Copiar PID ({})", s.pid)).icon("E8C8"));
                if let Some(p) = port {
                    v.push(Command::new(format!("copy:{p}"), format!("Copiar porta ({p})")).icon("E8C8"));
                }
                if !s.cwd.is_empty() {
                    v.push(Command::new(format!("folder:{}|{}", s.host.code(), s.cwd), "Abrir a pasta do processo").icon("EC50"));
                }
                v
            };
            let ports: Vec<Option<u16>> = if s.ports.is_empty() { vec![None] } else { s.ports.iter().map(|p| Some(*p)).collect() };
            for port in ports {
                let title = match port {
                    Some(p) => format!(":{p}  {name}"),
                    None => name.clone(),
                };
                let subtitle = match port {
                    Some(_) => format!("PID {} · {}{place}{access}", s.pid, s.addr),
                    None => format!("sem porta · PID {}{place}{access}", s.pid),
                };
                let mut keywords = vec![s.exe.clone(), s.label.clone(), "porta".into(), "processo".into(), "port".into()];
                if let Some(p) = port {
                    keywords.push(p.to_string());
                }
                let mut c = Command::new(format!("kill:{id}"), title)
                    .subtitle(subtitle)
                    .icon(if port.is_some() { "E839" } else { "E756" })
                    .confirm(!s.protected)
                    .children(extra(port));
                c.keywords = keywords;
                if let Some(t) = &tag {
                    c = c.tag(t.clone());
                }
                items.push(c);
            }
        }
        items
    }

    fn commands(&self) -> Vec<Command> {
        let children = self.port_children();
        let in_use = children.iter().filter(|c| c.icon == "E839").count();
        let mut out = vec![Command::new("ports", "Portas e processos")
            .subtitle(match in_use {
                0 => "Nenhuma porta em uso".to_string(),
                1 => "1 porta em uso · Enter encerra, → mais ações".to_string(),
                n => format!("{n} portas em uso · Enter encerra, → mais ações"),
            })
            .icon("E839")
            .keywords(&["portas", "processos", "matar", "kill", "liberar", "port", "netstat", "dev", "servidor"])
            .children(children)];
        if let Some(p) = &self.project {
            for &app in &self.apps {
                out.push(
                    Command::new(format!("open:{}", app.key()), format!("Abrir {} no {}", p.name, app.label()))
                        .subtitle(p.root.display())
                        .icon(app.glyph())
                        .keywords(&["projeto", "dev", "abrir"]),
                );
            }
            if let Some(g) = &self.git {
                if let Some(url) = g.remote.as_deref().and_then(git::web_url) {
                    out.push(Command::new("open:remote", format!("Abrir {} no navegador", p.name)).subtitle(url).icon("E774").keywords(&["github", "gitlab", "repositório", "remoto"]));
                }
                if g.remote.is_some() {
                    out.push(Command::new("fetch", format!("Git fetch: {}", p.name)).icon("E72C").keywords(&["git", "atualizar", "remoto"]));
                }
                out.push(Command::new("copy-branch", format!("Copiar branch ({})", g.branch)).icon("E8C8").keywords(&["git", "branch"]));
            }
        }
        out
    }

    fn publish(&mut self) {
        let view = self.view();
        if self.last_view.as_ref() != Some(&view) {
            self.ctx.view(view.clone());
            self.last_view = Some(view);
        }
        let commands = self.commands();
        if self.last_commands.as_ref() != Some(&commands) {
            self.ctx.commands(commands.clone());
            self.last_commands = Some(commands);
        }
        let status = match &self.project {
            Some(p) => {
                let branch = self.git.as_ref().map_or("sem git".to_string(), |g| g.branch.clone());
                format!("Projeto: {} ({}) · {} · {}", p.name, p.source.label(), branch, p.root.display())
            }
            None => "Nenhum projeto em foco.".to_string(),
        };
        if status != self.last_status {
            self.ctx.status(status.clone());
            self.last_status = status;
        }
    }

    // --- Eventos ------------------------------------------------------------------------------

    fn island_changed(&mut self, state: IslandState) {
        let was = self.visible();
        self.island = state;
        if self.visible() && !was {
            self.request_scan(false);
            self.request_ports();
            self.next_git = Some(Instant::now() + VISIBLE_EVERY);
            self.next_ports = Some(Instant::now() + if self.palette { PALETTE_EVERY } else { VISIBLE_EVERY });
        } else if !self.visible() {
            self.next_git = None;
            if !self.palette {
                self.next_ports = None;
            }
        }
    }

    fn palette_changed(&mut self, open: bool) {
        self.palette = open;
        if open {
            self.request_ports();
            self.next_ports = Some(Instant::now() + PALETTE_EVERY);
        } else {
            self.next_ports = self.visible().then(|| Instant::now() + VISIBLE_EVERY);
            // Sem a paleta, as distros do WSL que não são do projeto saem da lista.
            let keep = self.project.as_ref().and_then(|p| p.root.distro().map(str::to_lowercase));
            self.wsl.retain(|(d, _)| keep.as_deref() == Some(d.to_lowercase().as_str()));
        }
    }

    fn next_deadline(&self) -> Option<Instant> {
        [self.next_git, self.next_ports, self.next_fetch].into_iter().flatten().min()
    }

    fn tick(&mut self) {
        let now = Instant::now();
        if self.next_git.is_some_and(|t| t <= now) {
            self.request_scan(false);
            self.next_git = self.visible().then(|| now + VISIBLE_EVERY);
        }
        if self.next_ports.is_some_and(|t| t <= now) {
            self.request_ports();
            self.next_ports = if self.palette {
                Some(now + PALETTE_EVERY)
            } else {
                self.visible().then(|| now + VISIBLE_EVERY)
            };
        }
        if self.next_fetch.is_some_and(|t| t <= now) {
            self.request_fetch(false);
            self.next_fetch = (self.cfg.fetch_minutes > 0 && self.project.is_some())
                .then(|| now + Duration::from_secs(self.cfg.fetch_minutes * 60));
        }
    }

    fn custom(&mut self, c: Custom) {
        match c {
            Custom::Focus(p) => self.set_project(p),
            Custom::Scanned { key, techs, git } => {
                self.scan_busy = false;
                let is_pending = self.pending.as_ref().is_some_and(|p| p.root.key() == key);
                let is_current = self.project.as_ref().is_some_and(|p| p.root.key() == key);
                if is_pending {
                    self.project = self.pending.take();
                    self.armed = None;
                }
                if is_pending || is_current {
                    if let Some(t) = techs {
                        self.techs = t;
                    }
                    match git {
                        Ok(info) => {
                            self.git = info;
                            self.git_error = None;
                        }
                        Err(e) => {
                            self.git = None;
                            self.git_error = Some(e);
                        }
                    }
                    self.publish();
                }
                if self.scan_again || self.pending.is_some() {
                    self.scan_again = false;
                    self.request_scan(false);
                }
            }
            Custom::Ports { windows, wsl } => {
                self.ports_busy = false;
                self.windows = windows;
                self.wsl = wsl;
                self.publish();
                if self.ports_again {
                    self.ports_again = false;
                    self.request_ports();
                }
            }
            Custom::Fetched { key, manual, result } => {
                self.fetch_busy = false;
                let name = self.project.as_ref().filter(|p| p.root.key() == key).map(|p| p.name.clone());
                match (&result, manual) {
                    (Ok(()), true) => self.ctx.alert(alert("dev-fetch", "Git fetch concluído".into(), name.unwrap_or_default(), GREEN, "E72C")),
                    (Err(e), true) => self.ctx.alert(alert("dev-fetch", "Git fetch falhou".into(), e.clone(), RED, "E783")),
                    (Err(e), false) => self.ctx.log(format!("git fetch: {e}")),
                    _ => {}
                }
                if result.is_ok() {
                    self.request_scan(false);
                }
            }
            Custom::Killed { result, label, ports } => {
                match result {
                    Ok(n) => {
                        let title = match ports.len() {
                            0 => "Processo encerrado".to_string(),
                            1 => format!("Porta {} liberada", ports[0]),
                            _ => format!("Portas {} liberadas", ports.iter().map(u16::to_string).collect::<Vec<_>>().join(", ")),
                        };
                        let body = if n > 1 { format!("{label} · {n} processos") } else { label };
                        self.ctx.alert(alert("dev-kill", title, body, GREEN, "E73E"));
                    }
                    Err(e) => self.ctx.alert(alert("dev-kill", "Não foi possível encerrar".into(), e, RED, "E783")),
                }
                self.request_ports();
            }
            Custom::Disarm(id) => {
                if self.armed.as_deref() == Some(id.as_str()) {
                    self.armed = None;
                    self.publish();
                }
            }
        }
    }

    fn kill(&mut self, root: u32, pid: u32, host: Host, tree: bool) {
        let service = self.find_service(root, pid, &host);
        let label = service.as_ref().map_or(format!("PID {pid}"), |s| s.label.clone());
        let ports = service.map(|s| s.ports).unwrap_or_default();
        let target = if tree { root } else { pid };
        let (tx, scanner) = (self.tx.clone(), self.scanner.clone());
        self.ctx.log(format!("encerrando {label} (PID {target}{}, {:?})", if tree { " e filhos" } else { "" }, host));
        std::thread::spawn(move || {
            // Uma leitura nova: PIDs podem ter mudado desde a lista que o usuário viu.
            let table = match &host {
                Host::Windows => scanner.lock().map(|mut s| s.windows()).unwrap_or_default(),
                Host::Wsl(d) => ports::wsl(d).unwrap_or_default(),
            };
            let result = ports::kill(&host, &table, target, tree);
            std::thread::sleep(Duration::from_millis(300));
            let _ = tx.send(Event::Custom(Custom::Killed { result, label, ports }));
        });
    }

    fn action(&mut self, id: &str) {
        if let Some(app) = id.strip_prefix("open:") {
            let Some(p) = self.project.clone() else { return };
            if app == "remote" {
                if let Some(url) = self.git.as_ref().and_then(|g| g.remote.as_deref()).and_then(git::web_url) {
                    apps::open_url(&url);
                }
                return;
            }
            if let Some(app) = App::parse(app) {
                if let Err(e) = apps::open(app, &p.root) {
                    self.ctx.alert(alert("dev-open", "Não foi possível abrir".into(), e, RED, "E783"));
                }
            }
        } else if id == "fetch" {
            self.request_fetch(true);
        } else if id == "copy-branch" {
            if let Some(g) = &self.git {
                apps::copy(&g.branch);
            }
        } else if let Some(text) = id.strip_prefix("copy:") {
            apps::copy(text);
        } else if let Some(port) = id.strip_prefix("browse:") {
            apps::open_url(&format!("http://localhost:{port}"));
        } else if let Some(rest) = id.strip_prefix("folder:") {
            if let Some((host, cwd)) = rest.split_once('|') {
                let loc = match Host::parse(host) {
                    Some(Host::Wsl(distro)) => Location::Wsl { distro, path: cwd.to_string() },
                    _ => Location::Windows(cwd.to_string()),
                };
                let _ = apps::open(App::Explorer, &loc);
            }
        } else if let Some(rest) = id.strip_prefix("btnkill:") {
            // Botão da ilha: o 1º clique arma, o 2º (em até 3 s) encerra.
            if self.armed.as_deref() == Some(rest) {
                self.armed = None;
                if let Some((root, pid, host)) = parse_service_id(rest) {
                    self.kill(root, pid, host, true);
                }
            } else {
                self.armed = Some(rest.to_string());
                let (tx, armed) = (self.tx.clone(), rest.to_string());
                std::thread::spawn(move || {
                    std::thread::sleep(ARM_FOR);
                    let _ = tx.send(Event::Custom(Custom::Disarm(armed)));
                });
            }
            self.publish();
        } else if let Some(rest) = id.strip_prefix("kill:") {
            if let Some((root, pid, host)) = parse_service_id(rest) {
                self.kill(root, pid, host, true);
            }
        } else if let Some(rest) = id.strip_prefix("killone:") {
            if let Some((_, pid, host)) = parse_service_id(rest) {
                self.kill(pid, pid, host, false);
            }
        } else if id == "ports" {
            // Sem portas, a sublista vem vazia e o comando chega aqui.
            self.ctx.alert(alert("dev-ports", "Nenhuma porta em uso".into(), String::new(), GRAY, "E839"));
        }
    }
}

fn main() {
    run::<Custom>(|ctx: Ctx, rx, tx| {
        let mut dev = Dev::new(ctx, tx.clone());
        let forced = std::env::var("ISLAND_DEV_FOCUS").ok().filter(|s| !s.trim().is_empty());
        loop {
            let timeout = dev.next_deadline().map(|d| d.saturating_duration_since(Instant::now())).unwrap_or(Duration::from_secs(3600));
            let event = match rx.recv_timeout(timeout) {
                Ok(e) => Some(e),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
                Err(_) => break,
            };
            match event {
                Some(Event::Host(HostMsg::Init { settings, data_dir, .. })) => {
                    dev.cfg = Settings::from(&settings);
                    if let Ok(mut f) = dev.focus_cfg.lock() {
                        *f = dev.cfg.focus();
                    }
                    let distros = paths::wsl_distros();
                    match &forced {
                        Some(path) => dev.set_project(Some(Project::new(locate(path, &distros), Source::Forced))),
                        None => {
                            let favorites = PathBuf::from(&data_dir).join("plugin-data").join("favorites.json");
                            let resolver = Resolver::new(distros, Some(favorites));
                            let tx = tx.clone();
                            dev.focus_thread =
                                focus::start(dev.focus_cfg.clone(), resolver, move |p| tx.send(Event::Custom(Custom::Focus(p))).is_ok());
                        }
                    }
                    dev.request_ports();
                    dev.publish();
                }
                Some(Event::Host(HostMsg::Settings { settings })) => {
                    dev.cfg = Settings::from(&settings);
                    if let Ok(mut f) = dev.focus_cfg.lock() {
                        *f = dev.cfg.focus();
                    }
                    focus::poke(dev.focus_thread);
                    if dev.cfg.fetch_minutes == 0 {
                        dev.next_fetch = None;
                    } else if dev.next_fetch.is_none() && dev.project.is_some() {
                        dev.next_fetch = Some(Instant::now() + Duration::from_secs(dev.cfg.fetch_minutes * 60));
                    }
                    dev.publish();
                }
                Some(Event::Host(HostMsg::Island { state })) => dev.island_changed(state),
                Some(Event::Host(HostMsg::Palette { open })) => dev.palette_changed(open),
                Some(Event::Host(HostMsg::Action { id, .. })) => dev.action(&id),
                Some(Event::Host(HostMsg::Shutdown)) => break,
                Some(Event::Host(_)) => {}
                Some(Event::Custom(c)) => dev.custom(c),
                None => dev.tick(),
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_de_servico() {
        let s = Service {
            host: Host::Wsl("Ubuntu".into()),
            pid: 20,
            root: 10,
            ports: vec![3000],
            addr: String::new(),
            exe: "node".into(),
            label: "vite".into(),
            cwd: String::new(),
            protected: false,
            system: false,
            denied: false,
        };
        assert_eq!(parse_service_id(&service_id(&s)), Some((10, 20, Host::Wsl("Ubuntu".into()))));
        assert_eq!(parse_service_id("1:2:w"), Some((1, 2, Host::Windows)));
        assert_eq!(ports_text(&[3000, 24678]), ":3000 :24678");
    }

    #[test]
    fn contadores() {
        let g = GitInfo { ahead: 2, modified: 5, untracked: 3, stash: 1, ..Default::default() };
        assert_eq!(counters(&g, TextStyle::Caption, false).len(), 3);
        assert_eq!(counters(&g, TextStyle::Caption, true).len(), 4);
        assert!(counters(&GitInfo::default(), TextStyle::Label, true).is_empty());
    }

    #[test]
    fn configuracoes() {
        let s = Settings::from(&serde_json::json!({ "sources": ["vscode"], "roots": [{ "path": "C:\\p" }], "fetch_minutes": 10.0 }));
        let f = s.focus();
        assert!(f.vscode && !f.zed && !f.explorer);
        assert_eq!(s.roots, ["C:\\p"]);
        assert_eq!(s.fetch_minutes, 10);
        assert!(s.compact_has("branch"));
    }
}

/// Diagnóstico no sistema real (só leitura): `cargo test -p island-dev -- --ignored --nocapture`.
#[cfg(test)]
mod real {
    use super::*;

    #[test]
    #[ignore]
    fn git_deste_repositorio() {
        let root = Location::Windows(env!("CARGO_MANIFEST_DIR").replace("\\plugins\\dev", ""));
        let t = Instant::now();
        let g = git::read(&root).unwrap().expect("é um repositório");
        println!("{g:#?}\n({:?})", t.elapsed());
        println!("techs: {:?}", tech::detect(Path::new(&root.windows_path())).iter().map(|t| t.id).collect::<Vec<_>>());
    }

    #[test]
    #[ignore]
    fn portas_agora() {
        let mut s = ports::Scanner::default();
        let t = Instant::now();
        let w = s.windows();
        println!("windows: {} processos, {} portas ({:?})", w.procs.len(), w.listeners.len(), t.elapsed());
        let t = Instant::now();
        let w2 = s.windows();
        println!("2ª leitura (cache): {:?}", t.elapsed());
        for sv in ports::services(&w2, &Host::Windows, None).iter().filter(|s| !s.system) {
            println!("  {:?} {} {} pid {} raiz {} prot {} cwd {}", sv.ports, sv.exe, sv.label, sv.pid, sv.root, sv.protected, sv.cwd);
        }
        for d in shell::running_distros() {
            let t = Instant::now();
            let table = ports::wsl(&d).unwrap_or_default();
            println!("wsl {d}: {} processos, {} portas ({:?})", table.procs.len(), table.listeners.len(), t.elapsed());
            for sv in ports::services(&table, &Host::Wsl(d.clone()), None) {
                println!("  {:?} {} {} pid {} raiz {} cwd {}", sv.ports, sv.exe, sv.label, sv.pid, sv.root, sv.cwd);
            }
        }
    }

    #[test]
    #[ignore]
    fn indice_dos_editores() {
        let distros = paths::wsl_distros();
        println!("distros: {distros:?}");
        let mut r = Resolver::new(distros, None);
        for (title, distro) in [
            ("main.rs - mini-erp - Visual Studio Code", Some(None)),
            ("x.ts - egglang [WSL: Ubuntu] - Visual Studio Code", Some(Some("Ubuntu"))),
        ] {
            let (names, d, _) = resolve::vscode_title(title, &r.profiles.clone());
            let found = r.find(&names, distro.map(|_| d.as_deref()), false);
            println!("{title} → {found:?}");
        }
        println!("zed egglang → {:?}", r.find(&["egglang".to_string()], None, true));
        println!("perfis: {:?}", r.profiles);
    }
}
