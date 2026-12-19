//! Uso ao vivo. Windows recentes deixaram de anotar o uso no registro (o histórico foi para
//! um banco que só administradores leem), então o plugin também pergunta direto ao sistema:
//! - **microfone**: sessões de gravação de áudio ativas (WASAPI), com o processo de cada uma;
//! - **câmera**: o monitor de sensores do Media Foundation, que avisa quando um processo
//!   começa ou para de transmitir de uma câmera.
//!
//! Tudo roda numa thread própria; o resultado vai como lista de processos por dispositivo.

use std::collections::{BTreeSet, HashMap};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use windows::core::{implement, Interface, Ref, Result, PWSTR};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Media::Audio::{
    eCapture, AudioSessionStateActive, IAudioSessionControl2, IAudioSessionManager2, IMMDeviceEnumerator,
    MMDeviceEnumerator, DEVICE_STATE_ACTIVE,
};
use windows::Win32::Media::MediaFoundation::{
    IMFSensorActivitiesReport, IMFSensorActivitiesReportCallback, IMFSensorActivitiesReportCallback_Impl,
    IMFSensorActivityMonitor, MFCreateSensorActivityMonitor, MFStartup, MFSTARTUP_LITE, MF_VERSION,
};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};

/// Processos usando cada dispositivo agora.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LiveUsage {
    pub camera: BTreeSet<String>,
    pub microphone: BTreeSet<String>,
}

/// Nome do executável de um processo ("Discord.exe").
fn exe_name(pid: u32) -> Option<String> {
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(process);
        if !ok {
            return None;
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        path.rsplit('\\').next().map(str::to_string)
    }
}

/// Processos com uma gravação de áudio ativa em algum microfone.
unsafe fn mic_pids(enumerator: &IMMDeviceEnumerator) -> Result<BTreeSet<u32>> {
    let mut out = BTreeSet::new();
    let devices = enumerator.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE)?;
    for i in 0..devices.GetCount()? {
        let Ok(device) = devices.Item(i) else { continue };
        let Ok(manager) = device.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else { continue };
        let Ok(sessions) = manager.GetSessionEnumerator() else { continue };
        for j in 0..sessions.GetCount().unwrap_or(0) {
            let Ok(session) = sessions.GetSession(j) else { continue };
            if session.GetState().ok() != Some(AudioSessionStateActive) {
                continue;
            }
            if let Ok(pid) = session.cast::<IAudioSessionControl2>().and_then(|s| s.GetProcessId()) {
                if pid != 0 {
                    out.insert(pid);
                }
            }
        }
    }
    Ok(out)
}

/// Câmeras em uso: processos transmitindo, por câmera (o relatório chega por dispositivo).
type CameraMap = Arc<Mutex<HashMap<String, BTreeSet<u32>>>>;

#[implement(IMFSensorActivitiesReportCallback)]
struct CameraWatch {
    map: CameraMap,
    wake: Sender<()>,
}

impl IMFSensorActivitiesReportCallback_Impl for CameraWatch_Impl {
    fn OnActivitiesReport(&self, report: Ref<'_, IMFSensorActivitiesReport>) -> Result<()> {
        let report = report.ok()?;
        unsafe {
            for i in 0..report.GetCount()? {
                let Ok(device) = report.GetActivityReport(i) else { continue };
                let mut buf = [0u16; 512];
                let mut written = 0u32;
                let _ = device.GetSymbolicLink(&mut buf, &mut written);
                let link = String::from_utf16_lossy(&buf[..(written as usize).min(buf.len())]);
                let mut pids = BTreeSet::new();
                for j in 0..device.GetProcessCount().unwrap_or(0) {
                    let Ok(activity) = device.GetProcessActivity(j) else { continue };
                    if activity.GetStreamingState().is_ok_and(|s| s.as_bool()) {
                        if let Ok(pid) = activity.GetProcessId() {
                            pids.insert(pid);
                        }
                    }
                }
                if let Ok(mut map) = self.map.lock() {
                    map.insert(link, pids);
                }
            }
        }
        let _ = self.wake.send(());
        Ok(())
    }
}

/// Liga o monitor de câmeras (fica vivo enquanto o valor existir).
unsafe fn start_camera(map: CameraMap, wake: Sender<()>) -> Result<IMFSensorActivityMonitor> {
    MFStartup(MF_VERSION, MFSTARTUP_LITE)?;
    let callback: IMFSensorActivitiesReportCallback = CameraWatch { map, wake }.into();
    let monitor = MFCreateSensorActivityMonitor(&callback)?;
    monitor.Start()?;
    Ok(monitor)
}

/// Thread que acompanha câmera e microfone e chama `send` só quando o uso muda.
/// O microfone é conferido a cada segundo (barato: só lista as sessões); a câmera avisa sozinha.
pub fn watch(mut send: impl FnMut(LiveUsage) -> bool + Send + 'static) {
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let own = std::process::id();
        let (wake, woken): (Sender<()>, Receiver<()>) = std::sync::mpsc::channel();
        let map: CameraMap = Arc::default();
        let monitor = start_camera(map.clone(), wake);
        if let Err(e) = &monitor {
            eprintln!("monitor de câmera indisponível: {e:?}");
        }
        let enumerator: Option<IMMDeviceEnumerator> = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok();
        let mut names: HashMap<u32, Option<String>> = HashMap::new();
        let mut last = LiveUsage::default();
        let mut first = true;
        loop {
            let mut name_of = |pid: u32| -> Option<String> {
                if pid == own {
                    return None;
                }
                names.entry(pid).or_insert_with(|| exe_name(pid)).clone()
            };
            let mic = enumerator.as_ref().and_then(|e| mic_pids(e).ok()).unwrap_or_default();
            let cam: BTreeSet<u32> = map.lock().map(|m| m.values().flatten().copied().collect()).unwrap_or_default();
            let now = LiveUsage {
                camera: cam.into_iter().filter_map(&mut name_of).collect(),
                microphone: mic.into_iter().filter_map(&mut name_of).collect(),
            };
            if first || now != last {
                first = false;
                last = now.clone();
                if !send(now) {
                    break;
                }
            }
            // Processos encerrados saem do cache (os ids são reaproveitados).
            if names.len() > 64 {
                names.clear();
            }
            let _ = woken.recv_timeout(Duration::from_secs(1));
        }
        drop(monitor);
    });
}

#[cfg(test)]
mod tests {
    /// Lê o uso atual sem mudar nada (para conferir à mão: `cargo test -- --ignored --nocapture`).
    #[test]
    #[ignore]
    fn uso_ao_vivo() {
        let (tx, rx) = std::sync::mpsc::channel();
        super::watch(move |u| tx.send(u).is_ok());
        let first = rx.recv_timeout(std::time::Duration::from_secs(5)).expect("primeira leitura");
        println!("câmera: {:?}", first.camera);
        println!("microfone: {:?}", first.microphone);
    }
}
