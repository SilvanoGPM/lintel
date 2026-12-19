//! Sons dos lembretes: `.wav` do Windows (`C:\Windows\Media`) ou um arquivo escolhido
//! (`.wav` pelo `PlaySound`, `.mp3`/`.wma` pelo MCI). Sem som que funcione, o bipe do Windows.

use std::path::PathBuf;

use windows::core::HSTRING;
use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_FILENAME, SND_NODEFAULT};
use windows::Win32::Media::Multimedia::mciSendStringW;
use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::UI::WindowsAndMessaging::MB_ICONASTERISK;

use crate::model::Sound;

/// Valor da configuração "Som padrão": "none", "beep", "sys:<nome>" ou um caminho.
pub const DEFAULT_SETTING: &str = "sys:Windows Notify Calendar";

pub fn media_dir() -> PathBuf {
    let windir = std::env::var("WINDIR").or_else(|_| std::env::var("SystemRoot")).unwrap_or_else(|_| r"C:\Windows".into());
    PathBuf::from(windir).join("Media")
}

/// Nomes (sem extensão) dos `.wav` do Windows, em ordem alfabética.
pub fn system_sounds() -> Vec<String> {
    let mut out: Vec<String> = std::fs::read_dir(media_dir())
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            if !p.extension().is_some_and(|x| x.eq_ignore_ascii_case("wav")) {
                return None;
            }
            Some(p.file_stem()?.to_string_lossy().into_owned())
        })
        .collect();
    out.sort_by_key(|s| s.to_lowercase());
    out
}

/// Nome curto para mostrar ("Alarm01", "Padrão", "Sem som", "musica.mp3").
pub fn label(sound: &Sound) -> String {
    match sound {
        Sound::Default => "Som padrão".into(),
        Sound::None => "Sem som".into(),
        Sound::System(name) => name.clone(),
        Sound::File(path) => path.rsplit(['\\', '/']).next().unwrap_or(path).to_string(),
    }
}

/// Converte o valor da configuração "Som padrão".
pub fn from_setting(value: &str) -> Sound {
    match value.trim() {
        "" | "beep" => Sound::Default, // o bipe
        "none" => Sound::None,
        v => match v.strip_prefix("sys:") {
            Some(name) => Sound::System(name.to_string()),
            None => Sound::File(v.to_string()),
        },
    }
}

/// Toca o som de um lembrete (`default` = o som padrão das configurações).
pub fn play(sound: &Sound, default: &Sound) {
    let sound = if *sound == Sound::Default { default } else { sound };
    let path = match sound {
        Sound::None => return,
        Sound::Default => None,
        Sound::System(name) => Some(media_dir().join(format!("{name}.wav"))),
        Sound::File(path) => Some(PathBuf::from(path)),
    };
    let Some(path) = path.filter(|p| p.is_file()) else {
        beep();
        return;
    };
    let wav = path.extension().is_some_and(|x| x.eq_ignore_ascii_case("wav"));
    if wav {
        let ok = unsafe { PlaySoundW(&HSTRING::from(path.as_os_str()), None, SND_FILENAME | SND_ASYNC | SND_NODEFAULT) };
        if !ok.as_bool() {
            beep();
        }
    } else {
        // MCI toca mp3/wma; numa thread para o `wait` não travar o plugin.
        std::thread::spawn(move || unsafe {
            let alias = "habitsound";
            let _ = mciSendStringW(&HSTRING::from(format!("close {alias}")), None, None);
            let open = format!("open \"{}\" type mpegvideo alias {alias}", path.display());
            if mciSendStringW(&HSTRING::from(open), None, None) != 0 {
                beep();
                return;
            }
            let _ = mciSendStringW(&HSTRING::from(format!("play {alias} wait")), None, None);
            let _ = mciSendStringW(&HSTRING::from(format!("close {alias}")), None, None);
        });
    }
}

pub fn beep() {
    unsafe {
        let _ = MessageBeep(MB_ICONASTERISK);
    }
}
