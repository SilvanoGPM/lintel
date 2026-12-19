//! Ícone na área de notificação (bandeja). Clique esquerdo abre/fecha a ilha; o menu tem
//! "Abrir ilha", "Configurações…", "Iniciar com o Windows" e "Sair". O mesmo menu abre com
//! o clique direito na própria ilha.

use std::cell::RefCell;

use windows::core::{w, Result, HSTRING, PCSTR, PCWSTR};
use windows::Win32::Foundation::{ERROR_SUCCESS, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateDIBSection, DeleteObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    DIB_RGB_COLORS,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::System::Registry::{
    RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ,
    RRF_RT_REG_DWORD, RRF_RT_REG_SZ,
};
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetSystemMetricsForDpi};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NIM_SETVERSION, NIN_SELECT, NOTIFYICONDATAW, NOTIFYICON_VERSION_4,
};
use windows::Win32::UI::WindowsAndMessaging::*;

/// A ilha recebe esta mensagem para abrir/fechar (mesmo efeito do atalho).
pub const WM_ISLAND_TOGGLE: u32 = WM_APP + 3;
/// A ilha pede o menu (clique direito nela); abre na posição do cursor.
pub const WM_TRAY_MENU: u32 = WM_APP + 4;
/// A ilha recebe esta mensagem para abrir a janela de configurações.
pub const WM_OPEN_SETTINGS: u32 = WM_APP + 6;
/// A ilha recebe esta mensagem para abrir a paleta de comandos.
pub const WM_OPEN_PALETTE: u32 = WM_APP + 8;
/// Eventos do ícone (cliques, menu de contexto), no formato NOTIFYICON_VERSION_4.
const WM_TRAY_CALLBACK: u32 = WM_APP + 5;
const NIN_KEYSELECT: u32 = NIN_SELECT | 1;
const ICON_ID: u32 = 1;

const CMD_TOGGLE: u32 = 1;
const CMD_AUTOSTART: u32 = 2;
const CMD_QUIT: u32 = 3;
const CMD_SETTINGS: u32 = 4;
const CMD_PALETTE: u32 = 5;

const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_VALUE: PCWSTR = w!("DynamicIsland");
const PERSONALIZE_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");

struct TrayState {
    island: HWND,
    /// Texto do atalho mostrado no menu (só se ele foi registrado com sucesso).
    hotkey_label: Option<String>,
    palette_label: Option<String>,
    icon: Option<HICON>,
    /// Mensagem que o Explorer manda ao (re)criar a barra de tarefas.
    taskbar_created: u32,
}

thread_local! {
    static TRAY: RefCell<Option<TrayState>> = const { RefCell::new(None) };
}

fn with_tray<R>(f: impl FnOnce(&mut TrayState) -> R) -> Option<R> {
    TRAY.with(|cell| cell.try_borrow_mut().ok()?.as_mut().map(f))
}

/// Dono do ícone. Ao ser descartado (fim do app), remove o ícone da bandeja.
pub struct Tray {
    hwnd: HWND,
}

impl Tray {
    pub fn new(island: HWND, hotkey_label: Option<String>) -> Result<Self> {
        enable_dark_menus();
        unsafe {
            let instance = GetModuleHandleW(None)?;
            let class_name = w!("DynamicIslandTray");
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(tray_proc),
                hInstance: instance.into(),
                lpszClassName: class_name,
                ..Default::default()
            };
            if RegisterClassExW(&wc) == 0 {
                return Err(windows::core::Error::from_win32());
            }
            // Janela invisível: recebe os eventos do ícone e é dona do menu.
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                class_name,
                w!("Dynamic Island"),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(instance.into()),
                None,
            )?;
            TRAY.with(|cell| {
                *cell.borrow_mut() = Some(TrayState {
                    island,
                    hotkey_label,
                    palette_label: None,
                    icon: None,
                    taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
                })
            });
            add_icon(hwnd);
            Ok(Self { hwnd })
        }
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }
}

/// Atualiza o atalho mostrado no menu (`None` = sem atalho registrado).
pub fn set_hotkey_label(label: Option<String>) {
    with_tray(|t| t.hotkey_label = label);
}

