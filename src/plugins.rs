//! Host de plugins: descobre, inicia e conversa com os plugins (processos separados).
//!
//! - Plugins que vêm com a ilha: manifestos embutidos aqui; o executável fica ao lado do
//!   `dynamic-island.exe`.
//! - Plugins instalados pelo usuário: `<dados>\plugins\<id>\plugin.json`.
//!
//! Cada plugin roda com stdin/stdout ligados à ilha (JSON por linha) e stderr num log em
//! `<dados>\logs\<id>.log`. Todos ficam num Job Object que os encerra se a ilha morrer
//! (os programas que eles abrirem não entram no job: "silent breakaway").

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command as Process, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use island_sdk::{Alert, Command, Compact, HostMsg, IslandState, Manifest, Map, Node, PluginMsg, Value, View};
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, WPARAM};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK,
};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use crate::config::Config;

/// Mensagem que as threads de leitura postam para a thread de UI.
pub const WM_PLUGIN: u32 = WM_APP + 30;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// Falhas seguidas (cada uma < `STABLE_AFTER` depois de iniciar) até desistir.
const MAX_FAILURES: u32 = 3;
const STABLE_AFTER: Duration = Duration::from_secs(20);

/// Plugins que vêm com a ilha (manifesto embutido; executável ao lado da ilha).
/// (manifesto, logo SVG).
const BUNDLED: &[(&str, &str)] = &[
    (include_str!("../plugins/media/plugin.json"), include_str!("../plugins/media/logo.svg")),
    (include_str!("../plugins/sysmon/plugin.json"), include_str!("../plugins/sysmon/logo.svg")),
    (include_str!("../plugins/claude/plugin.json"), include_str!("../plugins/claude/logo.svg")),
    (include_str!("../plugins/scripts/plugin.json"), include_str!("../plugins/scripts/logo.svg")),
    (include_str!("../plugins/favorites/plugin.json"), include_str!("../plugins/favorites/logo.svg")),
    (include_str!("../plugins/notion/plugin.json"), include_str!("../plugins/notion/logo.svg")),
    (include_str!("../plugins/clipboard/plugin.json"), include_str!("../plugins/clipboard/logo.svg")),
    (include_str!("../plugins/timer/plugin.json"), include_str!("../plugins/timer/logo.svg")),
    (include_str!("../plugins/privacy/plugin.json"), include_str!("../plugins/privacy/logo.svg")),
    (include_str!("../plugins/dev/plugin.json"), include_str!("../plugins/dev/logo.svg")),
    (include_str!("../plugins/cleanup/plugin.json"), include_str!("../plugins/cleanup/logo.svg")),
    (include_str!("../plugins/habits/plugin.json"), include_str!("../plugins/habits/logo.svg")),
];

