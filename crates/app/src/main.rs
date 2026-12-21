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
            .with_min_inner_size(ui::HOME_MIN),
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

/// Um ecrã aceso, desenhado em código para não carregar imagens.
fn icon() -> egui::IconData {
    const N: usize = 64;
    // Distância à borda de um retângulo de cantos redondos (negativa por dentro).
    let edge = |x: f32, y: f32, cx: f32, cy: f32, w: f32, h: f32, r: f32| {
        let (dx, dy) = ((x - cx).abs() - w / 2.0 + r, (y - cy).abs() - h / 2.0 + r);
        dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - r
    };
    let mut rgba = Vec::with_capacity(N * N * 4);
    for n in 0..N * N {
        let (x, y) = ((n % N) as f32 + 0.5, (n / N) as f32 + 0.5);
        let frame = edge(x, y, 32.0, 27.0, 60.0, 42.0, 9.0);
        let foot = edge(x, y, 32.0, 56.0, 28.0, 5.0, 2.5).min(edge(x, y, 32.0, 51.0, 9.0, 10.0, 0.0));
        let k = ((x + y) / 96.0).min(1.0);
        let lit = [64.0 + 190.0 * k * k, 78.0 + 30.0 * k, 226.0 - 90.0 * k];
        let c = if frame < -3.5 { lit } else if frame < 0.5 { [22.0, 22.0, 25.0] } else { [140.0, 141.0, 150.0] };
        let alpha = (0.5 - frame.min(foot)).clamp(0.0, 1.0) * 255.0;
        rgba.extend([c[0] as u8, c[1] as u8, c[2] as u8, alpha as u8]);
    }
    egui::IconData { rgba, width: N as u32, height: N as u32 }
}
