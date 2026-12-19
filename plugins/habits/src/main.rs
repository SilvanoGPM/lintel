//! Plugin "Hábitos" da Dynamic Island.
//!
//! - **Lembretes na ilha:** no horário de cada lembrete (vários por hábito, cada um com o seu
//!   som), a ilha desce com o hábito e os botões Feito/+1, Adiar e Não vou fazer.
//! - **Hoje:** uma janela com os hábitos do dia, que abre sozinha no primeiro uso do PC no dia.
//! - **Painel:** visão geral (o que você está seguindo e o que está falhando) e o detalhe de
//!   cada hábito, com heatmap estilo GitHub, dias da semana, horários, força e motivos.
//! - **Ilha expandida e paleta:** marcar, adiar, pular, dizer que não fez e abrir os links.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod demo;
mod launch;
mod model;
mod schedule;
mod sound;
mod stats;
mod ui;

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::mpsc::{RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use island_sdk::ui::*;
use island_sdk::{
    run, setting, Alert, ButtonStyle, Command, Compact, Ctx, Event, HostMsg, IslandState, NodeKind, SettingOption, TextStyle,
    Value, View,
};

use model::{habit_day, hhmm, minute_of, Date, Habit, Mark, Sound, Stamp, Store};

pub const GREEN: &str = "#30D158";
pub const ORANGE: &str = "#FF9F0A";
pub const RED: &str = "#FF453A";

// --- Estado compartilhado (laço do plugin e janelas) ------------------------------------------

pub enum Custom {
    /// Os dados mudaram por uma janela (`Some(id)` = esse hábito foi resolvido: some o alerta).
    Changed(Option<String>),
}

pub type Tx = Sender<Event<Custom>>;

#[derive(Clone, Debug, PartialEq)]
pub struct Cfg {
    /// Minuto do dia em que o "dia dos hábitos" começa.
    pub day_start: u32,
    pub default_sound: Sound,
    /// Quanto o lembrete fica na ilha (0 = até responder).
    pub alert_secs: u32,
    pub morning: bool,
    pub show_expanded: bool,
    pub show_compact: bool,
}

impl Cfg {
    fn from(v: &Value) -> Cfg {
        Cfg {
            day_start: (setting(v, "day_start", 4.0f64).clamp(0.0, 12.0) * 60.0) as u32,
            default_sound: sound::from_setting(&setting(v, "sound", sound::DEFAULT_SETTING.to_string())),
            alert_secs: setting(v, "alert_secs", 30.0f64).clamp(0.0, 600.0) as u32,
            morning: setting(v, "morning", true),
            show_expanded: setting(v, "show_expanded", true),
            show_compact: setting(v, "show_compact", true),
        }
    }
}

impl Default for Cfg {
    fn default() -> Self {
        Cfg::from(&Value::Null)
    }
}

pub struct Env {
    pub store: Mutex<Store>,
    pub cfg: Mutex<Cfg>,
    tx: Mutex<Tx>,
}

impl Env {
    pub fn store(&self) -> MutexGuard<'_, Store> {
        self.store.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn cfg(&self) -> Cfg {
        self.cfg.lock().map(|c| c.clone()).unwrap_or_default()
    }

    pub fn send(&self, c: Custom) {
        if let Ok(tx) = self.tx.lock() {
            let _ = tx.send(Event::Custom(c));
        }
    }

    /// Agora e o dia dos hábitos.
    pub fn now(&self) -> (Stamp, Date) {
        let now = model::now();
        (now, habit_day(now, self.cfg().day_start))
    }

    // --- Mudanças (de qualquer lugar: alerta, ilha, paleta, janelas) ---

    pub fn done(&self, id: &str) {
        let (now, day) = self.now();
        self.store().mark_done(day, id, minute_of(now));
    }

    pub fn undo(&self, id: &str) {
        let (_, day) = self.now();
        self.store().undo(day, id);
    }

    pub fn snooze(&self, id: &str, minutes: u32) {
        let (now, _) = self.now();
        self.store().snooze(id, now + minutes as i64 * 60);
    }

    /// Adia até um instante (o lembrete volta nessa hora).
    pub fn snooze_until(&self, id: &str, until: Stamp) {
        self.store().snooze(id, until);
    }

    pub fn skip(&self, id: &str) {
        let (_, day) = self.now();
        self.store().set_mark(day, id, Mark::Skipped, None);
    }

    pub fn fail(&self, id: &str, reason: Option<String>) {
        let (_, day) = self.now();
        self.store().set_mark(day, id, Mark::Failed, reason);
    }

    /// Hábito do dia já resolvido (meta batida, pulado ou não feito).
    pub fn settled(&self, id: &str) -> bool {
        let (_, day) = self.now();
        let store = self.store();
        store.habit(id).is_some_and(|h| store.settled(day, h))
    }
}

// --- Plugin ----------------------------------------------------------------------------------

struct Plugin {
    ctx: Ctx,
    tx: Tx,
    env: Option<Arc<Env>>,
    island: IslandState,
    /// Hábitos com alerta na ilha (para tirar quando forem resolvidos).
    alerted: HashSet<String>,
    late_alert: bool,
    last_view: Option<View>,
    last_commands: Option<Vec<Command>>,
    last_status: String,
}

/// Nó do ícone de um hábito (glifo ou emoji) na cor dele.
pub fn habit_icon(h: &Habit, size: f32) -> island_sdk::Node {
    icon(&h.icon, size, Some(&h.color))
}

fn round_button(glyph: &str, action: String, color: Option<&str>, tip: &str) -> island_sdk::Node {
    node(NodeKind::Button { icon: Some(glyph.into()), text: None, size: 30.0, style: ButtonStyle::Subtle, color: color.map(Into::into) })
        .action(action)
        .tooltip(tip)
}

/// "2 de 3 hoje" / "Feito hoje" / "" (meta 1 ainda em aberto).
fn progress_label(h: &Habit, count: u32) -> String {
    let target = h.target.max(1);
    if target == 1 {
        return String::new();
    }
    if h.unit.trim().is_empty() {
        format!("{count} de {target} hoje")
    } else {
        format!("{count} de {target} {} hoje", h.unit.trim())
    }
}

impl Plugin {
    fn env(&self) -> Option<Arc<Env>> {
        self.env.clone()
    }

    // --- Agenda --------------------------------------------------------------------------------

    fn tick(&mut self) {
        let Some(env) = self.env() else { return };
        let cfg = env.cfg();
        let now = model::now();
        let day = habit_day(now, cfg.day_start);
        let fires = {
            let mut store = env.store();
            let before = store.state.clone();
            let Store { habits, log, state, .. } = &mut *store;
            let fires = schedule::tick(habits, log, state, now, cfg.day_start);
            if store.state != before {
                store.save_state();
            }
            fires
        };
        let (live, late): (Vec<_>, Vec<_>) = fires.into_iter().partition(|f| !f.late);
        for f in &live {
            self.remind(&env, f, &cfg);
        }
        if late.len() == 1 {
            self.remind(&env, &late[0], &cfg);
        } else if late.len() > 1 {
            self.late_summary(&env, &late, &cfg);
        }
        self.morning(&env, &cfg, day);
        self.publish();
    }

    fn remind(&mut self, env: &Env, f: &schedule::Fire, cfg: &Cfg) {
        let (h, count) = {
            let store = env.store();
            let Some(h) = store.habit(&f.habit).cloned() else { return };
            let count = store.count(habit_day(model::now(), cfg.day_start), &h.id);
            (h, count)
        };
        sound::play(&f.sound, &cfg.default_sound);
        let mut body = Vec::new();
        let p = progress_label(&h, count);
        if !p.is_empty() {
            body.push(p);
        }
        body.push(if f.snooze {
            "Lembrando de novo".to_string()
        } else if f.late {
            format!("{} · atrasado", hhmm(f.time))
        } else {
            hhmm(f.time)
        });
        if !h.links.is_empty() && h.open_links_on_click {
            body.push(format!("clique para abrir {}", h.links[0].title()));
        }
        let done_glyph = if h.target > 1 { "E710" } else { "E73E" };
        let done_tip = if h.target > 1 { "+1" } else { "Feito" };
        let trailing = row_gap(
            6.0,
            vec![
                round_button(done_glyph, format!("done:{}", h.id), Some(GREEN), done_tip),
                round_button("E916", format!("snooze:{}", h.id), None, "Adiar (escolher o horário)"),
                round_button("E711", format!("fail:{}", h.id), None, "Não vou fazer (dizer o motivo)"),
            ],
        );
        self.ctx.alert(Alert {
            id: format!("r:{}", h.id),
            title: h.name.clone(),
            body: body.join(" · "),
            leading: Some(habit_icon(&h, 22.0)),
            trailing: Some(trailing),
            duration_ms: cfg.alert_secs * 1000,
            action: Some(format!("click:{}", h.id)),
            accent: Some(h.color.clone()),
        });
        self.alerted.insert(h.id);
    }

    /// Vários atrasados de uma vez (o PC estava desligado ou suspenso): um alerta só.
    fn late_summary(&mut self, env: &Env, late: &[schedule::Fire], cfg: &Cfg) {
        let names: Vec<String> = {
            let store = env.store();
            late.iter().filter_map(|f| store.habit(&f.habit).map(|h| h.name.clone())).collect()
        };
        sound::play(&Sound::Default, &cfg.default_sound);
        self.ctx.alert(Alert {
            id: "late".into(),
            title: format!("{} hábitos esperando você", names.len()),
            body: island_sdk::ellipsize(&names.join(", "), 80),
            leading: Some(icon("E823", 22.0, Some(ORANGE))),
            trailing: Some(text_button("Ver", Some("E8FD"), "today")),
            duration_ms: cfg.alert_secs * 1000,
            action: Some("today".into()),
            accent: Some(ORANGE.into()),
        });
        self.late_alert = true;
    }

    /// No primeiro uso do PC no dia, a janela "Hoje".
    fn morning(&mut self, env: &Arc<Env>, cfg: &Cfg, day: Date) {
        if !cfg.morning {
            return;
        }
        {
            let store = env.store();
            if store.state.today_shown == Some(day) || store.of_day(day).is_empty() {
                return;
            }
        }
        if !ui::user_present() {
            return;
        }
        {
            let mut store = env.store();
            store.state.today_shown = Some(day);
            store.save_state();
        }
        ui::open(env.clone(), ui::Screen::Today { focus: None, activate: false });
    }

    /// Tira o alerta de um hábito resolvido.
    fn resolved(&mut self, id: &str) {
        if self.alerted.remove(id) {
            self.ctx.dismiss(&format!("r:{id}"));
        }
        if self.late_alert {
            self.late_alert = false;
            self.ctx.dismiss("late");
        }
    }

    fn changed(&mut self, id: Option<&str>) {
        if let Some(id) = id {
            let settled = self.env.as_ref().is_some_and(|e| e.settled(id));
            let snoozed = self.env.as_ref().is_some_and(|e| e.store().snoozed_until(id).is_some());
            if settled || snoozed {
                self.resolved(id);
            }
        }
        ui::notify();
        self.publish();
    }

    // --- Ilha e paleta -------------------------------------------------------------------------

    fn view(&self) -> View {
        let Some(env) = self.env.as_ref() else { return View::default() };
        let cfg = env.cfg();
        let (now, day) = env.now();
        let store = env.store();
        let today = store.of_day(day);
        let mut view = View { priority: 6, ..Default::default() };

        // Compacta: quantos lembretes foram ignorados (o alerta já saiu da ilha).
        if cfg.show_compact {
            let ignored = schedule::ignored(&store.habits, &store.log, &store.state, now, cfg.day_start, cfg.alert_secs as i64);
            if !ignored.is_empty() {
                let names: Vec<String> = ignored.iter().filter_map(|id| store.habit(id).map(|h| h.name.clone())).collect();
                let item = row_gap(
                    4.0,
                    vec![icon("E73A", 14.0, Some(ORANGE)), text_color(ignored.len().to_string(), TextStyle::Label, ORANGE)],
                )
                .action("today")
                .tooltip(format!("Esperando você:\n{}", names.join("\n")));
                view.compact = Some(Compact { left: vec![], right: vec![item] });
                view.ambient = true;
            }
        }

        if !cfg.show_expanded {
            return view;
        }
        if store.active().next().is_none() {
            view.expanded = Some(row(vec![
                icon("E73E", 22.0, Some(GREEN)),
                column(2.0, vec![text("Hábitos", TextStyle::Label), text_color("Crie o seu primeiro hábito", TextStyle::Caption, "dim")])
                    .grow(1.0),
                text_button("Novo hábito", Some("E710"), "editor"),
            ]));
            return view;
        }
        if today.is_empty() {
            view.expanded = Some(row(vec![
                icon("E73E", 22.0, Some(GREEN)),
                column(2.0, vec![text("Hábitos", TextStyle::Label), text_color("Nenhum hábito para hoje", TextStyle::Caption, "dim")])
                    .grow(1.0),
                button("E9D2", 30.0, "dashboard").tooltip("Painel de hábitos"),
            ]));
            return view;
        }
        let settled: Vec<&&Habit> = today.iter().filter(|h| store.settled(day, h)).collect();
        let pending: Vec<&&Habit> = today.iter().filter(|h| !store.settled(day, h)).collect();
        let total = today.len();
        let done = today.iter().filter(|h| store.count(day, &h.id) >= h.target.max(1)).count();
        let frac = settled.len() as f32 / total as f32;
        let ring = node(NodeKind::Ring {
            value: frac,
            size: 40.0,
            thickness: 4.0,
            color: Some(GREEN.into()),
            label: Some(format!("{}/{}", settled.len(), total)),
            icon: None,
            caption: None,
        })
        .action("today")
        .tooltip(format!("{done} de {total} feitos hoje"));
        let next = pending
            .iter()
            .filter_map(|h| schedule::next_reminder(h, now, cfg.day_start).map(|t| (t, h.name.clone())))
            .min_by_key(|(t, _)| model::stamp_in_day(day, *t, cfg.day_start));
        let caption = if pending.is_empty() {
            "Tudo feito hoje".to_string()
        } else if let Some((t, name)) = next {
            format!("{} pendentes · {name} às {}", pending.len(), hhmm(t))
        } else {
            format!("{} pendentes", pending.len())
        };
        let header = row(vec![
            ring,
            column(2.0, vec![text("Hábitos de hoje", TextStyle::Label), text_color(caption, TextStyle::Caption, "dim")]).grow(1.0),
            text_button("Hoje", Some("E8BF"), "today").tooltip("Lista do dia"),
            button("E9D2", 30.0, "dashboard").tooltip("Painel de hábitos"),
        ]);
        let mut rows = vec![header];
        for h in pending.iter().take(3) {
            let count = store.count(day, &h.id);
            let mut detail = Vec::new();
            if h.target > 1 {
                detail.push(format!("{count}/{}", h.target));
            }
            if let Some(until) = store.snoozed_until(&h.id) {
                detail.push(format!("adiado até {}", hhmm(minute_of(until))));
            } else if let Some(t) = schedule::next_reminder(h, now, cfg.day_start) {
                detail.push(hhmm(t));
            }
            let mut items = vec![
                gap(12.0),
                habit_icon(h, 16.0),
                text(h.name.clone(), TextStyle::Body).grow(1.0),
                text_color(detail.join(" · "), TextStyle::Caption, "dim"),
            ];
            if let Some(l) = h.links.first() {
                items.push(button("E8A7", 28.0, &format!("link:{}:0", h.id)).tooltip(format!("Abrir {}", l.title())));
            }
            let (glyph, tip) = if h.target > 1 { ("E710", "+1") } else { ("E73E", "Feito") };
            items.push(round_button(glyph, format!("done:{}", h.id), Some(GREEN), tip));
            rows.push(row(items));
        }
        if pending.len() > 3 {
            rows.push(
                row(vec![gap(12.0), text_color(format!("+{} pendentes", pending.len() - 3), TextStyle::Caption, "dim")]).action("today"),
            );
        }
        view.expanded = Some(column(6.0, rows));
        view
    }

    fn commands(&self) -> Vec<Command> {
        let mut out = vec![
            Command::new("today", "Hábitos de hoje").icon("E8BF").keywords(&["hábitos", "habitos", "hoje", "rotina", "habits", "dia"]),
            Command::new("dashboard", "Painel de hábitos")
                .subtitle("Gráficos: o que você está seguindo e o que está falhando")
                .icon("E9D2")
                .keywords(&["hábitos", "habitos", "estatísticas", "gráficos", "dashboard", "progresso", "sequência"]),
            Command::new("new", "Novo hábito").icon("E710").input("Nome do hábito").keywords(&["hábito", "habito", "criar", "adicionar"]),
        ];
        let Some(env) = self.env.as_ref() else { return out };
        let cfg = env.cfg();
        let (now, day) = env.now();
        let store = env.store();
        let today = store.of_day(day);
        let settled = today.iter().filter(|h| store.settled(day, h)).count();
        if !today.is_empty() {
            out[0] = out[0].clone().subtitle(format!("{settled} de {} resolvidos hoje", today.len()));
        }
        let mut children = Vec::new();
        for h in &today {
            let count = store.count(day, &h.id);
            let entry = store.entry(day, &h.id);
            let mut sub = Vec::new();
            if h.target > 1 {
                sub.push(format!("{count} de {}", h.target_label(h.target)));
            }
            match entry.and_then(|e| e.mark) {
                Some(Mark::Skipped) => sub.push("pulado hoje".into()),
                Some(Mark::Failed) => sub.push("não feito hoje".into()),
                None if count >= h.target.max(1) => sub.push("feito hoje".into()),
                None => {
                    if let Some(t) = schedule::next_reminder(h, now, cfg.day_start) {
                        sub.push(format!("próximo às {}", hhmm(t)));
                    }
                }
            }
            let mut variants = vec![
                Command::new(format!("snooze:{}", h.id), "Adiar até…").subtitle("Escolha o horário em que o lembrete volta").icon("E916").children(
                    schedule::snooze_slots(now, cfg.day_start, 8)
                        .into_iter()
                        .map(|t| Command::new(format!("snooze-at:{}:{t}", h.id), format!("Às {}", hhmm(minute_of(t)))).icon("E916"))
                        .chain([Command::new(format!("snoozepick:{}", h.id), "Outro horário…").subtitle("Digite qualquer horário").icon("E70F")])
                        .collect(),
                ),
                Command::new(format!("skip:{}", h.id), "Pular hoje").subtitle("Não conta nem quebra a sequência").icon("E893"),
                Command::new(format!("habit:{}", h.id), "Ver no painel").icon("E9D2"),
            ];
            if count > 0 || entry.is_some_and(|e| e.mark.is_some()) {
                variants.insert(0, Command::new(format!("undo:{}", h.id), "Desfazer a última marcação").icon("E7A7"));
            }
            let settled = store.settled(day, h);
            let (id, tag) = if settled {
                (format!("undo:{}", h.id), "Desfazer")
            } else if h.target > 1 {
                (format!("done:{}", h.id), "+1")
            } else {
                (format!("done:{}", h.id), "Feito")
            };
            let title = if settled { format!("✓ {}", h.name) } else { h.name.clone() };
            children.push(Command::new(id, title).subtitle(sub.join(" · ")).icon(h.icon.clone()).tag(tag).children(variants));
        }
        if !children.is_empty() {
            out.push(
                Command::new("mark", "Marcar hábito")
                    .subtitle("Enter marca · → adiar, pular ou desfazer")
                    .icon("E73E")
                    .keywords(&["hábito", "habito", "feito", "concluir", "check", "adiar", "pular"])
                    .children(children),
            );
        }
        let open: Vec<SettingOption> =
            today.iter().filter(|h| !store.settled(day, h)).map(|h| SettingOption::new(h.id.clone(), h.name.clone())).collect();
        if !open.is_empty() {
            out.push(
                Command::new("failpick", "Não fiz um hábito")
                    .subtitle("Diga o motivo (opcional) e escolha o hábito")
                    .icon("E711")
                    .input("Motivo (opcional)")
                    .choices(open)
                    .keywords(&["hábito", "habito", "falhei", "motivo", "não fiz"]),
            );
        }
        for h in store.active() {
            for (i, l) in h.links.iter().enumerate() {
                let mut c = Command::new(format!("link:{}:{i}", h.id), format!("Abrir {}", l.title()))
                    .subtitle(format!("Hábito: {}", h.name))
                    .icon(h.icon.clone());
                c.keywords = vec![h.name.clone(), "hábito".into()];
                out.push(c);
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
        let status = match self.env.as_ref() {
            None => String::new(),
            Some(env) => {
                let (_, day) = env.now();
                let store = env.store();
                let n = store.active().count();
                let today = store.of_day(day);
                let settled = today.iter().filter(|h| store.settled(day, h)).count();
                if n == 0 {
                    "Nenhum hábito ainda. Abra \"Novo hábito\" na paleta.".to_string()
                } else {
                    format!("{n} hábitos · hoje {settled} de {} resolvidos.", today.len())
                }
            }
        };
        if status != self.last_status {
            self.ctx.status(status.clone());
            self.last_status = status;
        }
    }

    // --- Ações ---------------------------------------------------------------------------------

    fn action(&mut self, id: &str, value: &Value) {
        let Some(env) = self.env() else { return };
        let (verb, rest) = id.split_once(':').unwrap_or((id, ""));
        match verb {
            "today" | "late" => ui::open(env, ui::Screen::Today { focus: None, activate: true }),
            "dashboard" | "mark" => ui::open(env, ui::Screen::Overview),
            "editor" => ui::open(env, ui::Screen::Editor { id: None, name: String::new() }),
            "new" => {
                let name = value.as_str().unwrap_or("").trim().to_string();
                ui::open(env, ui::Screen::Editor { id: None, name });
            }
            "habit" => ui::open(env, ui::Screen::Habit(rest.to_string())),
            "done" => {
                env.done(rest);
                self.changed(Some(rest));
            }
            "undo" => {
                env.undo(rest);
                self.changed(Some(rest));
            }
            "skip" => {
                env.skip(rest);
                self.changed(Some(rest));
            }
            "snooze" => {
                // `snooze:<id>:<minutos>` (linha de comando), `--value=17:30`, ou sem nada:
                // abre a escolha do horário.
                let (now, _) = env.now();
                let day_start = env.cfg().day_start;
                if let Some((hid, min)) = rest.rsplit_once(':').and_then(|(h, m)| Some((h, m.parse::<u32>().ok()?))) {
                    env.snooze(hid, min);
                    self.changed(Some(hid));
                } else if let Some(t) = value.as_str().and_then(|v| schedule::snooze_target(v, now, day_start).ok()) {
                    env.snooze_until(rest, t);
                    self.changed(Some(rest));
                } else {
                    ui::open(env, ui::Screen::Snooze(rest.to_string()));
                }
            }
            "snoozepick" => ui::open(env, ui::Screen::Snooze(rest.to_string())),
            "snooze-at" => {
                if let Some((hid, t)) = rest.rsplit_once(':').and_then(|(h, t)| Some((h, t.parse::<Stamp>().ok()?))) {
                    let (now, _) = env.now();
                    if t > now {
                        env.snooze_until(hid, t);
                        self.changed(Some(hid));
                    } else {
                        ui::open(env, ui::Screen::Snooze(hid.to_string()));
                    }
                }
            }
            "fail" => match value.as_str() {
                // `--action=habits:fail:<id> --value=motivo`
                Some(reason) => {
                    env.fail(rest, Some(reason.to_string()));
                    self.changed(Some(rest));
                }
                // O ✕ do alerta: o motivo é dito na janela "Hoje".
                None => {
                    self.resolved(rest);
                    ui::open(env, ui::Screen::Today { focus: Some(rest.to_string()), activate: true });
                }
            },
            "failpick" => {
                let text = value.get("text").and_then(Value::as_str).map(String::from);
                if let Some(hid) = value.get("choice").and_then(Value::as_str) {
                    env.fail(hid, text);
                    self.changed(Some(hid));
                }
            }
            "click" => {
                let links = env.store().habit(rest).filter(|h| h.open_links_on_click).map(|h| h.links.clone()).unwrap_or_default();
                if links.is_empty() {
                    ui::open(env, ui::Screen::Today { focus: None, activate: true });
                } else {
                    launch::open_all(&links);
                }
            }
            "link" => {
                let (hid, i) = rest.rsplit_once(':').unwrap_or((rest, "0"));
                let link = env.store().habit(hid).and_then(|h| h.links.get(i.parse::<usize>().unwrap_or(0)).cloned());
                if let Some(l) = link {
                    launch::open(&l);
                }
            }
            "snapshot" => {
                let dir = value.as_str().map(PathBuf::from).unwrap_or_else(|| env.store().dir.join("snapshots"));
                self.ctx.log(format!("capturas em {}", dir.display()));
                ui::snapshot(env, dir);
            }
            _ => {}
        }
    }

    fn init(&mut self, settings: &Value, data_dir: &str) {
        let cfg = Cfg::from(settings);
        let dir = PathBuf::from(data_dir).join("habits");
        let mut store = Store::load(dir);
        if std::env::var("ISLAND_HABITS_DEMO").is_ok_and(|v| v == "1") && store.habits.is_empty() {
            let now = model::now();
            demo::seed(&mut store, habit_day(now, cfg.day_start), minute_of(now));
        }
        self.env = Some(Arc::new(Env { store: Mutex::new(store), cfg: Mutex::new(cfg), tx: Mutex::new(self.tx.clone()) }));
        self.send_sound_options();
    }

    fn send_sound_options(&self) {
        let mut options = vec![SettingOption::new("beep", "Bipe do Windows"), SettingOption::new("none", "Sem som")];
        for name in sound::system_sounds() {
            options.push(SettingOption::new(format!("sys:{name}"), name).group("Sons do Windows"));
        }
        self.ctx.options("sound", options);
    }
}

/// Próximo instante em que a agenda precisa rodar: a virada do minuto (lembretes, virada do
/// dia, começo do dia) ou o fim de um adiamento, o que vier antes.
fn next_wake(env: Option<&Arc<Env>>) -> Stamp {
    let now = model::now();
    let minute = now - now.rem_euclid(60) + 60;
    let snooze = env.and_then(|e| e.store().state.snoozes.iter().map(|s| s.until).min());
    snooze.map_or(minute, |s| s.max(now).min(minute))
}

fn wait_for(deadline: Stamp) -> Duration {
    Duration::from_millis(((deadline - model::now()).max(0) * 1000 + 50) as u64)
}

fn main() {
    // As janelas usam DPI por monitor (o processo do plugin não herda isso da ilha).
    unsafe {
        let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    run::<Custom>(|ctx: Ctx, rx, tx| {
        let mut p = Plugin {
            ctx,
            tx,
            env: None,
            island: IslandState::Hidden,
            alerted: HashSet::new(),
            late_alert: false,
            last_view: None,
            last_commands: None,
            last_status: String::new(),
        };
        let mut deadline = next_wake(None);
        loop {
            let event = match rx.recv_timeout(wait_for(deadline)) {
                Ok(e) => Some(e),
                Err(RecvTimeoutError::Timeout) => None,
                Err(_) => break,
            };
            match event {
                None => {}
                Some(Event::Host(HostMsg::Init { settings, data_dir, .. })) => {
                    p.init(&settings, &data_dir);
                    p.tick();
                }
                Some(Event::Host(HostMsg::Settings { settings })) => {
                    if let Some(env) = p.env() {
                        if let Ok(mut c) = env.cfg.lock() {
                            *c = Cfg::from(&settings);
                        }
                    }
                    ui::notify();
                    p.publish();
                }
                Some(Event::Host(HostMsg::Island { state })) => {
                    p.island = state;
                    if state == IslandState::Expanded {
                        p.publish();
                    }
                }
                Some(Event::Host(HostMsg::Palette { open: true })) => p.publish(),
                Some(Event::Host(HostMsg::Action { id, value })) => p.action(&id, &value),
                Some(Event::Host(HostMsg::Shutdown)) => {
                    ui::close();
                    break;
                }
                Some(Event::Custom(Custom::Changed(id))) => p.changed(id.as_deref()),
                Some(_) => {}
            }
            // Depois de qualquer evento (ex.: um adiamento novo), a agenda pode já ter vencido.
            if p.env.is_some() && model::now() >= deadline {
                p.tick();
            }
            if p.env.is_some() {
                deadline = next_wake(p.env.as_ref());
            }
        }
    });
}
