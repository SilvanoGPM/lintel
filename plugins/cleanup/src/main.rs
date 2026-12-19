//! Plugin "Limpeza": mostra o que ocupa espaço no disco e limpa o que dá para limpar.
//!
//! - **Janela "Espaço em disco"** (estilo WizTree): árvore de pastas com %, tamanho e
//!   contagens, resumo por extensão, maiores arquivos e a aba Limpeza.
//! - **Paleta:** "Espaço em disco" abre a janela; "Limpeza" lista o que dá para limpar (Enter
//!   duas vezes limpa; o primeiro item limpa tudo o que é recomendado); "Esvaziar Lixeira".
//! - **Ilha expandida:** espaço livre do disco, quanto dá para limpar e botões.
//! - **Aviso de pouco espaço:** a ilha desce quando uma unidade fica abaixo do limite.

#![windows_subsystem = "windows"]

mod cache;
mod clean;
mod procs;
mod scan;
mod shell;
mod state;
mod util;
mod window;

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use island_sdk::ui::*;
use island_sdk::{run, setting, Alert, Command, Ctx, Event, HostMsg, IslandState, NodeKind, TextStyle, Value, View};

use clean::{Cat, Item};
use state::{Custom, Env, Shared, Tx};
use window::Tab;

const GREEN: &str = "#30D158";
const ORANGE: &str = "#FF9F0A";
const BLUE: &str = "#64D2FF";

/// Idade máxima da análise antes de refazer: ao abrir a paleta ou a janela, e com a ilha.
const STALE_PALETTE: u64 = 5 * 60;
const STALE_ISLAND: u64 = 30 * 60;
const DISK_EVERY: Duration = Duration::from_secs(10 * 60);
const GIB: u64 = 1024 * 1024 * 1024;

// --- Configurações ----------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct Settings {
    show_expanded: bool,
    drives: Vec<char>,
    low_space_gb: u64,
    idle_days: u64,
    roots: Vec<String>,
    wsl_projects: bool,
    temp_min_age_h: u64,
    dry_run: bool,
}

impl Settings {
    fn from(v: &Value) -> Self {
        let roots = v
            .get("project_roots")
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
            show_expanded: setting(v, "show_expanded", true),
            drives: util::parse_drives(&setting::<String>(v, "drives", "C".into())),
            low_space_gb: setting::<f64>(v, "low_space_gb", 10.0).max(0.0) as u64,
            idle_days: setting::<f64>(v, "idle_days", 30.0).max(1.0) as u64,
            roots,
            wsl_projects: setting(v, "wsl_projects", true),
            temp_min_age_h: setting::<f64>(v, "temp_min_age_hours", 24.0).max(0.0) as u64,
            dry_run: setting(v, "dry_run", false),
        }
    }

    fn clean_config(&self, data_dir: &std::path::Path) -> clean::Config {
        clean::Config {
            data_dir: data_dir.to_path_buf(),
            idle_days: self.idle_days,
            temp_min_age_h: self.temp_min_age_h,
            roots: self.roots.clone(),
            wsl_projects: self.wsl_projects,
        }
    }
}

// --- Plugin -----------------------------------------------------------------------------------

struct Plugin {
    ctx: Ctx,
    tx: Tx,
    env: Option<Arc<Env>>,
    cfg: Settings,
    data_dir: PathBuf,
    island: IslandState,
    disk: Option<(char, u64, u64)>,
    low_alerted: HashSet<char>,
    next_disk: Instant,
    last_view: Option<View>,
    last_commands: Option<Vec<Command>>,
    last_status: String,
}

fn alert(id: &str, title: String, body: String, color: &str, glyph: &str, action: Option<&str>) -> Alert {
    Alert {
        id: id.into(),
        title,
        body,
        leading: Some(icon(glyph, 18.0, Some(color))),
        trailing: None,
        duration_ms: 6000,
        action: action.map(Into::into),
        accent: Some(color.into()),
    }
}

