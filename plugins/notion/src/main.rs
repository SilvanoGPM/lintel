//! Plugin do Notion: lembretes de um banco (simula o "Inbox": a ilha avisa quando a data de
//! uma página chega e mostra quantos vencidos você ainda não viu) e "Inserir TODO rápido"
//! pela paleta, num banco e com campos extras escolhidos nas configurações.
//!
//! Toda chamada de rede roda numa thread e volta como evento: o laço principal nunca espera.

mod api;
mod props;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use island_sdk::{run, ui, Alert, Command, Compact, Ctx, Event, HostMsg, SettingOption, TextStyle, View};
use serde_json::{json, Map, Value};

use api::{ApiError, ApiResult, Source};
use props::{Clock, Prop, Reminder, ReminderRules};

const LOGO: &str = include_str!("../logo.svg");
const TOKENS_URL: &str = "https://www.notion.so/developers/tokens";
const TICK: Duration = Duration::from_secs(15);
/// Só avisa na hora lembretes que venceram há pouco (os antigos ficam no contador).
const ALERT_GRACE_S: i64 = 30 * 60;

#[derive(Clone, Debug, PartialEq)]
struct Settings {
    reminder_db: String,
    reminder_date: String,
    done_prop: String,
    default_time: (u32, u32),
    notify_before_min: i64,
    alerts: bool,
    window_days: i64,
    poll_min: u64,
    todo_db: String,
    /// Outros bancos que dá para escolher na hora de lançar.
    todo_dbs: Vec<String>,
    /// (banco ou "" = todos, campo, valor).
    todo_fields: Vec<(String, String, String)>,
    todo_alert: bool,
    open_in_app: bool,
}

impl Settings {
    fn from(v: &Value) -> Self {
        let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").trim().to_string();
        let n = |k: &str, d: f64| v.get(k).and_then(Value::as_f64).unwrap_or(d);
        let b = |k: &str, d: bool| v.get(k).and_then(Value::as_bool).unwrap_or(d);
        let time = s("default_time");
        Self {
            reminder_db: s("reminder_db"),
            reminder_date: s("reminder_date"),
            done_prop: s("done_prop"),
            default_time: props::parse_hhmm(if time.is_empty() { "09:00" } else { &time }),
            notify_before_min: n("notify_before", 0.0) as i64,
            alerts: b("alerts", true),
            window_days: n("window_days", 7.0).clamp(1.0, 60.0) as i64,
            poll_min: n("poll_min", 2.0).clamp(1.0, 60.0) as u64,
            todo_db: s("todo_db"),
            todo_dbs: v
                .get("todo_dbs")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|f| f.get("db")?.as_str().map(|d| d.trim().to_string()))
                        .filter(|d| !d.is_empty())
                        .collect()
                })
                .unwrap_or_default(),
            todo_fields: v
                .get("todo_fields")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|f| {
                            let p = f.get("property")?.as_str()?.trim();
                            let get = |k: &str| f.get(k).and_then(Value::as_str).unwrap_or("").trim().to_string();
                            (!p.is_empty()).then(|| (get("db"), p.to_string(), get("value")))
                        })
                        .collect()
                })
                .unwrap_or_default(),
            todo_alert: b("todo_alert", true),
            open_in_app: b("open_in_app", true),
        }
    }

    fn reminders_ready(&self) -> bool {
        !self.reminder_db.is_empty() && !self.reminder_date.is_empty()
    }

    /// Bancos do TODO: o padrão primeiro, depois os outros (sem repetir).
    fn todo_targets(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for id in std::iter::once(&self.todo_db).chain(&self.todo_dbs) {
            if !id.is_empty() && !out.contains(id) {
                out.push(id.clone());
            }
        }
        out
    }
}

enum Custom {
    Tick,
    /// Resultado de validar um token (`pasted` = veio da área de transferência agora).
    Connected { token: String, pasted: bool, result: ApiResult<(String, String)> },
    Sources(ApiResult<Vec<Source>>),
    Schema(String, ApiResult<Vec<Prop>>),
    Pages { source: String, result: ApiResult<Vec<Value>> },
    Created { title: String, db: String, result: ApiResult<String> },
}

fn spawn(tx: &Sender<Event<Custom>>, f: impl FnOnce() -> Custom + Send + 'static) {
    let tx = tx.clone();
    std::thread::spawn(move || {
        let _ = tx.send(Event::Custom(f()));
    });
}

