//! Plugin "Recursos do sistema": CPU, memória, GPU, rede, armazenamento e bateria em
//! medidores circulares (a ilha pinta cada anel de verde a vermelho conforme ele enche).
//!
//! Só mede com a ilha à vista: escondida, o processo fica parado esperando mensagens. Cada
//! lista (ilha compacta sem música, com música, expandida) tem seus próprios medidores.

#![windows_subsystem = "windows"]

mod power;

use std::time::{Duration, Instant};

use island_sdk::ui::*;
use island_sdk::{
    run, setting, Alert, Command, Compact, Ctx, Event, HostMsg, IslandState, Node, NodeKind, TextStyle, Value, View,
};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::FILETIME;
use windows::Win32::NetworkManagement::IpHelper::{FreeMibTable, GetIfTable2, MIB_IF_TABLE2};
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::Win32::System::Performance::{
    PdhAddEnglishCounterW, PdhCollectQueryData, PdhGetFormattedCounterArrayW, PdhOpenQueryW, PDH_FMT_COUNTERVALUE_ITEM_W,
    PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA,
};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::GetSystemTimes;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

const IF_TYPE_SOFTWARE_LOOPBACK: u32 = 24;
const IF_TYPE_TUNNEL: u32 = 131;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Metric {
    Cpu,
    Ram,
    Gpu,
    Net,
    Disk,
    Battery,
}

impl Metric {
    fn parse(s: &str) -> Option<Metric> {
        Some(match s {
            "cpu" => Metric::Cpu,
            "ram" => Metric::Ram,
            "gpu" => Metric::Gpu,
            "net" => Metric::Net,
            "disk" => Metric::Disk,
            "battery" => Metric::Battery,
            _ => return None,
        })
    }

    /// Ícone (Segoe Fluent Icons) que identifica a métrica no anel pequeno.
    fn glyph(self) -> &'static str {
        match self {
            Metric::Cpu => "E950",     // chip
            Metric::Ram => "E964",     // pente de memória
            Metric::Gpu => "EEA0",     // placa de vídeo
            Metric::Net => "E968",     // rede
            Metric::Disk => "EDA2",    // disco
            Metric::Battery => "E83F", // bateria
        }
    }

    fn key(self) -> &'static str {
        match self {
            Metric::Cpu => "cpu",
            Metric::Ram => "ram",
            Metric::Gpu => "gpu",
            Metric::Net => "net",
            Metric::Disk => "disk",
            Metric::Battery => "battery",
        }
    }

    fn caption(self) -> &'static str {
        match self {
            Metric::Cpu => "CPU",
            Metric::Ram => "RAM",
            Metric::Gpu => "GPU",
            Metric::Net => "Rede",
            Metric::Disk => "Disco",
            Metric::Battery => "Bateria",
        }
    }
}

struct Settings {
    compact_idle: Vec<Metric>,
    compact_playing: Vec<Metric>,
    expanded: Vec<Metric>,
    interval: Duration,
    drives: Vec<char>,
    power: power::Rules,
    power_alerts: bool,
}

impl Settings {
    fn from(v: &Value) -> Self {
        let list = |key: &str, default: &[&str]| -> Vec<Metric> {
            let raw: Vec<String> = setting(v, key, default.iter().map(|s| s.to_string()).collect());
            raw.iter().filter_map(|s| Metric::parse(s)).collect()
        };
        let drives: String = setting(v, "drives", "C".to_string());
        let mut drives: Vec<char> = drives
            .split([',', ';', ' '])
            .filter_map(|d| d.trim().chars().next())
            .filter(|c| c.is_ascii_alphabetic())
            .map(|c| c.to_ascii_uppercase())
            .collect();
        if drives.is_empty() {
            drives.push('C');
        }
        Self {
            compact_idle: list("compact_idle", &["cpu", "ram"]),
            compact_playing: list("compact_playing", &["cpu"]),
            expanded: list("expanded", &["cpu", "ram", "gpu", "net", "disk"]),
            interval: Duration::from_secs_f64(setting(v, "interval", 1.0f64).clamp(0.5, 10.0)),
            drives,
            power: power::Rules {
                charger: setting(v, "charger_alerts", true),
                low: Some(setting(v, "low_pct", 20.0f64).clamp(0.0, 100.0) as u8).filter(|p| *p > 0),
                critical: Some(setting(v, "critical_pct", 10.0f64).clamp(0.0, 100.0) as u8).filter(|p| *p > 0),
                full: setting(v, "full_alert", false),
            },
            power_alerts: setting(v, "power_alerts", true),
        }
    }

