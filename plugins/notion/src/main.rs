//! Plugin do Notion: lembretes de um banco (simula o "Inbox": a ilha avisa quando a data de
//! uma página chega e mostra quantos vencidos você ainda não viu) e "Inserir TODO rápido"
//! pela paleta, em bancos escolhidos nas configurações, cada um com os seus campos extras.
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
    /// Bancos do TODO (o primeiro é o padrão), cada um com os seus campos extras.
    todo_banks: Vec<Bank>,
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
            todo_banks: v
                .get("todo_banks")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Bank::from).collect())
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
        for bank in &self.todo_banks {
            if !out.contains(&bank.db) {
                out.push(bank.db.clone());
            }
        }
        out
    }

    /// Campos extras de um banco do TODO.
    fn todo_fields(&self, db: &str) -> Vec<(String, String)> {
        self.todo_banks.iter().find(|b| b.db == db).map(|b| b.fields.clone()).unwrap_or_default()
    }
}

/// Campos extras por banco (no item da lista: `field1`/`value1` … `field4`/`value4`).
const SLOTS: usize = 4;

/// Um banco do TODO e os campos (nome, valor) preenchidos em cada TODO novo.
#[derive(Clone, Debug, PartialEq)]
struct Bank {
    db: String,
    fields: Vec<(String, String)>,
}

impl Bank {
    fn from(item: &Value) -> Option<Self> {
        let get = |k: &str| item.get(k).and_then(Value::as_str).unwrap_or("").trim().to_string();
        let db = get("db");
        let fields = (1..=SLOTS)
            .filter_map(|i| {
                let name = get(&format!("field{i}"));
                (!name.is_empty()).then(|| (name, get(&format!("value{i}"))))
            })
            .collect();
        (!db.is_empty()).then_some(Self { db, fields })
    }
}

/// Configuração antiga (banco padrão, outros bancos e campos por banco ou de "todos") → a
/// lista de bancos com os campos de cada um. `None` = nada a migrar (a lista nova já tem
/// algo; o host manda a lista vazia como padrão). Depois de migrar, as chaves antigas são
/// apagadas, então esvaziar a lista nova não traz as antigas de volta.
fn migrate_todo(v: &Value) -> Option<(Value, usize)> {
    if v.get("todo_banks").and_then(Value::as_array).is_some_and(|a| !a.is_empty()) {
        return None;
    }
    let text = |x: &Value| x.as_str().unwrap_or("").trim().to_string();
    let mut dbs: Vec<String> = Vec::new();
    let others = v.get("todo_dbs").and_then(Value::as_array).into_iter().flatten().map(|i| text(&i["db"]));
    for db in std::iter::once(text(&v["todo_db"])).chain(others) {
        if !db.is_empty() && !dbs.contains(&db) {
            dbs.push(db);
        }
    }
    if dbs.is_empty() {
        return None;
    }
    let fields: Vec<(String, String, String)> = v
        .get("todo_fields")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|f| (text(&f["db"]), text(&f["property"]), text(&f["value"])))
        .filter(|(_, p, _)| !p.is_empty())
        .collect();
    let mut dropped = 0;
    let banks = dbs
        .iter()
        .map(|db| {
            let mut item = Map::new();
            item.insert("db".into(), json!(db));
            let mine: Vec<_> = fields.iter().filter(|(d, _, _)| d.is_empty() || d == db).collect();
            dropped += mine.len().saturating_sub(SLOTS);
            for (i, (_, name, value)) in mine.into_iter().take(SLOTS).enumerate() {
                item.insert(format!("field{}", i + 1), json!(name));
                item.insert(format!("value{}", i + 1), json!(value));
            }
            Value::Object(item)
        })
        .collect();
    Some((Value::Array(banks), dropped))
}

/// Página onde o banco está (do cache de títulos), se tiver nome.
fn db_context(s: &Source, parents: &HashMap<String, String>) -> Option<String> {
    s.parent.as_ref().and_then(|(_, id)| parents.get(id)).filter(|t| !t.is_empty()).cloned()
}

/// "2026-03-17T…" → "editado em 17/03/2026".
fn edited_label(iso: &str) -> Option<String> {
    let (y, rest) = iso.split_once('-')?;
    let (m, rest) = rest.split_once('-')?;
    let d = rest.get(..2)?;
    Some(format!("editado em {d}/{m}/{y}"))
}

