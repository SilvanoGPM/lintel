//! Dados do plugin: hábitos, registro do que foi feito em cada dia e estado do agendamento.
//!
//! Tudo em `<data_dir>\habits\` (a pasta de dados que a ilha passa no `Init`), em JSON,
//! gravado de forma atômica (arquivo temporário + troca de nome).
//!
//! - `habits.json`: as definições.
//! - `log.json`: `"AAAA-MM-DD" -> id -> Entry`.
//! - `state.json`: adiamentos, lembretes já disparados hoje e o último dia em que a janela
//!   "Hoje" abriu sozinha.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

// --- Datas -----------------------------------------------------------------------------------

/// Data civil, em dias desde 1970-01-01 (sem fuso: é sempre a data local).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Default)]
pub struct Date(pub i32);

pub const WEEKDAYS_SHORT: [&str; 7] = ["Seg", "Ter", "Qua", "Qui", "Sex", "Sáb", "Dom"];
pub const MONTHS_SHORT: [&str; 12] = ["jan", "fev", "mar", "abr", "mai", "jun", "jul", "ago", "set", "out", "nov", "dez"];
pub const MONTHS_LONG: [&str; 12] =
    ["janeiro", "fevereiro", "março", "abril", "maio", "junho", "julho", "agosto", "setembro", "outubro", "novembro", "dezembro"];

impl Date {
    /// Algoritmo "days from civil" (Howard Hinnant).
    pub fn from_ymd(y: i32, m: u32, d: u32) -> Date {
        let y = if m <= 2 { y - 1 } else { y };
        let era = y.div_euclid(400);
        let yoe = y - era * 400;
        let mp = (m as i32 + 9) % 12;
        let doy = (153 * mp + 2) / 5 + d as i32 - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        Date(era * 146097 + doe - 719468)
    }

    pub fn ymd(self) -> (i32, u32, u32) {
        let z = self.0 + 719468;
        let era = z.div_euclid(146097);
        let doe = z - era * 146097;
        let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
        let y = yoe + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
        let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
        (if m <= 2 { y + 1 } else { y }, m, d)
    }

    /// 0 = segunda … 6 = domingo (1970-01-01 foi uma quinta).
    pub fn weekday(self) -> usize {
        (self.0 + 3).rem_euclid(7) as usize
    }

    pub fn add(self, days: i32) -> Date {
        Date(self.0 + days)
    }

    pub fn parse(text: &str) -> Option<Date> {
        let mut it = text.trim().splitn(3, '-');
        let y = it.next()?.parse().ok()?;
        let m: u32 = it.next()?.parse().ok()?;
        let d: u32 = it.next()?.parse().ok()?;
        ((1..=12).contains(&m) && (1..=31).contains(&d)).then(|| Date::from_ymd(y, m, d))
    }

    pub fn iso(self) -> String {
        let (y, m, d) = self.ymd();
        format!("{y:04}-{m:02}-{d:02}")
    }

    /// "19 de dezembro".
    pub fn long(self) -> String {
        let (_, m, d) = self.ymd();
        format!("{d} de {}", MONTHS_LONG[m as usize - 1])
    }

    /// "19 dez".
    pub fn short(self) -> String {
        let (_, m, d) = self.ymd();
        format!("{d} {}", MONTHS_SHORT[m as usize - 1])
    }

    /// Segunda-feira da semana desta data.
    pub fn week_start(self) -> Date {
        self.add(-(self.weekday() as i32))
    }
}

impl Serialize for Date {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.iso())
    }
}

impl<'de> Deserialize<'de> for Date {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = String::deserialize(d)?;
        Date::parse(&text).ok_or_else(|| serde::de::Error::custom(format!("data inválida: {text}")))
    }
}

// --- Relógio ---------------------------------------------------------------------------------

/// Segundos "locais" desde 1970-01-01 00:00 (data e hora da parede, sem fuso).
pub type Stamp = i64;

pub fn stamp_of(date: Date, minute: u32) -> Stamp {
    date.0 as i64 * 86400 + minute as i64 * 60
}

pub fn date_of(stamp: Stamp) -> Date {
    Date(stamp.div_euclid(86400) as i32)
}

/// Minuto do dia (0..1440) de um instante.
pub fn minute_of(stamp: Stamp) -> u32 {
    (stamp.rem_euclid(86400) / 60) as u32
}