/// Logo SVG de um plugin instalado (`logo` do manifesto, dentro da pasta dele).
fn read_logo(manifest: &Manifest, dir: &std::path::Path) -> Option<String> {
    let name = manifest.logo.trim();
    if !name.to_ascii_lowercase().ends_with(".svg") || name.contains("..") {
        return None;
    }
    let path = dir.join(name);
    if std::fs::metadata(&path).ok()?.len() > 256 * 1024 {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

enum Incoming {
    Msg(PluginMsg),
    Exited,
}

/// Caixa de entrada compartilhada com as threads de leitura: (id, geração, mensagem).
static INBOX: Mutex<VecDeque<(String, u64, Incoming)>> = Mutex::new(VecDeque::new());

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RunState {
    Stopped,
    Running,
    /// Parou sozinho muitas vezes; não tenta mais até ser religado.
    Failed,
    /// Executável não encontrado.
    Missing,
}

struct Proc {
    child: Child,
    stdin: ChildStdin,
    gen: u64,
    started: Instant,
}

/// Atalho de teclado declarado por um plugin.
#[derive(Clone, Debug, PartialEq)]
pub struct PluginHotkey {
    pub plugin: String,
    pub plugin_name: String,
    pub key: String,
    pub command: String,
    pub title: String,
    pub description: String,
    /// "Win+V", ou "" sem atalho.
    pub value: String,
}

pub struct Slot {
    pub manifest: Manifest,
    pub dir: PathBuf,
    pub bundled: bool,
    pub state: RunState,
    pub view: View,
    pub commands: Vec<Command>,
    pub status: String,
    pub settings: Map<String, Value>,
    /// Logo SVG (ou nada: usa o glifo `icon`).
    pub logo: Option<String>,
    /// Opções de `Select` mandadas pelo plugin ("chave" ou "lista.campo").
    pub options: std::collections::HashMap<String, Vec<island_sdk::SettingOption>>,
    proc: Option<Proc>,
    failures: u32,
    restart_at: Option<Instant>,
}

impl Slot {
    pub fn id(&self) -> &str {
        &self.manifest.id
    }

    /// Configurações do manifesto com as opções de `Select` mandadas pelo plugin.
    pub fn settings_defs(&self) -> Vec<island_sdk::SettingDef> {
        fn apply(def: &mut island_sdk::SettingDef, key: String, opts: &std::collections::HashMap<String, Vec<island_sdk::SettingOption>>) {
            match &mut def.kind {
                island_sdk::SettingKind::Select { options, .. } => {
                    if let Some(o) = opts.get(&key) {
                        *options = o.clone();
                    }
                }
                island_sdk::SettingKind::List { fields, .. } => {
                    for f in fields {
                        let k = format!("{key}.{}", f.key);
                        apply(f, k, opts);
                    }
                }
                _ => {}
            }
        }
        let mut defs = self.manifest.settings.clone();
        for d in &mut defs {
            let key = d.key.clone();
            apply(d, key, &self.options);
        }
        defs
    }

    fn exe(&self) -> PathBuf {
        let main = Path::new(&self.manifest.main);
        if main.is_absolute() {
            return main.to_path_buf();
        }
        let local = self.dir.join(main);
        if local.exists() {
            return local;
        }
        // Plugins de desenvolvimento: o executável também pode estar ao lado da ilha.
        exe_dir().join(main)
    }
}

/// O que mudou depois de processar a caixa de entrada.
#[derive(Default)]
pub struct Changes {
    pub content: bool,
    pub alerts: Vec<(String, Alert)>,
    pub dismissed: Vec<(String, String)>,
    pub commands: bool,
    /// Status, estado ou configurações de algum plugin (a tela de configurações redesenha).
    pub info: bool,
    /// Algum plugin caiu e deve reiniciar daqui a pouco.
    pub restart_pending: bool,
}

/// Um nó de algum plugin, já com o dono.
#[derive(Clone)]
pub struct Placed {
    pub plugin: String,
    pub node: Node,
}

/// O que a ilha mostra, composto a partir de todos os plugins.
#[derive(Clone, Default)]
pub struct Content {
    pub left: Vec<Placed>,
    pub right: Vec<Placed>,
    pub sections: Vec<Placed>,
    pub wants_visible: bool,
}

pub struct Host {
    hwnd: isize,
    job: Option<HANDLE>,
    pub slots: Vec<Slot>,
    next_gen: u64,
    island_state: IslandState,
}

pub fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_default()
}

fn plugins_dir() -> PathBuf {
    Config::data_dir().join("plugins")
}

fn settings_path(id: &str) -> PathBuf {
    Config::data_dir().join("plugin-data").join(format!("{id}.json"))
}

/// Acrescenta uma linha (com data e hora) ao log do plugin: o mesmo arquivo do stderr dele.
fn append_log(id: &str, message: &str) {
    use std::io::Write;
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    let line = format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}  {}\n",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, message
    );
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(log_path(id)) {
        let _ = f.write_all(line.as_bytes());
    }
}

fn log_path(id: &str) -> PathBuf {
    Config::data_dir().join("logs").join(format!("{id}.log"))
}

/// Id seguro para nome de pasta/arquivo.
fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn create_job() -> Option<HANDLE> {
    unsafe {
        let job = CreateJobObjectW(None, None).ok()?;
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags =
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK;
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const _,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
        .ok()?;
        Some(job)
    }
}

