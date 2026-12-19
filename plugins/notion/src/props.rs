//! Partes puras do plugin (sem rede): datas, valores dos campos do TODO, esquema dos bancos
//! e cálculo dos lembretes vencidos.

use serde_json::{json, Value};

// --- Datas ------------------------------------------------------------------------------------

/// Dias desde 1970-01-01 de uma data civil (algoritmo de Howard Hinnant).
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = m as i64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Data civil de um número de dias desde 1970-01-01.
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Relógio e fuso usados para calcular datas locais.
#[derive(Clone, Copy, Debug)]
pub struct Clock {
    /// Agora, em segundos Unix (UTC).
    pub now: i64,
    /// Diferença do horário local para o UTC, em minutos (Brasília = -180).
    pub offset_min: i32,
}

impl Clock {
    /// Segundos Unix "no relógio local" (para extrair dia e hora locais).
    fn local(&self, utc: i64) -> i64 {
        utc + self.offset_min as i64 * 60
    }

    /// Data local "AAAA-MM-DD", `days` dias a partir de hoje.
    pub fn date(&self, days: i64) -> String {
        let (y, m, d) = civil_from_days(self.local(self.now).div_euclid(86400) + days);
        format!("{y:04}-{m:02}-{d:02}")
    }

    /// "AAAA-MM-DDTHH:MM:SS-03:00" (agora, no fuso local).
    pub fn datetime(&self) -> String {
        let local = self.local(self.now);
        let (y, m, d) = civil_from_days(local.div_euclid(86400));
        let secs = local.rem_euclid(86400);
        let sign = if self.offset_min < 0 { '-' } else { '+' };
        let off = self.offset_min.abs();
        format!(
            "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}{sign}{:02}:{:02}",
            secs / 3600,
            secs / 60 % 60,
            secs % 60,
            off / 60,
            off % 60
        )
    }

    /// Hora local "HH:MM" de um instante.
    pub fn hhmm(&self, utc: i64) -> String {
        let secs = self.local(utc).rem_euclid(86400);
        format!("{:02}:{:02}", secs / 3600, secs / 60 % 60)
    }

    /// Dia local de um instante (dias desde 1970).
    pub fn day(&self, utc: i64) -> i64 {
        self.local(utc).div_euclid(86400)
    }
}

/// "09:00" → (9, 0). Inválido = 9h.
pub fn parse_hhmm(s: &str) -> (u32, u32) {
    let mut it = s.trim().split([':', 'h', 'H']);
    let h = it.next().and_then(|v| v.trim().parse::<u32>().ok()).filter(|h| *h < 24);
    let m = it.next().map(|v| v.trim()).filter(|v| !v.is_empty()).and_then(|v| v.parse::<u32>().ok()).unwrap_or(0);
    match h {
        Some(h) if m < 60 => (h, m),
        _ => (9, 0),
    }
}

fn num<T: std::str::FromStr>(s: &str, range: std::ops::Range<usize>) -> Option<T> {
    s.get(range)?.parse().ok()
}