fn real_now() -> Stamp {
    #[cfg(windows)]
    {
        let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        stamp_of(Date::from_ymd(t.wYear as i32, t.wMonth as u32, t.wDay as u32), t.wHour as u32 * 60 + t.wMinute as u32)
            + t.wSecond as i64
    }
    #[cfg(not(windows))]
    {
        0
    }
}

/// Deslocamento do relógio para testes: `ISLAND_HABITS_NOW=2026-12-19T15:59` faz o plugin
/// começar nesse instante e seguir andando em tempo real (não congela).
fn offset() -> i64 {
    static OFFSET: OnceLock<i64> = OnceLock::new();
    *OFFSET.get_or_init(|| {
        let Ok(text) = std::env::var("ISLAND_HABITS_NOW") else { return 0 };
        let Some((date, time)) = text.trim().split_once(['T', ' ']) else { return 0 };
        let (Some(date), Some(minute)) = (Date::parse(date), parse_hhmm(time)) else { return 0 };
        stamp_of(date, minute) - real_now()
    })
}

pub fn now() -> Stamp {
    real_now() + offset()
}

/// "HH:MM" → minuto do dia.
pub fn parse_hhmm(text: &str) -> Option<u32> {
    let (h, m) = text.trim().split_once(':')?;
    let (h, m): (u32, u32) = (h.trim().parse().ok()?, m.trim().get(..2).unwrap_or(m.trim()).parse().ok()?);
    (h < 24 && m < 60).then_some(h * 60 + m)
}

/// Horário digitado de vários jeitos: "17", "17:30", "1730", "17h", "17h30", "17.30", "730".
pub fn parse_time_loose(text: &str) -> Option<u32> {
    let t = text.trim().to_lowercase().replace(['h', '.', ' '], ":");
    let t = t.trim_end_matches(':');
    if t.contains(':') {
        let (h, m) = t.split_once(':')?;
        let h: u32 = h.parse().ok()?;
        let m: u32 = if m.is_empty() { 0 } else { m.parse().ok()? };
        return (h < 24 && m < 60).then_some(h * 60 + m);
    }
    if t.is_empty() || !t.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let (h, m): (u32, u32) = match t.len() {
        1 | 2 => (t.parse().ok()?, 0),
        3 => (t[..1].parse().ok()?, t[1..].parse().ok()?),
        4 => (t[..2].parse().ok()?, t[2..].parse().ok()?),
        _ => return None,
    };
    (h < 24 && m < 60).then_some(h * 60 + m)
}

/// "em 25 min", "em 1 h", "em 2 h 10 min".
pub fn until_label(seconds: i64) -> String {
    let min = ((seconds.max(0) + 59) / 60) as u32;
    match (min / 60, min % 60) {
        (0, m) => format!("em {m} min"),
        (h, 0) => format!("em {h} h"),
        (h, m) => format!("em {h} h {m} min"),
    }
}

pub fn hhmm(minute: u32) -> String {
    format!("{:02}:{:02}", minute / 60 % 24, minute % 60)
}

/// O dia "dos hábitos" de um instante: antes de `day_start` (minutos) ainda é o dia anterior
/// (quem marca à 1h da manhã está fechando o dia que passou).
pub fn habit_day(stamp: Stamp, day_start: u32) -> Date {
    date_of(stamp - day_start as i64 * 60)
}

/// Instante de um horário do dia `day` dos hábitos (horários antes de `day_start` caem na
/// madrugada seguinte).
pub fn stamp_in_day(day: Date, minute: u32, day_start: u32) -> Stamp {
    if minute >= day_start {
        stamp_of(day, minute)
    } else {
        stamp_of(day.add(1), minute)
    }
}

// --- Hábitos ---------------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Sound {
    /// O som padrão das configurações do plugin.
    #[default]
    Default,
    None,
    /// Um `.wav` de `C:\Windows\Media` (nome sem extensão).
    System(String),
    /// Arquivo escolhido (.wav, .mp3).
    File(String),
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Reminder {
    /// Minuto do dia.
    #[serde(serialize_with = "ser_hhmm", deserialize_with = "de_hhmm")]
    pub time: u32,
    #[serde(default)]
    pub sound: Sound,
}

