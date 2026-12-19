//! Histórico da área de transferência: guarda os textos e imagens copiados (de qualquer app)
//! e os oferece na paleta como uma sublista pesquisável. Cada texto é reconhecido (cor,
//! número, e-mail, link, caminho, telefone, JSON): cores mostram a amostra, números as outras
//! bases. Imagens têm miniatura e prévia. Escolher um item o copia de novo e, com "Colar
//! direto", cola no app em que você estava.
//!
//! Respeita os marcadores de privacidade do Windows (o que gerenciadores de senha marcam
//! como privado não entra) e a lista de apps ignorados.

mod image;
mod kind;

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use island_sdk::{run, Command, Ctx, Event, HostMsg};
use serde_json::{json, Value};
use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HGLOBAL, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardOwner,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::{CF_DIB, CF_DIBV5, CF_UNICODETEXT};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VIRTUAL_KEY, VK_CONTROL,
    VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT, VK_V,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetClassNameW, GetForegroundWindow, GetMessageW,
    GetWindowThreadProcessId, RegisterClassW, HWND_MESSAGE, MSG, WINDOW_EX_STYLE, WINDOW_STYLE, WNDCLASSW,
};

const WM_CLIPBOARDUPDATE: u32 = 0x031D;
/// Textos maiores que isto não entram (evita guardar arquivos inteiros).
const MAX_CHARS: usize = 100_000;
/// Imagens maiores que isto (bytes na área de transferência) não entram.
const MAX_IMAGE_BYTES: usize = 64 * 1024 * 1024;
/// Miniatura (lista da paleta) e prévia (painel abaixo da lista), em px.
const THUMB_PX: u32 = 96;
const PREVIEW_PX: u32 = 720;

/// Imagens ligadas nas configurações (lido pela janela que escuta a área de transferência).
static IMAGES_ON: AtomicBool = AtomicBool::new(true);

#[derive(Clone, Debug, PartialEq)]
enum Content {
    Text { text: String, kind: kind::Kind },
    /// Arquivos em `cache/clipboard/<hash>.png` (+ `-t` miniatura, `-p` prévia).
    Image { hash: String, w: u32, h: u32, bytes: usize },
}

impl Content {
    fn text(text: String) -> Self {
        let kind = kind::classify(&text);
        Content::Text { text, kind }
    }
    /// O que identifica o item para não repetir.
    fn key(&self) -> &str {
        match self {
            Content::Text { text, .. } => text,
            Content::Image { hash, .. } => hash,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Entry {
    id: u64,
    content: Content,
    /// Instante (Unix) da cópia.
    at: i64,
    /// Executável de quem copiou ("Code.exe").
    app: String,
}

struct Settings {
    max_items: usize,
    paste: bool,
    persist: bool,
    images: bool,
    ignore_apps: Vec<String>,
}

impl Settings {
    fn from(v: &Value) -> Self {
        let ignore = v.get("ignore_apps").and_then(Value::as_str).unwrap_or("KeePass.exe, KeePassXC.exe, 1Password.exe, Bitwarden.exe");
        Self {
            max_items: v.get("max_items").and_then(Value::as_f64).unwrap_or(50.0).clamp(10.0, 500.0) as usize,
            paste: v.get("paste").and_then(Value::as_bool).unwrap_or(true),
            persist: v.get("persist").and_then(Value::as_bool).unwrap_or(false),
            images: v.get("images").and_then(Value::as_bool).unwrap_or(true),
            ignore_apps: ignore.split([',', ';']).map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty()).collect(),
        }
    }
}

/// O que a área de transferência tem.
enum Clip {
    Text(String),
    Image(image::Raw),
}

enum Custom {
    Copied { clip: Clip, app: String },
}

// --- Histórico (puro) -----------------------------------------------------------------------

/// Põe o item no topo (sem repetir) e corta no máximo. `false` = ignorado.
fn push(history: &mut Vec<Entry>, next_id: &mut u64, content: Content, app: String, at: i64, max: usize) -> bool {
    if let Content::Text { text, .. } = &content {
        if text.trim().is_empty() || text.chars().count() > MAX_CHARS {
            return false;
        }
    }
    history.retain(|e| e.content.key() != content.key());
    *next_id += 1;
    history.insert(0, Entry { id: *next_id, content, at, app });
    history.truncate(max);
    true
}

/// Imagens que algum item ainda usa (o resto dos arquivos pode ir embora).
fn image_hashes(history: &[Entry]) -> HashSet<String> {
    history
        .iter()
        .filter_map(|e| match &e.content {
            Content::Image { hash, .. } => Some(hash.clone()),
            _ => None,
        })
        .collect()
}

/// Hash do arquivo "abc123-t.png" → "abc123".
fn hash_of_file(name: &str) -> &str {
    let stem = name.split('.').next().unwrap_or(name);
    stem.split('-').next().unwrap_or(stem)
}

fn size_label(bytes: usize) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / 1_048_576.0).replace('.', ",")
    } else {
        format!("{} KB", (bytes / 1024).max(1))
    }
}