/// Texto do resultado de uma limpeza (título, corpo, cor).
fn result_text(report: &clean::Report, dry: bool) -> (String, String, &'static str) {
    let o = report.outcome;
    let mut body = Vec::new();
    if o.inside > 0 {
        body.push(format!("+{} dentro do Docker/WSL (compacte os discos para devolver ao Windows)", util::size(o.inside)));
    }
    if o.failed > 0 {
        body.push(format!("{} itens em uso ficaram", util::count(o.failed)));
    }
    if let Some(n) = report.notes.first() {
        body.insert(0, n.clone());
    }
    let title = if dry {
        format!("Simulação: liberaria {}", util::size(o.freed))
    } else if o.freed > 0 {
        format!("Liberados {}", util::size(o.freed))
    } else if o.inside > 0 {
        "Limpeza concluída".to_string()
    } else {
        "Nada foi liberado".to_string()
    };
    let color = if !report.notes.is_empty() {
        ORANGE
    } else if dry {
        BLUE
    } else {
        GREEN
    };
    (title, body.join(" · "), color)
}

impl Plugin {
    fn new(ctx: Ctx, tx: Tx) -> Self {
        Plugin {
            ctx,
            tx,
            env: None,
            cfg: Settings::from(&Value::Null),
            data_dir: PathBuf::new(),
            island: IslandState::Hidden,
            disk: None,
            low_alerted: HashSet::new(),
            next_disk: Instant::now(),
            last_view: None,
            last_commands: None,
            last_status: String::new(),
        }
    }

    fn env(&self) -> Option<&Arc<Env>> {
        self.env.as_ref()
    }

    fn shared<R>(&self, f: impl FnOnce(&mut Shared) -> R) -> Option<R> {
        self.env().and_then(|e| e.shared.lock().ok().map(|mut s| f(&mut s)))
    }

    fn items(&self) -> Vec<Item> {
        self.shared(|s| s.items.clone()).unwrap_or_default()
    }

    // --- Disco --------------------------------------------------------------------------------

    /// Unidades já avisadas (gravado, para não repetir o aviso a cada reinício da ilha).
    fn alerted_file(&self) -> PathBuf {
        cache::dir(&self.data_dir).join("low-space-alerted.txt")
    }

    fn load_alerted(&mut self) {
        self.low_alerted = std::fs::read_to_string(self.alerted_file()).unwrap_or_default().chars().filter(|c| c.is_ascii_uppercase()).collect();
    }

    fn save_alerted(&self) {
        let file = self.alerted_file();
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let mut v: Vec<char> = self.low_alerted.iter().copied().collect();
        v.sort();
        let _ = std::fs::write(file, v.into_iter().collect::<String>());
    }

    fn check_disks(&mut self) {
        self.next_disk = Instant::now() + DISK_EVERY;
        let before = self.low_alerted.clone();
        let mut first = None;
        for &d in &self.cfg.drives {
            let Some((total, free)) = util::disk_space(d) else { continue };
            first.get_or_insert((d, total, free));
            if self.cfg.low_space_gb == 0 {
                continue;
            }
            let limit = self.cfg.low_space_gb * GIB;
            if free < limit && !self.low_alerted.contains(&d) {
                self.low_alerted.insert(d);
                let mut a = alert(
                    &format!("cleanup-low-{d}"),
                    format!("Pouco espaço em {d}:"),
                    format!("{} livres de {} · clique para limpar", util::size(free), util::size(total)),
                    ORANGE,
                    "EDA2",
                    Some("open:clean"),
                );
                a.duration_ms = 9000;
                self.ctx.alert(a);
            } else if free > limit + 2 * GIB {
                self.low_alerted.remove(&d);
            }
        }
        if self.low_alerted != before && !self.data_dir.as_os_str().is_empty() {
            self.save_alerted();
        }
        self.disk = first;
    }

    // --- Análise e limpeza --------------------------------------------------------------------