/// Vistos e já avisados (chave → instante), para não repetir depois de reiniciar.
#[derive(Default)]
struct Memory {
    seen: HashMap<String, i64>,
    alerted: HashMap<String, i64>,
}

impl Memory {
    fn load(path: &Option<PathBuf>) -> Self {
        let Some(v) = path.as_ref().and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice::<Value>(&b).ok()) else {
            return Self::default();
        };
        let map = |k: &str| {
            v.get(k)
                .and_then(Value::as_object)
                .map(|m| m.iter().filter_map(|(k, v)| Some((k.clone(), v.as_i64()?))).collect())
                .unwrap_or_default()
        };
        Self { seen: map("seen"), alerted: map("alerted") }
    }

    fn save(&mut self, path: &Option<PathBuf>, now: i64) {
        let Some(path) = path else { return };
        // Esquece o que ficou bem para trás.
        let old = now - 90 * 86400;
        self.seen.retain(|_, at| *at > old);
        self.alerted.retain(|_, at| *at > old);
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(path, json!({ "seen": self.seen, "alerted": self.alerted }).to_string());
    }
}

struct Plugin {
    ctx: Ctx,
    tx: Sender<Event<Custom>>,
    cfg: Settings,
    memory_path: Option<PathBuf>,
    memory: Memory,
    token: Option<String>,
    /// Dono do token: (id, nome).
    me: Option<(String, String)>,
    /// Mensagem de erro da conexão (token recusado, colado inválido...).
    account_error: Option<String>,
    checking: bool,
    sources: Option<Vec<Source>>,
    sources_error: Option<String>,
    schemas: HashMap<String, Vec<Prop>>,
    schema_pending: HashSet<String>,
    reminders: Vec<Reminder>,
    reminders_error: Option<String>,
    polling: bool,
    last_poll: Option<Instant>,
}

impl Plugin {
    fn clock(&self) -> Clock {
        Clock { now: api::now_unix(), offset_min: api::local_offset_min() }
    }

    // --- Conta ---------------------------------------------------------------------------

    fn check_token(&mut self, token: String, pasted: bool) {
        self.checking = true;
        self.publish();
        spawn(&self.tx, move || {
            let result = api::me(&token);
            Custom::Connected { token, pasted, result }
        });
    }

    fn paste_token(&mut self) {
        match api::clipboard_text().map(|t| t.trim().to_string()) {
            // O que estiver copiado pode ser qualquer segredo: nunca vai para status ou log.
            Some(text) if api::looks_like_token(&text) => self.check_token(text, true),
            _ => {
                self.account_error = Some("O que está copiado não parece um token do Notion. Copie o token e clique de novo.".into());
                self.publish();
            }
        }
    }

    fn disconnect(&mut self) {
        api::delete_token();
        self.token = None;
        self.me = None;
        self.account_error = None;
        self.sources = None;
        self.sources_error = None;
        self.schemas.clear();
        self.reminders.clear();
        self.reminders_error = None;
        self.ctx.options("reminder_db", Vec::new());
        self.ctx.options("todo_db", Vec::new());
        self.ctx.log("conta desconectada");
        self.publish();
    }

    fn on_connected(&mut self, token: String, pasted: bool, result: ApiResult<(String, String)>) {
        self.checking = false;
        match result {
            Ok(me) => {
                if pasted && !api::save_token(&token) {
                    self.account_error = Some("Não deu para guardar o token no Gerenciador de Credenciais do Windows.".into());
                } else {
                    self.account_error = None;
                }
                self.ctx.log(format!("conectado como {}", me.1));
                self.me = Some(me);
                self.token = Some(token);
                self.load_sources();
                self.sync_schemas();
                self.poll();
            }
            Err(e) if pasted => {
                self.account_error = Some(if e.auth {
                    "O Notion recusou o token copiado. Confira se copiou o token inteiro.".into()
                } else {
                    format!("Não deu para validar o token: {e}")
                });
            }
            Err(e) => {
                // Token guardado: recusado = precisa de outro; sem rede = tenta de novo depois.
                if e.auth {
                    self.account_error = Some(format!("{e}. Crie outro token e clique em “Colar token”."));
                } else {
                    self.account_error = Some(format!("{e}. Tentando de novo em instantes."));
                    self.token = Some(token);
                }
            }
        }
        self.publish();
    }

