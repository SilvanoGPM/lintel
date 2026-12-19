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

#[cfg(test)]
mod tests {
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