/// Primeira linha com conteúdo, com espaços colapsados, até 80 caracteres.
fn title_of(text: &str) -> String {
    let line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    let collapsed: String = line.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = collapsed.chars().take(80).collect();
    if collapsed.chars().count() > 80 {
        out.push('…');
    }
    out
}

/// Data civil (Hinnant) de um dia desde 1970: (ano, mês, dia).
fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// "2026-12-19 14.32.05" (hora local): nome do arquivo arrastado.
fn stamp(at: i64, offset_min: i32) -> String {
    let local = at + offset_min as i64 * 60;
    let (y, m, d) = civil(local.div_euclid(86400));
    let secs = local.rem_euclid(86400);
    format!("{y:04}-{m:02}-{d:02} {:02}.{:02}.{:02}", secs / 3600, secs / 60 % 60, secs % 60)
}

/// "14:32", "ontem 09:10" ou "12/03 18:00".
fn when(at: i64, now: i64, offset_min: i32) -> String {
    let local = |t: i64| t + offset_min as i64 * 60;
    let day = |t: i64| local(t).div_euclid(86400);
    let secs = local(at).rem_euclid(86400);
    let hm = format!("{:02}:{:02}", secs / 3600, secs / 60 % 60);
    match day(now) - day(at) {
        0 => hm,
        1 => format!("ontem {hm}"),
        _ => {
            let (_, m, d) = civil(day(at));
            format!("{d:02}/{m:02} {hm}")
        }
    }
}

fn subtitle_of(e: &Entry, now: i64, offset_min: i32) -> String {
    let mut parts = Vec::new();
    // Cor e número: o detalhe (outros formatos/bases) vem primeiro.
    if let Content::Text { kind: kind::Kind::Color { detail, .. } | kind::Kind::Number { detail }, .. } = &e.content {
        parts.push(detail.clone());
    }
    parts.push(when(e.at, now, offset_min));
    if !e.app.is_empty() {
        parts.push(e.app.trim_end_matches(".exe").trim_end_matches(".EXE").to_string());
    }
    match &e.content {
        Content::Text { kind: kind::Kind::Color { .. } | kind::Kind::Number { .. }, .. } => {}
        Content::Text { text, .. } => {
            let lines = text.lines().count();
            parts.push(if lines > 1 { format!("{lines} linhas") } else { format!("{} caracteres", text.chars().count()) });
        }
        Content::Image { bytes, .. } => parts.push(size_label(*bytes)),
    }
    parts.join(" · ")
}

fn title_of_entry(e: &Entry) -> String {
    match &e.content {
        Content::Text { text, .. } => title_of(text),
        Content::Image { w, h, .. } => format!("Imagem {w}×{h}"),
    }
}

/// Texto do painel de prévia: as primeiras linhas (cores: um formato por linha).
fn preview_text_of(e: &Entry) -> Option<String> {
    match &e.content {
        Content::Text { kind: kind::Kind::Color { detail, .. }, .. } => Some(detail.replace(" · ", "\n")),
        Content::Text { kind: kind::Kind::Number { detail }, text } => Some(format!("{}\n\n{}", text.trim(), detail.replace(" · ", "\n"))),
        Content::Text { text, .. } => {
            let mut out: String = text.lines().take(14).collect::<Vec<_>>().join("\n");
            if out.chars().count() > 1200 {
                out = out.chars().take(1200).collect::<String>() + "…";
            } else if text.lines().count() > 14 {
                out.push_str("\n…");
            }
            Some(out)
        }
        Content::Image { .. } => None,
    }
}