fn ser_hhmm<S: Serializer>(m: &u32, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&hhmm(*m))
}

fn de_hhmm<'de, D: Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    let text = String::deserialize(d)?;
    parse_hhmm(&text).ok_or_else(|| serde::de::Error::custom(format!("horário inválido: {text}")))
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum LinkKind {
    #[default]
    Url,
    /// .exe, .lnk ou `shell:AppsFolder\<id>`.
    Program,
    Folder,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct Link {
    #[serde(default)]
    pub kind: LinkKind,
    pub target: String,
    #[serde(default)]
    pub label: String,
}

impl Link {
    /// Nome curto para botões e dicas.
    pub fn title(&self) -> String {
        if !self.label.trim().is_empty() {
            return self.label.trim().to_string();
        }
        let t = self.target.trim();
        match self.kind {
            LinkKind::Url => {
                let rest = t.split_once("://").map_or(t, |(_, r)| r);
                rest.trim_start_matches("www.").split(['/', '?', '#']).next().unwrap_or(rest).to_string()
            }
            _ => {
                let name = t.rsplit(['\\', '/']).next().unwrap_or(t);
                let name = name.strip_prefix("shell:AppsFolder").unwrap_or(name);
                name.rsplit_once('.').filter(|(_, ext)| ext.len() <= 4).map_or(name, |(n, _)| n).to_string()
            }
        }
    }
}

pub const COLORS: [&str; 10] =
    ["#30D158", "#0A84FF", "#FF9F0A", "#FF375F", "#BF5AF2", "#64D2FF", "#FFD60A", "#FF6B3D", "#5E5CE6", "#8E8E93"];

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Habit {
    pub id: String,
    pub name: String,
    /// Glifo da Segoe Fluent Icons (hex, ex.: "E8C6") ou emoji.
    #[serde(default = "default_icon")]
    pub icon: String,
    #[serde(default = "default_color")]
    pub color: String,
    /// Segunda..domingo.
    #[serde(default = "all_days")]
    pub days: [bool; 7],
    /// Vezes por dia (1 = sim/não).
    #[serde(default = "one")]
    pub target: u32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub unit: String,
    #[serde(default)]
    pub reminders: Vec<Reminder>,
    #[serde(default)]
    pub links: Vec<Link>,
    /// Clique no lembrete abre os links (senão, a janela "Hoje").
    #[serde(default = "yes")]
    pub open_links_on_click: bool,
    pub created: Date,
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub order: i32,
}

fn default_icon() -> String {
    "E73E".into()
}
fn default_color() -> String {
    COLORS[0].into()
}
fn all_days() -> [bool; 7] {
    [true; 7]
}
fn one() -> u32 {
    1
}
fn yes() -> bool {
    true
}

impl Habit {
    pub fn new(name: &str, created: Date) -> Habit {
        Habit {
            id: new_id(),
            name: name.trim().to_string(),
            icon: default_icon(),
            color: default_color(),
            days: all_days(),
            target: 1,
            unit: String::new(),
            reminders: Vec::new(),
            links: Vec::new(),
            open_links_on_click: true,
            created,
            archived: false,
            order: 0,
        }
    }

    pub fn scheduled(&self, day: Date) -> bool {
        !self.archived && day >= self.created && self.days[day.weekday()]
    }

    /// Minuto do primeiro lembrete (para agrupar por período do dia).
    pub fn first_time(&self) -> Option<u32> {
        self.reminders.iter().map(|r| r.time).min()
    }

    /// "Todo dia", "Seg–Sex", "Fim de semana" ou "Seg, Qua, Sex".
    pub fn days_label(&self) -> String {
        let d = self.days;
        if d.iter().all(|&x| x) {
            return "Todo dia".into();
        }
        if d[..5].iter().all(|&x| x) && !d[5] && !d[6] {
            return "Seg–Sex".into();
        }
        if !d[..5].iter().any(|&x| x) && d[5] && d[6] {
            return "Fim de semana".into();
        }
        if !d.iter().any(|&x| x) {
            return "Nenhum dia".into();
        }
        (0..7).filter(|&i| d[i]).map(|i| WEEKDAYS_SHORT[i]).collect::<Vec<_>>().join(", ")
    }

    /// "3 copos" / "3x".
    pub fn target_label(&self, n: u32) -> String {
        if self.unit.trim().is_empty() {
            format!("{n}x")
        } else {
            format!("{n} {}", self.unit.trim())
        }
    }
}

pub fn new_id() -> String {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    format!("h{:x}{:x}", nanos as u64 & 0xFFFF_FFFF_FFFF, N.fetch_add(1, Ordering::Relaxed))
}

// --- Registro --------------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Mark {
    /// Não conta (nem a favor nem contra) e não quebra a sequência.
    Skipped,
    /// Não fez (com motivo opcional).
    Failed,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct Entry {
    #[serde(default, skip_serializing_if = "is_zero")]
    pub count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mark: Option<Mark>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Minuto do dia de cada marcação (para "a que horas você faz").
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub marks: Vec<u32>,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

impl Entry {
    pub fn is_empty(&self) -> bool {
        self.count == 0 && self.mark.is_none() && self.reason.is_none()
    }
}

pub type Log = BTreeMap<Date, HashMap<String, Entry>>;

// --- Estado do agendamento -------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Snooze {
    pub habit: String,
    pub until: Stamp,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct State {
    /// Último dia em que a janela "Hoje" abriu sozinha no começo do dia.
    #[serde(default)]
    pub today_shown: Option<Date>,
    /// Dia a que `fired` se refere.
    #[serde(default)]
    pub fired_day: Option<Date>,
    /// Lembretes já disparados no dia: (hábito, minuto do lembrete, quando avisou).
    #[serde(default)]
    pub fired: Vec<(String, u32, Stamp)>,
    #[serde(default)]
    pub snoozes: Vec<Snooze>,
}

// --- Armazenamento ---------------------------------------------------------------------------

#[derive(Default)]
pub struct Store {
    pub dir: PathBuf,
    pub habits: Vec<Habit>,
    pub log: Log,
    pub state: State,
}

fn read_json<T: serde::de::DeserializeOwned + Default>(path: &Path) -> T {
    match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text).unwrap_or_else(|e| {
            eprintln!("{} inválido ({e}); guardando uma cópia e começando vazio", path.display());
            let _ = std::fs::copy(path, path.with_extension("json.bad"));
            T::default()
        }),
        Err(_) => T::default(),
    }
}