/// Lê os manifestos disponíveis: os embutidos e os instalados (estes vencem num conflito).
fn discover() -> Vec<(Manifest, PathBuf, bool, Option<String>)> {
    let mut found: Vec<(Manifest, PathBuf, bool, Option<String>)> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(plugins_dir()) {
        let mut dirs: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
        dirs.sort();
        for dir in dirs {
            let Ok(text) = std::fs::read_to_string(dir.join("plugin.json")) else { continue };
            match serde_json::from_str::<Manifest>(&text) {
                Ok(m) if valid_id(&m.id) && !found.iter().any(|(f, ..)| f.id == m.id) => {
                    let logo = read_logo(&m, &dir);
                    found.push((m, dir, false, logo))
                }
                Ok(_) => {}
                Err(e) => eprintln!("plugin.json inválido em {}: {e}", dir.display()),
            }
        }
    }
    let mut bundled: Vec<(Manifest, PathBuf, bool, Option<String>)> = BUNDLED
        .iter()
        .filter_map(|(text, logo)| serde_json::from_str::<Manifest>(text).ok().map(|m| (m, *logo)))
        .filter(|(m, _)| !found.iter().any(|(f, ..)| f.id == m.id))
        .map(|(m, logo)| (m, exe_dir(), true, Some(logo.to_string())))
        .collect();
    bundled.append(&mut found);
    bundled
}

fn load_settings(manifest: &Manifest) -> Map<String, Value> {
    let mut settings = manifest.default_settings();
    if let Some(Value::Object(saved)) = std::fs::read_to_string(settings_path(&manifest.id))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
    {
        for (k, v) in saved {
            settings.insert(k, v);
        }
    }
    settings
}

fn save_settings(id: &str, settings: &Map<String, Value>) {
    let path = settings_path(id);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(text) = serde_json::to_string_pretty(settings) {
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
}

fn reader_thread(hwnd: isize, id: String, gen: u64, stdout: std::process::ChildStdout) {
    let push = |incoming: Incoming| {
        if let Ok(mut inbox) = INBOX.lock() {
            inbox.push_back((id.clone(), gen, incoming));
        }
        unsafe {
            let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_PLUGIN, WPARAM(0), LPARAM(0));
        }
    };
    let reader = BufReader::with_capacity(64 * 1024, stdout);
    for line in reader.lines() {
        let Ok(line) = line else { break };
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        match serde_json::from_str::<PluginMsg>(line) {
            Ok(msg) => push(Incoming::Msg(msg)),
            Err(e) => eprintln!("[{id}] mensagem inválida: {e}"),
        }
    }
    push(Incoming::Exited);
}

impl Host {
    pub fn new(hwnd: HWND, config: &Config) -> Self {
        let mut host = Self {
            hwnd: hwnd.0 as isize,
            job: create_job(),
            slots: Vec::new(),
            next_gen: 1,
            island_state: IslandState::Hidden,
        };
        host.rescan(config);
        host
    }

    /// Relê os plugins disponíveis: inicia os novos ligados e para os removidos/desligados.
    pub fn rescan(&mut self, config: &Config) {
        let found = discover();
        // Remove os que sumiram.
        let mut i = 0;
        while i < self.slots.len() {
            if found.iter().any(|(m, ..)| m.id == self.slots[i].manifest.id) {
                i += 1;
            } else {
                self.stop_index(i);
                self.slots.remove(i);
            }
        }
        for (manifest, dir, bundled, logo) in found {
            if let Some(slot) = self.slots.iter_mut().find(|s| s.manifest.id == manifest.id) {
                slot.manifest = manifest;
                slot.dir = dir;
                slot.bundled = bundled;
                slot.logo = logo;
                continue;
            }
            let settings = load_settings(&manifest);
            self.slots.push(Slot {
                manifest,
                dir,
                bundled,
                state: RunState::Stopped,
                view: View::default(),
                commands: Vec::new(),
                status: String::new(),
                settings,
                logo,
                options: Default::default(),
                proc: None,
                failures: 0,
                restart_at: None,
            });
        }
        for i in 0..self.slots.len() {
            let enabled = config.plugin_enabled(self.slots[i].id());
            match (enabled, self.slots[i].proc.is_some()) {
                (true, false) if self.slots[i].state != RunState::Failed => self.start_index(i),
                (false, true) => self.stop_index(i),
                _ => {}
            }
        }
    }

    fn index(&self, id: &str) -> Option<usize> {
        self.slots.iter().position(|s| s.manifest.id == id)
    }