    fn on_auth_error(&mut self, e: &ApiError) {
        if e.auth {
            self.account_error = Some(format!("{e}. Crie outro token e clique em “Colar token”."));
            self.me = None;
        }
    }

    // --- Bancos e esquemas ----------------------------------------------------------------

    fn load_sources(&mut self) {
        let Some(token) = self.token.clone() else { return };
        spawn(&self.tx, move || Custom::Sources(api::sources(&token)));
    }

    fn on_sources(&mut self, result: ApiResult<Vec<Source>>) {
        match result {
            Ok(list) => {
                self.sources_error = list.is_empty().then(|| "Nenhum banco de dados visível para este token.".into());
                let options: Vec<SettingOption> =
                    list.iter().map(|s| SettingOption { value: s.id.clone(), label: s.title.clone() }).collect();
                self.ctx.options("reminder_db", options.clone());
                self.ctx.options("todo_db", options.clone());
                self.ctx.options("todo_dbs.db", options);
                self.sources = Some(list);
                self.send_todo_options();
            }
            Err(e) => {
                self.on_auth_error(&e);
                self.sources_error = Some(e.message);
            }
        }
        self.publish();
    }

    /// Pede os esquemas que faltam (só quando o banco escolhido muda).
    fn sync_schemas(&mut self) {
        let Some(token) = self.token.clone() else { return };
        let mut ids = vec![self.cfg.reminder_db.clone()];
        ids.extend(self.cfg.todo_targets());
        for id in ids {
            if id.is_empty() {
                continue;
            }
            if self.schemas.contains_key(&id) {
                self.send_field_options(&id);
            } else if self.schema_pending.insert(id.clone()) {
                let token = token.clone();
                spawn(&self.tx, move || {
                    let result = api::schema(&token, &id);
                    Custom::Schema(id, result)
                });
            }
        }
    }

    fn on_schema(&mut self, id: String, result: ApiResult<Vec<Prop>>) {
        self.schema_pending.remove(&id);
        match result {
            Ok(props) => {
                let done: Vec<String> = props.iter().filter(|p| p.kind == "status").map(|p| format!("{}: {}", p.name, p.done.join(", "))).collect();
                self.ctx.log(format!("esquema de {} ({} campos); concluídos por status: {}", self.db_title(&id), props.len(), if done.is_empty() { "-".into() } else { done.join(" | ") }));
                self.schemas.insert(id.clone(), props);
                self.send_field_options(&id);
                if id == self.cfg.reminder_db {
                    self.poll();
                }
            }
            Err(e) => {
                self.on_auth_error(&e);
                self.ctx.log(format!("esquema do banco {id}: {e}"));
            }
        }
        self.publish();
    }

    /// Opções dos campos que dependem do banco e limpeza de escolhas que não existem mais.
    fn send_field_options(&mut self, id: &str) {
        let Some(props) = self.schemas.get(id).cloned() else { return };
        let option = |p: &Prop| SettingOption { value: p.name.clone(), label: format!("{} · {}", p.name, kind_label(&p.kind)) };
        let mut fix = Map::new();
        if id == self.cfg.reminder_db {
            let dates: Vec<&Prop> = props.iter().filter(|p| p.kind == "date").collect();
            self.ctx.options("reminder_date", dates.iter().map(|p| option(p)).collect());
            if !dates.iter().any(|p| p.name == self.cfg.reminder_date) {
                // Um campo de data só: escolhe sozinho.
                let only = if dates.len() == 1 { dates[0].name.clone() } else { String::new() };
                if only != self.cfg.reminder_date {
                    fix.insert("reminder_date".into(), json!(only));
                }
            }
            let done: Vec<&Prop> = props.iter().filter(|p| p.kind == "checkbox" || p.kind == "status").collect();
            let mut options = vec![SettingOption { value: String::new(), label: "Nenhum (mostra todos)".into() }];
            options.extend(done.iter().map(|p| option(p)));
            self.ctx.options("done_prop", options);
            if !self.cfg.done_prop.is_empty() && !done.iter().any(|p| p.name == self.cfg.done_prop) {
                fix.insert("done_prop".into(), json!(""));
            }
        }
        if self.cfg.todo_targets().iter().any(|t| t == id) {
            self.send_todo_options();
        }
        if !fix.is_empty() {
            for (k, v) in &fix {
                if k == "reminder_date" {
                    self.cfg.reminder_date = v.as_str().unwrap_or("").to_string();
                } else if k == "done_prop" {
                    self.cfg.done_prop = String::new();
                }
            }
            self.ctx.set_settings(Value::Object(fix));
        }
    }

