//! Chamadas ao Windows: entrada, janela, monitores, DPAPI e data local.
use crate::session::Session;
use ra_core::proto::{Button, Input};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Mutex};
use windows::core::BOOL;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Security::Cryptography::*;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;

/// Marca posta na entrada que injetamos, para a nossa própria janela a ignorar.
const INJECTED: usize = 0x5241_4343;

// ---------- monitores ----------

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Monitor {
    pub handle: isize,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub primary: bool,
}

pub fn monitors() -> Vec<Monitor> {
    unsafe extern "system" fn each(m: HMONITOR, _: HDC, _: *mut RECT, out: LPARAM) -> BOOL {
        let mut i = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetMonitorInfoW(m, &mut i).as_bool() {
            let r = i.rcMonitor;
            (*(out.0 as *mut Vec<Monitor>)).push(Monitor {
                handle: m.0 as isize,
                x: r.left,
                y: r.top,
                w: r.right - r.left,
                h: r.bottom - r.top,
                primary: i.dwFlags & 1 != 0,
            });
        }
        true.into()
    }
    let mut v: Vec<Monitor> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(each), LPARAM(&mut v as *mut _ as isize));
    }
    v.sort_by_key(|m| (!m.primary, m.x, m.y));
    v
}

pub fn cursor_on(m: &Monitor) -> Option<(u16, u16)> {
    let mut p = POINT::default();
    unsafe { GetCursorPos(&mut p).ok()? };
    let (x, y) = (p.x - m.x, p.y - m.y);
    let norm = |v: i32, size: i32| (v as i64 * 65535 / (size - 1).max(1) as i64) as u16;
    (x >= 0 && y >= 0 && x < m.w && y < m.h).then(|| (norm(x, m.w), norm(y, m.h)))
}

// ---------- injeção de rato e teclado ----------

pub trait Injector: Send {
    fn inject(&mut self, input: Input, on: &Monitor);
}

/// Usa `SendInput`. O Windows bloqueia-o em janelas elevadas e no ecrã seguro;
/// esse limite é respeitado de propósito.
#[derive(Default)]
pub struct SystemInjector {
    keys: HashSet<(u8, u8, bool)>,
    buttons: HashSet<u8>,
}

fn mouse(dx: i32, dy: i32, data: i32, flags: MOUSE_EVENT_FLAGS) {
    send(INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT { dx, dy, mouseData: data as u32, dwFlags: flags, time: 0, dwExtraInfo: INJECTED },
        },
    })
}

fn key(vk: u8, scan: u8, ext: bool, down: bool) {
    let mut f = KEYBD_EVENT_FLAGS(0);
    if ext {
        f |= KEYEVENTF_EXTENDEDKEY;
    }
    if !down {
        f |= KEYEVENTF_KEYUP;
    }
    send(INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk as u16),
                wScan: scan as u16,
                dwFlags: f,
                time: 0,
                dwExtraInfo: INJECTED,
            },
        },
    })
}

fn send(i: INPUT) {
    unsafe { SendInput(&[i], size_of::<INPUT>() as i32) };
}