    fn start_index(&mut self, i: usize) {
        let gen = self.next_gen;
        self.next_gen += 1;
        let slot = &mut self.slots[i];
        let exe = slot.exe();
        if !exe.exists() {
            slot.state = RunState::Missing;
            slot.status = format!("Executável não encontrado: {}", exe.display());
            return;
        }
        let log = log_path(&slot.manifest.id);
        if let Some(dir) = log.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let stderr = std::fs::File::create(&log).map(Stdio::from).unwrap_or_else(|_| Stdio::null());
        let spawned = Process::new(&exe)
            .args(&slot.manifest.args)
            .current_dir(&slot.dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(stderr)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
        let mut child = match spawned {
            Ok(child) => child,
            Err(e) => {
                slot.state = RunState::Failed;
                slot.status = format!("Não foi possível iniciar: {e}");
                return;
            }
        };
        if let Some(job) = self.job {
            unsafe {
                let _ = AssignProcessToJobObject(job, HANDLE(child.as_raw_handle()));
            }
        }
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            let _ = child.kill();
            return;
        };
        let (hwnd, id) = (self.hwnd, slot.manifest.id.clone());
        std::thread::spawn(move || reader_thread(hwnd, id, gen, stdout));
        slot.proc = Some(Proc { child, stdin, gen, started: Instant::now() });
        slot.state = RunState::Running;
        slot.status.clear();
        slot.restart_at = None;
        let init = HostMsg::Init {
            api: island_sdk::API_VERSION,
            plugin_id: slot.manifest.id.clone(),
            settings: Value::Object(slot.settings.clone()),
            host_exe: std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default(),
            data_dir: Config::data_dir().display().to_string(),
        };
        let state = HostMsg::Island { state: self.island_state };
        self.send_index(i, &init);
        self.send_index(i, &state);
    }

    fn stop_index(&mut self, i: usize) {
        let slot = &mut self.slots[i];
        if let Some(mut proc) = slot.proc.take() {
            let line = serde_json::to_string(&HostMsg::Shutdown).unwrap_or_default();
            let _ = writeln!(proc.stdin, "{line}");
            let _ = proc.stdin.flush();
            drop(proc.stdin);
            // Dá um instante para sair sozinho; depois encerra.
            let deadline = Instant::now() + Duration::from_millis(300);
            loop {
                match proc.child.try_wait() {
                    Ok(Some(_)) => break,
                    _ if Instant::now() >= deadline => {
                        let _ = proc.child.kill();
                        let _ = proc.child.wait();
                        break;
                    }
                    _ => std::thread::sleep(Duration::from_millis(15)),
                }
            }
        }
        slot.state = RunState::Stopped;
        slot.view = View::default();
        slot.commands.clear();
        slot.restart_at = None;
    }

    fn send_index(&mut self, i: usize, msg: &HostMsg) {
        let Some(proc) = self.slots[i].proc.as_mut() else { return };
        let Ok(line) = serde_json::to_string(msg) else { return };
        if writeln!(proc.stdin, "{line}").and_then(|_| proc.stdin.flush()).is_err() {
            // O processo morreu; a thread de leitura vai avisar.
        }
    }

    pub fn send(&mut self, id: &str, msg: &HostMsg) {
        if let Some(i) = self.index(id) {
            self.send_index(i, msg);
        }
    }

    /// Ação vinda da interface (nó clicado, comando da paleta, botão, alerta).
    pub fn action(&mut self, id: &str, action: &str, value: Value) {
        self.send(id, &HostMsg::Action { id: action.to_string(), value });
    }

    pub fn external(&mut self, id: &str, data: Value) {
        self.send(id, &HostMsg::External { data });
    }

    pub fn set_island_state(&mut self, state: IslandState) {
        if self.island_state == state {
            return;
        }
        self.island_state = state;
        for i in 0..self.slots.len() {
            self.send_index(i, &HostMsg::Island { state });
        }
    }

    /// A paleta abriu ou fechou: avisa os plugins (para atualizarem comandos que envelhecem).
    pub fn set_palette_open(&mut self, open: bool) {
        for i in 0..self.slots.len() {
            self.send_index(i, &HostMsg::Palette { open });
        }
    }

    /// Clique "principal" (tocar/pausar): vai ao plugin de maior prioridade que o oferece.
    pub fn primary(&mut self) -> bool {
        let target = self
            .slots
            .iter()
            .enumerate()
            .filter(|(_, s)| s.proc.is_some() && s.view.primary)
            .max_by_key(|(_, s)| s.view.priority)
            .map(|(i, _)| i);
        match target {
            Some(i) => {
                self.send_index(i, &HostMsg::Primary);
                true
            }
            None => false,
        }
    }