    /// Opções dos campos extras do TODO: os bancos escolhidos e os campos de todos eles.
    fn send_todo_options(&self) {
        let targets = self.cfg.todo_targets();
        let mut dbs = vec![SettingOption { value: String::new(), label: "Todos os bancos".into() }];
        dbs.extend(targets.iter().map(|id| SettingOption { value: id.clone(), label: self.db_title(id) }));
        self.ctx.options("todo_fields.db", dbs);
        let mut fields: Vec<SettingOption> = Vec::new();
        for id in &targets {
            for p in self.schemas.get(id).into_iter().flatten().filter(|p| props::fillable(&p.kind)) {
                if !fields.iter().any(|f| f.value == p.name) {
                    fields.push(SettingOption { value: p.name.clone(), label: format!("{} · {}", p.name, kind_label(&p.kind)) });
                }
            }
        }
        fields.sort_by_key(|f| f.label.to_lowercase());
        self.ctx.options("todo_fields.property", fields);
    }

    fn db_title(&self, id: &str) -> String {
        self.sources
            .as_ref()
            .and_then(|l| l.iter().find(|s| s.id == id))
            .map(|s| s.title.clone())
            .unwrap_or_else(|| "Banco sem acesso".into())
    }

    // --- Lembretes ----------------------------------------------------------------------

    fn poll(&mut self) {
        let (Some(token), true) = (self.token.clone(), self.cfg.reminders_ready()) else {
            self.reminders.clear();
            return;
        };
        // Sem o esquema, o "concluído" por status não funciona: espera ele (on_schema chama
        // poll de novo) para não avisar nem contar páginas já finalizadas.
        if self.polling || self.me.is_none() || !self.schemas.contains_key(&self.cfg.reminder_db) {
            if !self.schemas.contains_key(&self.cfg.reminder_db) {
                self.sync_schemas();
            }
            return;
        }
        self.polling = true;
        self.last_poll = Some(Instant::now());
        let clock = self.clock();
        let (source, date_prop) = (self.cfg.reminder_db.clone(), self.cfg.reminder_date.clone());
        let (from, to) = (clock.date(-self.cfg.window_days), clock.date(1));
        spawn(&self.tx, move || {
            let result = api::pages_between(&token, &source, &date_prop, &from, &to);
            Custom::Pages { source, result }
        });
    }

    fn on_pages(&mut self, source: String, result: ApiResult<Vec<Value>>) {
        self.polling = false;
        if source != self.cfg.reminder_db {
            self.poll();
            return;
        }
        match result {
            Ok(pages) => {
                let schema = self.schemas.get(&source).cloned().unwrap_or_default();
                let rules = ReminderRules {
                    date_prop: &self.cfg.reminder_date,
                    done_prop: &self.cfg.done_prop,
                    default_time: self.cfg.default_time,
                    offset_min: api::local_offset_min(),
                };
                self.reminders = props::reminders(&pages, &rules, &schema);
                self.reminders_error = None;
            }
            Err(e) => {
                self.on_auth_error(&e);
                self.reminders_error = Some(e.message);
            }
        }
        self.check_alerts();
        self.publish();
    }

    /// Avisa os lembretes que acabaram de vencer (uma vez cada).
    fn check_alerts(&mut self) {
        let clock = self.clock();
        let now = clock.now;
        let before = self.cfg.notify_before_min * 60;
        let mut changed = false;
        for r in &self.reminders {
            if now < r.at - before || now - r.at > ALERT_GRACE_S || self.memory.alerted.contains_key(&r.key) {
                continue;
            }
            self.memory.alerted.insert(r.key.clone(), r.at);
            changed = true;
            if !self.cfg.alerts {
                continue;
            }
            self.ctx.log(format!("lembrete: {}", r.title));
            self.ctx.alert(Alert {
                id: format!("reminder:{}", r.key),
                title: r.title.clone(),
                body: format!("Lembrete do Notion · {}", props::when_label(&clock, r.at)),
                leading: Some(ui::svg(LOGO, 26.0, 26.0)),
                trailing: None,
                duration_ms: 12_000,
                action: Some(format!("open:{}", r.url)),
                accent: None,
            });
        }
        if changed {
            self.memory.save(&self.memory_path, now);
        }
    }