/// Instante (segundos Unix) do `start` de uma data do Notion. Data sem hora usa
/// `default_time` no fuso local; data e hora sem fuso (com `time_zone`) contam como locais.
pub fn parse_date(start: &str, default_time: (u32, u32), offset_min: i32) -> Option<i64> {
    let s = start.trim();
    let (y, mo, d): (i64, u32, u32) = (num(s, 0..4)?, num(s, 5..7)?, num(s, 8..10)?);
    if s.get(4..5) != Some("-") || s.get(7..8) != Some("-") || !(1..=12).contains(&mo) || !(1..=31).contains(&d) {
        return None;
    }
    let day = days_from_civil(y, mo, d) * 86400;
    let local = offset_min as i64 * 60;
    if s.len() == 10 {
        return Some(day + (default_time.0 * 3600 + default_time.1 * 60) as i64 - local);
    }
    let rest = s.get(10..)?;
    let rest = rest.strip_prefix('T').or_else(|| rest.strip_prefix(' '))?;
    let h: i64 = num(rest, 0..2)?;
    let mi: i64 = num(rest, 3..5)?;
    let mut i = 5;
    let mut sec = 0i64;
    if rest.get(5..6) == Some(":") {
        sec = num(rest, 6..8)?;
        i = 8;
    }
    // Frações de segundo.
    if rest.get(i..i + 1) == Some(".") {
        i += 1;
        while rest.as_bytes().get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
    }
    let base = day + h * 3600 + mi * 60 + sec;
    let zone = &rest[i..];
    if zone.is_empty() {
        return Some(base - local);
    }
    if zone == "Z" || zone == "z" {
        return Some(base);
    }
    let sign = match zone.as_bytes()[0] {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let zh: i64 = num(zone, 1..3)?;
    let zm: i64 = if zone.get(3..4) == Some(":") { num(zone, 4..6)? } else { num(zone, 3..5).unwrap_or(0) };
    Some(base - sign * (zh * 3600 + zm * 60))
}

/// "Hoje 14:30", "Amanhã 09:00", "Ontem", "12/03 10:00".
pub fn when_label(clock: &Clock, utc: i64) -> String {
    let day = clock.day(utc) - clock.day(clock.now);
    let time = clock.hhmm(utc);
    match day {
        0 => format!("Hoje {time}"),
        1 => format!("Amanhã {time}"),
        -1 => format!("Ontem {time}"),
        _ => {
            let (_, m, d) = civil_from_days(clock.day(utc));
            format!("{d:02}/{m:02} {time}")
        }
    }
}

// --- Valores do TODO ----------------------------------------------------------------------------

/// Substitui `{hoje}`, `{amanhã}` (ou `{amanha}`), `{agora}` e `{eu}`.
pub fn expand(value: &str, clock: &Clock, me: Option<&str>) -> String {
    value
        .replace("{hoje}", &clock.date(0))
        .replace("{amanhã}", &clock.date(1))
        .replace("{amanha}", &clock.date(1))
        .replace("{agora}", &clock.datetime())
        .replace("{eu}", me.unwrap_or(""))
}

fn rich(text: &str) -> Value {
    json!([{ "type": "text", "text": { "content": text } }])
}

/// Valor de propriedade (formato da API) para o título.
pub fn title_value(text: &str) -> Value {
    json!({ "title": rich(text) })
}

/// Tipos que dá para preencher com um valor fixo.
pub fn fillable(kind: &str) -> bool {
    matches!(
        kind,
        "rich_text" | "select" | "multi_select" | "status" | "date" | "checkbox" | "number" | "url" | "email" | "phone_number" | "people"
    )
}

/// Converte o texto configurado (já com os tokens trocados) no valor da propriedade.
/// `Err` explica por que não deu.
pub fn property_value(kind: &str, raw: &str) -> Result<Value, String> {
    let raw = raw.trim();
    let list = || raw.split(',').map(str::trim).filter(|s| !s.is_empty()).collect::<Vec<_>>();
    Ok(match kind {
        "rich_text" => json!({ "rich_text": rich(raw) }),
        "select" => json!({ "select": { "name": raw } }),
        "status" => json!({ "status": { "name": raw } }),
        "multi_select" => json!({ "multi_select": list().iter().map(|n| json!({ "name": n })).collect::<Vec<_>>() }),
        "date" => {
            if parse_date(raw, (0, 0), 0).is_none() {
                return Err(format!("\"{raw}\" não é uma data (use {{hoje}}, {{amanhã}}, {{agora}} ou AAAA-MM-DD)"));
            }
            json!({ "date": { "start": raw } })
        }
        "checkbox" => {
            let on = matches!(raw.to_lowercase().as_str(), "sim" | "true" | "1" | "x" | "marcado" | "yes" | "on");
            json!({ "checkbox": on })
        }
        "number" => {
            let n: f64 = raw.replace(',', ".").parse().map_err(|_| format!("\"{raw}\" não é um número"))?;
            json!({ "number": n })
        }
        "url" => json!({ "url": raw }),
        "email" => json!({ "email": raw }),
        "phone_number" => json!({ "phone_number": raw }),
        "people" => json!({ "people": list().iter().map(|id| json!({ "object": "user", "id": id })).collect::<Vec<_>>() }),
        other => return Err(format!("o tipo \"{other}\" não pode ser preenchido")),
    })
}

// --- Esquema ------------------------------------------------------------------------------------

/// Uma propriedade do banco.
#[derive(Clone, Debug, PartialEq)]
pub struct Prop {
    pub name: String,
    pub kind: String,
    /// Status: opções do grupo "Concluído".
    pub done: Vec<String>,
}

/// Propriedades de um data source (`properties` da API), em ordem alfabética.
pub fn schema(data_source: &Value) -> Vec<Prop> {
    let Some(props) = data_source.get("properties").and_then(Value::as_object) else { return Vec::new() };
    let mut out: Vec<Prop> = props
        .iter()
        .map(|(name, p)| {
            let kind = p.get("type").and_then(Value::as_str).unwrap_or("").to_string();
            let mut done = Vec::new();
            if kind == "status" {
                let options = p["status"]["options"].as_array().cloned().unwrap_or_default();
                for group in p["status"]["groups"].as_array().into_iter().flatten() {
                    let gname = group["name"].as_str().unwrap_or("").to_lowercase();
                    if gname == "complete" || gname.starts_with("conclu") || gname == "done" {
                        for id in group["option_ids"].as_array().into_iter().flatten() {
                            if let Some(o) = options.iter().find(|o| o["id"] == *id) {
                                done.push(o["name"].as_str().unwrap_or("").to_string());
                            }
                        }
                    }
                }
            }
            Prop { name: name.clone(), kind, done }
        })
        .collect();
    out.sort_by_key(|p| p.name.to_lowercase());
    out
}

/// Texto de um rich text (`title`, `rich_text`).
pub fn plain(rich: &Value) -> String {
    rich.as_array()
        .map(|a| a.iter().filter_map(|t| t.get("plain_text").and_then(Value::as_str)).collect::<String>())
        .unwrap_or_default()
}

/// Título de uma página (a propriedade do tipo `title`).
pub fn page_title(page: &Value) -> String {
    let title = page
        .get("properties")
        .and_then(Value::as_object)
        .and_then(|props| props.values().find(|p| p.get("type").and_then(Value::as_str) == Some("title")))
        .map(|p| plain(&p["title"]))
        .unwrap_or_default();
    if title.trim().is_empty() {
        "Sem título".into()
    } else {
        title.trim().to_string()
    }
}

/// A página está concluída (checkbox marcado ou status num grupo de concluído)?
pub fn is_done(page: &Value, done_prop: &str, schema: &[Prop]) -> bool {
    if done_prop.is_empty() {
        return false;
    }
    let value = &page["properties"][done_prop];
    match value.get("type").and_then(Value::as_str) {
        Some("checkbox") => value["checkbox"].as_bool().unwrap_or(false),
        Some("status") => {
            let name = value["status"]["name"].as_str().unwrap_or("");
            schema.iter().find(|p| p.name == done_prop).is_some_and(|p| p.done.iter().any(|d| d == name))
        }
        _ => false,
    }
}

// --- Lembretes ----------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub struct Reminder {
    /// Página + data (uma data remarcada avisa de novo).
    pub key: String,
    pub title: String,
    pub url: String,
    /// Instante (Unix) do lembrete.
    pub at: i64,
}

