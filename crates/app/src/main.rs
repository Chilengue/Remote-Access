#![windows_subsystem = "windows"]
mod ui;

use eframe::egui;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use remote_access::config::Store;
use remote_access::net::{Engine, Event, Options};
use remote_access::win;
use std::sync::{mpsc::channel, Arc, Mutex};

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Remote Access")
            .with_icon(icon())
            .with_inner_size(ui::HOME_SIZE)
            .with_min_inner_size([340.0, 200.0]),
        centered: true,
        // Só 2D: sem profundidade nem multiamostragem, para gastar menos memória.
        multisampling: 0,
        depth_buffer: 0,
        stencil_buffer: 0,
        ..Default::default()
    };
    eframe::run_native(
        "Remote Access",
        options,
        Box::new(|cc| {
            if let RawWindowHandle::Win32(h) = cc.window_handle()?.as_raw() {
                win::attach_window(h.hwnd.get());
            }
            ui::style(&cc.egui_ctx);
            let (tx, rx) = channel();
            let (tx, ctx) = (Mutex::new(tx), cc.egui_ctx.clone());
            let events = Arc::new(move |e| {
                // Feito aqui porque uma janela minimizada não redesenha.
                if matches!(e, Event::Incoming(_)) {
                    win::show_window();
                }
                let _ = tx.lock().unwrap().send(e);
                ctx.request_repaint();
            });
            let engine = Engine::start(Store::open(Store::default_dir())?, events, Options::default())?;
            Ok(Box::new(ui::App::new(engine, rx)))
        }),
    )
}

/// Dois ecrãs sobrepostos, desenhados em código para não carregar imagens.
fn icon() -> egui::IconData {
    const N: i32 = 64;
    let mut rgba = Vec::with_capacity((N * N * 4) as usize);
    for y in 0..N {
        for x in 0..N {
            let inside = |l: i32, t: i32, r: i32, b: i32| x >= l && x < r && y >= t && y < b;
            let c: [u8; 4] = if inside(26, 28, 58, 52) {
                if inside(30, 32, 54, 48) { [255, 255, 255, 255] } else { [13, 92, 99, 255] }
            } else if inside(22, 24, 62, 56) {
                [0; 4]
            } else if inside(6, 10, 44, 40) {
                if inside(10, 14, 40, 36) { [214, 232, 233, 255] } else { [27, 38, 49, 255] }
            } else {
                [0; 4]
            };
            rgba.extend(c);
        }
    }
    egui::IconData { rgba, width: N as u32, height: N as u32 }
}