    fn unseen(&self) -> Vec<&Reminder> {
        let now = api::now_unix();
        self.reminders.iter().filter(|r| r.at <= now && !self.memory.seen.contains_key(&r.key)).collect()
    }

    fn open_reminders(&mut self) {
        let now = api::now_unix();
        let due: Vec<(String, i64)> = self.unseen().iter().map(|r| (r.key.clone(), r.at)).collect();
        self.memory.seen.extend(due);
        self.memory.save(&self.memory_path, now);
        let url = self.sources.as_ref().and_then(|l| l.iter().find(|s| s.id == self.cfg.reminder_db)).map(Source::url);
        match url {
            Some(url) => api::open(&url, self.cfg.open_in_app),
            None => self.ctx.log("abrir lembretes: banco não configurado"),
        }
        self.publish();
    }

    // --- TODO ---------------------------------------------------------------------------

    fn create_todo(&mut self, text: &str, choice: Option<&str>) {
        let text = text.trim().to_string();
        if text.is_empty() {
            return;
        }
        let fail = |ctx: &Ctx, body: &str| {
            ctx.alert(Alert {
                id: "todo".into(),
                title: "Não deu para criar o TODO".into(),
                body: body.into(),
                leading: Some(ui::svg(LOGO, 26.0, 26.0)),
                trailing: None,
                duration_ms: 8000,
                action: None,
                accent: Some("#FF6B6B".into()),
            })
        };
        let Some(token) = self.token.clone().filter(|_| self.me.is_some()) else {
            fail(&self.ctx, "Conecte sua conta nas configurações do plugin do Notion.");
            return;
        };
        let source = match choice.filter(|c| !c.is_empty()) {
            Some(c) => c.to_string(),
            None => self.cfg.todo_targets().into_iter().next().unwrap_or_default(),
        };
        if source.is_empty() {
            fail(&self.ctx, "Escolha o banco do TODO nas configurações do plugin do Notion.");
            return;
        }
        let db_title = self.db_title(&source);
        let cached = self.schemas.get(&source).cloned();
        // Campos de "todos os bancos" e os deste banco.
        let fields: Vec<(String, String)> = self
            .cfg
            .todo_fields
            .iter()
            .filter(|(db, _, _)| db.is_empty() || *db == source)
            .map(|(_, p, v)| (p.clone(), v.clone()))
            .collect();
        let clock = self.clock();
        let me = self.me.as_ref().map(|m| m.0.clone());
        let ctx = self.ctx.clone();
        spawn(&self.tx, move || {
            let result = (|| {
                let schema = match cached {
                    Some(s) => s,
                    None => api::schema(&token, &source)?,
                };
                let title_prop = schema
                    .iter()
                    .find(|p| p.kind == "title")
                    .map(|p| p.name.clone())
                    .ok_or_else(|| ApiError { auth: false, message: "O banco não tem campo de título".into() })?;
                let mut properties = Map::new();
                properties.insert(title_prop, props::title_value(&text));
                for (name, raw) in &fields {
                    let Some(prop) = schema.iter().find(|p| &p.name == name) else {
                        ctx.log(format!("TODO: o banco \"{db_title}\" não tem o campo \"{name}\" (ignorado)"));
                        continue;
                    };
                    match props::property_value(&prop.kind, &props::expand(raw, &clock, me.as_deref())) {
                        Ok(v) => {
                            properties.insert(name.clone(), v);
                        }
                        Err(e) => ctx.log(format!("TODO: campo \"{name}\" ignorado: {e}")),
                    }
                }
                api::create_page(&token, &source, Value::Object(properties))
            })();
            Custom::Created { title: text, db: db_title, result }
        });
    }

    fn on_created(&mut self, title: String, db: String, result: ApiResult<String>) {
        match result {
            Ok(url) => {
                self.ctx.log(format!("TODO criado em {db}: {title}"));
                if self.cfg.todo_alert {
                    self.ctx.alert(Alert {
                        id: "todo".into(),
                        title: format!("TODO criado em {db}"),
                        body: format!("{title} · clique para abrir"),
                        leading: Some(ui::svg(LOGO, 26.0, 26.0)),
                        trailing: None,
                        duration_ms: 6000,
                        action: Some(format!("open:{url}")),
                        accent: None,
                    });
                }
            }
            Err(e) => {
                self.on_auth_error(&e);
                self.ctx.log(format!("TODO não criado: {e}"));
                self.ctx.alert(Alert {
                    id: "todo".into(),
                    title: "Não deu para criar o TODO".into(),
                    body: e.message,
                    leading: Some(ui::svg(LOGO, 26.0, 26.0)),
                    trailing: None,
                    duration_ms: 8000,
                    action: None,
                    accent: Some("#FF6B6B".into()),
                });
                self.publish();
            }
        }
    }