    /// Processa as mensagens que chegaram dos plugins.
    pub fn drain(&mut self) -> Changes {
        let incoming: Vec<_> = INBOX.lock().map(|mut q| q.drain(..).collect()).unwrap_or_default();
        let mut changes = Changes::default();
        for (id, gen, msg) in incoming {
            let Some(i) = self.index(&id) else { continue };
            // Mensagem de um processo antigo (já reiniciado/parado).
            if self.slots[i].proc.as_ref().map(|p| p.gen) != Some(gen) {
                continue;
            }
            match msg {
                Incoming::Msg(PluginMsg::View(view)) => {
                    if self.slots[i].view != view {
                        self.slots[i].view = view;
                        changes.content = true;
                    }
                }
                Incoming::Msg(PluginMsg::Commands { items }) => {
                    self.slots[i].commands = items;
                    changes.commands = true;
                }
                Incoming::Msg(PluginMsg::Alert(alert)) => changes.alerts.push((id, alert)),
                Incoming::Msg(PluginMsg::Dismiss { id: alert }) => changes.dismissed.push((id, alert)),
                Incoming::Msg(PluginMsg::SetSettings { settings }) => {
                    if let Value::Object(values) = settings {
                        let slot = &mut self.slots[i];
                        for (k, v) in values {
                            slot.settings.insert(k, v);
                        }
                        save_settings(&id, &slot.settings);
                        changes.info = true;
                    }
                }
                Incoming::Msg(PluginMsg::Status { text }) => {
                    self.slots[i].status = text;
                    changes.info = true;
                }
                Incoming::Msg(PluginMsg::Log { message }) => append_log(&id, &message),
                Incoming::Msg(PluginMsg::Options { key, options }) => {
                    self.slots[i].options.insert(key, options);
                    changes.info = true;
                }
                Incoming::Exited => {
                    let slot = &mut self.slots[i];
                    let Some(mut proc) = slot.proc.take() else { continue };
                    let _ = proc.child.wait();
                    let quick = proc.started.elapsed() < STABLE_AFTER;
                    slot.failures = if quick { slot.failures + 1 } else { 1 };
                    slot.view = View::default();
                    slot.commands.clear();
                    changes.content = true;
                    changes.commands = true;
                    changes.info = true;
                    if slot.failures >= MAX_FAILURES {
                        slot.state = RunState::Failed;
                        slot.status = format!(
                            "Parou {} vezes seguidas. Veja o log em {}",
                            slot.failures,
                            log_path(&id).display()
                        );
                    } else {
                        slot.state = RunState::Stopped;
                        slot.restart_at = Some(Instant::now() + Duration::from_secs(2 * slot.failures as u64));
                        changes.restart_pending = true;
                    }
                }
            }
        }
        changes
    }

    /// Reinicia os plugins que caíram e já esperaram o bastante. Retorna `true` se ainda
    /// há algum esperando.
    pub fn restart_due(&mut self) -> bool {
        let now = Instant::now();
        let mut pending = false;
        for i in 0..self.slots.len() {
            match self.slots[i].restart_at {
                Some(at) if at <= now => self.start_index(i),
                Some(_) => pending = true,
                None => {}
            }
        }
        pending
    }

    /// Liga ou desliga um plugin (a configuração já foi atualizada por quem chama).
    pub fn set_enabled(&mut self, id: &str, enabled: bool) {
        let Some(i) = self.index(id) else { return };
        if enabled {
            self.slots[i].failures = 0;
            if self.slots[i].proc.is_none() {
                self.start_index(i);
            }
        } else {
            self.stop_index(i);
        }
    }

    pub fn restart(&mut self, id: &str) {
        if let Some(i) = self.index(id) {
            self.stop_index(i);
            self.slots[i].failures = 0;
            self.start_index(i);
        }
    }

    /// Altera uma configuração de um plugin (tela de configurações).
    pub fn set_setting(&mut self, id: &str, key: &str, value: Value) {
        let Some(i) = self.index(id) else { return };
        let slot = &mut self.slots[i];
        slot.settings.insert(key.to_string(), value);
        save_settings(id, &slot.settings);
        let msg = HostMsg::Settings { settings: Value::Object(slot.settings.clone()) };
        self.send_index(i, &msg);
    }

