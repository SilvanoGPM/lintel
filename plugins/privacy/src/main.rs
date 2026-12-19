//! Câmera e microfone em uso: o Windows anota em
//! `HKCU\...\CapabilityAccessManager\ConsentStore\{webcam,microphone}` quando cada app começa
//! e para de usar o dispositivo (`LastUsedTimeStop` = 0 enquanto está usando). O plugin
//! espera mudanças nessas chaves (sem ficar consultando) e mostra um pontinho na ilha
//! compacta: verde com a câmera, laranja só com o microfone.
//!
//! Windows recentes (build 26xxx) não anotam mais o uso nessas chaves: por isso o plugin também
//! acompanha o uso ao vivo (`live.rs`: sessões de gravação e monitor de câmeras) e junta os dois.
//!
//! `ISLAND_PRIVACY_ROOT` troca a raiz (sob HKCU) para testes, sem tocar nas chaves reais.

mod live;

use std::collections::BTreeSet;
use std::time::Duration;

use island_sdk::ui;
use island_sdk::{run, Alert, Compact, Ctx, Event, HostMsg, TextStyle, View};
use serde_json::Value;
use windows::core::{HSTRING, PWSTR};
use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, HANDLE, WAIT_TIMEOUT};
use windows::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegGetValueW, RegNotifyChangeKeyValue, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, KEY_NOTIFY,
    KEY_READ, REG_NOTIFY_CHANGE_LAST_SET, REG_NOTIFY_CHANGE_NAME, RRF_RT_REG_QWORD,
};
use windows::Win32::System::Threading::{CreateEventW, WaitForMultipleObjects};

const DEFAULT_ROOT: &str = r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore";
const GREEN: &str = "#30D158";
const ORANGE: &str = "#FF9F0A";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Device {
    Camera,
    Microphone,
}

impl Device {
    fn key(self) -> &'static str {
        match self {
            Device::Camera => "webcam",
            Device::Microphone => "microphone",
        }
    }
}

/// Quem está usando cada dispositivo agora (nomes amigáveis).
#[derive(Clone, Debug, Default, PartialEq)]
struct Usage {
    camera: BTreeSet<String>,
    microphone: BTreeSet<String>,
}

// --- Puro ------------------------------------------------------------------------------------

/// Nome amigável a partir do nome da chave: `C:#Program Files#Discord#Discord.exe` →
/// "Discord"; `Microsoft.WindowsCamera_8wekyb3d8bbwe` → "WindowsCamera".
fn app_name(key: &str, packaged: bool) -> String {
    let raw = if packaged {
        let family = key.split('_').next().unwrap_or(key);
        family.rsplit('.').next().unwrap_or(family).to_string()
    } else {
        let file = key.rsplit('#').next().unwrap_or(key);
        let stem = file.strip_suffix(".exe").or_else(|| file.strip_suffix(".EXE")).unwrap_or(file);
        stem.to_string()
    };
    let mut chars = raw.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().collect::<String>() + chars.as_str(),
        None => raw,
    }
}

/// Em uso: começou e ainda não parou.
fn in_use(start: Option<u64>, stop: Option<u64>) -> bool {
    matches!((start, stop), (Some(s), Some(0)) if s > 0)
}

/// "Discord", "Discord e Brave", "Discord, Brave e mais 1".
fn list_names(names: &BTreeSet<String>) -> String {
    let v: Vec<&str> = names.iter().map(String::as_str).collect();
    match v.len() {
        0 => String::new(),
        1 => v[0].to_string(),
        2 => format!("{} e {}", v[0], v[1]),
        n => format!("{}, {} e mais {}", v[0], v[1], n - 2),
    }
}

// --- Registro ---------------------------------------------------------------------------------

struct Key(HKEY);