/// Atalho da paleta mostrado no menu.
pub fn set_palette_label(label: Option<String>) {
    with_tray(|t| t.palette_label = label);
}

impl Drop for Tray {
    fn drop(&mut self) {
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &base_data(self.hwnd));
            if let Some(Some(icon)) = with_tray(|t| t.icon.take()) {
                let _ = DestroyIcon(icon);
            }
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

fn base_data(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: ICON_ID,
        ..Default::default()
    }
}

/// Cria (ou troca) o ícone conforme o tema da barra de tarefas e o registra na bandeja.
fn add_icon(hwnd: HWND) {
    set_icon(hwnd, NIM_ADD);
}

fn set_icon(hwnd: HWND, message: windows::Win32::UI::Shell::NOTIFY_ICON_MESSAGE) {
    let Ok(icon) = create_icon(taskbar_is_light()) else { return };
    let old = with_tray(|t| t.icon.replace(icon)).flatten();

    let mut data = base_data(hwnd);
    data.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP;
    data.uCallbackMessage = WM_TRAY_CALLBACK;
    data.hIcon = icon;
    let tip: Vec<u16> = "Dynamic Island".encode_utf16().collect();
    data.szTip[..tip.len()].copy_from_slice(&tip);
    unsafe {
        // Pode falhar se o Explorer ainda não subiu; o TaskbarCreated tenta de novo.
        if Shell_NotifyIconW(message, &data).as_bool() && message == NIM_ADD {
            data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
            let _ = Shell_NotifyIconW(NIM_SETVERSION, &data);
        }
        if let Some(old) = old {
            let _ = DestroyIcon(old);
        }
    }
}

unsafe extern "system" fn tray_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let (island, taskbar_created) = match with_tray(|t| (t.island, t.taskbar_created)) {
        Some(v) => v,
        None => return DefWindowProcW(hwnd, msg, wparam, lparam),
    };

    if msg == taskbar_created && taskbar_created != 0 {
        // O Explorer reiniciou: o ícone sumiu junto com a barra antiga.
        add_icon(hwnd);
        return LRESULT(0);
    }

    match msg {
        WM_TRAY_CALLBACK => {
            match (lparam.0 & 0xFFFF) as u32 {
                NIN_SELECT | NIN_KEYSELECT => {
                    let _ = PostMessageW(Some(island), WM_ISLAND_TOGGLE, WPARAM(0), LPARAM(0));
                }
                WM_CONTEXTMENU => {
                    // Na versão 4, wParam traz a posição (coordenadas de tela) do ícone.
                    let x = (wparam.0 & 0xFFFF) as i16 as i32;
                    let y = ((wparam.0 >> 16) & 0xFFFF) as i16 as i32;
                    show_menu(hwnd, island, x, y, false);
                }
                _ => {}
            }
            LRESULT(0)
        }

        WM_TRAY_MENU => {
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            show_menu(hwnd, island, pt.x, pt.y, true);
            LRESULT(0)
        }

        // Mudou o tema claro/escuro: troca a cor do ícone e o estilo do menu.
        WM_SETTINGCHANGE => {
            let area = PCWSTR(lparam.0 as *const u16);
            if !area.is_null() && area.to_string().is_ok_and(|s| s == "ImmersiveColorSet") {
                set_icon(hwnd, NIM_MODIFY);
                enable_dark_menus();
            }
            LRESULT(0)
        }

        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// Mostra o menu e executa o comando escolhido. `below` = abre para baixo do ponto (usado
/// no clique direito na ilha, que fica no topo da tela; na bandeja ele abre para cima).
fn show_menu(hwnd: HWND, island: HWND, x: i32, y: i32, below: bool) {
    let (label, palette) = with_tray(|t| (t.hotkey_label.clone(), t.palette_label.clone())).unwrap_or_default();
    let autostart = autostart_enabled();
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let open = match label {
            Some(keys) => format!("Abrir ilha\t{keys}"),
            None => "Abrir ilha".to_string(),
        };
        let _ = AppendMenuW(menu, MF_STRING, CMD_TOGGLE as usize, &HSTRING::from(open));
        let palette = match palette {
            Some(keys) => format!("Paleta de comandos\t{keys}"),
            None => "Paleta de comandos".to_string(),
        };
        let _ = AppendMenuW(menu, MF_STRING, CMD_PALETTE as usize, &HSTRING::from(palette));
        let _ = AppendMenuW(menu, MF_STRING, CMD_SETTINGS as usize, w!("Configurações…"));
        let check = if autostart { MF_CHECKED } else { MF_UNCHECKED };
        let _ = AppendMenuW(menu, MF_STRING | check, CMD_AUTOSTART as usize, w!("Iniciar com o Windows"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, CMD_QUIT as usize, w!("Sair"));
        let _ = SetMenuDefaultItem(menu, CMD_TOGGLE, 0);

        // Sem isto o menu não fecha ao clicar fora dele (comportamento documentado).
        let _ = SetForegroundWindow(hwnd);
        let horizontal = if GetSystemMetrics(SM_MENUDROPALIGNMENT) != 0 {
            TPM_RIGHTALIGN
        } else {
            TPM_LEFTALIGN
        };
        let vertical = if below { TPM_TOPALIGN } else { TPM_BOTTOMALIGN };
        let flags = TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON | horizontal | vertical;
        let command = TrackPopupMenuEx(menu, flags.0, x, y, hwnd, None).0 as u32;
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);

        match command {
            CMD_TOGGLE => {
                let _ = PostMessageW(Some(island), WM_ISLAND_TOGGLE, WPARAM(0), LPARAM(0));
            }
            CMD_SETTINGS => {
                let _ = PostMessageW(Some(island), WM_OPEN_SETTINGS, WPARAM(0), LPARAM(0));
            }
            CMD_PALETTE => {
                let _ = PostMessageW(Some(island), WM_OPEN_PALETTE, WPARAM(0), LPARAM(0));
            }
            CMD_AUTOSTART => set_autostart(!autostart),
            CMD_QUIT => PostQuitMessage(0),
            _ => {}
        }
    }
}