    /// Compõe o conteúdo da ilha a partir das views de todos os plugins.
    pub fn content(&self) -> Content {
        let mut running: Vec<&Slot> = self.slots.iter().filter(|s| s.proc.is_some()).collect();
        // Estável: em empate, vale a ordem do catálogo.
        running.sort_by_key(|s| std::cmp::Reverse(s.view.priority));
        let views: Vec<(&str, &View)> = running.iter().map(|s| (s.id(), &s.view)).collect();
        let chosen = compose_compact(&views);
        let mut content = Content::default();
        let mut right: Vec<Placed> = Vec::new();
        for (slot, compact) in running.iter().zip(chosen) {
            if let Some(compact) = compact {
                for node in &compact.left {
                    content.left.push(Placed { plugin: slot.id().to_string(), node: node.clone() });
                }
                // Direita: o de maior prioridade fica mais perto da borda (no fim).
                let mut nodes: Vec<Placed> = compact
                    .right
                    .iter()
                    .map(|n| Placed { plugin: slot.id().to_string(), node: n.clone() })
                    .collect();
                nodes.append(&mut right);
                right = nodes;
            }
            if let Some(section) = &slot.view.expanded {
                content.sections.push(Placed { plugin: slot.id().to_string(), node: section.clone() });
            }
            content.wants_visible |= slot.view.wants_visible;
        }
        content.right = right;
        content
    }

    /// Atalhos (`SettingKind::Hotkey`) dos plugins rodando, com o valor gravado.
    pub fn hotkey_defs(&self) -> Vec<PluginHotkey> {
        let mut out = Vec::new();
        for slot in self.slots.iter().filter(|s| s.proc.is_some()) {
            for def in &slot.manifest.settings {
                if let island_sdk::SettingKind::Hotkey { command, default } = &def.kind {
                    let value = slot.settings.get(&def.key).and_then(Value::as_str).unwrap_or(default).to_string();
                    out.push(PluginHotkey {
                        plugin: slot.id().to_string(),
                        plugin_name: slot.manifest.name.clone(),
                        key: def.key.clone(),
                        command: command.clone(),
                        title: def.title.clone(),
                        description: def.description.clone(),
                        value,
                    });
                }
            }
        }
        out
    }

    /// Comandos de todos os plugins rodando, com o dono.
    pub fn commands(&self) -> Vec<(String, String, Command)> {
        self.slots
            .iter()
            .filter(|s| s.proc.is_some())
            .flat_map(|s| s.commands.iter().map(move |c| (s.id().to_string(), s.manifest.name.clone(), c.clone())))
            .collect()
    }

    /// Instala um plugin a partir de uma pasta com `plugin.json` (copia para a pasta de
    /// plugins). Retorna o id.
    pub fn install_from(&mut self, source: &Path, config: &Config) -> Result<String, String> {
        let text = std::fs::read_to_string(source.join("plugin.json"))
            .map_err(|_| "A pasta escolhida não tem um plugin.json.".to_string())?;
        let manifest: Manifest = serde_json::from_str(&text).map_err(|e| format!("plugin.json inválido: {e}"))?;
        if !valid_id(&manifest.id) {
            return Err("O id do plugin só pode ter letras, números, - e _.".into());
        }
        let target = plugins_dir().join(&manifest.id);
        if let Some(i) = self.index(&manifest.id) {
            self.stop_index(i);
        }
        if target.exists() {
            std::fs::remove_dir_all(&target).map_err(|e| format!("Não foi possível substituir: {e}"))?;
        }
        copy_dir(source, &target).map_err(|e| format!("Não foi possível copiar: {e}"))?;
        self.rescan(config);
        Ok(manifest.id)
    }

