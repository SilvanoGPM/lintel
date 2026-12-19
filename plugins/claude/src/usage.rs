//! Uso do plano do Claude (limite semanal e de 5 horas), como o `/usage` do Claude Code.
//!
//! Lê o token OAuth que o próprio Claude Code guarda (`~/.claude/.credentials.json`) e
//! consulta `api.anthropic.com/api/oauth/usage`. O token nunca é renovado aqui (a renovação
//! troca o refresh token e desconectaria o Claude Code): vencido, fica o último valor lido.
//! O token não vai para log, aviso nem mensagem de erro.

use std::path::Path;

use island_sdk::Value;

const URL: &str = "https://api.anthropic.com/api/oauth/usage";

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Usage {
    /// Uso da semana, 0 a 100.
    pub week: f32,
    /// Quando o limite semanal reinicia (ISO 8601).
    pub week_resets: Option<String>,
    /// Uso das últimas 5 horas, 0 a 100.
    pub session: Option<f32>,
}

#[derive(Debug, PartialEq)]
pub enum Error {
    /// 429: tente de novo depois destes segundos.
    RateLimited(u64),
    /// 401/403: token recusado (o Claude Code renova sozinho quando você usa).
    Unauthorized,
    Other(String),
}

/// Token OAuth e vencimento (ms desde 1970) de um `.credentials.json`.
pub fn read_token(path: &Path) -> Option<(String, Option<i64>)> {
    let text = std::fs::read_to_string(path).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    let oauth = v.get("claudeAiOauth")?;
    let token = oauth.get("accessToken")?.as_str()?.to_string();
    let expires = oauth.get("expiresAt").and_then(Value::as_i64);
    (!token.is_empty()).then_some((token, expires))
}

/// O token que ainda vale entre os arquivos (o que vence mais tarde).
pub fn best_token(paths: &[std::path::PathBuf], now_ms: i64) -> Option<String> {
    paths
        .iter()
        .filter_map(|p| read_token(p))
        .filter(|(_, exp)| exp.is_none_or(|e| e > now_ms))
        .max_by_key(|(_, exp)| exp.unwrap_or(i64::MAX))
        .map(|(t, _)| t)
}

fn percent(v: &Value) -> Option<f32> {
    let n = v.get("utilization")?.as_f64()?;
    n.is_finite().then(|| n.clamp(0.0, 100.0) as f32)
}

pub fn parse(v: &Value) -> Option<Usage> {
    let week = v.get("seven_day")?;
    Some(Usage {
        week: percent(week)?,
        week_resets: week.get("resets_at").and_then(Value::as_str).map(str::to_string),
        session: v.get("five_hour").and_then(percent),
    })
}

pub fn fetch(token: &str) -> Result<Usage, Error> {
    let auth = format!("Bearer {token}");
    let headers = [
        ("Authorization", auth.as_str()),
        ("anthropic-beta", "oauth-2025-04-20"),
        ("Accept", "application/json"),
    ];
    let req = island_http::Request { headers: &headers, max: 256 * 1024, ..island_http::Request::get(URL) };
    let Some(res) = island_http::send(&req) else { return Err(Error::Other("sem conexão".into())) };
    match res.status {
        200 => {
            let v: Value = serde_json::from_slice(&res.body).map_err(|_| Error::Other("resposta inválida".into()))?;
            parse(&v).ok_or_else(|| Error::Other("resposta sem o limite semanal".into()))
        }
        401 | 403 => Err(Error::Unauthorized),
        // (O island-http não expõe o Retry-After: 5 min, a janela do limite da API.)
        429 => Err(Error::RateLimited(300)),
        n => Err(Error::Other(format!("HTTP {n}"))),
    }
}

/// Dias desde 1970-01-01 (calendário civil).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// "2026-12-26T10:00:00.123+00:00" (ou "…Z") → segundos Unix.
fn parse_iso(iso: &str) -> Option<i64> {
    let n = |a: usize, b: usize| iso.get(a..b)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, sec) = (n(0, 4)?, n(5, 7)?, n(8, 10)?, n(11, 13)?, n(14, 16)?, n(17, 19)?);
    let tail = &iso[19..];
    let tail = tail.trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    let offset = match tail.as_bytes().first() {
        Some(b'+') | Some(b'-') => {
            let sign = if tail.starts_with('-') { -1 } else { 1 };
            let oh = tail.get(1..3)?.parse::<i64>().ok()?;
            let om = tail.get(4..6).and_then(|x| x.parse::<i64>().ok()).unwrap_or(0);
            sign * (oh * 3600 + om * 60)
        }
        _ => 0,
    };
    Some(days_from_civil(y, mo, d) * 86400 + h * 3600 + mi * 60 + sec - offset)
}