pub struct ReminderRules<'a> {
    pub date_prop: &'a str,
    pub done_prop: &'a str,
    pub default_time: (u32, u32),
    pub offset_min: i32,
}

/// Lembretes das páginas de uma consulta (sem concluídas, na lixeira ou sem data), por data.
pub fn reminders(pages: &[Value], rules: &ReminderRules, schema: &[Prop]) -> Vec<Reminder> {
    let mut out: Vec<Reminder> = pages
        .iter()
        .filter(|p| !p["in_trash"].as_bool().unwrap_or(false) && !p["archived"].as_bool().unwrap_or(false))
        .filter(|p| !is_done(p, rules.done_prop, schema))
        .filter_map(|p| {
            let start = p["properties"][rules.date_prop]["date"]["start"].as_str()?;
            let at = parse_date(start, rules.default_time, rules.offset_min)?;
            Some(Reminder {
                key: format!("{}|{start}", p["id"].as_str().unwrap_or("")),
                title: page_title(p),
                url: p["url"].as_str().unwrap_or("").to_string(),
                at,
            })
        })
        .collect();
    out.sort_by_key(|r| r.at);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // 2026-12-18 15:30:00 UTC = 12:30 em Brasília.
    const NOW: i64 = 1_797_607_800;
    fn clock() -> Clock {
        Clock { now: NOW, offset_min: -180 }
    }

    #[test]
    fn calendario() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(civil_from_days(days_from_civil(2024, 2, 29)), (2024, 2, 29));
        assert_eq!(civil_from_days(days_from_civil(2026, 12, 31) + 1), (2027, 1, 1));
        assert_eq!(NOW, days_from_civil(2026, 12, 18) * 86400 + 15 * 3600 + 30 * 60);
    }

    #[test]
    fn tokens() {
        let c = clock();
        assert_eq!(c.date(0), "2026-12-18");
        assert_eq!(c.date(1), "2026-12-19");
        assert_eq!(c.datetime(), "2026-12-18T12:30:00-03:00");
        assert_eq!(expand("{hoje} / {amanhã} / {amanha}", &c, None), "2026-12-18 / 2026-12-19 / 2026-12-19");
        assert_eq!(expand("{eu}", &c, Some("abc")), "abc");
        // Perto da meia-noite UTC, "hoje" segue o fuso local.
        let late = Clock { now: days_from_civil(2026, 12, 19) * 86400 + 3600, offset_min: -180 };
        assert_eq!(late.date(0), "2026-12-18");
    }

    #[test]
    fn datas() {
        let off = -180;
        let day = days_from_civil(2026, 12, 18) * 86400;
        // Só a data: hora padrão no fuso local (09:00 BRT = 12:00 UTC).
        assert_eq!(parse_date("2026-12-18", (9, 0), off), Some(day + 12 * 3600));
        assert_eq!(parse_date("2026-12-18T10:00:00.000Z", (9, 0), off), Some(day + 10 * 3600));
        assert_eq!(parse_date("2026-12-18T10:00:00.000-03:00", (9, 0), off), Some(day + 13 * 3600));
        assert_eq!(parse_date("2026-12-18T10:00:00+0530", (9, 0), off), Some(day + 10 * 3600 - 5 * 3600 - 1800));
        // Com hora e sem fuso (vem com time_zone): local.
        assert_eq!(parse_date("2026-12-18T10:00", (9, 0), off), Some(day + 13 * 3600));
        assert_eq!(parse_date("amanhã", (9, 0), off), None);
        assert_eq!(parse_date("2026-13-01", (9, 0), off), None);
        assert_eq!(parse_hhmm("14:30"), (14, 30));
        assert_eq!(parse_hhmm("8h"), (8, 0));
        assert_eq!(parse_hhmm("xx"), (9, 0));
        assert_eq!(when_label(&clock(), NOW + 3600), "Hoje 13:30");
        assert_eq!(when_label(&clock(), NOW + 86400), "Amanhã 12:30");
    }

    #[test]
    fn valores() {
        assert_eq!(property_value("select", " Alta ").unwrap(), json!({ "select": { "name": "Alta" } }));
        assert_eq!(
            property_value("multi_select", "casa, urgente,").unwrap(),
            json!({ "multi_select": [{ "name": "casa" }, { "name": "urgente" }] })
        );
        assert_eq!(property_value("checkbox", "sim").unwrap(), json!({ "checkbox": true }));
        assert_eq!(property_value("checkbox", "não").unwrap(), json!({ "checkbox": false }));
        assert_eq!(property_value("number", "2,5").unwrap(), json!({ "number": 2.5 }));
        assert!(property_value("number", "dois").is_err());
        assert_eq!(property_value("date", "2026-12-18").unwrap(), json!({ "date": { "start": "2026-12-18" } }));
        assert!(property_value("date", "amanhã").is_err());
        assert_eq!(property_value("people", "u1").unwrap(), json!({ "people": [{ "object": "user", "id": "u1" }] }));
        assert!(property_value("formula", "x").is_err());
        assert_eq!(title_value("Pagar"), json!({ "title": [{ "type": "text", "text": { "content": "Pagar" } }] }));
    }

    fn sample_schema() -> Value {
        json!({ "properties": {
            "Nome": { "type": "title", "title": {} },
            "Quando": { "type": "date", "date": {} },
            "Status": { "type": "status", "status": {
                "options": [ { "id": "a", "name": "A fazer" }, { "id": "b", "name": "Feito" }, { "id": "c", "name": "Arquivado" } ],
                "groups": [ { "name": "To-do", "option_ids": ["a"] }, { "name": "Complete", "option_ids": ["b", "c"] } ] } },
            "Ok": { "type": "checkbox", "checkbox": {} }
        } })
    }

    fn page(id: &str, title: &str, start: Option<&str>, status: &str, ok: bool) -> Value {
        json!({ "id": id, "url": format!("https://www.notion.so/{id}"), "in_trash": false, "properties": {
            "Nome": { "type": "title", "title": [ { "plain_text": title } ] },
            "Quando": { "type": "date", "date": start.map(|s| json!({ "start": s })) },
            "Status": { "type": "status", "status": { "name": status } },
            "Ok": { "type": "checkbox", "checkbox": ok }
        } })
    }

    #[test]
    fn esquema_e_lembretes() {
        let s = schema(&sample_schema());
        assert_eq!(s.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["Nome", "Ok", "Quando", "Status"]);
        assert_eq!(s.iter().find(|p| p.name == "Status").unwrap().done, ["Feito", "Arquivado"]);

        let pages = [
            page("p1", "Dentista", Some("2026-12-18"), "A fazer", false),
            page("p2", "Feito já", Some("2026-12-17"), "Feito", false),
            page("p3", "Sem data", None, "A fazer", false),
            page("p4", "Reunião", Some("2026-12-18T08:00:00.000-03:00"), "A fazer", false),
            page("p5", "", Some("2026-12-19"), "A fazer", true),
        ];
        let rules = ReminderRules { date_prop: "Quando", done_prop: "Status", default_time: (9, 0), offset_min: -180 };
        let r = reminders(&pages, &rules, &s);
        assert_eq!(r.iter().map(|r| r.title.as_str()).collect::<Vec<_>>(), ["Reunião", "Dentista", "Sem título"]);
        assert_eq!(r[1].key, "p1|2026-12-18");

        // Pelo checkbox, a p5 some e a p2 volta.
        let rules = ReminderRules { done_prop: "Ok", ..rules };
        let r = reminders(&pages, &rules, &s);
        assert_eq!(r.iter().map(|r| r.title.as_str()).collect::<Vec<_>>(), ["Feito já", "Reunião", "Dentista"]);
    }
}