    /// Instala de um pacote: `.zip`, `plugin.json` ou a pasta do plugin.
    pub fn install_package(&mut self, path: &Path, config: &Config) -> Result<String, String> {
        let is_zip = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("zip"));
        if path.is_dir() {
            return self.install_checked(path, config);
        }
        if path.file_name().is_some_and(|n| n.eq_ignore_ascii_case("plugin.json")) {
            return self.install_checked(path.parent().unwrap_or(path), config);
        }
        if !is_zip {
            return Err("Escolha um .zip, um plugin.json ou a pasta do plugin.".into());
        }
        let temp = std::env::temp_dir().join(format!(
            "dynamic-island-install-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)
        ));
        let result = (|| {
            extract_zip(path, &temp)?;
            let dir = find_manifest_dir(&temp).ok_or("O .zip não tem um plugin.json (na raiz ou numa pasta).")?;
            self.install_checked(&dir, config)
        })();
        let _ = std::fs::remove_dir_all(&temp);
        result
    }

    /// `install_from`, conferindo antes que o executável está no pacote.
    fn install_checked(&mut self, dir: &Path, config: &Config) -> Result<String, String> {
        let text = std::fs::read_to_string(dir.join("plugin.json"))
            .map_err(|_| "A pasta escolhida não tem um plugin.json.".to_string())?;
        let manifest: Manifest = serde_json::from_str(&text).map_err(|e| format!("plugin.json inválido: {e}"))?;
        let main = Path::new(&manifest.main);
        if manifest.main.trim().is_empty() || (!main.is_absolute() && !dir.join(main).is_file()) {
            return Err(format!("O pacote não tem o executável \"{}\" que o plugin.json indica.", manifest.main));
        }
        self.install_from(dir, config)
    }

    /// Remove um plugin instalado pelo usuário (os que vêm com a ilha só podem ser desligados).
    pub fn uninstall(&mut self, id: &str, config: &Config) -> Result<(), String> {
        let Some(i) = self.index(id) else { return Err("Plugin não encontrado.".into()) };
        if self.slots[i].bundled {
            return Err("Plugins que vêm com a ilha podem ser desligados, não removidos.".into());
        }
        self.stop_index(i);
        let dir = self.slots[i].dir.clone();
        std::fs::remove_dir_all(&dir).map_err(|e| format!("Não foi possível remover: {e}"))?;
        self.rescan(config);
        Ok(())
    }

    pub fn shutdown(&mut self) {
        for i in 0..self.slots.len() {
            self.stop_index(i);
        }
    }
}

/// Extrai um .zip com o `tar.exe` do Windows (bsdtar: recusa caminhos com ".." e absolutos).
fn extract_zip(zip: &Path, to: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    std::fs::create_dir_all(to).map_err(|e| format!("Não foi possível criar a pasta temporária: {e}"))?;
    let system = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let tar = system.join("System32").join("tar.exe");
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let out = std::process::Command::new(&tar)
        .arg("-xf")
        .arg(zip)
        .arg("-C")
        .arg(to)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("Não foi possível abrir o .zip ({}): {e}", tar.display()))?;
    if !out.status.success() {
        let msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(format!("Não foi possível extrair o .zip: {msg}"));
    }
    Ok(())
}