    // --- Saída ---------------------------------------------------------------------------

    fn publish(&self) {
        let unseen = self.unseen().len();
        let mut view = View { priority: 5, ..Default::default() };
        if unseen > 0 {
            let counter = ui::row_gap(5.0, vec![ui::svg(LOGO, 16.0, 16.0), ui::text(unseen.to_string(), TextStyle::Label)])
                .key("count")
                .action("open_reminders");
            let compact = Compact { left: Vec::new(), right: vec![counter] };
            view.compact = Some(compact.clone());
            view.compact_shared = Some(compact);
        }
        self.ctx.view(view);

        let targets = self.cfg.todo_targets();
        let names: Vec<String> = targets.iter().map(|id| self.db_title(id)).collect();
        let todo_sub = match names.as_slice() {
            [] => "Salva num banco do Notion (escolha nas configurações)".to_string(),
            [one] => format!("Salva em “{one}” no Notion"),
            [first, rest @ ..] => format!("Salva em “{first}” ou em mais {} banco(s)", rest.len()),
        };
        let choices: Vec<SettingOption> = if targets.len() > 1 {
            targets.iter().zip(&names).map(|(id, name)| SettingOption { value: id.clone(), label: name.clone() }).collect()
        } else {
            Vec::new()
        };
        let mut keywords = vec!["todo", "tarefa", "notion", "lembrar", "anotar"];
        keywords.extend(names.iter().map(String::as_str));
        self.ctx.commands(vec![
            Command::new("todo", "Inserir TODO rápido")
                .subtitle(todo_sub)
                .icon("E710")
                .keywords(&keywords)
                .input("O que precisa fazer?")
                .choices(choices),
            Command::new("open_reminders", "Notion: abrir lembretes")
                .subtitle(match unseen {
                    0 => "Nenhum lembrete vencido sem ver".to_string(),
                    1 => "1 lembrete vencido".to_string(),
                    n => format!("{n} lembretes vencidos"),
                })
                .icon("E8F5")
                .keywords(&["notion", "lembretes", "inbox"]),
            Command::new("refresh", "Notion: atualizar").icon("E72C").keywords(&["notion", "sincronizar"]),
        ]);

        let status = if self.checking {
            "Validando o token…".to_string()
        } else if let Some(e) = &self.account_error {
            e.clone()
        } else if let Some((_, name)) = &self.me {
            let mut parts = vec![format!("Conectado como {name}")];
            match (&self.sources, &self.sources_error) {
                (_, Some(e)) => parts.push(e.clone()),
                (Some(l), None) => parts.push(format!("{} banco(s)", l.len())),
                _ => {}
            }
            if let Some(e) = &self.reminders_error {
                parts.push(format!("Lembretes: {e}"));
            } else if self.cfg.reminders_ready() {
                let now = api::now_unix();
                let next = self.reminders.iter().filter(|r| r.at > now).count();
                parts.push(format!("{} vencido(s) sem ver, {next} por vir", unseen));
            } else {
                parts.push("Escolha o banco e o campo de data dos lembretes".into());
            }
            parts.join(" · ")
        } else if self.token.is_some() {
            "Conectando…".to_string()
        } else {
            "Não conectado. Em “Criar token…”, crie um token, copie-o e clique em “Colar token”.".to_string()
        };
        self.ctx.status(status);
    }

    // --- Eventos -------------------------------------------------------------------------

    fn on_settings(&mut self, settings: &Value) {
        let new = Settings::from(settings);
        let old = std::mem::replace(&mut self.cfg, new);
        if old.reminder_db != self.cfg.reminder_db || old.todo_targets() != self.cfg.todo_targets() {
            self.sync_schemas();
            self.send_todo_options();
        }
        let reminders_changed = old.reminder_db != self.cfg.reminder_db
            || old.reminder_date != self.cfg.reminder_date
            || old.done_prop != self.cfg.done_prop
            || old.default_time != self.cfg.default_time
            || old.window_days != self.cfg.window_days;
        if reminders_changed {
            if !self.cfg.reminders_ready() {
                self.reminders.clear();
            }
            self.poll();
        }
        self.publish();
    }

