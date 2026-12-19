//! Links: busca o título e o favicon direto no próprio site (WinHTTP, sem serviço de
//! terceiros), como o navegador faz ao salvar um favorito.

use std::path::{Path, PathBuf};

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

/// "exemplo.com" (sem "www.") para nomear o link quando a página não tem título.
pub fn host_label(url: &str) -> String {
    parse(&normalize(url)).map(|u| u.host.trim_start_matches("www.").to_string()).unwrap_or_else(|| url.to_string())
}

/// Resolve `href` (absoluto, "//host/x", "/x" ou relativo) contra a página `base`.
pub fn resolve(base: &str, href: &str) -> Option<String> {
    let href = href.trim();
    if href.starts_with("http://") || href.starts_with("https://") {
        return Some(href.to_string());
    }
    let b = parse(base)?;
    let origin = format!(
        "{}://{}{}",
        if b.https { "https" } else { "http" },
        b.host,
        match (b.https, b.port) {
            (true, 443) | (false, 80) => String::new(),
            (_, p) => format!(":{p}"),
        }
    );
    if let Some(rest) = href.strip_prefix("//") {
        return Some(format!("{}://{rest}", if b.https { "https" } else { "http" }));
    }
    if href.starts_with('/') {
        return Some(format!("{origin}{href}"));
    }
    let dir = b.path.split('?').next().unwrap_or("/");
    let dir = &dir[..dir.rfind('/').map(|i| i + 1).unwrap_or(1)];
    Some(format!("{origin}{dir}{href}"))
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

pub struct Response {
    pub body: Vec<u8>,
    pub content_type: String,
    /// Endereço final (depois dos redirecionamentos).
    pub url: String,
}

/// GET simples (segue redirecionamentos), lendo no máximo `max` bytes.
pub fn get(url: &str, max: usize) -> Option<Response> {
    let u = parse(url)?;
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
        let _ = WinHttpSetTimeouts(session.0, 5000, 5000, 5000, 8000);
        let connect = Handle(WinHttpConnect(session.0, &HSTRING::from(u.host.as_str()), u.port, 0));
        if connect.0.is_null() {
            return None;
        }
        let flags = if u.https { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) };
        let request = Handle(WinHttpOpenRequest(
            connect.0,
            &HSTRING::from("GET"),
            &HSTRING::from(u.path.as_str()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            flags,
        ));
        if request.0.is_null() {
            return None;
        }
        let headers: Vec<u16> = "Accept: text/html,image/*;q=0.9,*/*;q=0.8\r\nAccept-Language: pt-BR,pt;q=0.9,en;q=0.8\r\n"
            .encode_utf16()
            .collect();
        WinHttpSendRequest(request.0, Some(&headers), None, 0, 0, 0).ok()?;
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
        if !(200..300).contains(&status) {
            return None;
        }
        let content_type = query_string(request.0, |buf, len| {
            WinHttpQueryHeaders(request.0, WINHTTP_QUERY_CONTENT_TYPE, PCWSTR::null(), buf, len, std::ptr::null_mut())
        })
        .unwrap_or_default();
        let final_url = query_string(request.0, |buf, len| WinHttpQueryOption(request.0, WINHTTP_OPTION_URL, buf, len))
            .unwrap_or_else(|| url.to_string());

        let mut body = Vec::new();
        let mut chunk = vec![0u8; 16 * 1024];
        loop {
            let mut read = 0u32;
            if WinHttpReadData(request.0, chunk.as_mut_ptr() as *mut _, chunk.len() as u32, &mut read).is_err() || read == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..read as usize]);
            if body.len() >= max {
                body.truncate(max);
                break;
            }
        }
        Some(Response { body, content_type: content_type.to_ascii_lowercase(), url: final_url })
    }
}

/// Lê um texto de tamanho variável (cabeçalho/opção) da WinHTTP.
unsafe fn query_string(
    _h: *mut core::ffi::c_void,
    query: impl Fn(Option<*mut core::ffi::c_void>, *mut u32) -> windows::core::Result<()>,
) -> Option<String> {
    let mut buf = vec![0u16; 2048];
    let mut len = (buf.len() * 2) as u32;
    query(Some(buf.as_mut_ptr() as *mut _), &mut len).ok()?;
    let n = (len as usize / 2).min(buf.len());
    Some(String::from_utf16_lossy(&buf[..n]).trim_end_matches('\0').to_string())
}

// --- HTML ---------------------------------------------------------------------------------------