/// Pasta com o plugin.json: a raiz ou, como nos .zip feitos de uma pasta, a única subpasta
/// (até dois níveis).
fn find_manifest_dir(root: &Path) -> Option<PathBuf> {
    if root.join("plugin.json").is_file() {
        return Some(root.to_path_buf());
    }
    let dirs: Vec<PathBuf> = std::fs::read_dir(root).ok()?.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
    let mut found: Vec<PathBuf> = Vec::new();
    for d in &dirs {
        if d.join("plugin.json").is_file() {
            found.push(d.clone());
        } else if dirs.len() == 1 {
            if let Some(inner) = std::fs::read_dir(d).ok().into_iter().flatten().flatten().map(|e| e.path()).find(|p| p.join("plugin.json").is_file()) {
                found.push(inner);
            }
        }
    }
    (found.len() == 1).then(|| found.remove(0))
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

pub fn plugins_folder() -> PathBuf {
    plugins_dir()
}

pub fn log_file(id: &str) -> PathBuf {
    log_path(id)
}

/// Que conteúdo de cada plugin entra na ilha compacta (na ordem de `views`, já por
/// prioridade): `compact_shared` quando outro plugin (que não seja de fundo) também mostra algo;
/// e o lado esquerdo dos plugins de fundo (`ambient`) só sem ninguém mais à esquerda.
fn compose_compact(views: &[(&str, &View)]) -> Vec<Option<Compact>> {
    let has_compact = |v: &View| !v.ambient && v.compact.as_ref().is_some_and(|c| !c.is_empty());
    let mut chosen: Vec<Option<Compact>> = views
        .iter()
        .map(|(id, view)| {
            let others = views.iter().any(|(o, v)| o != id && has_compact(v));
            let compact = if others { view.compact_shared.as_ref().or(view.compact.as_ref()) } else { view.compact.as_ref() };
            compact.cloned()
        })
        .collect();
    let left_taken = views.iter().zip(&chosen).any(|((_, v), c)| !v.ambient && c.as_ref().is_some_and(|c| !c.left.is_empty()));
    if left_taken {
        for ((_, v), c) in views.iter().zip(chosen.iter_mut()) {
            if let (true, Some(c)) = (v.ambient, c.as_mut()) {
                c.left.clear();
            }
        }
    }
    chosen
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compacta_de_fundo() {
        use island_sdk::ui::text;
        use island_sdk::TextStyle;
        let side = |s: &str| vec![text(s, TextStyle::Body)];
        let media = View { compact: Some(Compact { left: side("capa"), right: side("eq") }), priority: 50, ..Default::default() };
        let dev = View { compact: Some(Compact { left: side("branch"), right: vec![] }), ambient: true, priority: 30, ..Default::default() };
        let sysmon = View {
            compact: Some(Compact { left: vec![], right: side("anel") }),
            compact_shared: Some(Compact::default()),
            priority: 10,
            ..Default::default()
        };
        // Sem mídia: o dev fica à esquerda e o sysmon continua com o conjunto "sozinho".
        let out = compose_compact(&[("dev", &dev), ("sysmon", &sysmon)]);
        assert_eq!(out[0].as_ref().unwrap().left.len(), 1);
        assert_eq!(out[1].as_ref().unwrap().right.len(), 1);
        // Com mídia: o dev cede a esquerda; o sysmon vê outro plugin e usa o compartilhado.
        let out = compose_compact(&[("media", &media), ("dev", &dev), ("sysmon", &sysmon)]);
        assert_eq!(out[0].as_ref().unwrap().left.len(), 1);
        assert!(out[1].as_ref().unwrap().left.is_empty());
        assert!(out[2].as_ref().unwrap().right.is_empty());
    }


    #[test]
    fn acha_o_manifesto_no_pacote() {
        let root = std::env::temp_dir().join(format!("island-pkg-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        // Uma pasta só dentro do .zip (o comum ao compactar a pasta do plugin).
        std::fs::create_dir_all(root.join("a/meu-plugin")).unwrap();
        std::fs::write(root.join("a/meu-plugin/plugin.json"), "{}").unwrap();
        assert_eq!(find_manifest_dir(&root.join("a")), Some(root.join("a/meu-plugin")));
        // Na raiz.
        std::fs::create_dir_all(root.join("b")).unwrap();
        std::fs::write(root.join("b/plugin.json"), "{}").unwrap();
        assert_eq!(find_manifest_dir(&root.join("b")), Some(root.join("b")));
        // Dois níveis (pasta/versão/plugin.json).
        std::fs::create_dir_all(root.join("c/pacote/v1")).unwrap();
        std::fs::write(root.join("c/pacote/v1/plugin.json"), "{}").unwrap();
        assert_eq!(find_manifest_dir(&root.join("c")), Some(root.join("c/pacote/v1")));
        // Nenhum ou ambíguo.
        std::fs::create_dir_all(root.join("d/x")).unwrap();
        assert_eq!(find_manifest_dir(&root.join("d")), None);
        std::fs::create_dir_all(root.join("e/p1")).unwrap();
        std::fs::create_dir_all(root.join("e/p2")).unwrap();
        std::fs::write(root.join("e/p1/plugin.json"), "{}").unwrap();
        std::fs::write(root.join("e/p2/plugin.json"), "{}").unwrap();
        assert_eq!(find_manifest_dir(&root.join("e")), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn extrai_zip_com_o_tar_do_windows() {
        let root = std::env::temp_dir().join(format!("island-zip-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src/meu-plugin")).unwrap();
        std::fs::write(root.join("src/meu-plugin/plugin.json"), r#"{"id":"x"}"#).unwrap();
        let tar = PathBuf::from(std::env::var("SystemRoot").unwrap()).join("System32/tar.exe");
        let ok = std::process::Command::new(tar)
            .args(["-a", "-cf"])
            .arg(root.join("p.zip"))
            .arg("-C")
            .arg(root.join("src"))
            .arg("meu-plugin")
            .status()
            .unwrap()
            .success();
        assert!(ok);
        extract_zip(&root.join("p.zip"), &root.join("out")).unwrap();
        assert_eq!(find_manifest_dir(&root.join("out")), Some(root.join("out/meu-plugin")));
        let _ = std::fs::remove_dir_all(&root);
    }
}