    fn analyze(&mut self, force: bool, max_age: u64) {
        let Some(env) = self.env().cloned() else { return };
        {
            let mut s = env.shared.lock().unwrap();
            if s.analyzing || s.cleaning {
                return;
            }
            if !force && s.analyzed_at > 0 && util::now_unix().saturating_sub(s.analyzed_at) < max_age {
                return;
            }
            s.analyzing = true;
        }
        window::notify_clean();
        self.publish();
        let cfg = self.cfg.clean_config(&self.data_dir);
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let items = clean::analyze(&cfg, &Cat::ALL);
            let _ = tx.send(Event::Custom(Custom::Analyzed(items)));
        });
    }

    fn analyzed(&mut self, items: Vec<Item>) {
        let total = clean::total(&items.iter().filter(|i| i.default_on).cloned().collect::<Vec<_>>());
        self.ctx.log(format!("análise: {} itens, {} recomendados", items.len(), util::size(total)));
        self.shared(|s| {
            s.items = items;
            s.analyzing = false;
            s.analyzed_at = util::now_unix();
        });
        window::notify_clean();
        self.publish();
    }

    fn clean(&mut self, ids: &[String]) {
        let items: Vec<Item> = self.items().into_iter().filter(|i| ids.contains(&i.id)).collect();
        self.run_items(items);
    }

    fn run_items(&mut self, items: Vec<Item>) {
        if items.is_empty() {
            return;
        }
        let Some(env) = self.env().cloned() else { return };
        {
            let mut s = env.shared.lock().unwrap();
            if s.cleaning {
                return;
            }
            s.cleaning = true;
        }
        window::notify_clean();
        self.publish();
        let dry = self.cfg.dry_run;
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let report = clean::run(&items, dry, &|line| ctx.log(line));
            let _ = tx.send(Event::Custom(Custom::Cleaned { report, dry }));
        });
    }

    fn cleaned(&mut self, report: clean::Report, dry: bool) {
        self.shared(|s| s.cleaning = false);
        let (title, body, color) = result_text(&report, dry);
        self.ctx.log(format!("{title} · {body}"));
        self.ctx.alert(alert("cleanup-done", title, body, color, "EA99", Some("open:clean")));
        self.check_disks();
        self.analyze(true, 0);
    }

    fn open(&mut self, tab: Tab) {
        if let Some(env) = self.env().cloned() {
            window::open(env, tab);
        }
    }

    // --- Ilha e paleta ------------------------------------------------------------------------

    fn view(&self) -> View {
        if !self.cfg.show_expanded {
            return View::default();
        }
        let Some((d, total, free)) = self.disk else { return View::default() };
        let used = total.saturating_sub(free);
        let frac = if total == 0 { 0.0 } else { used as f32 / total as f32 };
        let ring = node(NodeKind::Ring {
            value: frac,
            size: 40.0,
            thickness: 4.0,
            color: None,
            label: Some(format!("{}%", (frac * 100.0).round() as u32)),
            icon: None,
            caption: None,
        })
        .tooltip(format!("Disco {d}: {} usados de {}", util::size(used), util::size(total)));
        let (items, analyzing, cleaning) = self.shared(|s| (s.items.clone(), s.analyzing, s.cleaning)).unwrap_or_default();
        let rec = clean::total(&items.iter().filter(|i| i.default_on).cloned().collect::<Vec<_>>());
        let mut texts = vec![
            text(format!("Disco {d}:"), TextStyle::Label),
            text_color(format!("{} livres de {}", util::size(free), util::size(total)), TextStyle::Caption, "dim"),
        ];
        if cleaning {
            texts.push(text_color("Limpando…", TextStyle::Caption, BLUE));
        } else if rec > 0 {
            texts.push(text_color(format!("≈ {} para limpar", util::size(rec)), TextStyle::Caption, GREEN));
        } else if analyzing {
            texts.push(text_color("Analisando…", TextStyle::Caption, "dim"));
        }
        let expanded = row(vec![
            ring,
            column(2.0, texts).grow(1.0),
            text_button("Explorar", Some("EDA2"), "open").tooltip("Pastas e arquivos que mais ocupam"),
            text_button("Limpar", Some("EA99"), "open:clean").tooltip("Temporários, node_modules parados e Docker/WSL"),
        ]);
        View { expanded: Some(expanded), priority: 5, ..Default::default() }
    }

    fn commands(&self) -> Vec<Command> {
        let (items, analyzing, cleaning) = self.shared(|s| (s.items.clone(), s.analyzing, s.cleaning)).unwrap_or_default();
        let disk = self.disk.map(|(d, t, f)| format!("{d}: {} livres de {}", util::size(f), util::size(t))).unwrap_or_default();
        let mut out = vec![Command::new("open", "Espaço em disco")
            .subtitle(if disk.is_empty() { "Pastas e arquivos que mais ocupam".to_string() } else { format!("Pastas e arquivos que mais ocupam · {disk}") })
            .icon("EDA2")
            .keywords(&["disco", "espaço", "pastas", "tamanho", "armazenamento", "wiztree", "storage", "disk", "ocupando"])];

        let rec: Vec<Item> = items.iter().filter(|i| i.default_on).cloned().collect();
        let rec_total = clean::total(&rec);
        let mut children = Vec::new();
        if !rec.is_empty() {
            let verb = if self.cfg.dry_run { "Simular a limpeza do recomendado" } else { "Limpar o recomendado" };
            let title = if rec_total > 0 { format!("{verb} · {}", util::size(rec_total)) } else { verb.to_string() };
            children.push(
                Command::new("clean:recommended", title)
                    .subtitle(format!("{} itens marcados por padrão (temporários, node_modules parados, prune do Docker…)", rec.len()))
                    .icon("EA99")
                    .confirm(true),
            );
        }
        for it in &items {
            let subtitle = match &it.warning {
                Some(w) => format!("⚠ {w}"),
                None => it.detail.clone(),
            };
            let mut c = Command::new(format!("clean:{}", it.id), it.title.clone()).subtitle(subtitle).icon(it.cat.glyph()).confirm(true);
            c.keywords = vec![it.cat.title().to_string(), "limpar".into()];
            if let Some(s) = it.size {
                c = c.tag(util::size(s));
            }
            children.push(c);
        }
        children.push(Command::new("open:clean", "Abrir a limpeza na janela").subtitle("Escolher item por item").icon("EDA2"));
        let subtitle = if cleaning {
            "Limpando…".to_string()
        } else if analyzing && items.is_empty() {
            "Analisando…".to_string()
        } else if rec_total > 0 {
            format!("≈ {} para limpar · Enter duas vezes limpa, → mais", util::size(rec_total))
        } else if items.is_empty() {
            "Temporários, node_modules parados e Docker/WSL".to_string()
        } else {
            "Nada recomendado agora · → para ver os itens".to_string()
        };
        out.push(
            Command::new("clean", "Limpeza")
                .subtitle(subtitle)
                .icon("EA99")
                .keywords(&["limpar", "limpeza", "lixo", "temporários", "temp", "cache", "node_modules", "docker", "wsl", "liberar", "espaço"])
                .children(children),
        );
        if let Some(bin) = items.iter().find(|i| i.id == "temp:recycle") {
            out.push(
                Command::new("empty-bin", "Esvaziar Lixeira")
                    .subtitle(format!("{} · {}", bin.size.map(util::size).unwrap_or_default(), bin.detail))
                    .icon("E74D")
                    .keywords(&["lixeira", "recycle", "esvaziar"])
                    .confirm(true),
            );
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
        let status = match self.shared(|s| (s.analyzed_at, clean::total(&s.items.iter().filter(|i| i.default_on).cloned().collect::<Vec<_>>()))) {
            Some((0, _)) | None => "Abra \"Espaço em disco\" ou \"Limpeza\" na paleta.".to_string(),
            Some((at, total)) => format!("Última análise {}: ≈ {} recomendados para limpar.", util::ago(at), util::size(total)),
        };
        let status = if self.cfg.dry_run { format!("{status} (Só simular está ligado.)") } else { status };
        if status != self.last_status {
            self.ctx.status(status.clone());
            self.last_status = status;
        }
    }

    fn action(&mut self, id: &str) {
        match id {
            "open" => self.open(Tab::Overview),
            "open:clean" => self.open(Tab::Clean),
            "clean" => {
                // Sem itens, a sublista vem vazia e o comando chega aqui.
                self.open(Tab::Clean);
            }
            "analyze" => self.analyze(true, 0),
            "empty-bin" => self.clean(&["temp:recycle".to_string()]),
            "clean:recommended" => {
                let items: Vec<Item> = self.items().into_iter().filter(|i| i.default_on).collect();
                self.run_items(items);
            }
            _ => {
                if let Some(rest) = id.strip_prefix("clean:") {
                    self.clean(&[rest.to_string()]);
                }
            }
        }
    }

    fn custom(&mut self, c: Custom) {
        match c {
            Custom::Analyze(force) => self.analyze(force, STALE_PALETTE),
            Custom::Analyzed(items) => self.analyzed(items),
            Custom::Clean(ids) => self.clean(&ids),
            Custom::Cleaned { report, dry } => self.cleaned(report, dry),
            Custom::Scanned => self.analyze(true, 0),
            Custom::Window(_) => {}
        }
    }
}