// --- Iniciar com o Windows (HKCU\...\Run) -------------------------------------------------

/// Comando gravado no registro: o caminho deste executável, entre aspas.
fn run_command() -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    Some(format!("\"{}\"", exe.display()))
}

/// Ligado = existe a entrada e ela aponta para este executável (se o .exe mudou de lugar,
/// aparece desmarcado e marcar de novo corrige o caminho).
pub fn autostart_enabled() -> bool {
    let Some(expected) = run_command() else { return false };
    unsafe {
        let mut size = 0u32;
        let found = RegGetValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE, RRF_RT_REG_SZ, None, None, Some(&mut size));
        if found != ERROR_SUCCESS || size == 0 {
            return false;
        }
        let mut buf = vec![0u16; (size as usize).div_ceil(2)];
        let read = RegGetValueW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            RUN_VALUE,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        );
        if read != ERROR_SUCCESS {
            return false;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..end]).eq_ignore_ascii_case(&expected)
    }
}

pub fn set_autostart(enable: bool) {
    unsafe {
        if enable {
            let Some(command) = run_command() else { return };
            let wide: Vec<u16> = command.encode_utf16().chain(std::iter::once(0)).collect();
            let _ = RegSetKeyValueW(
                HKEY_CURRENT_USER,
                RUN_KEY,
                RUN_VALUE,
                REG_SZ.0,
                Some(wide.as_ptr().cast()),
                (wide.len() * 2) as u32,
            );
        } else {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE);
        }
    }
}

// --- Aparência --------------------------------------------------------------------------

/// A barra de tarefas está no tema claro? (Então o ícone é escuro.)
fn taskbar_is_light() -> bool {
    let mut value = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    let read = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PERSONALIZE_KEY,
            w!("SystemUsesLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut value as *mut u32).cast()),
            Some(&mut size),
        )
    };
    read == ERROR_SUCCESS && value == 1
}

