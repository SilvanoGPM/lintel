//! Cliente HTTP mínimo para os plugins, em cima da WinHTTP do Windows (proxy do sistema,
//! TLS do sistema, sem dependências extras). Síncrono: chame de uma thread própria.

use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders, WinHttpQueryOption,
    WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetTimeouts,
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_OPEN_REQUEST_FLAGS, WINHTTP_OPTION_URL,
    WINHTTP_QUERY_CONTENT_TYPE, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
};

/// Partes de um endereço http(s).
#[derive(Debug, PartialEq)]
pub struct Url {
    pub https: bool,
    pub host: String,
    pub port: u16,
    /// Caminho + consulta ("/a/b?x=1").
    pub path: String,
}

/// "github.com/x" (sem esquema) vira https.
pub fn normalize(url: &str) -> String {
    let url = url.trim();
    if url.contains("://") {
        url.to_string()
    } else {
        format!("https://{url}")
    }
}

pub fn parse(url: &str) -> Option<Url> {
    let (scheme, rest) = url.split_once("://")?;
    let https = match scheme.to_ascii_lowercase().as_str() {
        "https" => true,
        "http" => false,
        _ => return None,
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) && !p.is_empty() => (h, p.parse().ok()?),
        _ => (authority, if https { 443 } else { 80 }),
    };
    if host.is_empty() {
        return None;
    }
    let tail = tail.split('#').next().unwrap_or("");
    let path = if tail.is_empty() || tail.starts_with('?') { format!("/{tail}") } else { tail.to_string() };
    Some(Url { https, host: host.to_string(), port, path })
}

pub struct Response {
    /// Código HTTP (200, 404...).
    pub status: u32,
    pub body: Vec<u8>,
    /// Em minúsculas ("text/html; charset=utf-8").
    pub content_type: String,
    /// Endereço final (depois dos redirecionamentos).
    pub url: String,
}

impl Response {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// Uma requisição.
pub struct Request<'a> {
    pub method: &'a str,
    pub url: &'a str,
    pub headers: &'a [(&'a str, &'a str)],
    pub body: Option<&'a [u8]>,
    /// Lê no máximo estes bytes da resposta.
    pub max: usize,
}

impl<'a> Request<'a> {
    pub fn get(url: &'a str) -> Self {
        Self { method: "GET", url, headers: &[], body: None, max: 4 * 1024 * 1024 }
    }
}

/// Cabeçalhos no formato da WinHTTP ("A: b\r\nC: d\r\n").
pub fn header_block(headers: &[(&str, &str)]) -> String {
    headers.iter().map(|(k, v)| format!("{k}: {v}\r\n")).collect()
}

struct Handle(*mut core::ffi::c_void);
impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

/// Faz a requisição (segue redirecionamentos). `None` = falha de rede; respostas de erro
/// (4xx/5xx) voltam com o código e o corpo.
pub fn send(req: &Request) -> Option<Response> {
    let u = parse(req.url)?;
    unsafe {
        let session = Handle(WinHttpOpen(
            &HSTRING::from("Mozilla/5.0 (Windows NT 10.0; Win64; x64) DynamicIsland/1.0"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        ));
        if session.0.is_null() {
            return None;
        }
        let _ = WinHttpSetTimeouts(session.0, 5000, 5000, 8000, 15000);
        let connect = Handle(WinHttpConnect(session.0, &HSTRING::from(u.host.as_str()), u.port, 0));
        if connect.0.is_null() {
            return None;
        }
        let flags = if u.https { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) };
        let request = Handle(WinHttpOpenRequest(
            connect.0,
            &HSTRING::from(req.method),
            &HSTRING::from(u.path.as_str()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            flags,
        ));
        if request.0.is_null() {
            return None;
        }
        let headers: Vec<u16> = header_block(req.headers).encode_utf16().collect();
        let body = req.body.unwrap_or(&[]);
        WinHttpSendRequest(
            request.0,
            if headers.is_empty() { None } else { Some(&headers) },
            (!body.is_empty()).then_some(body.as_ptr() as *const _),
            body.len() as u32,
            body.len() as u32,
            0,
        )
        .ok()?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut()).ok()?;

        let mut status = 0u32;
        let mut len = 4u32;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status as *mut u32 as *mut _),
            &mut len,
            std::ptr::null_mut(),
        )
        .ok()?;
        let content_type = query_string(|buf, len| {
            WinHttpQueryHeaders(request.0, WINHTTP_QUERY_CONTENT_TYPE, PCWSTR::null(), buf, len, std::ptr::null_mut())
        })
        .unwrap_or_default();
        let final_url = query_string(|buf, len| WinHttpQueryOption(request.0, WINHTTP_OPTION_URL, buf, len))
            .unwrap_or_else(|| req.url.to_string());

        let mut body = Vec::new();
        let mut chunk = vec![0u8; 16 * 1024];
        loop {
            let mut read = 0u32;
            if WinHttpReadData(request.0, chunk.as_mut_ptr() as *mut _, chunk.len() as u32, &mut read).is_err() || read == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..read as usize]);
            if body.len() >= req.max {
                body.truncate(req.max);
                break;
            }
        }
        Some(Response { status, body, content_type: content_type.to_ascii_lowercase(), url: final_url })
    }
}

/// Lê um texto de tamanho variável (cabeçalho/opção) da WinHTTP.
unsafe fn query_string(
    query: impl Fn(Option<*mut core::ffi::c_void>, *mut u32) -> windows::core::Result<()>,
) -> Option<String> {
    let mut buf = vec![0u16; 2048];
    let mut len = (buf.len() * 2) as u32;
    query(Some(buf.as_mut_ptr() as *mut _), &mut len).ok()?;
    let n = (len as usize / 2).min(buf.len());
    Some(String::from_utf16_lossy(&buf[..n]).trim_end_matches('\0').to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        let u = parse("https://api.notion.com/v1/data_sources/abc/query?x=1#f").unwrap();
        assert_eq!((u.https, u.host.as_str(), u.port, u.path.as_str()), (true, "api.notion.com", 443, "/v1/data_sources/abc/query?x=1"));
        let u = parse("http://localhost:3000").unwrap();
        assert_eq!((u.https, u.port, u.path.as_str()), (false, 3000, "/"));
        assert!(parse("ftp://x").is_none());
        assert_eq!(normalize("github.com"), "https://github.com");
    }

    #[test]
    fn cabecalhos() {
        assert_eq!(
            header_block(&[("Authorization", "Bearer x"), ("Content-Type", "application/json")]),
            "Authorization: Bearer x\r\nContent-Type: application/json\r\n"
        );
        assert_eq!(header_block(&[]), "");
    }
}