    fn uses(&self, m: Metric) -> bool {
        self.compact_idle.contains(&m) || self.compact_playing.contains(&m) || self.expanded.contains(&m)
    }
}

// --- Leituras ---------------------------------------------------------------------------------

#[derive(Clone, Default)]
struct Reading {
    cpu: f32,
    ram: f32,
    ram_used_gb: f64,
    ram_total_gb: f64,
    gpu: Option<f32>,
    /// Bytes/s (recebidos, enviados) e fração do link.
    net_down: f64,
    net_up: f64,
    net_frac: f32,
    /// Unidade mais cheia: (letra, fração usada, GB livres).
    disk: Option<(char, f32, f64)>,
    /// (fração, carregando).
    battery: Option<(f32, bool)>,
}

struct Sampler {
    cpu_prev: Option<(u64, u64)>,
    net_prev: Option<(Instant, u64, u64)>,
    gpu: Option<Gpu>,
    gpu_failed: bool,
}

struct Gpu {
    query: PDH_HQUERY,
    counter: PDH_HCOUNTER,
}

fn ft(f: FILETIME) -> u64 {
    (f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64
}

impl Sampler {
    fn new() -> Self {
        Self { cpu_prev: None, net_prev: None, gpu: None, gpu_failed: false }
    }

    /// Lê os contadores sem publicar: base para a próxima diferença (CPU, rede, GPU).
    fn prime(&mut self, s: &Settings) {
        let _ = self.cpu();
        let _ = self.net();
        if s.uses(Metric::Gpu) {
            let _ = self.gpu();
        }
    }

    fn sample(&mut self, s: &Settings) -> Reading {
        let mut r = Reading { cpu: self.cpu(), ..Default::default() };
        unsafe {
            let mut mem = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
            if GlobalMemoryStatusEx(&mut mem).is_ok() && mem.ullTotalPhys > 0 {
                let used = mem.ullTotalPhys - mem.ullAvailPhys;
                r.ram = used as f32 / mem.ullTotalPhys as f32;
                r.ram_used_gb = used as f64 / 1073741824.0;
                r.ram_total_gb = mem.ullTotalPhys as f64 / 1073741824.0;
            }
        }
        if s.uses(Metric::Gpu) {
            r.gpu = self.gpu();
        }
        if s.uses(Metric::Net) {
            let (down, up, frac) = self.net();
            r.net_down = down;
            r.net_up = up;
            r.net_frac = frac;
        }
        if s.uses(Metric::Disk) {
            r.disk = s
                .drives
                .iter()
                .filter_map(|&d| disk(d).map(|(frac, free)| (d, frac, free)))
                .max_by(|a, b| a.1.total_cmp(&b.1));
        }
        if s.uses(Metric::Battery) {
            r.battery = battery();
        }
        r
    }

    fn cpu(&mut self) -> f32 {
        let (mut idle, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
        if unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) }.is_err() {
            return 0.0;
        }
        // O tempo de kernel já inclui o ocioso.
        let (idle, total) = (ft(idle), ft(kernel) + ft(user));
        let usage = match self.cpu_prev {
            Some((pi, pt)) if total > pt => 1.0 - (idle.saturating_sub(pi)) as f32 / (total - pt) as f32,
            _ => 0.0,
        };
        self.cpu_prev = Some((idle, total));
        usage.clamp(0.0, 1.0)
    }

    /// (bytes/s recebidos, enviados, fração do link mais rápido).
    fn net(&mut self) -> (f64, f64, f32) {
        let (mut inb, mut outb, mut link) = (0u64, 0u64, 0u64);
        unsafe {
            let mut table: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
            if GetIfTable2(&mut table).is_err() || table.is_null() {
                return (0.0, 0.0, 0.0);
            }
            let count = (*table).NumEntries as usize;
            let rows = std::slice::from_raw_parts((*table).Table.as_ptr(), count);
            for row in rows {
                let hardware = row.InterfaceAndOperStatusFlags._bitfield & 1 != 0;
                if !hardware
                    || row.OperStatus != IfOperStatusUp
                    || row.Type == IF_TYPE_SOFTWARE_LOOPBACK
                    || row.Type == IF_TYPE_TUNNEL
                {
                    continue;
                }
                inb += row.InOctets;
                outb += row.OutOctets;
                link = link.max(row.ReceiveLinkSpeed.max(row.TransmitLinkSpeed));
            }
            FreeMibTable(table as *const _);
        }
        let now = Instant::now();
        let result = match self.net_prev {
            Some((t, pi, po)) => {
                let dt = now.duration_since(t).as_secs_f64().max(0.05);
                let down = inb.saturating_sub(pi) as f64 / dt;
                let up = outb.saturating_sub(po) as f64 / dt;
                // Fração do link (bits/s); links enormes viram uma barra quase vazia, que é a
                // verdade. Sem link conhecido, 100 Mbit/s.
                let capacity = if link > 0 { link as f64 / 8.0 } else { 12_500_000.0 };
                (down, up, ((down + up) / capacity).clamp(0.0, 1.0) as f32)
            }
            None => (0.0, 0.0, 0.0),
        };
        self.net_prev = Some((now, inb, outb));
        result
    }

    /// Soma do uso dos motores 3D da GPU (como o Gerenciador de Tarefas), 0..1.
    fn gpu(&mut self) -> Option<f32> {
        if self.gpu_failed {
            return None;
        }
        if self.gpu.is_none() {
            unsafe {
                let mut query = PDH_HQUERY::default();
                let mut counter = PDH_HCOUNTER::default();
                if PdhOpenQueryW(PCWSTR::null(), 0, &mut query) != 0
                    || PdhAddEnglishCounterW(query, w!("\\GPU Engine(*engtype_3D)\\Utilization Percentage"), 0, &mut counter) != 0
                {
                    self.gpu_failed = true;
                    return None;
                }
                let _ = PdhCollectQueryData(query);
                self.gpu = Some(Gpu { query, counter });
                return Some(0.0);
            }
        }
        let gpu = self.gpu.as_ref()?;
        unsafe {
            if PdhCollectQueryData(gpu.query) != 0 {
                return Some(0.0);
            }
            let (mut size, mut count) = (0u32, 0u32);
            let status = PdhGetFormattedCounterArrayW(gpu.counter, PDH_FMT_DOUBLE, &mut size, &mut count, None);
            if status != PDH_MORE_DATA || size == 0 {
                return Some(0.0);
            }
            // u64 garante o alinhamento dos itens.
            let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
            let items = buffer.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
            if PdhGetFormattedCounterArrayW(gpu.counter, PDH_FMT_DOUBLE, &mut size, &mut count, Some(items)) != 0 {
                return Some(0.0);
            }
            let total: f64 = std::slice::from_raw_parts(items, count as usize)
                .iter()
                .filter(|i| i.FmtValue.CStatus == 0)
                .map(|i| i.FmtValue.Anonymous.doubleValue)
                .sum();
            Some((total / 100.0).clamp(0.0, 1.0) as f32)
        }
    }
}