/// Grava num temporário e troca o nome: um desligamento no meio não corrompe o arquivo.
fn write_json<T: Serialize>(path: &Path, value: &T) {
    let Ok(text) = serde_json::to_string_pretty(value) else { return };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, text).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

impl Store {
    pub fn load(dir: PathBuf) -> Store {
        let mut store = Store {
            habits: read_json(&dir.join("habits.json")),
            log: read_json(&dir.join("log.json")),
            state: read_json(&dir.join("state.json")),
            dir,
        };
        store.sort();
        store
    }

    pub fn sort(&mut self) {
        self.habits.sort_by_key(|h| (h.archived, h.order));
    }

    pub fn save_habits(&self) {
        write_json(&self.dir.join("habits.json"), &self.habits);
    }

    pub fn save_log(&self) {
        write_json(&self.dir.join("log.json"), &self.log);
    }

    pub fn save_state(&self) {
        write_json(&self.dir.join("state.json"), &self.state);
    }

    pub fn habit(&self, id: &str) -> Option<&Habit> {
        self.habits.iter().find(|h| h.id == id)
    }

    pub fn active(&self) -> impl Iterator<Item = &Habit> {
        self.habits.iter().filter(|h| !h.archived)
    }

    pub fn entry(&self, day: Date, id: &str) -> Option<&Entry> {
        self.log.get(&day).and_then(|m| m.get(id))
    }

    pub fn entry_mut(&mut self, day: Date, id: &str) -> &mut Entry {
        self.log.entry(day).or_default().entry(id.to_string()).or_default()
    }

    /// Tira registros vazios (ex.: "limpar" um dia).
    pub fn prune(&mut self, day: Date) {
        if let Some(map) = self.log.get_mut(&day) {
            map.retain(|_, e| !e.is_empty());
            if map.is_empty() {
                self.log.remove(&day);
            }
        }
    }

    /// Quantas vezes já fez hoje.
    pub fn count(&self, day: Date, id: &str) -> u32 {
        self.entry(day, id).map_or(0, |e| e.count)
    }