/// Menus de contexto escuros quando o Windows está no tema escuro. Usa duas funções não
/// documentadas do uxtheme (SetPreferredAppMode e FlushMenuThemes, por ordinal), as mesmas
/// que o próprio Explorer e muitos apps usam; se não existirem, o menu fica no tema claro.
fn enable_dark_menus() {
    unsafe {
        let Ok(uxtheme) = LoadLibraryW(w!("uxtheme.dll")) else { return };
        if let Some(set_preferred_app_mode) = GetProcAddress(uxtheme, PCSTR(135 as *const u8)) {
            let f: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(set_preferred_app_mode);
            f(1); // AllowDark: segue o tema do sistema.
        }
        if let Some(flush_menu_themes) = GetProcAddress(uxtheme, PCSTR(136 as *const u8)) {
            let f: unsafe extern "system" fn() = std::mem::transmute(flush_menu_themes);
            f();
        }
    }
}

fn in_rounded_rect(x: f32, y: f32, x0: f32, y0: f32, x1: f32, y1: f32, r: f32) -> bool {
    if x < x0 || x > x1 || y < y0 || y > y1 {
        return false;
    }
    let cx = x.clamp(x0 + r, x1 - r);
    let cy = y.clamp(y0 + r, y1 - r);
    (x - cx).powi(2) + (y - cy).powi(2) <= r * r
}

/// Desenha o ícone (uma tela com o notch no topo) com antialiasing (supersampling 4×4),
/// no tamanho de ícone pequeno do DPI atual.
pub fn create_icon(light_taskbar: bool) -> Result<HICON> {
    unsafe {
        let n = GetSystemMetricsForDpi(SM_CXSMICON, GetDpiForSystem()).max(16);
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: n,
                biHeight: -n, // de cima para baixo
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let color = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)?;
        let size = n as usize;
        let pixels = std::slice::from_raw_parts_mut(bits as *mut u32, size * size);

        let rgb: u32 = if light_taskbar { 0x1A1A1A } else { 0xFFFFFF };
        let f = n as f32;
        // Contorno de uma tela (retângulo arredondado) com o notch pendurado na borda de cima.
        let stroke = (f * 0.085).max(1.25);
        let (x0, y0, x1, y1, r) = (f * 0.06, f * 0.19, f * 0.94, f * 0.81, f * 0.16);
        let (nx0, nx1, ny1, nr) = (f * 0.29, f * 0.71, y0 + f * 0.24, f * 0.11);
        let inside = |x: f32, y: f32| {
            let outline = in_rounded_rect(x, y, x0, y0, x1, y1, r)
                && !in_rounded_rect(x, y, x0 + stroke, y0 + stroke, x1 - stroke, y1 - stroke, (r - stroke).max(0.0));
            // Retângulo estendido para cima e cortado na borda: só os cantos de baixo arredondam.
            let notch = y >= y0 && in_rounded_rect(x, y, nx0, y0 - nr, nx1, ny1, nr);
            outline || notch
        };
        for py in 0..size {
            for px in 0..size {
                let mut hits = 0u32;
                for sy in 0..4 {
                    for sx in 0..4 {
                        let x = px as f32 + (sx as f32 + 0.5) / 4.0;
                        let y = py as f32 + (sy as f32 + 0.5) / 4.0;
                        hits += inside(x, y) as u32;
                    }
                }
                let alpha = hits * 255 / 16;
                // Ícones usam alfa "reto" (cor não pré-multiplicada).
                pixels[py * size + px] = (alpha << 24) | rgb;
            }
        }

        // Máscara monocromática obrigatória (ignorada quando a cor tem canal alfa).
        let mask_bits = vec![0u8; size.div_ceil(16) * 2 * size];
        let mask = CreateBitmap(n, n, 1, 1, Some(mask_bits.as_ptr().cast()));
        let icon = CreateIconIndirect(&ICONINFO {
            fIcon: true.into(),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask,
            hbmColor: color,
        });
        let _ = DeleteObject(mask.into());
        let _ = DeleteObject(color.into());
        icon
    }
}