fn button(b: Button, down: bool) {
    let (flags, data) = match (b, down) {
        (Button::Left, true) => (MOUSEEVENTF_LEFTDOWN, 0),
        (Button::Left, false) => (MOUSEEVENTF_LEFTUP, 0),
        (Button::Right, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
        (Button::Right, false) => (MOUSEEVENTF_RIGHTUP, 0),
        (Button::Middle, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
        (Button::Middle, false) => (MOUSEEVENTF_MIDDLEUP, 0),
        (b, true) => (MOUSEEVENTF_XDOWN, if b == Button::X1 { 1 } else { 2 }),
        (b, false) => (MOUSEEVENTF_XUP, if b == Button::X1 { 1 } else { 2 }),
    };
    mouse(0, 0, data, flags);
}

const BUTTONS: [Button; 5] = [Button::Left, Button::Right, Button::Middle, Button::X1, Button::X2];

impl Injector for SystemInjector {
    fn inject(&mut self, input: Input, on: &Monitor) {
        match input {
            Input::Move { x, y } => {
                let (vx, vy, vw, vh) = unsafe {
                    (
                        GetSystemMetrics(SM_XVIRTUALSCREEN),
                        GetSystemMetrics(SM_YVIRTUALSCREEN),
                        GetSystemMetrics(SM_CXVIRTUALSCREEN),
                        GetSystemMetrics(SM_CYVIRTUALSCREEN),
                    )
                };
                let abs = |n: u16, start: i32, len: i32, vstart: i32, vlen: i32| {
                    let px = start as i64 + (n as i64 * (len - 1) as i64 + 32767) / 65535;
                    let d = (vlen - 1).max(1) as i64;
                    (((px - vstart as i64) * 65535 + d / 2) / d) as i32
                };
                mouse(
                    abs(x, on.x, on.w, vx, vw),
                    abs(y, on.y, on.h, vy, vh),
                    0,
                    MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                );
            }
            Input::Button { button: b, down } => {
                let known = if down { self.buttons.insert(b as u8) } else { self.buttons.remove(&(b as u8)) };
                if known {
                    button(b, down);
                }
            }
            Input::Wheel { dx, dy } => {
                if dy != 0 {
                    mouse(0, 0, dy as i32, MOUSEEVENTF_WHEEL);
                }
                if dx != 0 {
                    mouse(0, 0, dx as i32, MOUSEEVENTF_HWHEEL);
                }
            }
            Input::Key { vk, scan, ext, down } => {
                // 1..=6 são botões do rato; 0xE7 (PACKET) e 0xFF não são teclas.
                if vk < 7 || vk == 0xE7 || vk == 0xFF {
                    return;
                }
                if down {
                    self.keys.insert((vk, scan, ext));
                } else if !self.keys.remove(&(vk, scan, ext)) {
                    return;
                }
                key(vk, scan, ext, down);
            }
            Input::ReleaseAll => {
                for (vk, scan, ext) in self.keys.drain() {
                    key(vk, scan, ext, false);
                }
                for b in BUTTONS {
                    if self.buttons.remove(&(b as u8)) {
                        button(b, false);
                    }
                }
            }
        }
    }
}

// ---------- janela principal ----------

static WINDOW: AtomicIsize = AtomicIsize::new(0);
static CAPTURING: AtomicBool = AtomicBool::new(false);
static TARGET: Mutex<Option<Arc<Session>>> = Mutex::new(None);

fn window() -> HWND {
    HWND(WINDOW.load(Ordering::Relaxed) as *mut _)
}

/// Enquanto houver destino, as teclas recebidas por esta janela vão para a
/// sessão. Só vê teclas dirigidas à própria janela: não há hook global.
pub fn capture_keys(to: Option<&Arc<Session>>) {
    let on = to.is_some();
    if CAPTURING.swap(on, Ordering::Relaxed) == on {
        return;
    }
    let mut t = TARGET.lock().unwrap();
    if let Some(old) = t.take() {
        old.send_input(Input::ReleaseAll);
    }
    *t = to.cloned();
}

unsafe extern "system" fn subclass(h: HWND, msg: u32, w: WPARAM, l: LPARAM, _: usize, _: usize) -> LRESULT {
    let is_key = (WM_KEYFIRST..=WM_KEYLAST).contains(&msg);
    let is_button = (WM_LBUTTONDOWN..=WM_MOUSELAST).contains(&msg);
    // O técnico não pode usar o controlo remoto para carregar em «Aceitar» ou
    // dar a si próprio mais permissões na janela do utilizador remoto.
    if (is_key || is_button) && GetMessageExtraInfo().0 as usize == INJECTED {
        return LRESULT(0);
    }
    if CAPTURING.load(Ordering::Relaxed) {
        if msg == WM_KILLFOCUS {
            if let Some(s) = &*TARGET.lock().unwrap() {
                s.send_input(Input::ReleaseAll);
            }
        } else if is_key {
            let down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
            if down || msg == WM_KEYUP || msg == WM_SYSKEYUP {
                if let Some(s) = &*TARGET.lock().unwrap() {
                    s.send_input(Input::Key {
                        vk: w.0 as u8,
                        scan: (l.0 >> 16) as u8,
                        ext: (l.0 >> 24) & 1 != 0,
                        down,
                    });
                }
            }
            return LRESULT(0);
        }
    }
    DefSubclassProc(h, msg, w, l)
}

pub fn attach_window(hwnd: isize) {
    WINDOW.store(hwnd, Ordering::Relaxed);
    unsafe {
        let _ = SetWindowSubclass(window(), Some(subclass), 1, 0);
    }
}

/// Traz a janela para a frente quando chega um pedido.
pub fn show_window() {
    let h = window();
    if h.0.is_null() {
        return;
    }
    unsafe {
        let _ = ShowWindowAsync(h, if IsIconic(h).as_bool() { SW_RESTORE } else { SW_SHOW });
        let _ = SetForegroundWindow(h);
    }
}

/// O aviso de sessão ativa não pode ficar minimizado.
pub fn keep_window_visible() {
    let h = window();
    unsafe {
        if !h.0.is_null() && IsIconic(h).as_bool() {
            let _ = ShowWindowAsync(h, SW_SHOWNOACTIVATE);
        }
    }
}

// ---------- vários ----------

/// Protege (ou recupera) um segredo com a conta Windows atual.
pub fn dpapi(data: &[u8], protect: bool) -> Option<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
    let mut out = CRYPT_INTEGER_BLOB::default();
    unsafe {
        if protect {
            CryptProtectData(&input, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out).ok()?;
        } else {
            CryptUnprotectData(&input, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out).ok()?;
        }
        let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        LocalFree(Some(HLOCAL(out.pbData as *mut _)));
        Some(v)
    }
}

pub fn now() -> String {
    let t = unsafe { GetLocalTime() };
    format!("{:02}/{:02}/{} {:02}:{:02}", t.wDay, t.wMonth, t.wYear, t.wHour, t.wMinute)
}

pub fn os_name() -> String {
    #[repr(C)]
    struct Info {
        size: u32,
        major: u32,
        minor: u32,
        build: u32,
        platform: u32,
        text: [u16; 128],
    }
    #[link(name = "ntdll")]
    extern "system" {
        fn RtlGetVersion(i: *mut Info) -> i32;
    }
    unsafe {
        let mut i: Info = std::mem::zeroed();
        i.size = size_of::<Info>() as u32;
        RtlGetVersion(&mut i);
        format!("Windows {} (build {})", if i.build >= 22000 { 11 } else { i.major }, i.build)
    }
}

pub fn downloads() -> PathBuf {
    std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default().join("Downloads").join("Remote Access")
}