/// (fração usada, GB livres) de uma unidade.
fn disk(letter: char) -> Option<(f32, f64)> {
    let root = HSTRING::from(format!("{letter}:\\"));
    let (mut free, mut total, mut total_free) = (0u64, 0u64, 0u64);
    unsafe { GetDiskFreeSpaceExW(&root, Some(&mut free), Some(&mut total), Some(&mut total_free)).ok()? };
    (total > 0).then(|| (1.0 - total_free as f32 / total as f32, free as f64 / 1073741824.0))
}

fn battery() -> Option<(f32, bool)> {
    let mut status = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut status).ok()? };
    // 128 = sem bateria; 255 = desconhecido.
    if status.BatteryFlag == 128 || status.BatteryFlag == 255 || status.BatteryLifePercent > 100 {
        return None;
    }
    Some((status.BatteryLifePercent as f32 / 100.0, status.ACLineStatus == 1))
}

// --- Interface --------------------------------------------------------------------------------

fn rate_label(bytes: f64) -> String {
    let (value, unit) = if bytes >= 1_000_000_000.0 {
        (bytes / 1_000_000_000.0, "G")
    } else if bytes >= 1_000_000.0 {
        (bytes / 1_000_000.0, "M")
    } else if bytes >= 1_000.0 {
        (bytes / 1_000.0, "K")
    } else {
        return format!("{}B", bytes.round());
    };
    let text = if value < 10.0 { format!("{value:.1}") } else { format!("{}", value.round()) };
    format!("{}{unit}", text.replace('.', ","))
}

