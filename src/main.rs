// Em release não abre console; em debug mantemos o console para logs.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod compositor;
mod config;
mod ipc;
mod island;
mod palette;
mod plugins;
mod render;
mod scene;
mod settings;
mod textedit;
mod theme;
mod tooltip;
mod tray;
mod window;
mod winkey;

use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_SINGLETHREADED};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};

fn main() -> windows::core::Result<()> {
    // Hooks e scripts: `--send <plugin>` entrega a entrada padrão a um plugin e sai.
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--send") {
        ipc::run_send(args.get(i + 1).map(String::as_str).unwrap_or(""));
    }
    // `--quit` fecha a ilha que está rodando (instalador, atualizações) e nunca abre uma.
    if args.iter().any(|a| a == "--quit") {
        ipc::send_command("quit");
        return Ok(());
    }
    // Já existe uma ilha desta instância: só repassa o pedido (configurações, paleta...).
    let Some(_instance) = ipc::claim_instance(&ipc::command_from_args()) else {
        return Ok(());
    };
    config::Config::migrate_data_dir();

    unsafe {
        // Coordenadas em pixels reais, com reescala própria por monitor.
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)?;
        RoInitialize(RO_INIT_SINGLETHREADED)?;
        // Arrastar arquivos da paleta (OLE) precisa do OLE na thread de UI.
        if let Err(e) = windows::Win32::System::Ole::OleInitialize(None) {
            eprintln!("OLE indisponível (arrastar arquivos não funciona): {e:?}");
        }
    }
    palette::clear_drag_dir();

    // O Compositor exige um DispatcherQueue na thread de UI.
    let _dispatcher = compositor::create_dispatcher_queue()?;

    let result = window::run();
    palette::clear_drag_dir();
    result
}