    /// Hábitos do dia (agendados e ativos), na ordem do usuário.
    pub fn of_day(&self, day: Date) -> Vec<&Habit> {
        self.active().filter(|h| h.scheduled(day)).collect()
    }

    /// Terminou o dia: bateu a meta, pulou ou disse que não fez.
    pub fn settled(&self, day: Date, h: &Habit) -> bool {
        self.entry(day, &h.id).is_some_and(|e| e.count >= h.target.max(1) || e.mark.is_some())
    }

    // --- Mudanças (gravam na hora) ---

    /// Soma uma vez (até a meta). `minute` = hora da marcação.
    pub fn mark_done(&mut self, day: Date, id: &str, minute: u32) {
        let Some(target) = self.habit(id).map(|h| h.target.max(1)) else { return };
        let e = self.entry_mut(day, id);
        if e.count < target {
            e.count += 1;
            e.marks.push(minute);
        }
        if e.count >= target {
            e.mark = None;
            e.reason = None;
        }
        self.drop_snooze(id);
        self.save_log();
    }

    /// Feito de uma vez (completa a meta), para editar dias passados.
    pub fn set_complete(&mut self, day: Date, id: &str) {
        let Some(target) = self.habit(id).map(|h| h.target.max(1)) else { return };
        let e = self.entry_mut(day, id);
        e.count = target;
        e.mark = None;
        e.reason = None;
        self.save_log();
    }

    /// Desfaz uma marcação.
    pub fn undo(&mut self, day: Date, id: &str) {
        let e = self.entry_mut(day, id);
        if e.mark.is_some() {
            e.mark = None;
            e.reason = None;
        } else if e.count > 0 {
            e.count -= 1;
            e.marks.pop();
        }
        self.prune(day);
        self.save_log();
    }

    pub fn set_mark(&mut self, day: Date, id: &str, mark: Mark, reason: Option<String>) {
        let reason = reason.map(|r| r.trim().to_string()).filter(|r| !r.is_empty());
        let e = self.entry_mut(day, id);
        e.mark = Some(mark);
        e.reason = reason;
        self.drop_snooze(id);
        self.save_log();
    }

    pub fn clear_day(&mut self, day: Date, id: &str) {
        if let Some(map) = self.log.get_mut(&day) {
            map.remove(id);
        }
        self.prune(day);
        self.save_log();
    }

    pub fn snooze(&mut self, id: &str, until: Stamp) {
        self.state.snoozes.retain(|s| s.habit != id);
        self.state.snoozes.push(Snooze { habit: id.to_string(), until });
        self.save_state();
    }

    fn drop_snooze(&mut self, id: &str) {
        let before = self.state.snoozes.len();
        self.state.snoozes.retain(|s| s.habit != id);
        if self.state.snoozes.len() != before {
            self.save_state();
        }
    }

    pub fn snoozed_until(&self, id: &str) -> Option<Stamp> {
        self.state.snoozes.iter().find(|s| s.habit == id).map(|s| s.until)
    }

    /// Cria ou substitui um hábito.
    pub fn upsert(&mut self, mut habit: Habit) {
        habit.name = habit.name.trim().to_string();
        habit.reminders.sort_by_key(|r| r.time);
        habit.reminders.dedup_by_key(|r| r.time);
        habit.links.retain(|l| !l.target.trim().is_empty());
        match self.habits.iter_mut().find(|h| h.id == habit.id) {
            Some(h) => *h = habit,
            None => {
                habit.order = self.habits.iter().map(|h| h.order).max().unwrap_or(0) + 1;
                self.habits.push(habit);
            }
        }
        self.sort();
        self.save_habits();
    }

    pub fn delete(&mut self, id: &str) {
        self.habits.retain(|h| h.id != id);
        for map in self.log.values_mut() {
            map.remove(id);
        }
        self.log.retain(|_, m| !m.is_empty());
        self.state.snoozes.retain(|s| s.habit != id);
        self.state.fired.retain(|f| f.0 != id);
        self.save_habits();
        self.save_log();
        self.save_state();
    }

    pub fn set_archived(&mut self, id: &str, archived: bool) {
        if let Some(h) = self.habits.iter_mut().find(|h| h.id == id) {
            h.archived = archived;
        }
        self.sort();
        self.save_habits();
    }