// --- Windows ----------------------------------------------------------------------------------

fn now_unix() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn local_offset_min() -> i32 {
    unsafe {
        let mut tz = TIME_ZONE_INFORMATION::default();
        let id = GetTimeZoneInformation(&mut tz);
        // 2 = horário de verão em vigor.
        -(tz.Bias + if id == 2 { tz.DaylightBias } else { tz.StandardBias })
    }
}

fn exe_of_window(hwnd: HWND) -> String {
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return String::new();
        }
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return String::new() };
        let mut buf = [0u16; 520];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(process);
        if !ok {
            return String::new();
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        path.rsplit('\\').next().unwrap_or("").to_string()
    }
}

fn open_clipboard(owner: Option<HWND>) -> bool {
    for _ in 0..10 {
        if unsafe { OpenClipboard(owner) }.is_ok() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

/// Bytes de um formato da área de transferência (já aberta), até `max`.
unsafe fn clipboard_bytes(format: u32, max: usize) -> Option<Vec<u8>> {
    let h = unsafe { GetClipboardData(format) }.ok()?;
    let global = HGLOBAL(h.0);
    let size = unsafe { GlobalSize(global) };
    if size == 0 || size > max {
        return None;
    }
    let ptr = unsafe { GlobalLock(global) } as *const u8;
    if ptr.is_null() {
        return None;
    }
    let bytes = unsafe { std::slice::from_raw_parts(ptr, size) }.to_vec();
    let _ = unsafe { GlobalUnlock(global) };
    Some(bytes)
}

/// O que está na área de transferência agora, se pode entrar no histórico (texto, ou imagem
/// quando não há texto). Só copia os bytes: decodificar fica para depois, com ela já fechada.
fn read_clipboard(owner: Option<HWND>) -> Option<(Clip, String)> {
    unsafe {
        // Marcadores de privacidade (gerenciadores de senha, apps que pedem para não registrar).
        let exclude = RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing"));
        let ignore = RegisterClipboardFormatW(w!("Clipboard Viewer Ignore"));
        let history = RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory"));
        let png = RegisterClipboardFormatW(w!("PNG"));
        if IsClipboardFormatAvailable(exclude).is_ok() || IsClipboardFormatAvailable(ignore).is_ok() {
            return None;
        }
        let has_text = IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32).is_ok();
        let images = IMAGES_ON.load(Ordering::Relaxed);
        // Com texto, nem pergunta pelas imagens (evita a renderização atrasada do Office).
        let image_format = if has_text || !images {
            None
        } else {
            [png, CF_DIB.0 as u32, CF_DIBV5.0 as u32].into_iter().find(|f| IsClipboardFormatAvailable(*f).is_ok())
        };
        if !has_text && image_format.is_none() {
            return None;
        }
        let app = GetClipboardOwner().map(exe_of_window).unwrap_or_default();
        if !open_clipboard(owner) {
            return None;
        }
        let clip = (|| {
            if let Ok(h) = GetClipboardData(history) {
                let p = GlobalLock(HGLOBAL(h.0)) as *const u32;
                let allowed = p.is_null() || *p != 0;
                let _ = GlobalUnlock(HGLOBAL(h.0));
                if !allowed {
                    return None;
                }
            }
            if has_text {
                let h = GetClipboardData(CF_UNICODETEXT.0 as u32).ok()?;
                let global = HGLOBAL(h.0);
                let size = GlobalSize(global) / 2;
                let ptr = GlobalLock(global) as *const u16;
                if ptr.is_null() {
                    return None;
                }
                let mut len = 0;
                while len < size && *ptr.add(len) != 0 {
                    len += 1;
                }
                let s = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
                let _ = GlobalUnlock(global);
                return Some(Clip::Text(s));
            }
            let format = image_format?;
            let bytes = clipboard_bytes(format, MAX_IMAGE_BYTES)?;
            Some(Clip::Image(if format == png { image::Raw::Png(bytes) } else { image::Raw::Dib(bytes) }))
        })();
        let _ = CloseClipboard();
        clip.map(|c| (c, app))
    }
}

/// Põe `bytes` como o formato `format` (área de transferência já aberta e esvaziada).
unsafe fn set_bytes(format: u32, bytes: &[u8]) -> Option<()> {
    let global = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) }.ok()?;
    let ptr = unsafe { GlobalLock(global) } as *mut u8;
    if ptr.is_null() {
        return None;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
        let _ = GlobalUnlock(global);
        SetClipboardData(format, Some(HANDLE(global.0))).ok()?;
    }
    Some(())
}