/// Opções de banco com contexto: a página onde cada um está. Página com dois ou mais bancos
/// vira submenu; os outros ficam soltos, com a página à direita. Nome repetido sem página
/// conhecida: a data da última edição.
fn db_options(sources: &[Source], parents: &HashMap<String, String>) -> Vec<SettingOption> {
    let contexts: Vec<Option<String>> = sources.iter().map(|s| db_context(s, parents)).collect();
    let mut per_page: HashMap<&str, usize> = HashMap::new();
    for c in contexts.iter().flatten() {
        *per_page.entry(c.as_str()).or_default() += 1;
    }
    let mut per_title: HashMap<String, usize> = HashMap::new();
    for s in sources {
        *per_title.entry(api::sort_key(&s.title)).or_default() += 1;
    }
    let mut out: Vec<(bool, String, String, SettingOption)> = sources
        .iter()
        .zip(&contexts)
        .map(|(s, context)| {
            let mut o = SettingOption::new(&s.id, &s.title);
            match context {
                Some(c) => {
                    o = o.detail(c);
                    if per_page[c.as_str()] > 1 {
                        o = o.group(c);
                    }
                }
                None if per_title[&api::sort_key(&s.title)] > 1 => {
                    if let Some(e) = edited_label(&s.edited) {
                        o = o.detail(e);
                    }
                }
                None => {}
            }
            let group = o.group.as_deref().map(api::sort_key).unwrap_or_default();
            (o.group.is_some(), group, api::sort_key(&s.title), o)
        })
        .collect();
    out.sort_by(|a, b| (a.0, &a.1, &a.2).cmp(&(b.0, &b.1, &b.2)));
    out.into_iter().map(|(.., o)| o).collect()
}