fn pct(f: f32) -> String {
    format!("{}%", (f * 100.0).round())
}

/// Valor (0..1), texto e cor fixa (a bateria vai ao contrário: vazia é que é ruim).
fn metric_value(m: Metric, r: &Reading) -> Option<(f32, String, Option<String>)> {
    Some(match m {
        Metric::Cpu => (r.cpu, pct(r.cpu), None),
        Metric::Ram => (r.ram, pct(r.ram), None),
        Metric::Gpu => {
            let g = r.gpu?;
            (g, pct(g), None)
        }
        Metric::Net => (r.net_frac.max(0.02), rate_label(r.net_down + r.net_up), Some("#60A5FA".into())),
        Metric::Disk => {
            let (_, frac, _) = r.disk?;
            (frac, pct(frac), None)
        }
        Metric::Battery => {
            let (frac, charging) = r.battery?;
            let color = if charging || frac > 0.4 {
                "#34D399"
            } else if frac > 0.2 {
                "#FBBF24"
            } else {
                "#F87171"
            };
            (frac, pct(frac), Some(color.into()))
        }
    })
}

/// Completa com espaços de largura de dígito (U+2007) à direita: "7%" ocupa o mesmo espaço
/// que "75%", e a ilha não muda de largura (nem balança) a cada atualização.
fn fixed_width(label: &str, chars: usize) -> String {
    let n = label.chars().count();
    let mut out = label.to_string();
    for _ in n..chars {
        out.push('\u{2007}');
    }
    out
}

fn ring(value: f32, size: f32, thickness: f32, color: Option<String>, label: Option<String>, caption: Option<String>) -> Node {
    node(NodeKind::Ring { value, size, thickness, color, label, icon: None, caption })
}

/// Medidor pequeno da ilha compacta: anel + valor.
fn compact_metric(m: Metric, r: &Reading) -> Option<Node> {
    let (value, label, color) = metric_value(m, r)?;
    let label = fixed_width(&label, if m == Metric::Net { 4 } else { 3 });
    Some(
        row_gap(
            4.0,
            vec![
                // Chave própria (não a do anel grande): senão a ilha trata os dois como o mesmo
                // elemento e o deforma entre 50 px e 26 px ao abrir/fechar. O ícone no meio diz
                // qual é a métrica.
                {
                    let mut r = ring(value, 26.0, 2.5, color, None, None).key(format!("cring-{}", m.key()));
                    if let NodeKind::Ring { icon, .. } = &mut r.kind {
                        *icon = Some(m.glyph().to_string());
                    }
                    r
                },
                text_color(label, TextStyle::Label, "#FFFFFFD9"),
            ],
        )
        .key(format!("c-{}", m.key())),
    )
}