fn main() {
    // A janela usa DPI por monitor (o processo do plugin não herda isso da ilha).
    unsafe {
        let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    run::<Custom>(|ctx: Ctx, rx, tx| {
        let mut p = Plugin::new(ctx.clone(), tx.clone());
        loop {
            let timeout = p.next_disk.saturating_duration_since(Instant::now());
            let event = match rx.recv_timeout(timeout) {
                Ok(e) => Some(e),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
                Err(_) => break,
            };
            match event {
                Some(Event::Host(HostMsg::Init { settings, data_dir, .. })) => {
                    p.cfg = Settings::from(&settings);
                    p.data_dir = PathBuf::from(&data_dir);
                    p.load_alerted();
                    p.env = Some(Arc::new(Env {
                        data_dir: p.data_dir.clone(),
                        ctx: ctx.clone(),
                        tx: Mutex::new(tx.clone()),
                        shared: Mutex::new(Shared { dry_run: p.cfg.dry_run, ..Default::default() }),
                    }));
                    p.check_disks();
                    p.publish();
                }
                Some(Event::Host(HostMsg::Settings { settings })) => {
                    let old = p.cfg.clone();
                    p.cfg = Settings::from(&settings);
                    let dry = p.cfg.dry_run;
                    p.shared(|s| s.dry_run = dry);
                    if old.drives != p.cfg.drives || old.low_space_gb != p.cfg.low_space_gb {
                        p.low_alerted.clear();
                        p.save_alerted();
                        p.check_disks();
                    }
                    if old.idle_days != p.cfg.idle_days || old.roots != p.cfg.roots || old.temp_min_age_h != p.cfg.temp_min_age_h || old.wsl_projects != p.cfg.wsl_projects {
                        p.shared(|s| s.analyzed_at = 0);
                    }
                    window::notify_clean();
                    p.publish();
                }
                Some(Event::Host(HostMsg::Island { state })) => {
                    p.island = state;
                    if state == IslandState::Expanded && p.cfg.show_expanded {
                        p.disk = None;
                        p.check_disks();
                        p.analyze(false, STALE_ISLAND);
                        p.publish();
                    }
                }
                Some(Event::Host(HostMsg::Palette { open: true })) => {
                    p.check_disks();
                    p.analyze(false, STALE_PALETTE);
                    p.publish();
                }
                Some(Event::Host(HostMsg::Action { id, .. })) => p.action(&id),
                Some(Event::Host(HostMsg::Shutdown)) => {
                    window::close();
                    break;
                }
                Some(Event::Host(_)) => {}
                Some(Event::Custom(c)) => p.custom(c),
                None => {
                    p.check_disks();
                    p.publish();
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configuracoes() {
        let s = Settings::from(&serde_json::json!({ "drives": "c, d", "low_space_gb": 20.0, "project_roots": [{ "path": "C:\\p" }], "dry_run": true }));
        assert_eq!(s.drives, vec!['C', 'D']);
        assert_eq!(s.low_space_gb, 20);
        assert_eq!(s.roots, ["C:\\p"]);
        assert!(s.dry_run && s.show_expanded);
        let d = Settings::from(&Value::Null);
        assert_eq!((d.idle_days, d.temp_min_age_h, d.low_space_gb), (30, 24, 10));
    }

    #[test]
    fn textos_do_resultado() {
        let mut r = clean::Report::default();
        r.outcome.freed = 3 * GIB;
        r.outcome.inside = GIB;
        r.outcome.failed = 2;
        let (t, b, c) = result_text(&r, false);
        assert_eq!(t, "Liberados 3,0 GB");
        assert!(b.contains("dentro do Docker/WSL") && b.contains("2 itens em uso"));
        assert_eq!(c, GREEN);
        let (t, _, c) = result_text(&r, true);
        assert!(t.starts_with("Simulação"));
        assert_eq!(c, BLUE);
        r.notes.push("Docker: falhou".into());
        assert_eq!(result_text(&r, false).2, ORANGE);
    }

    #[test]
    fn manifesto_valido() {
        let m: island_sdk::Manifest = serde_json::from_str(include_str!("../plugin.json")).unwrap();
        assert_eq!(m.id, "cleanup");
        assert_eq!(m.main, "island-cleanup.exe");
        let d = m.default_settings();
        assert_eq!(d["idle_days"], serde_json::json!(30.0));
        assert_eq!(d["dry_run"], serde_json::json!(false));
    }
}