/// Atributo `name` de uma tag (`<link rel="icon" href="...">`), sem diferenciar maiúsculas.
fn attr(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let mut from = 0;
    while let Some(i) = lower[from..].find(name) {
        let at = from + i;
        from = at + name.len();
        // Precisa ser o nome inteiro do atributo ("href", não "data-href").
        if at > 0 && !lower.as_bytes()[at - 1].is_ascii_whitespace() {
            continue;
        }
        let rest = tag[from..].trim_start();
        let Some(rest) = rest.strip_prefix('=') else { continue };
        let rest = rest.trim_start();
        let value = match rest.chars().next()? {
            q @ ('"' | '\'') => rest[1..].split(q).next()?.to_string(),
            _ => rest.split(|c: char| c.is_whitespace() || c == '>').next()?.to_string(),
        };
        return Some(decode_entities(&value));
    }
    None
}

pub fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let end = rest.find(';').filter(|&e| e <= 10);
        let Some(end) = end else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let entity = &rest[1..end];
        let ch = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            "ndash" => Some('–'),
            "mdash" => Some('—'),
            _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                u32::from_str_radix(&entity[2..], 16).ok().and_then(char::from_u32)
            }
            _ if entity.starts_with('#') => entity[1..].parse().ok().and_then(char::from_u32),
            _ => None,
        };
        match ch {
            Some(c) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Tags `<name ...>` do HTML (só a parte de dentro do `<...>`).
fn tags<'a>(html: &'a str, name: &str) -> Vec<&'a str> {
    let lower = html.to_ascii_lowercase();
    let open = format!("<{name}");
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = lower[from..].find(&open) {
        let start = from + i;
        let Some(end) = lower[start..].find('>') else { break };
        out.push(&html[start..start + end]);
        from = start + end;
    }
    out
}

/// Título da página: `og:title`/`<title>`, sem espaços sobrando.
pub fn page_title(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let title = lower.find("<title").and_then(|i| {
        let start = i + lower[i..].find('>')? + 1;
        let end = start + lower[start..].find("</title")?;
        Some(decode_entities(&html[start..end]))
    });
    let og = tags(html, "meta").into_iter().find_map(|t| {
        let prop = attr(t, "property").or_else(|| attr(t, "name"))?.to_ascii_lowercase();
        (prop == "og:title").then(|| attr(t, "content")).flatten()
    });
    title
        .or(og)
        .map(|t| short_title(&t.split_whitespace().collect::<Vec<_>>().join(" ")))
        .filter(|t| !t.is_empty())
}

/// Títulos longos com o nome do site ("Vídeo - YouTube", "GitHub · A mudança é...") ficam
/// só com a primeira parte, como cabe num favorito.
fn short_title(t: &str) -> String {
    if t.chars().count() <= 40 {
        return t.to_string();
    }
    for sep in [" | ", " · ", " — ", " – ", " - "] {
        if let Some((first, _)) = t.split_once(sep) {
            if first.chars().count() >= 3 {
                return first.trim().to_string();
            }
        }
    }
    t.to_string()
}

/// Candidatos a ícone, do melhor para o pior (apple-touch-icon e PNGs grandes antes).
pub fn icon_candidates(html: &str, page_url: &str) -> Vec<String> {
    let mut found: Vec<(i32, String)> = Vec::new();
    for t in tags(html, "link") {
        let Some(rel) = attr(t, "rel").map(|r| r.to_ascii_lowercase()) else { continue };
        let Some(href) = attr(t, "href") else { continue };
        let lower_href = href.to_ascii_lowercase();
        if lower_href.ends_with(".svg") || attr(t, "type").is_some_and(|ty| ty.contains("svg")) {
            continue; // o decodificador de imagens não lê SVG
        }
        let size = attr(t, "sizes")
            .and_then(|s| s.split(['x', 'X']).next().and_then(|n| n.trim().parse::<i32>().ok()))
            .unwrap_or(0);
        let score = if rel.contains("apple-touch-icon") {
            300 + size.min(180)
        } else if rel.split_whitespace().any(|r| r == "icon") {
            100 + size.min(256)
        } else {
            continue;
        };
        if let Some(url) = resolve(page_url, &href) {
            found.push((score, url));
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0));
    let mut out: Vec<String> = found.into_iter().map(|(_, u)| u).collect();
    if let Some(ico) = resolve(page_url, "/favicon.ico") {
        if !out.contains(&ico) {
            out.push(ico);
        }
    }
    out
}