enum Custom {
    Tick,
    /// Resultado de validar um token (`pasted` = veio da área de transferência agora).
    Connected { token: String, pasted: bool, result: ApiResult<(String, String)> },
    Sources(ApiResult<Vec<Source>>),
    Schema(String, ApiResult<Vec<Prop>>),
    Pages { source: String, result: ApiResult<Vec<Value>> },
    Created { title: String, db: String, result: ApiResult<String> },
    /// Títulos das páginas onde os bancos estão (id → título; "" = sem título ou sem acesso).
    Parents(HashMap<String, String>),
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
    /// Páginas onde os bancos estão (id → título), guardadas entre execuções.
    parents: HashMap<String, String>,
    parents_path: Option<PathBuf>,
    parents_busy: bool,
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
        self.ctx.options("todo_banks.db", Vec::new());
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
                self.sources = Some(list);
                self.log_context();
                self.send_db_options();
                self.send_todo_options();
                self.resolve_parents();
            }
            Err(e) => {
                self.on_auth_error(&e);
                self.sources_error = Some(e.message);
            }
        }
        self.publish();
    }

    /// Quantos bancos têm a página conhecida (para conferir a busca na conta real).
    fn log_context(&self) {
        let Some(list) = &self.sources else { return };
        let with_page = list.iter().filter(|s| s.parent.is_some()).count();
        let named = list.iter().filter(|s| db_context(s, &self.parents).is_some()).count();
        self.ctx.log(format!("{} banco(s); {with_page} dentro de uma página; {named} com o nome da página", list.len()));
    }

    fn send_db_options(&self) {
        let Some(list) = &self.sources else { return };
        let options = db_options(list, &self.parents);
        self.ctx.options("reminder_db", options.clone());
        self.ctx.options("todo_banks.db", options);
    }

    /// Busca (numa thread) os títulos das páginas onde os bancos estão que ainda não estão no
    /// cache.
    fn resolve_parents(&mut self) {
        let (Some(token), Some(list)) = (self.token.clone(), self.sources.as_ref()) else { return };
        if self.parents_busy {
            return;
        }
        let mut missing: Vec<(String, String)> = Vec::new();
        for (kind, id) in list.iter().filter_map(|s| s.parent.as_ref()) {
            if !self.parents.contains_key(id) && !missing.iter().any(|(_, i)| i == id) {
                missing.push((kind.clone(), id.clone()));
            }
        }
        if missing.is_empty() {
            return;
        }
        self.parents_busy = true;
        spawn(&self.tx, move || {
            let mut found = HashMap::new();
            for (kind, id) in missing.into_iter().take(150) {
                match api::parent_title(&token, &kind, &id) {
                    Ok(title) => {
                        found.insert(id, title.unwrap_or_default());
                    }
                    // Token recusado ou "espere": fica para a próxima atualização.
                    Err(_) => break,
                }
            }
            Custom::Parents(found)
        });
    }

    fn on_parents(&mut self, found: HashMap<String, String>) {
        self.parents_busy = false;
        if found.is_empty() {
            return;
        }
        self.parents.extend(found);
        self.log_context();
        if let Some(path) = &self.parents_path {
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = std::fs::write(path, json!(self.parents).to_string());
        }
        self.send_db_options();
        self.send_todo_options();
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
        let option = |p: &Prop| SettingOption::new(&p.name, format!("{} · {}", p.name, kind_label(&p.kind)));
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
            let mut options = vec![SettingOption::new("", "Nenhum (mostra todos)")];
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

    /// Opções dos campos extras do TODO: os campos de cada banco escolhido, marcados com o
    /// banco (a página do item mostra só os do banco dele).
    fn send_todo_options(&self) {
        let mut fields = vec![SettingOption::new("", "Nenhum")];
        for id in &self.cfg.todo_targets() {
            let name = self.db_title(id);
            let mut list: Vec<&Prop> = self.schemas.get(id).into_iter().flatten().filter(|p| props::fillable(&p.kind)).collect();
            list.sort_by_key(|p| p.name.to_lowercase());
            fields.extend(
                list.iter().map(|p| SettingOption::new(&p.name, format!("{} · {}", p.name, kind_label(&p.kind))).scope(id).group(&name)),
            );
            // Campo escolhido que o banco não tem (veio de "todos os bancos", ou foi renomeado):
            // aparece marcado em vez de sumir.
            if let Some(schema) = self.schemas.get(id) {
                for (field, _) in self.cfg.todo_fields(id) {
                    if !schema.iter().any(|p| p.name == field) && !fields.iter().any(|o| o.value == field && o.scope.as_deref() == Some(id)) {
                        fields.push(SettingOption::new(&field, format!("{field} (não existe neste banco)")).scope(id).group(&name));
                    }
                }
            }
        }
        for i in 1..=SLOTS {
            self.ctx.options(&format!("todo_banks.field{i}"), fields.clone());
        }
    }

    /// Nome do banco; com a página onde ele está quando há outro com o mesmo nome.
    fn db_title(&self, id: &str) -> String {
        let Some(list) = &self.sources else { return "Banco sem acesso".into() };
        let Some(s) = list.iter().find(|s| s.id == id) else { return "Banco sem acesso".into() };
        let key = api::sort_key(&s.title);
        let repeated = list.iter().filter(|o| api::sort_key(&o.title) == key).count() > 1;
        match db_context(s, &self.parents).filter(|_| repeated) {
            Some(page) => format!("{} · {page}", s.title),
            None => s.title.clone(),
        }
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
        let fields = self.cfg.todo_fields(&source);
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
                    .ok_or_else(|| ApiError { auth: false, message: "O banco não tem campo de título".into(), wait: false })?;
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
            targets.iter().zip(&names).map(|(id, name)| SettingOption::new(id, name)).collect()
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
        // Títulos de página que ficaram faltando (o Notion pediu para esperar, por exemplo).
        self.resolve_parents();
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
                self.parents.clear();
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
            parents: HashMap::new(),
            parents_path: None,
            parents_busy: false,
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
                    p.memory_path = Some(PathBuf::from(&data_dir).join("cache").join("notion.json"));
                    p.memory = Memory::load(&p.memory_path);
                    p.parents_path = Some(PathBuf::from(&data_dir).join("cache").join("notion-pages.json"));
                    p.parents = p
                        .parents_path
                        .as_ref()
                        .and_then(|f| std::fs::read(f).ok())
                        .and_then(|b| serde_json::from_slice(&b).ok())
                        .unwrap_or_default();
                    let mut settings = settings;
                    if let Some((banks, dropped)) = migrate_todo(&settings) {
                        p.ctx.log(match dropped {
                            0 => "TODO: bancos e campos extras passados para a lista nova".to_string(),
                            n => format!("TODO: bancos e campos extras passados para a lista nova ({n} campo(s) além de {SLOTS} por banco ficaram de fora)"),
                        });
                        p.ctx.set_settings(json!({ "todo_banks": banks, "todo_db": "", "todo_dbs": [], "todo_fields": [] }));
                        settings["todo_banks"] = banks;
                    }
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
                Event::Custom(Custom::Parents(found)) => p.on_parents(found),
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(id: &str, title: &str, parent: Option<&str>, edited: &str) -> Source {
        Source {
            id: id.into(),
            title: title.into(),
            database_id: String::new(),
            parent: parent.map(|p| ("page_id".to_string(), p.to_string())),
            edited: edited.into(),
        }
    }

    #[test]
    fn migra_bancos_e_campos() {
        let old = json!({
            "todo_db": "a",
            "todo_dbs": [{ "db": "b" }, { "db": "a" }, { "db": "" }],
            "todo_fields": [
                { "db": "", "property": "Status", "value": "Não iniciado" },
                { "db": "b", "property": "Tags", "value": "casa" },
                { "db": "a", "property": "", "value": "x" }
            ]
        });
        let (banks, dropped) = migrate_todo(&old).unwrap();
        assert_eq!(dropped, 0);
        assert_eq!(banks, json!([
            { "db": "a", "field1": "Status", "value1": "Não iniciado" },
            { "db": "b", "field1": "Status", "value1": "Não iniciado", "field2": "Tags", "value2": "casa" }
        ]));
        // Já migrado ou sem nada: não mexe.
        assert!(migrate_todo(&json!({ "todo_banks": [{ "db": "x" }], "todo_db": "a" })).is_none());
        assert!(migrate_todo(&json!({ "todo_banks": [], "todo_db": "a" })).is_some());
        assert!(migrate_todo(&json!({ "todo_banks": [], "todo_db": "", "todo_dbs": [], "todo_fields": [] })).is_none());
        assert!(migrate_todo(&json!({})).is_none());
        // E a lista nova vira a configuração.
        let cfg = Settings::from(&json!({ "todo_banks": banks }));
        assert_eq!(cfg.todo_targets(), ["a", "b"]);
        assert_eq!(cfg.todo_fields("b"), [("Status".to_string(), "Não iniciado".to_string()), ("Tags".to_string(), "casa".to_string())]);
        assert!(cfg.todo_fields("c").is_empty());
    }

    #[test]
    fn bancos_com_contexto() {
        let parents: HashMap<String, String> =
            [("p1", "Projeto A"), ("p2", "Projeto B"), ("p3", "Casa")].map(|(k, v)| (k.to_string(), v.to_string())).into();
        let sources = vec![
            source("1", "Cards", Some("p1"), ""),
            source("2", "Ideias", Some("p1"), ""),
            source("3", "Cards", Some("p2"), ""),
            source("4", "Ideias", Some("p2"), ""),
            source("5", "💡 Ideias", None, ""),
            source("6", "To-dos", Some("p3"), ""),
            source("7", "Gastos", None, "2026-03-17T10:00:00.000Z"),
            source("8", "Gastos", Some("sem-acesso"), "2026-01-02T10:00:00.000Z"),
        ];
        let options = db_options(&sources, &parents);
        let shown: Vec<(String, Option<String>, Option<String>)> =
            options.iter().map(|o| (o.label.clone(), o.group.clone(), o.detail.clone())).collect();
        let s = |x: &str| Some(x.to_string());
        assert_eq!(shown, vec![
            // Soltos (emoji não conta na ordem), depois os submenus por página.
            ("Gastos".into(), None, s("editado em 17/03/2026")),
            ("Gastos".into(), None, s("editado em 02/01/2026")),
            ("💡 Ideias".into(), None, None),
            ("To-dos".into(), None, s("Casa")),
            ("Cards".into(), s("Projeto A"), s("Projeto A")),
            ("Ideias".into(), s("Projeto A"), s("Projeto A")),
            ("Cards".into(), s("Projeto B"), s("Projeto B")),
            ("Ideias".into(), s("Projeto B"), s("Projeto B")),
        ]);
    }

    #[test]
    fn banco_do_item() {
        let item = json!({ "db": " a ", "field1": "Status", "value1": "Feito", "field2": "", "value2": "x", "field3": "Tags" });
        let bank = Bank::from(&item).unwrap();
        assert_eq!(bank.db, "a");
        assert_eq!(bank.fields, [("Status".to_string(), "Feito".to_string()), ("Tags".to_string(), String::new())]);
        assert!(Bank::from(&json!({ "db": "" })).is_none());
    }
}