impl Key {
    fn open(parent: HKEY, path: &str, access: windows::Win32::System::Registry::REG_SAM_FLAGS) -> Option<Key> {
        let mut key = HKEY::default();
        let r = unsafe { RegOpenKeyExW(parent, &HSTRING::from(path), Some(0), access, &mut key) };
        (r == ERROR_SUCCESS).then_some(Key(key))
    }
    fn subkeys(&self) -> Vec<String> {
        let mut out = Vec::new();
        for i in 0.. {
            let mut buf = [0u16; 512];
            let mut len = buf.len() as u32;
            let r = unsafe { RegEnumKeyExW(self.0, i, Some(PWSTR(buf.as_mut_ptr())), &mut len, None, None, None, None) };
            if r != ERROR_SUCCESS {
                break;
            }
            out.push(String::from_utf16_lossy(&buf[..len as usize]));
        }
        out
    }
    fn qword(&self, sub: &str, name: &str) -> Option<u64> {
        let mut value = 0u64;
        let mut size = 8u32;
        let r = unsafe {
            RegGetValueW(
                self.0,
                &HSTRING::from(sub),
                &HSTRING::from(name),
                RRF_RT_REG_QWORD,
                None,
                Some(&mut value as *mut u64 as *mut _),
                Some(&mut size),
            )
        };
        (r == ERROR_SUCCESS).then_some(value)
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

fn root() -> String {
    std::env::var("ISLAND_PRIVACY_ROOT").unwrap_or_else(|_| DEFAULT_ROOT.to_string())
}

fn users_of(device: Device) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let Some(key) = Key::open(HKEY_CURRENT_USER, &format!(r"{}\{}", root(), device.key()), KEY_READ) else { return out };
    for sub in key.subkeys() {
        if sub == "NonPackaged" {
            let Some(np) = Key::open(key.0, &sub, KEY_READ) else { continue };
            for app in np.subkeys() {
                if in_use(np.qword(&app, "LastUsedTimeStart"), np.qword(&app, "LastUsedTimeStop")) {
                    out.insert(app_name(&app, false));
                }
            }
        } else if in_use(key.qword(&sub, "LastUsedTimeStart"), key.qword(&sub, "LastUsedTimeStop")) {
            out.insert(app_name(&sub, true));
        }
    }
    out
}

fn scan() -> Usage {
    Usage { camera: users_of(Device::Camera), microphone: users_of(Device::Microphone) }
}

enum Custom {
    /// Pelo registro (Windows até 24H2).
    Changed(Usage),
    /// Ao vivo (sessões de áudio e monitor de câmeras).
    Live(Usage),
}

/// Junta o que o registro e a leitura ao vivo dizem.
fn merge(a: &Usage, b: &Usage) -> Usage {
    Usage {
        camera: a.camera.union(&b.camera).cloned().collect(),
        microphone: a.microphone.union(&b.microphone).cloned().collect(),
    }
}

/// Espera mudanças nas duas chaves (com uma releitura a cada 15 s por garantia) e avisa
/// só quando o uso muda.
fn watch(tx: std::sync::mpsc::Sender<Event<Custom>>) {
    std::thread::spawn(move || {
        let mut last = scan();
        let _ = tx.send(Event::Custom(Custom::Changed(last.clone())));
        loop {
            let keys: Vec<Key> = [Device::Camera, Device::Microphone]
                .iter()
                .filter_map(|d| Key::open(HKEY_CURRENT_USER, &format!(r"{}\{}", root(), d.key()), KEY_NOTIFY))
                .collect();
            let events: Vec<HANDLE> = keys
                .iter()
                .filter_map(|k| unsafe {
                    let ev = CreateEventW(None, false, false, None).ok()?;
                    let r = RegNotifyChangeKeyValue(k.0, true, REG_NOTIFY_CHANGE_LAST_SET | REG_NOTIFY_CHANGE_NAME, Some(ev), true);
                    if r != ERROR_SUCCESS {
                        let _ = CloseHandle(ev);
                        return None;
                    }
                    Some(ev)
                })
                .collect();
            if events.is_empty() {
                std::thread::sleep(Duration::from_secs(15));
            } else {
                let r = unsafe { WaitForMultipleObjects(&events, false, 15_000) };
                if r != WAIT_TIMEOUT {
                    // Várias escritas chegam juntas (início + fim): espera assentar.
                    std::thread::sleep(Duration::from_millis(150));
                }
                for ev in events {
                    unsafe {
                        let _ = CloseHandle(ev);
                    }
                }
            }
            drop(keys);
            let now = scan();
            if now != last {
                last = now.clone();
                if tx.send(Event::Custom(Custom::Changed(now))).is_err() {
                    break;
                }
            }
        }
    });
}

// --- Plugin -----------------------------------------------------------------------------------

struct Settings {
    camera: bool,
    microphone: bool,
    alert: bool,
    keep_visible: bool,
    ignore: Vec<String>,
}

impl Settings {
    fn from(v: &Value) -> Self {
        let b = |k: &str, d: bool| v.get(k).and_then(Value::as_bool).unwrap_or(d);
        let ignore = v.get("ignore_apps").and_then(Value::as_str).unwrap_or("");
        Self {
            camera: b("camera", true),
            microphone: b("microphone", true),
            alert: b("alert", true),
            keep_visible: b("keep_visible", false),
            ignore: ignore
                .split([',', ';'])
                .map(|s| s.trim().trim_end_matches(".exe").to_lowercase())
                .filter(|s| !s.is_empty())
                .collect(),
        }
    }
    /// O uso que conta, já sem os apps ignorados e os dispositivos desligados.
    fn filter(&self, u: &Usage) -> Usage {
        let keep = |set: &BTreeSet<String>| set.iter().filter(|n| !self.ignore.contains(&n.to_lowercase())).cloned().collect();
        Usage {
            camera: if self.camera { keep(&u.camera) } else { BTreeSet::new() },
            microphone: if self.microphone { keep(&u.microphone) } else { BTreeSet::new() },
        }
    }
}

struct Plugin {
    ctx: Ctx,
    cfg: Settings,
    raw: Usage,
    live: Usage,
    shown: Usage,
    started: bool,
}

impl Plugin {
    fn publish(&mut self) {
        let u = self.cfg.filter(&merge(&self.raw, &self.live));
        // Aviso só para o que começou agora (não ao abrir a ilha com uma chamada já em curso).
        if self.cfg.alert && self.started {
            let new_cam: BTreeSet<String> = u.camera.difference(&self.shown.camera).cloned().collect();
            let new_mic: BTreeSet<String> =
                u.microphone.difference(&self.shown.microphone).filter(|n| !u.camera.contains(*n)).cloned().collect();
            let (title, who, color, glyph) = if !new_cam.is_empty() {
                ("Câmera em uso", list_names(&new_cam), GREEN, "E714")
            } else if !new_mic.is_empty() {
                ("Microfone em uso", list_names(&new_mic), ORANGE, "E720")
            } else {
                ("", String::new(), "", "")
            };
            if !title.is_empty() {
                self.ctx.alert(Alert {
                    id: "privacy".into(),
                    title: title.into(),
                    body: who,
                    leading: Some(ui::icon(glyph, 20.0, Some(color))),
                    trailing: Some(ui::dot(8.0, color, false)),
                    duration_ms: 3000,
                    action: None,
                    accent: Some(color.into()),
                });
            }
        }
        self.started = true;
        self.shown = u.clone();
        let camera = !u.camera.is_empty();
        let mic = !u.microphone.is_empty();
        self.ctx.status(match (camera, mic) {
            (false, false) => "Nenhum app usando câmera ou microfone.".to_string(),
            _ => {
                let mut parts = Vec::new();
                if camera {
                    parts.push(format!("Câmera: {}", list_names(&u.camera)));
                }
                if mic {
                    parts.push(format!("Microfone: {}", list_names(&u.microphone)));
                }
                parts.join(" · ")
            }
        });
        if !camera && !mic {
            self.ctx.view(View::default());
            return;
        }
        let color = if camera { GREEN } else { ORANGE };
        let dot = ui::dot(7.0, color, false).key("privacy-dot");
        let compact = Compact { left: Vec::new(), right: vec![dot] };
        let mut rows = Vec::new();
        if camera {
            rows.push(ui::row_gap(
                8.0,
                vec![ui::dot(7.0, GREEN, false), ui::icon("E714", 13.0, Some("#AEAEB2")), ui::text(list_names(&u.camera), TextStyle::Body)],
            ));
        }
        if mic {
            rows.push(ui::row_gap(
                8.0,
                vec![
                    ui::dot(7.0, ORANGE, false),
                    ui::icon("E720", 13.0, Some("#AEAEB2")),
                    ui::text(list_names(&u.microphone), TextStyle::Body),
                ],
            ));
        }
        self.ctx.view(View {
            compact: Some(compact.clone()),
            compact_shared: Some(compact),
            expanded: Some(ui::column(6.0, rows)),
            // A maior: o pontinho fica na borda da ilha compacta (como no iPhone) e é o
            // último a sair quando falta largura.
            priority: 100,
            wants_visible: self.cfg.keep_visible,
            primary: false,
            ambient: false,
        });
    }
}

fn main() {
    run::<Custom>(|ctx: Ctx, rx, tx| {
        let mut p = Plugin {
            ctx,
            cfg: Settings::from(&Value::Null),
            raw: Usage::default(),
            live: Usage::default(),
            shown: Usage::default(),
            started: false,
        };
        let mut watching = Some(tx);
        for event in rx {
            match event {
                Event::Host(HostMsg::Init { settings, .. }) => {
                    p.cfg = Settings::from(&settings);
                    if let Some(tx) = watching.take() {
                        let live_tx = tx.clone();
                        live::watch(move |u| {
                            let names = |set: BTreeSet<String>| set.iter().map(|exe| app_name(exe, false)).collect();
                            let usage = Usage { camera: names(u.camera), microphone: names(u.microphone) };
                            live_tx.send(Event::Custom(Custom::Live(usage))).is_ok()
                        });
                        watch(tx);
                    }
                }
                Event::Host(HostMsg::Settings { settings }) => {
                    p.cfg = Settings::from(&settings);
                    p.publish();
                }
                Event::Host(HostMsg::Shutdown) => break,
                Event::Host(_) => {}
                Event::Custom(Custom::Changed(u)) => {
                    p.raw = u;
                    p.publish();
                }
                Event::Custom(Custom::Live(u)) => {
                    p.live = u;
                    p.publish();
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nomes_e_uso() {
        assert_eq!(app_name(r"C:#Program Files#Discord#Discord.exe", false), "Discord");
        assert_eq!(app_name(r"C:#Program Files#BraveSoftware#brave.exe", false), "Brave");
        assert_eq!(app_name("Microsoft.WindowsCamera_8wekyb3d8bbwe", true), "WindowsCamera");
        assert_eq!(app_name("MSTeams_8wekyb3d8bbwe", true), "MSTeams");
        assert!(in_use(Some(133_000_000_000_000_000), Some(0)));
        assert!(!in_use(Some(133_000_000_000_000_000), Some(133_000_000_100_000_000)));
        assert!(!in_use(None, Some(0)));
        assert!(!in_use(Some(0), Some(0)));
        let set = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<BTreeSet<_>>();
        assert_eq!(list_names(&set(&["Zoom"])), "Zoom");
        assert_eq!(list_names(&set(&["Brave", "Discord"])), "Brave e Discord");
        assert_eq!(list_names(&set(&["A", "B", "C", "D"])), "A, B e mais 2");
    }

    #[test]
    fn filtro() {
        let cfg = Settings::from(&serde_json::json!({ "ignore_apps": "discord.exe, OBS64", "microphone": false }));
        let u = Usage {
            camera: ["Discord", "Zoom"].iter().map(|s| s.to_string()).collect(),
            microphone: ["Zoom"].iter().map(|s| s.to_string()).collect(),
        };
        let f = cfg.filter(&u);
        assert_eq!(f.camera.into_iter().collect::<Vec<_>>(), ["Zoom"]);
        assert!(f.microphone.is_empty());
    }
}