fn write_clipboard(text: &str) -> bool {
    unsafe {
        if !open_clipboard(None) {
            return false;
        }
        let bytes: Vec<u8> = text.encode_utf16().chain(Some(0)).flat_map(u16::to_le_bytes).collect();
        let ok = EmptyClipboard().is_ok() && set_bytes(CF_UNICODETEXT.0 as u32, &bytes).is_some();
        let _ = CloseClipboard();
        ok
    }
}

/// Imagem: o PNG (mantém a transparência, para navegadores e Office) e o DIB (para o resto).
fn write_clipboard_image(png: &[u8], dib: &[u8]) -> bool {
    unsafe {
        if !open_clipboard(None) {
            return false;
        }
        let format = RegisterClipboardFormatW(w!("PNG"));
        let ok = EmptyClipboard().is_ok() && set_bytes(format, png).is_some() && set_bytes(CF_DIB.0 as u32, dib).is_some();
        let _ = CloseClipboard();
        ok
    }
}

fn class_of(hwnd: HWND) -> String {
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

fn key(vk: VIRTUAL_KEY, up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: vk, wScan: 0, dwFlags: if up { KEYEVENTF_KEYUP } else { Default::default() }, time: 0, dwExtraInfo: 0 },
        },
    }
}

/// Cola (Ctrl+V) no app que voltar ao primeiro plano depois que a paleta fechar. Desiste se
/// a ilha continuar na frente ou se o usuário estiver segurando outra tecla de comando.
fn paste_when_back() {
    std::thread::spawn(|| {
        let start = Instant::now();
        loop {
            std::thread::sleep(Duration::from_millis(60));
            let fg = unsafe { GetForegroundWindow() };
            let class = class_of(fg);
            let ours = class.starts_with("DynamicIsland");
            if !fg.is_invalid() && !ours {
                break;
            }
            if start.elapsed() > Duration::from_millis(1500) {
                return;
            }
        }
        std::thread::sleep(Duration::from_millis(80));
        let held = [VK_SHIFT, VK_MENU, VK_LWIN, VK_RWIN, VK_CONTROL].iter().any(|k| unsafe { GetAsyncKeyState(k.0 as i32) } < 0);
        if held {
            return;
        }
        let inputs = [key(VK_CONTROL, false), key(VK_V, false), key(VK_V, true), key(VK_CONTROL, true)];
        unsafe {
            SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
        }
    });
}

/// Janela invisível (só mensagens) que recebe o aviso de cada cópia.
fn watch(tx: Sender<Event<Custom>>) {
    std::thread::spawn(move || unsafe {
        thread_local! {
            static TX: std::cell::RefCell<Option<Sender<Event<Custom>>>> = const { std::cell::RefCell::new(None) };
        }
        TX.with(|t| *t.borrow_mut() = Some(tx));
        extern "system" fn proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
            if msg == WM_CLIPBOARDUPDATE {
                // Deixa quem acabou de copiar (e quem lê logo depois) usar a área de
                // transferência antes: abrir no mesmo instante faz a leitura deles falhar.
                std::thread::sleep(Duration::from_millis(120));
                if let Some((clip, app)) = read_clipboard(Some(hwnd)) {
                    TX.with(|t| {
                        if let Some(tx) = t.borrow().as_ref() {
                            let _ = tx.send(Event::Custom(Custom::Copied { clip, app }));
                        }
                    });
                }
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let class = w!("DynamicIslandClipboardWatch");
        let wc = WNDCLASSW { lpfnWndProc: Some(proc), hInstance: instance.into(), lpszClassName: class, ..Default::default() };
        RegisterClassW(&wc);
        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            PCWSTR::null(),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(instance.into()),
            None,
        ) else {
            eprintln!("não foi possível criar a janela de escuta");
            return;
        };
        if AddClipboardFormatListener(hwnd).is_err() {
            eprintln!("não foi possível escutar a área de transferência");
            return;
        }
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            DispatchMessageW(&msg);
        }
    });
}