fn compact(list: &[Metric], r: &Reading) -> Option<Compact> {
    let nodes: Vec<Node> = list.iter().filter_map(|&m| compact_metric(m, r)).collect();
    if nodes.is_empty() {
        return None;
    }
    Some(Compact { left: Vec::new(), right: vec![row_gap(10.0, nodes)] })
}

fn expanded(list: &[Metric], r: &Reading) -> Option<Node> {
    let mut rings = Vec::new();
    for &m in list {
        let Some((value, label, color)) = metric_value(m, r) else { continue };
        let caption = match m {
            Metric::Disk => r.disk.map(|(d, ..)| format!("Disco {d}:")).unwrap_or_else(|| m.caption().into()),
            Metric::Battery if r.battery.is_some_and(|(_, c)| c) => "Carregando".into(),
            _ => m.caption().into(),
        };
        if !rings.is_empty() {
            rings.push(spacer());
        }
        let mut big = ring(value, 50.0, 5.0, color, Some(label), Some(caption));
        if let NodeKind::Ring { icon, .. } = &mut big.kind {
            *icon = Some(m.glyph().to_string());
        }
        rings.push(big.key(format!("ring-{}", m.key())).action("taskmgr"));
    }
    if rings.is_empty() {
        return None;
    }
    // Linha de detalhes embaixo.
    let mut details = Vec::new();
    if list.contains(&Metric::Ram) && r.ram_total_gb > 0.0 {
        details.push(format!("Memória {:.1} de {:.1} GB", r.ram_used_gb, r.ram_total_gb).replace('.', ","));
    }
    if list.contains(&Metric::Net) {
        details.push(format!("↓ {}/s  ↑ {}/s", rate_label(r.net_down), rate_label(r.net_up)));
    }
    if let (true, Some((d, _, free))) = (list.contains(&Metric::Disk), r.disk) {
        details.push(format!("{d}: {free:.0} GB livres"));
    }
    let mut children = vec![row_gap(0.0, rings)];
    if !details.is_empty() {
        children.push(text_color(details.join("   ·   "), TextStyle::Caption, "dim"));
    }
    Some(column(10.0, children))
}

fn view(s: &Settings, r: &Reading) -> View {
    View {
        compact: compact(&s.compact_idle, r),
        compact_shared: compact(&s.compact_playing, r).or_else(|| Some(Compact::default())),
        expanded: expanded(&s.expanded, r),
        priority: 10,
        wants_visible: false,
        primary: false,
        ambient: false,
    }
}

fn open_task_manager() {
    unsafe {
        ShellExecuteW(None, w!("open"), w!("taskmgr.exe"), None, None, SW_SHOWNORMAL);
    }
}

fn commands(r: &Reading) -> Vec<Command> {
    vec![Command::new("taskmgr", "Abrir o Gerenciador de Tarefas")
        .subtitle(format!("CPU {} · RAM {}", pct(r.cpu), pct(r.ram)))
        .icon("E9D9")
        .keywords(&["task manager", "processos", "cpu", "memória", "desempenho"])]
}