    /// Move um hábito uma posição para cima (-1) ou para baixo (+1) entre os ativos.
    pub fn reorder(&mut self, id: &str, delta: i32) {
        let ids: Vec<String> = self.active().map(|h| h.id.clone()).collect();
        let Some(i) = ids.iter().position(|x| x == id) else { return };
        let j = i as i32 + delta;
        if j < 0 || j as usize >= ids.len() {
            return;
        }
        let mut ids = ids;
        ids.swap(i, j as usize);
        for (n, hid) in ids.iter().enumerate() {
            if let Some(h) = self.habits.iter_mut().find(|h| &h.id == hid) {
                h.order = n as i32;
            }
        }
        self.sort();
        self.save_habits();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn datas_ida_e_volta() {
        for (y, m, d) in [(1970, 1, 1), (2000, 2, 29), (2026, 12, 19), (2024, 3, 1), (1969, 12, 31)] {
            let date = Date::from_ymd(y, m, d);
            assert_eq!(date.ymd(), (y, m, d));
            assert_eq!(Date::parse(&date.iso()), Some(date));
        }
        assert_eq!(Date::from_ymd(1970, 1, 1).weekday(), 3); // quinta
        assert_eq!(Date::from_ymd(2026, 12, 19).weekday(), 5); // sábado
        assert_eq!(Date::from_ymd(2026, 12, 21).week_start(), Date::from_ymd(2026, 12, 21));
    }

    #[test]
    fn dia_dos_habitos_comeca_de_madrugada() {
        let d = Date::from_ymd(2026, 12, 19);
        let start = 4 * 60;
        assert_eq!(habit_day(stamp_of(d, 60), start), d.add(-1)); // 1h ainda é ontem
        assert_eq!(habit_day(stamp_of(d, 4 * 60), start), d);
        assert_eq!(stamp_in_day(d, 30, start), stamp_of(d.add(1), 30)); // 00:30 do dia = madrugada seguinte
        assert_eq!(stamp_in_day(d, 12 * 60, start), stamp_of(d, 12 * 60));
    }

    #[test]
    fn horarios() {
        assert_eq!(parse_hhmm("7:05"), Some(425));
        assert_eq!(parse_hhmm("24:00"), None);
        assert_eq!(hhmm(425), "07:05");
        for (text, want) in [
            ("17", Some(17 * 60)),
            ("17:30", Some(17 * 60 + 30)),
            ("1730", Some(17 * 60 + 30)),
            ("17h", Some(17 * 60)),
            ("17h30", Some(17 * 60 + 30)),
            ("17.30", Some(17 * 60 + 30)),
            ("730", Some(7 * 60 + 30)),
            ("7", Some(7 * 60)),
            ("25", None),
            ("17:75", None),
            ("abc", None),
            ("", None),
        ] {
            assert_eq!(parse_time_loose(text), want, "{text}");
        }
        assert_eq!(until_label(25 * 60), "em 25 min");
        assert_eq!(until_label(3600), "em 1 h");
        assert_eq!(until_label(2 * 3600 + 600), "em 2 h 10 min");
    }

    #[test]
    fn registro_serializa() {
        let mut log = Log::new();
        log.entry(Date::from_ymd(2026, 1, 2)).or_default().insert("a".into(), Entry { count: 2, marks: vec![600, 700], ..Default::default() });
        let text = serde_json::to_string(&log).unwrap();
        assert!(text.contains("\"2026-01-02\""));
        let back: Log = serde_json::from_str(&text).unwrap();
        assert_eq!(back, log);
        let h = Habit { reminders: vec![Reminder { time: 720, sound: Sound::System("Alarm01".into()) }], ..Habit::new("Água", Date(0)) };
        let back: Habit = serde_json::from_str(&serde_json::to_string(&h).unwrap()).unwrap();
        assert_eq!(back, h);
    }

    #[test]
    fn titulo_dos_links() {
        let l = |kind, t: &str| Link { kind, target: t.into(), label: String::new() }.title();
        assert_eq!(l(LinkKind::Url, "https://www.duolingo.com/learn"), "duolingo.com");
        assert_eq!(l(LinkKind::Program, r"C:\Program Files\Anki\anki.exe"), "anki");
        assert_eq!(l(LinkKind::Folder, r"C:\Users\x\Livros"), "Livros");
    }
}