// --- Plugin -----------------------------------------------------------------------------------

struct Plugin {
    ctx: Ctx,
    cfg: Settings,
    history: Vec<Entry>,
    next_id: u64,
    store: Option<PathBuf>,
    /// Pasta das imagens (`cache/clipboard`).
    images_dir: Option<PathBuf>,
    /// Logo depois de copiarmos uma imagem de novo, a cópia que volta é a nossa: ignorada
    /// (ela viria como outro arquivo e duplicaria o item).
    own_image_until: Option<Instant>,
}

impl Plugin {
    fn image_path(&self, hash: &str, suffix: &str) -> Option<PathBuf> {
        self.images_dir.as_ref().map(|d| d.join(format!("{hash}{suffix}.png")))
    }

    fn save(&self) {
        let Some(path) = &self.store else { return };
        if !self.cfg.persist {
            let _ = std::fs::remove_file(path);
            return;
        }
        let items: Vec<Value> = self
            .history
            .iter()
            .map(|e| match &e.content {
                Content::Text { text, .. } => json!({ "text": text, "at": e.at, "app": e.app }),
                Content::Image { hash, w, h, bytes } => {
                    json!({ "image": hash, "w": w, "h": h, "bytes": bytes, "at": e.at, "app": e.app })
                }
            })
            .collect();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(path, Value::Array(items).to_string());
    }