/// É uma imagem que o WIC lê (PNG, ICO, JPEG, GIF, BMP, WebP)?
fn looks_like_image(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\x89PNG")
        || bytes.starts_with(&[0, 0, 1, 0])
        || bytes.starts_with(&[0xFF, 0xD8])
        || bytes.starts_with(b"GIF8")
        || bytes.starts_with(b"BM")
        || (bytes.len() > 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP")
}

/// Arquivo do favicon no cache, por site.
pub fn icon_path(cache: &Path, url: &str) -> PathBuf {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in host_label(url).to_lowercase().bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    cache.join(format!("{h:016x}.img"))
}

/// O que se descobre de um link: título (se pedido) e o favicon gravado no cache.
pub struct Info {
    pub title: Option<String>,
    pub icon: Option<String>,
}

pub fn fetch(url: &str, cache: &Path) -> Info {
    let url = normalize(url);
    let page = get(&url, 512 * 1024);
    let (title, candidates) = match &page {
        Some(r) if r.content_type.contains("html") || r.content_type.is_empty() => {
            let html = String::from_utf8_lossy(&r.body);
            (page_title(&html), icon_candidates(&html, &r.url))
        }
        _ => (None, resolve(&url, "/favicon.ico").into_iter().collect()),
    };
    let target = icon_path(cache, &url);
    let mut icon = None;
    for candidate in candidates.into_iter().take(4) {
        if let Some(r) = get(&candidate, 1024 * 1024) {
            if looks_like_image(&r.body) {
                let _ = std::fs::create_dir_all(cache);
                if std::fs::write(&target, &r.body).is_ok() {
                    icon = Some(target.to_string_lossy().into_owned());
                }
                break;
            }
        }
    }
    Info { title, icon }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        let u = parse("https://github.com/user/repo?tab=1#x").unwrap();
        assert_eq!((u.https, u.host.as_str(), u.port, u.path.as_str()), (true, "github.com", 443, "/user/repo?tab=1"));
        let u = parse("http://localhost:3000").unwrap();
        assert_eq!((u.https, u.host.as_str(), u.port, u.path.as_str()), (false, "localhost", 3000, "/"));
        assert_eq!(normalize("tabnews.com.br"), "https://tabnews.com.br");
        assert_eq!(host_label("https://www.youtube.com/watch?v=1"), "youtube.com");
        assert_eq!(resolve("https://a.com/x/y.html", "/i.png").unwrap(), "https://a.com/i.png");
        assert_eq!(resolve("https://a.com/x/y.html", "i.png").unwrap(), "https://a.com/x/i.png");
        assert_eq!(resolve("https://a.com:8443/x", "//cdn.b.com/i.png").unwrap(), "https://cdn.b.com/i.png");
        assert_eq!(resolve("http://a.com:8080/", "/f.ico").unwrap(), "http://a.com:8080/f.ico");
    }

    /// Rede de verdade: `FAV_CACHE=<pasta> cargo test -p island-favorites -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn busca_site_publico() {
        let cache = PathBuf::from(std::env::var("FAV_CACHE").expect("FAV_CACHE"));
        for url in ["github.com", "https://www.rust-lang.org/"] {
            let info = fetch(url, &cache);
            let size = info.icon.as_ref().and_then(|p| std::fs::metadata(p).ok()).map(|m| m.len()).unwrap_or(0);
            println!("{url}: título {:?}, ícone {:?} ({size} bytes)", info.title, info.icon);
        }
    }

    #[test]
    fn html() {
        let html = r#"<html><head><meta property="og:title" content="OG"><title>
            Meu &amp; Site &#8212; Início </title>
            <link rel="icon" href="/favicon-32.png" sizes="32x32">
            <link rel="apple-touch-icon" href="https://cdn.x.com/apple.png">
            <link rel="icon" type="image/svg+xml" href="/i.svg"></head>"#;
        assert_eq!(page_title(html).unwrap(), "Meu & Site — Início");
        let icons = icon_candidates(html, "https://x.com/a");
        assert_eq!(icons, vec!["https://cdn.x.com/apple.png", "https://x.com/favicon-32.png", "https://x.com/favicon.ico"]);
        assert_eq!(page_title("<meta name=\"og:title\" content=\"Só OG\">").unwrap(), "Só OG");
        assert_eq!(short_title("Um vídeo bem legal sobre Rust e Windows - YouTube"), "Um vídeo bem legal sobre Rust e Windows");
        assert_eq!(short_title("Rust Programming Language"), "Rust Programming Language");
    }
}