/// Aviso de energia na ilha.
fn power_alert(ctx: &Ctx, n: &power::Notice) {
    use power::Kind;
    let (title, color, glyph, duration) = match n.kind {
        Kind::Plugged => ("Carregador conectado", "#34D399", "\u{E945}", 3500),
        Kind::Unplugged => ("Carregador desconectado", "#AEAEB2", "\u{E83F}", 3500),
        Kind::Low => ("Bateria fraca", "#FBBF24", "\u{E83F}", 8000),
        Kind::Critical => ("Bateria crítica", "#F87171", "\u{E83F}", 15000),
        Kind::Full => ("Bateria carregada", "#34D399", "\u{E83F}", 5000),
    };
    let mut body = format!("{}%", n.percent);
    match n.kind {
        Kind::Plugged => body.push_str(" · carregando"),
        Kind::Low | Kind::Critical | Kind::Unplugged => {
            if let Some(s) = n.remaining_s {
                body.push_str(&format!(" · {}", power::remaining_label(s)));
            }
            if n.kind == Kind::Critical {
                body.push_str(" · conecte o carregador");
            }
        }
        Kind::Full => body.push_str(" · pode tirar da tomada"),
    }
    let ring = node(NodeKind::Ring {
        value: n.percent as f32 / 100.0,
        size: 30.0,
        thickness: 3.0,
        color: Some(color.into()),
        label: None,
        icon: Some(glyph.into()),
        caption: None,
    });
    ctx.alert(Alert {
        id: "power".into(),
        title: title.into(),
        body,
        leading: Some(ring),
        trailing: None,
        duration_ms: duration,
        action: None,
        accent: Some(color.into()),
    });
}

enum Custom {
    Power(power::Power),
}

fn main() {
    run::<Custom>(|ctx: Ctx, rx, tx| {
        // Energia: leitura leve a cada 5 s, mesmo com a ilha escondida (é quando o aviso
        // mais importa). Sem bateria, a thread termina.
        std::thread::spawn(move || {
            while let Some(p) = power::read() {
                if tx.send(Event::Custom(Custom::Power(p))).is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_secs(5));
            }
        });
        let mut watch = power::Watch::default();
        let mut cfg = Settings::from(&Value::Null);
        let mut sampler = Sampler::new();
        let mut visible = false;
        let mut next: Option<Instant> = None;
        let publish = |ctx: &Ctx, cfg: &Settings, r: &Reading| {
            ctx.view(view(cfg, r));
            ctx.commands(commands(r));
            ctx.status(format!("CPU {} · RAM {}", pct(r.cpu), pct(r.ram)));
        };
        loop {
            let timeout = next.map(|n| n.saturating_duration_since(Instant::now())).unwrap_or(Duration::from_secs(3600));
            let event = match rx.recv_timeout(timeout) {
                Ok(e) => Some(e),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
                Err(_) => break,
            };
            match event {
                Some(Event::Host(HostMsg::Init { settings, .. })) => {
                    cfg = Settings::from(&settings);
                    // Uma leitura inicial para a ilha já nascer com os medidores no lugar.
                    sampler.prime(&cfg);
                    std::thread::sleep(Duration::from_millis(250));
                    let reading = sampler.sample(&cfg);
                    publish(&ctx, &cfg, &reading);
                }
                Some(Event::Host(HostMsg::Settings { settings })) => {
                    cfg = Settings::from(&settings);
                    let reading = sampler.sample(&cfg);
                    publish(&ctx, &cfg, &reading);
                }
                Some(Event::Host(HostMsg::Island { state })) => {
                    let now_visible = state != IslandState::Hidden;
                    if now_visible && !visible {
                        // Base nova: a primeira leitura mede só os próximos instantes.
                        sampler.prime(&cfg);
                        next = Some(Instant::now() + Duration::from_millis(300));
                    } else if !now_visible {
                        next = None;
                    }
                    visible = now_visible;
                }
                Some(Event::Host(HostMsg::Action { id, .. })) if id == "taskmgr" => open_task_manager(),
                Some(Event::Host(HostMsg::Shutdown)) => break,
                Some(Event::Custom(Custom::Power(p))) => {
                    let notice = watch.update(p, &cfg.power);
                    if let (true, Some(n)) = (cfg.power_alerts, notice) {
                        power_alert(&ctx, &n);
                    }
                }
                Some(_) => {}
                None => {
                    if visible {
                        let reading = sampler.sample(&cfg);
                        publish(&ctx, &cfg, &reading);
                        next = Some(Instant::now() + cfg.interval);
                    } else {
                        next = None;
                    }
                }
            }
        }
    });
}