    fn load(&mut self) {
        let Some(path) = &self.store else { return };
        if !self.cfg.persist {
            return;
        }
        let Some(Value::Array(items)) = std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()) else { return };
        for item in items.iter().rev() {
            let app = item["app"].as_str().unwrap_or("").to_string();
            let at = item["at"].as_i64().unwrap_or(0);
            let content = match item["image"].as_str() {
                Some(hash) => {
                    // Arquivo sumiu (limpeza do Windows, por exemplo): o item vai junto.
                    if !self.cfg.images || !self.image_path(hash, "").is_some_and(|p| p.exists()) {
                        continue;
                    }
                    Content::Image {
                        hash: hash.to_string(),
                        w: item["w"].as_u64().unwrap_or(0) as u32,
                        h: item["h"].as_u64().unwrap_or(0) as u32,
                        bytes: item["bytes"].as_u64().unwrap_or(0) as usize,
                    }
                }
                None => Content::text(item["text"].as_str().unwrap_or("").to_string()),
            };
            push(&mut self.history, &mut self.next_id, content, app, at, self.cfg.max_items);
        }
    }

    /// Apaga os arquivos de imagens que nenhum item usa mais (inclusive os que sobraram de
    /// uma execução anterior sem "Guardar ao reiniciar").
    fn sweep_images(&self) {
        let Some(dir) = &self.images_dir else { return };
        let keep = image_hashes(&self.history);
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !keep.contains(hash_of_file(&name)) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    fn command_of(&self, e: &Entry, now: i64, offset: i32) -> Command {
        let mut cmd = Command::new(format!("paste:{}", e.id), title_of_entry(e)).subtitle(subtitle_of(e, now, offset));
        match &e.content {
            Content::Text { text, kind } => {
                // O texto inteiro (até um limite) entra na busca, não só a primeira linha.
                let body: String = text.chars().take(400).collect();
                cmd = cmd.icon(kind.glyph()).tag(kind.tag()).keywords(&[body.as_str(), kind.tag()]);
                if let kind::Kind::Color { hex, .. } = kind {
                    cmd = cmd.color(hex.clone());
                }
                if let Some(preview) = preview_text_of(e) {
                    cmd = cmd.preview_text(preview);
                }
                // "Copiar como…": a mesma coisa em outros formatos (→ na paleta).
                let variants: Vec<Command> = kind::variants(text, kind)
                    .into_iter()
                    .enumerate()
                    .map(|(i, v)| {
                        let mut c = Command::new(format!("as:{}:{i}", e.id), v.value.replace('\n', " "))
                            .icon(kind.glyph())
                            .tag(v.label)
                            .keywords(&[v.label]);
                        if let Some(hex) = v.color {
                            c = c.color(hex);
                        }
                        if v.value.contains('\n') {
                            c = c.preview_text(v.value.chars().take(2000).collect::<String>());
                        }
                        c
                    })
                    .collect();
                if !variants.is_empty() {
                    cmd = cmd.children(variants);
                }
            }
            Content::Image { hash, .. } => {
                cmd = cmd.icon("EB9F").tag("Imagem").keywords(&["imagem", "image", "print", "foto"]);
                if let Some(thumb) = self.image_path(hash, "-t") {
                    cmd = cmd.image(thumb.display().to_string());
                }
                if let Some(preview) = self.image_path(hash, "-p") {
                    cmd = cmd.preview(preview.display().to_string());
                }
                // A imagem original (tamanho real) pode ser arrastada para outro app.
                if let Some(full) = self.image_path(hash, "") {
                    cmd = cmd.file(full.display().to_string(), Some(format!("Imagem {}.png", stamp(e.at, offset))));
                }
            }
        }
        cmd
    }

    fn publish(&self) {
        let (now, offset) = (now_unix(), local_offset_min());
        let children: Vec<Command> = self.history.iter().map(|e| self.command_of(e, now, offset)).collect();
        let count = self.history.len();
        let mut commands = vec![Command::new("history", "Histórico da área de transferência")
            .subtitle(match count {
                0 => "Vazio: copie algo".to_string(),
                1 => "1 item".to_string(),
                n => format!("{n} itens"),
            })
            .icon("E77F")
            .keywords(&["clipboard", "copiar", "colar", "copiados", "ctrl+v", "win+v"])
            .pinned(true)
            .children(children)];
        if count > 0 {
            commands.push(
                Command::new("clear", "Limpar histórico da área de transferência")
                    .icon("E74D")
                    .keywords(&["clipboard", "apagar"])
                    .confirm(true),
            );
        }
        self.ctx.commands(commands);
        self.ctx.status(match count {
            0 => "Escutando. Nada copiado ainda.".to_string(),
            n => format!("{n} item(ns) no histórico{}", if self.cfg.persist { " · guardado em disco" } else { "" }),
        });
    }

    fn changed(&mut self) {
        self.sweep_images();
        self.save();
        self.publish();
    }

    fn on_copied(&mut self, clip: Clip, app: String) {
        if self.cfg.ignore_apps.contains(&app.to_lowercase()) {
            return;
        }
        let content = match clip {
            Clip::Text(text) => Content::text(text),
            Clip::Image(raw) => {
                if !self.cfg.images || self.own_image_until.is_some_and(|t| Instant::now() < t) {
                    return;
                }
                let Some(content) = self.store_image(&raw) else { return };
                content
            }
        };
        if push(&mut self.history, &mut self.next_id, content, app, now_unix(), self.cfg.max_items) {
            self.changed();
        }
    }

    /// Grava a imagem (original, miniatura e prévia). A mesma imagem de novo reaproveita os
    /// arquivos.
    fn store_image(&self, raw: &image::Raw) -> Option<Content> {
        let hash = image::hash(raw.bytes());
        if let Some(existing) = self.history.iter().find(|e| e.content.key() == hash) {
            return Some(existing.content.clone());
        }
        let dir = self.images_dir.as_ref()?;
        let _ = std::fs::create_dir_all(dir);
        let Some(pixels) = image::decode(raw) else {
            self.ctx.log("imagem copiada em um formato que não deu para ler");
            return None;
        };
        let (full, thumb, preview) = (self.image_path(&hash, "")?, self.image_path(&hash, "-t")?, self.image_path(&hash, "-p")?);
        let saved = image::save_png(&pixels, 0, &full)
            && image::save_png(&pixels, THUMB_PX, &thumb)
            && image::save_png(&pixels, PREVIEW_PX, &preview);
        if !saved {
            self.ctx.log("não foi possível gravar a imagem copiada");
            for p in [&full, &thumb, &preview] {
                let _ = std::fs::remove_file(p);
            }
            return None;
        }
        let bytes = std::fs::metadata(&full).map(|m| m.len() as usize).unwrap_or(raw.bytes().len());
        Some(Content::Image { hash, w: pixels.w, h: pixels.h, bytes })
    }

    fn copy_image(&mut self, hash: &str) -> bool {
        let Some(full) = self.image_path(hash, "") else { return false };
        let Ok(png) = std::fs::read(&full) else { return false };
        let Some(pixels) = image::decode_bytes(&png) else { return false };
        self.own_image_until = Some(Instant::now() + Duration::from_millis(800));
        write_clipboard_image(&png, &image::dib_from(&pixels))
    }

    fn on_action(&mut self, id: &str) {
        if id == "clear" {
            self.history.clear();
            self.changed();
            return;
        }
        // "as:<id>:<n>": a n-ésima variação ("Copiar como…") de um texto.
        if let Some((entry_id, n)) = id.strip_prefix("as:").and_then(|r| r.split_once(':')) {
            let (Ok(entry_id), Ok(n)) = (entry_id.parse::<u64>(), n.parse::<usize>()) else { return };
            let Some(Content::Text { text, kind }) = self.history.iter().find(|e| e.id == entry_id).map(|e| &e.content)
            else {
                return;
            };
            let Some(v) = kind::variants(text, kind).into_iter().nth(n) else { return };
            if !write_clipboard(&v.value) {
                self.ctx.log("não foi possível escrever na área de transferência");
                return;
            }
            if self.cfg.paste {
                paste_when_back();
            }
            return;
        }
        let Some(entry_id) = id.strip_prefix("paste:").and_then(|n| n.parse::<u64>().ok()) else { return };
        let Some(entry) = self.history.iter().find(|e| e.id == entry_id).cloned() else { return };
        let ok = match &entry.content {
            Content::Text { text, .. } => write_clipboard(text),
            Content::Image { hash, .. } => self.copy_image(hash),
        };
        if !ok {
            self.ctx.log("não foi possível escrever na área de transferência");
            return;
        }
        if self.cfg.paste {
            paste_when_back();
        }
    }

    fn apply_settings(&mut self, settings: &Value) {
        self.cfg = Settings::from(settings);
        IMAGES_ON.store(self.cfg.images, Ordering::Relaxed);
        if !self.cfg.images {
            self.history.retain(|e| !matches!(e.content, Content::Image { .. }));
        }
        self.history.truncate(self.cfg.max_items);
    }
}

