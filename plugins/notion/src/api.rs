//! Acesso ao Notion (API oficial, token pessoal) e ao Windows (Gerenciador de Credenciais,
//! área de transferência, fuso local, abrir links).

use serde_json::{json, Value};
use windows::core::{HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{HGLOBAL, FILETIME};
use windows::Win32::Security::Credentials::{
    CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_FLAGS, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC,
};
use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::System::Registry::{RegCloseKey, RegOpenKeyExW, HKEY, HKEY_CLASSES_ROOT, KEY_READ};
use windows::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use crate::props::Prop;

const BASE: &str = "https://api.notion.com/v1";
const VERSION: &str = "2026-03-11";

/// Erro de uma chamada: `auth` = token recusado (401, expirou ou foi revogado); `wait` = o
/// Notion pediu para esperar (429).
#[derive(Debug, Clone)]
pub struct ApiError {
    pub auth: bool,
    pub message: String,
    pub wait: bool,
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

pub type ApiResult<T> = Result<T, ApiError>;

fn err(message: impl Into<String>) -> ApiError {
    ApiError { auth: false, message: message.into(), wait: false }
}

/// Uma chamada à API. O token só vai no cabeçalho (nunca em log ou mensagem de erro).
fn call(token: &str, method: &str, path: &str, body: Option<&Value>) -> ApiResult<Value> {
    let url = format!("{BASE}{path}");
    let auth = format!("Bearer {token}");
    let headers = [
        ("Authorization", auth.as_str()),
        ("Notion-Version", VERSION),
        ("Content-Type", "application/json"),
        ("Accept", "application/json"),
    ];
    let bytes = body.map(|b| b.to_string().into_bytes());
    let response = island_http::send(&island_http::Request {
        method,
        url: &url,
        headers: &headers,
        body: bytes.as_deref(),
        max: 8 * 1024 * 1024,
    })
    .ok_or_else(|| err("Sem conexão com o Notion"))?;
    let value: Value = serde_json::from_slice(&response.body).unwrap_or(Value::Null);
    if response.ok() {
        return Ok(value);
    }
    let detail = value["message"].as_str().unwrap_or("").to_string();
    Err(match response.status {
        401 => ApiError { auth: true, message: "O Notion recusou o token (expirou ou foi revogado)".into(), wait: false },
        403 => err(format!("Sem permissão: {detail}")),
        404 => err("Não encontrado no Notion (o banco foi apagado ou o token não tem acesso)"),
        429 => ApiError { wait: true, ..err("O Notion pediu para esperar (muitas chamadas)") },
        s if detail.is_empty() => err(format!("Erro {s} do Notion")),
        _ => err(detail),
    })
}

/// Dono do token: (id da pessoa, nome).
pub fn me(token: &str) -> ApiResult<(String, String)> {
    let v = call(token, "GET", "/users/me", None)?;
    // Token pessoal: a própria pessoa. Integração: o bot, com o dono em bot.owner.user.
    let person = if v["type"] == "person" { &v } else { &v["bot"]["owner"]["user"] };
    let id = person["id"].as_str().or(v["id"].as_str()).unwrap_or("").to_string();
    let name = person["name"].as_str().or(v["name"].as_str()).unwrap_or("").to_string();
    Ok((id, name))
}

/// Um banco (data source) da conta.
#[derive(Clone, Debug)]
pub struct Source {
    pub id: String,
    pub title: String,
    /// Banco que o contém (para abrir no Notion).
    pub database_id: String,
    /// Onde o banco está: ("page_id" ou "block_id", id). Sem isso: na raiz do espaço.
    pub parent: Option<(String, String)>,
    /// Última edição (ISO 8601).
    pub edited: String,
}

impl Source {
    pub fn url(&self) -> String {
        let id = if self.database_id.is_empty() { &self.id } else { &self.database_id };
        format!("https://www.notion.so/{}", id.replace('-', ""))
    }
}

/// Todos os bancos visíveis para o token (busca paginada).
pub fn sources(token: &str) -> ApiResult<Vec<Source>> {
    let mut out = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..10 {
        let mut body = json!({
            "filter": { "property": "object", "value": "data_source" },
            "page_size": 100
        });
        if let Some(c) = &cursor {
            body["start_cursor"] = json!(c);
        }
        let v = call(token, "POST", "/search", Some(&body))?;
        for r in v["results"].as_array().into_iter().flatten() {
            if r["in_trash"].as_bool().unwrap_or(false) || r["archived"].as_bool().unwrap_or(false) {
                continue;
            }
            let title = crate::props::plain(&r["title"]);
            out.push(source_from(r, &title));
        }
        cursor = v["next_cursor"].as_str().map(String::from);
        if !v["has_more"].as_bool().unwrap_or(false) || cursor.is_none() {
            break;
        }
    }
    out.sort_by_key(|s| sort_key(&s.title));
    Ok(out)
}

fn source_from(r: &Value, title: &str) -> Source {
    let parent = &r["database_parent"];
    let kind = parent["type"].as_str().unwrap_or("");
    let parent = match kind {
        "page_id" | "block_id" => parent[kind].as_str().map(|id| (kind.to_string(), id.to_string())),
        _ => None,
    };
    Source {
        id: r["id"].as_str().unwrap_or("").to_string(),
        title: if title.trim().is_empty() { "Sem título".into() } else { title.trim().to_string() },
        database_id: r["parent"]["database_id"].as_str().unwrap_or("").to_string(),
        parent,
        edited: r["last_edited_time"].as_str().unwrap_or("").to_string(),
    }
}

/// Chave de ordem: sem emoji e símbolos no começo ("💡 Ideias" fica junto de "Ideias").
pub fn sort_key(title: &str) -> String {
    title.trim_start_matches(|c: char| !c.is_alphanumeric()).to_lowercase()
}

/// Título da página onde um banco está (sobe pelos blocos, como colunas e toggles). `None` =
/// sem título ou sem acesso; erro só para token recusado ou "espere".
pub fn parent_title(token: &str, kind: &str, id: &str) -> ApiResult<Option<String>> {
    let (mut kind, mut id) = (kind.to_string(), id.to_string());
    for _ in 0..5 {
        let path = match kind.as_str() {
            "page_id" => format!("/pages/{id}"),
            "block_id" => format!("/blocks/{id}"),
            _ => return Ok(None),
        };
        let v = match call(token, "GET", &path, None) {
            Ok(v) => v,
            Err(e) if e.auth || e.wait => return Err(e),
            Err(_) => return Ok(None),
        };
        if kind == "page_id" {
            return Ok(page_title(&v));
        }
        let parent = &v["parent"];
        kind = parent["type"].as_str().unwrap_or("").to_string();
        id = parent[kind.as_str()].as_str().unwrap_or("").to_string();
    }
    Ok(None)
}

fn page_title(page: &Value) -> Option<String> {
    let props = page["properties"].as_object()?;
    let title = props.values().find(|p| p["type"] == "title")?;
    let text = crate::props::plain(&title["title"]).trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// Esquema (propriedades) de um banco.
pub fn schema(token: &str, source: &str) -> ApiResult<Vec<Prop>> {
    let v = call(token, "GET", &format!("/data_sources/{source}"), None)?;
    Ok(crate::props::schema(&v))
}

/// Páginas com `date_prop` entre `from` e `to` (datas "AAAA-MM-DD"), no máximo 300.
pub fn pages_between(token: &str, source: &str, date_prop: &str, from: &str, to: &str) -> ApiResult<Vec<Value>> {
    let mut out = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..3 {
        let mut body = json!({
            "filter": { "and": [
                { "property": date_prop, "date": { "on_or_after": from } },
                { "property": date_prop, "date": { "on_or_before": to } }
            ] },
            "page_size": 100
        });
        if let Some(c) = &cursor {
            body["start_cursor"] = json!(c);
        }
        let v = call(token, "POST", &format!("/data_sources/{source}/query"), Some(&body))?;
        out.extend(v["results"].as_array().cloned().unwrap_or_default());
        cursor = v["next_cursor"].as_str().map(String::from);
        if !v["has_more"].as_bool().unwrap_or(false) || cursor.is_none() {
            break;
        }
    }
    Ok(out)
}

/// Cria uma página no banco; devolve o endereço dela.
pub fn create_page(token: &str, source: &str, properties: Value) -> ApiResult<String> {
    let body = json!({
        "parent": { "type": "data_source_id", "data_source_id": source },
        "properties": properties
    });
    let v = call(token, "POST", "/pages", Some(&body))?;
    Ok(v["url"].as_str().unwrap_or("").to_string())
}

// --- Credencial ---------------------------------------------------------------------------------

/// Nome da credencial. A ilha de teste (`ISLAND_INSTANCE`) usa outra: nunca enxerga o token
/// da ilha de verdade.
fn target() -> String {
    target_named("lintel")
}

/// Nome de antes do Lintel: o token salvo com ele passa para o nome novo na primeira leitura.
fn legacy_target() -> String {
    target_named("dynamic-island")
}

fn target_named(app: &str) -> String {
    match std::env::var("ISLAND_INSTANCE").ok().filter(|s| !s.trim().is_empty() && s != "default") {
        Some(instance) => format!("{app}:notion:{instance}"),
        None => format!("{app}:notion"),
    }
}

pub fn load_token() -> Option<String> {
    if let Some(token) = read_token(&target()) {
        return Some(token);
    }
    let token = read_token(&legacy_target())?;
    if save_token(&token) {
        unsafe {
            let _ = CredDeleteW(&HSTRING::from(legacy_target()), CRED_TYPE_GENERIC, None);
        }
    }
    Some(token)
}

fn read_token(target: &str) -> Option<String> {
    unsafe {
        let mut cred: *mut CREDENTIALW = std::ptr::null_mut();
        CredReadW(&HSTRING::from(target), CRED_TYPE_GENERIC, None, &mut cred).ok()?;
        let c = &*cred;
        let blob = std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize);
        let token = String::from_utf8(blob.to_vec()).ok();
        CredFree(cred as *const _);
        token.filter(|t| !t.is_empty())
    }
}

pub fn save_token(token: &str) -> bool {
    unsafe {
        let mut target: Vec<u16> = target().encode_utf16().chain(Some(0)).collect();
        let mut user: Vec<u16> = "Notion".encode_utf16().chain(Some(0)).collect();
        let mut blob = token.as_bytes().to_vec();
        let cred = CREDENTIALW {
            Flags: CRED_FLAGS(0),
            Type: CRED_TYPE_GENERIC,
            TargetName: PWSTR(target.as_mut_ptr()),
            Comment: PWSTR::null(),
            LastWritten: FILETIME::default(),
            CredentialBlobSize: blob.len() as u32,
            CredentialBlob: blob.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            AttributeCount: 0,
            Attributes: std::ptr::null_mut(),
            TargetAlias: PWSTR::null(),
            UserName: PWSTR(user.as_mut_ptr()),
        };
        CredWriteW(&cred, 0).is_ok()
    }
}

pub fn delete_token() {
    unsafe {
        let _ = CredDeleteW(&HSTRING::from(target()), CRED_TYPE_GENERIC, None);
        let _ = CredDeleteW(&HSTRING::from(legacy_target()), CRED_TYPE_GENERIC, None);
    }
}

/// Parece um token do Notion? (sem espaços, prefixo conhecido ou comprimento de token).
pub fn looks_like_token(s: &str) -> bool {
    let s = s.trim();
    let charset = s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    charset && (30..=200).contains(&s.len()) && (s.starts_with("ntn_") || s.starts_with("secret_") || s.len() >= 40)
}

// --- Windows ------------------------------------------------------------------------------------

pub fn clipboard_text() -> Option<String> {
    unsafe {
        OpenClipboard(None).ok()?;
        let text = (|| {
            let handle = GetClipboardData(CF_UNICODETEXT.0 as u32).ok()?;
            let global = HGLOBAL(handle.0);
            let ptr = GlobalLock(global) as *const u16;
            if ptr.is_null() {
                return None;
            }
            let mut len = 0;
            while *ptr.add(len) != 0 && len < 4096 {
                len += 1;
            }
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
            let _ = GlobalUnlock(global);
            Some(s)
        })();
        let _ = CloseClipboard();
        text
    }
}

/// Diferença do horário local para o UTC agora, em minutos (Brasília = -180).
pub fn local_offset_min() -> i32 {
    unsafe {
        let mut tz = TIME_ZONE_INFORMATION::default();
        let id = GetTimeZoneInformation(&mut tz);
        // 2 = TIME_ZONE_ID_DAYLIGHT (horário de verão em vigor).
        let extra = if id == 2 { tz.DaylightBias } else { tz.StandardBias };
        -(tz.Bias + extra)
    }
}

pub fn now_unix() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// O app do Notion está instalado (registra o protocolo `notion://`)?
pub fn notion_app_installed() -> bool {
    unsafe {
        let mut key = HKEY::default();
        let ok = RegOpenKeyExW(HKEY_CLASSES_ROOT, &HSTRING::from("notion"), Some(0), KEY_READ, &mut key).is_ok();
        if ok {
            let _ = RegCloseKey(key);
        }
        ok
    }
}

/// Abre um endereço do Notion no app (se pedido e instalado) ou no navegador.
pub fn open(url: &str, in_app: bool) {
    if url.is_empty() {
        return;
    }
    let target = match url.strip_prefix("https://") {
        Some(rest) if in_app && notion_app_installed() => format!("notion://{rest}"),
        _ => url.to_string(),
    };
    unsafe {
        ShellExecuteW(None, &HSTRING::from("open"), &HSTRING::from(target), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn banco_e_pagina() {
        let r = serde_json::json!({
            "id": "ds1",
            "title": [{ "plain_text": " Cards " }],
            "parent": { "type": "database_id", "database_id": "db1" },
            "database_parent": { "type": "page_id", "page_id": "pg1" },
            "last_edited_time": "2026-03-17T10:00:00.000Z"
        });
        let s = super::source_from(&r, &crate::props::plain(&r["title"]));
        assert_eq!((s.title.as_str(), s.database_id.as_str()), ("Cards", "db1"));
        assert_eq!(s.parent, Some(("page_id".to_string(), "pg1".to_string())));
        let root = serde_json::json!({ "id": "x", "database_parent": { "type": "workspace", "workspace": true } });
        assert_eq!(super::source_from(&root, "").parent, None);
        let page = serde_json::json!({ "properties": { "Nome": { "type": "title", "title": [{ "plain_text": "Projeto A" }] }, "Tags": { "type": "multi_select" } } });
        assert_eq!(super::page_title(&page).as_deref(), Some("Projeto A"));
        assert_eq!(super::sort_key("💡 Ideias"), "ideias");
    }

    use super::*;

    #[test]
    fn token_e_enderecos() {
        assert!(looks_like_token("ntn_1234567890abcdefghijklmnopqrstuvwxyzABCD"));
        assert!(!looks_like_token("minha senha secreta com espaços e tudo mais"));
        assert!(!looks_like_token("curto"));
        let s = Source { id: "a-b".into(), title: "x".into(), database_id: "1234-5678".into(), parent: None, edited: String::new() };
        assert_eq!(s.url(), "https://www.notion.so/12345678");
    }
}