/// Data e hora locais do reinício: (ano, mês, dia, hora, minuto).
pub type Local = (i64, i64, i64, i64, i64);

/// Segundos Unix → hora local do Windows (com horário de verão).
fn to_local(unix: i64) -> Option<Local> {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    let ticks = (unix + 11_644_473_600) as u64 * 10_000_000;
    let ft = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    unsafe {
        FileTimeToSystemTime(&ft, &mut utc).ok()?;
        SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).ok()?;
    }
    Some((local.wYear as i64, local.wMonth as i64, local.wDay as i64, local.wHour as i64, local.wMinute as i64))
}

/// "hoje às 15:00", "amanhã às 09:30" ou "sáb., 26/12 às 07:00".
pub fn reset_text(at: Local, today: (i64, i64, i64)) -> String {
    let (y, m, d, h, mi) = at;
    let day = days_from_civil(y, m, d);
    let hour = format!("{h:02}:{mi:02}");
    match day - days_from_civil(today.0, today.1, today.2) {
        0 => format!("hoje às {hour}"),
        1 => format!("amanhã às {hour}"),
        _ => {
            // 1970-01-01 foi quinta.
            let week = ["qui.", "sex.", "sáb.", "dom.", "seg.", "ter.", "qua."][day.rem_euclid(7) as usize];
            format!("{week}, {d:02}/{m:02} às {hour}")
        }
    }
}

/// Quando o limite semanal reinicia, em texto (hora local).
pub fn reset_label(iso: &str) -> Option<String> {
    let at = to_local(parse_iso(iso)?)?;
    let now = to_local(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs() as i64)?;
    Some(reset_text(at, (now.0, now.1, now.2)))
}

#[cfg(test)]
mod tests {
    #[test]
    fn reinicio() {
        assert_eq!(super::parse_iso("1970-01-02T00:00:00Z"), Some(86400));
        assert_eq!(super::parse_iso("2026-12-26T10:00:00.123456+00:00"), super::parse_iso("2026-12-26T07:00:00-03:00"));
        let today = (2026, 12, 19);
        assert_eq!(super::reset_text((2026, 12, 19, 15, 0), today), "hoje às 15:00");
        assert_eq!(super::reset_text((2026, 12, 20, 9, 5), today), "amanhã às 09:05");
        // 26/12/2026 é um sábado.
        assert_eq!(super::reset_text((2026, 12, 26, 7, 0), today), "sáb., 26/12 às 07:00");
    }

    use super::*;
    use island_sdk::json;

    #[test]
    fn resposta() {
        let v = json!({ "five_hour": { "utilization": 12.0, "resets_at": "x" }, "seven_day": { "utilization": 143.0, "resets_at": "2026-12-22T10:00:00Z" } });
        let u = parse(&v).unwrap();
        assert_eq!(u.week, 100.0);
        assert_eq!(u.session, Some(12.0));
        assert_eq!(u.week_resets.as_deref(), Some("2026-12-22T10:00:00Z"));
        assert!(parse(&json!({ "five_hour": {} })).is_none());
    }

    #[test]
    fn credenciais() {
        let dir = std::env::temp_dir().join(format!("island-claude-cred-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b) = (dir.join("a.json"), dir.join("b.json"));
        std::fs::write(&a, r#"{"claudeAiOauth":{"accessToken":"velho","expiresAt":1000}}"#).unwrap();
        std::fs::write(&b, r#"{"claudeAiOauth":{"accessToken":"novo","expiresAt":5000}}"#).unwrap();
        assert_eq!(best_token(&[a.clone(), b.clone()], 2000).as_deref(), Some("novo"));
        assert_eq!(best_token(&[a.clone()], 2000), None);
        assert_eq!(best_token(&[a, b], 500).as_deref(), Some("novo"));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Uma chamada de verdade (só leitura). Imprime só o status e os números, nunca o token.
    /// `cargo test -p island-claude uso_real -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn uso_real() {
        let home = std::env::var_os("USERPROFILE").map(std::path::PathBuf::from).unwrap();
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
        let Some(token) = best_token(&[home.join(".claude").join(".credentials.json")], now) else {
            println!("sem token válido no Windows");
            return;
        };
        match fetch(&token) {
            Ok(u) => println!("ok: semana {:.0}% (reinicia {:?}), 5 h {:?}", u.week, u.week_resets, u.session),
            Err(e) => println!("erro: {e:?}"),
        }
    }
}