fn main() {
    run::<Custom>(|ctx: Ctx, rx, tx| {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        watch(tx);
        let mut p = Plugin {
            ctx,
            cfg: Settings::from(&Value::Null),
            history: Vec::new(),
            next_id: 0,
            store: None,
            images_dir: None,
            own_image_until: None,
        };
        for event in rx {
            match event {
                Event::Host(HostMsg::Init { settings, data_dir, .. }) => {
                    p.apply_settings(&settings);
                    let cache = PathBuf::from(data_dir).join("cache");
                    p.store = Some(cache.join("clipboard.json"));
                    p.images_dir = Some(cache.join("clipboard"));
                    p.load();
                    // O que já estava copiado antes da ilha abrir também entra.
                    if let Some((clip, app)) = read_clipboard(None) {
                        p.on_copied(clip, app);
                    }
                    p.changed();
                }
                Event::Host(HostMsg::Settings { settings }) => {
                    p.apply_settings(&settings);
                    p.changed();
                }
                Event::Host(HostMsg::Action { id, .. }) => p.on_action(&id),
                Event::Host(HostMsg::Shutdown) => break,
                Event::Host(_) => {}
                Event::Custom(Custom::Copied { clip, app }) => p.on_copied(clip, app),
            }
        }
        // Sem guardar em disco, as imagens não sobrevivem ao fechamento.
        if !p.cfg.persist {
            if let Some(dir) = &p.images_dir {
                let _ = std::fs::remove_dir_all(dir);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> Content {
        Content::text(s.to_string())
    }
    fn keys(h: &[Entry]) -> Vec<&str> {
        h.iter().map(|e| e.content.key()).collect()
    }
    fn img(hash: &str) -> Content {
        Content::Image { hash: hash.into(), w: 10, h: 10, bytes: 100 }
    }

    #[test]
    fn historico() {
        let (mut h, mut id) = (Vec::new(), 0);
        assert!(push(&mut h, &mut id, t("a"), "x.exe".into(), 1, 3));
        assert!(push(&mut h, &mut id, t("b"), "".into(), 2, 3));
        assert!(!push(&mut h, &mut id, t("   \n "), "".into(), 3, 3));
        // Repetido sobe para o topo, sem duplicar.
        assert!(push(&mut h, &mut id, t("a"), "".into(), 4, 3));
        assert_eq!(keys(&h), ["a", "b"]);
        push(&mut h, &mut id, t("c"), "".into(), 5, 3);
        push(&mut h, &mut id, t("d"), "".into(), 6, 3);
        assert_eq!(keys(&h), ["d", "c", "a"]);
        assert!(!push(&mut h, &mut id, t(&"x".repeat(MAX_CHARS + 1)), "".into(), 7, 3));
    }

    #[test]
    fn imagens_no_historico() {
        let (mut h, mut id) = (Vec::new(), 0);
        push(&mut h, &mut id, img("aaa"), "".into(), 1, 3);
        push(&mut h, &mut id, t("x"), "".into(), 2, 3);
        // A mesma imagem de novo: sobe, sem duplicar, e o arquivo continua em uso.
        push(&mut h, &mut id, img("aaa"), "".into(), 3, 3);
        assert_eq!(keys(&h), ["aaa", "x"]);
        assert!(image_hashes(&h).contains("aaa"));
        push(&mut h, &mut id, t("y"), "".into(), 4, 3);
        push(&mut h, &mut id, t("z"), "".into(), 5, 3);
        assert_eq!(keys(&h), ["z", "y", "aaa"]);
        push(&mut h, &mut id, t("w"), "".into(), 6, 3);
        // Saiu do histórico: o arquivo pode ir embora.
        assert!(image_hashes(&h).is_empty());
        assert_eq!(hash_of_file("abc123-t.png"), "abc123");
        assert_eq!(hash_of_file("abc123.png"), "abc123");
    }

    #[test]
    fn subtitulos_por_tipo() {
        let now = 1_797_607_800;
        let e = |c: Content| Entry { id: 1, content: c, at: now, app: "Code.exe".into() };
        assert_eq!(subtitle_of(&e(t("#FF0000")), now, -180), "#FF0000 · rgb(255, 0, 0) · hsl(0, 100%, 50%) · 12:30 · Code");
        assert_eq!(subtitle_of(&e(t("255")), now, -180), "0xFF · 0b11111111 · 0o377 · 12:30 · Code");
        assert_eq!(subtitle_of(&e(img("a")), now, -180), "12:30 · Code · 1 KB");
        assert_eq!(title_of_entry(&e(img("a"))), "Imagem 10×10");
        assert_eq!(preview_text_of(&e(t("#FF0000"))).unwrap(), "#FF0000\nrgb(255, 0, 0)\nhsl(0, 100%, 50%)");
    }

    #[test]
    fn nome_do_arquivo_arrastado() {
        // 2026-12-19 17:32:05 UTC em UTC-3.
        assert_eq!(stamp(1_797_701_525, -180), "2026-12-19 14.32.05");
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(19_723), (2024, 1, 1));
    }

    #[test]
    fn rotulos() {
        assert_eq!(title_of("\n\n   fn  main()  {\n}"), "fn main() {");
        assert_eq!(title_of(&"a".repeat(90)).chars().count(), 81);
        // 2026-12-18 15:30 UTC = 12:30 em Brasília.
        let now = 1_797_607_800;
        assert_eq!(when(now - 60, now, -180), "12:29");
        assert_eq!(when(now - 86_400, now, -180), "ontem 12:30");
        assert_eq!(when(now - 5 * 86_400, now, -180), "13/12 12:30");
        let e = Entry { id: 1, content: t("a\nb\nc"), at: now, app: "Code.exe".into() };
        assert_eq!(subtitle_of(&e, now, -180), "12:30 · Code · 3 linhas");
    }
}
