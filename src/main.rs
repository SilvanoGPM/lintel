// Em release não abre console; em debug mantemos o console para logs.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod compositor;
mod config;
mod island;
mod render;
mod settings;
mod tray;
mod widgets;
mod window;

use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_SINGLETHREADED};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};

fn main() -> windows::core::Result<()> {
    unsafe {
        // Coordenadas em pixels reais, com reescala própria por monitor.
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)?;
        RoInitialize(RO_INIT_SINGLETHREADED)?;
    }

    // O Compositor exige um DispatcherQueue na thread de UI.
    let _dispatcher = compositor::create_dispatcher_queue()?;

    window::run()
}