    fn on_tick(&mut self) {
        let due = self.last_poll.is_none_or(|t| t.elapsed() >= Duration::from_secs(self.cfg.poll_min * 60));
        if self.me.is_none() {
            // Sem rede na hora de validar: tenta de novo a cada ~2 min.
            if let (Some(token), false) = (self.token.clone(), self.checking) {
                if due {
                    self.last_poll = Some(Instant::now());
                    self.check_token(token, false);
                }
            }
            return;
        }
        if self.sources.is_none() && due {
            self.load_sources();
        }
        if due {
            self.poll();
        }
        let before = self.unseen().len();
        self.check_alerts();
        // Um lembrete venceu desde o último tique: o contador muda.
        if self.reminders.iter().any(|r| r.at <= api::now_unix()) || before > 0 {
            self.publish();
        }
    }

    fn on_action(&mut self, id: &str, value: &Value) {
        match id {
            "create_token" => api::open(TOKENS_URL, false),
            "paste_token" => self.paste_token(),
            "disconnect" => self.disconnect(),
            "todo" => match value {
                Value::String(text) => self.create_todo(text, None),
                v => self.create_todo(v["text"].as_str().unwrap_or(""), v["choice"].as_str()),
            },
            "open_reminders" | "count" => self.open_reminders(),
            "refresh" => {
                self.schemas.clear();
                self.load_sources();
                self.sync_schemas();
                self.last_poll = None;
                self.poll();
            }
            _ => {
                if let Some(url) = id.strip_prefix("open:") {
                    // Abrir um lembrete pelo aviso conta como visto.
                    if let Some(r) = self.reminders.iter().find(|r| r.url == url) {
                        self.memory.seen.insert(r.key.clone(), r.at);
                        self.memory.save(&self.memory_path, api::now_unix());
                    }
                    api::open(url, self.cfg.open_in_app);
                    self.publish();
                }
            }
        }
    }
}

/// Nome do tipo de campo, em português.
fn kind_label(kind: &str) -> &str {
    match kind {
        "title" => "título",
        "rich_text" => "texto",
        "select" => "seleção",
        "multi_select" => "multisseleção",
        "status" => "status",
        "date" => "data",
        "checkbox" => "caixa",
        "number" => "número",
        "url" => "link",
        "email" => "e-mail",
        "phone_number" => "telefone",
        "people" => "pessoa",
        other => other,
    }
}

fn main() {
    run::<Custom>(|ctx: Ctx, rx, tx| {
        let ticker = tx.clone();
        std::thread::spawn(move || loop {
            std::thread::sleep(TICK);
            if ticker.send(Event::Custom(Custom::Tick)).is_err() {
                break;
            }
        });
        let mut p = Plugin {
            ctx,
            tx,
            cfg: Settings::from(&Value::Null),
            memory_path: None,
            memory: Memory::default(),
            token: None,
            me: None,
            account_error: None,
            checking: false,
            sources: None,
            sources_error: None,
            schemas: HashMap::new(),
            schema_pending: HashSet::new(),
            reminders: Vec::new(),
            reminders_error: None,
            polling: false,
            last_poll: None,
        };
        for event in rx {
            match event {
                Event::Host(HostMsg::Init { settings, data_dir, .. }) => {
                    p.memory_path = Some(PathBuf::from(data_dir).join("cache").join("notion.json"));
                    p.memory = Memory::load(&p.memory_path);
                    p.cfg = Settings::from(&settings);
                    match api::load_token() {
                        Some(token) => p.check_token(token, false),
                        None => p.publish(),
                    }
                }
                Event::Host(HostMsg::Settings { settings }) => p.on_settings(&settings),
                Event::Host(HostMsg::Action { id, value }) => p.on_action(&id, &value),
                Event::Host(HostMsg::Shutdown) => break,
                Event::Host(_) => {}
                Event::Custom(Custom::Tick) => p.on_tick(),
                Event::Custom(Custom::Connected { token, pasted, result }) => p.on_connected(token, pasted, result),
                Event::Custom(Custom::Sources(result)) => p.on_sources(result),
                Event::Custom(Custom::Schema(id, result)) => p.on_schema(id, result),
                Event::Custom(Custom::Pages { source, result }) => p.on_pages(source, result),
                Event::Custom(Custom::Created { title, db, result }) => p.on_created(title, db, result),
            }
        }
    });
}
