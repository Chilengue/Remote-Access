//! Chamadas ao Windows: entrada, janela, monitores, DPAPI e data local.
use crate::session::Session;
use ra_core::proto::{Button, Input};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Mutex};
use windows::core::{w, BOOL};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Security::Cryptography::*;
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};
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
    /// Texto copiado desde a última chamada.
    fn copied(&mut self, _host: bool) -> Option<String> {
        None
    }
    fn paste(&mut self, _text: &str) {}
}

/// Usa `SendInput`. O Windows bloqueia-o em janelas elevadas e no ecrã seguro;
/// esse limite é respeitado de propósito.
#[derive(Default)]
pub struct SystemInjector {
    keys: HashSet<(u8, u8, bool)>,
    buttons: HashSet<u8>,
    clip: Option<u32>,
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
    fn copied(&mut self, host: bool) -> Option<String> {
        let now = unsafe { GetClipboardSequenceNumber() };
        let old = *self.clip.get_or_insert(now);
        // Do lado de quem ajuda, só conta com esta janela à frente: o que copiar
        // noutros programas e não quiser usar aqui não sai do computador.
        if old == now || (!host && unsafe { GetForegroundWindow() } != window()) {
            return None;
        }
        self.clip = Some(now);
        read_clipboard()
    }

    fn paste(&mut self, text: &str) {
        write_clipboard(text);
        self.clip = Some(unsafe { GetClipboardSequenceNumber() });
    }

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

// ---------- área de transferência ----------

const CF_UNICODETEXT: u32 = 13;

/// Outro programa pode tê-la aberta por instantes.
fn with_clipboard<T>(f: impl FnOnce() -> Option<T>) -> Option<T> {
    for _ in 0..10 {
        if unsafe { OpenClipboard(Some(window())) }.is_ok() {
            let r = f();
            let _ = unsafe { CloseClipboard() };
            return r;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    None
}

fn read_clipboard() -> Option<String> {
    with_clipboard(|| unsafe {
        // Os gestores de palavras-passe marcam assim o que não deve ser partilhado.
        let secret = RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing"));
        if IsClipboardFormatAvailable(secret).is_ok() {
            return None;
        }
        let h = HGLOBAL(GetClipboardData(CF_UNICODETEXT).ok()?.0);
        let p = GlobalLock(h) as *const u16;
        if p.is_null() {
            return None;
        }
        let max = GlobalSize(h) / 2;
        let s = std::slice::from_raw_parts(p, max);
        let t = String::from_utf16_lossy(&s[..s.iter().position(|c| *c == 0).unwrap_or(max)]);
        let _ = GlobalUnlock(h);
        Some(t)
    })
}

fn write_clipboard(text: &str) {
    let data: Vec<u16> = text.encode_utf16().filter(|c| *c != 0).chain([0]).collect();
    with_clipboard(|| unsafe {
        EmptyClipboard().ok()?;
        let h = GlobalAlloc(GMEM_MOVEABLE, data.len() * 2).ok()?;
        let p = GlobalLock(h) as *mut u16;
        if !p.is_null() {
            std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
            let _ = GlobalUnlock(h);
        }
        // Se correr bem, a memória passa a ser do Windows.
        if p.is_null() || SetClipboardData(CF_UNICODETEXT, Some(HANDLE(h.0))).is_err() {
            let _ = GlobalFree(Some(h));
        }
        Some(())
    });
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
        // Barra de título da cor da janela. O Windows 10 ignora.
        for (what, c) in [(DWMWA_CAPTION_COLOR, COLORREF(0x001D_1816)), (DWMWA_TEXT_COLOR, COLORREF(0x00AF_A39D))] {
            let _ = DwmSetWindowAttribute(window(), what, &c as *const _ as _, size_of::<COLORREF>() as u32);
        }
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

/// Data local de um instante em segundos desde 1970 (vazio se não for válido).
pub fn local_date(secs: u64) -> String {
    use windows::Win32::Storage::FileSystem::FileTimeToLocalFileTime;
    use windows::Win32::System::Time::FileTimeToSystemTime;
    if secs == 0 {
        return String::new();
    }
    let t = (secs + 11_644_473_600) * 10_000_000;
    let utc = FILETIME { dwLowDateTime: t as u32, dwHighDateTime: (t >> 32) as u32 };
    let (mut local, mut st) = (FILETIME::default(), Default::default());
    unsafe {
        if FileTimeToLocalFileTime(&utc, &mut local).is_err() || FileTimeToSystemTime(&local, &mut st).is_err() {
            return String::new();
        }
    }
    let st: windows::Win32::Foundation::SYSTEMTIME = st;
    format!("{:02}/{:02}/{} {:02}:{:02}", st.wDay, st.wMonth, st.wYear, st.wHour, st.wMinute)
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

/// Pastas habituais do utilizador (já com o OneDrive, se for o caso), com o nome a mostrar.
pub fn places() -> Vec<(PathBuf, &'static str)> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::*;
    let list = [
        (FOLDERID_Desktop, "Ambiente de trabalho"),
        (FOLDERID_Documents, "Documentos"),
        (FOLDERID_Downloads, "Transferências"),
        (FOLDERID_Pictures, "Imagens"),
    ];
    list.iter()
        .filter_map(|(id, name)| unsafe {
            let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
            let path = p.to_string().ok().map(PathBuf::from);
            CoTaskMemFree(Some(p.0 as *const _));
            Some((path?, *name))
        })
        .collect()
}

/// Unidades com letra, com o nome a mostrar.
pub fn drives() -> Vec<(PathBuf, String)> {
    use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| {
            let root = format!("{}:\\", (b'A' + i) as char);
            let wide: Vec<u16> = root.encode_utf16().chain([0]).collect();
            let kind = match unsafe { GetDriveTypeW(windows::core::PCWSTR(wide.as_ptr())) } {
                2 => "Disco amovível",
                4 => "Unidade de rede",
                5 => "Unidade ótica",
                _ => "Disco local",
            };
            let label = format!("{kind} ({}:)", (b'A' + i) as char);
            (PathBuf::from(root), label)
        })
        .collect()
}

pub fn downloads() -> PathBuf {
    std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default().join("Downloads").join("Remote Access")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Mexe mesmo no rato, carrega numa tecla sem efeito (F24) e repõe
    /// tudo. Correr à parte: `cargo test real_ -- --ignored`.
    #[test]
    #[ignore = "usa o rato e o teclado verdadeiros"]
    fn real_mouse_and_keyboard() {
        let mut i = SystemInjector::default();
        let m = monitors().into_iter().find(|m| m.primary).unwrap();
        let mut was = POINT::default();
        unsafe { GetCursorPos(&mut was).unwrap() };
        i.inject(Input::Move { x: 32768, y: 32768 }, &m);
        std::thread::sleep(std::time::Duration::from_millis(30));
        let at = cursor_on(&m);
        unsafe { SetCursorPos(was.x, was.y).unwrap() };
        let (x, y) = at.expect("o rato tem de estar no monitor principal");
        assert!(x.abs_diff(32768) < 200 && y.abs_diff(32768) < 200, "{x} {y}");

        let f24 = |down| Input::Key { vk: 0x87, scan: 0x76, ext: false, down };
        let held = || unsafe { GetAsyncKeyState(0x87) } < 0;
        i.inject(f24(true), &m);
        std::thread::sleep(std::time::Duration::from_millis(30));
        let down = held();
        i.inject(Input::ReleaseAll, &m);
        std::thread::sleep(std::time::Duration::from_millis(30));
        assert!(down && !held());
    }

    /// Só corre com a área de transferência vazia, para não estragar o que lá esteja.
    #[test]
    #[ignore = "usa a área de transferência verdadeira"]
    fn real_clipboard() {
        if unsafe { CountClipboardFormats() } > 0 {
            panic!("esvazie primeiro a área de transferência");
        }
        let mut i = SystemInjector::default();
        i.paste("Olá, José\r\n2.ª linha €");
        let got = read_clipboard();
        assert_eq!(i.copied(true), None, "o que colámos não volta para trás");
        with_clipboard(|| unsafe { EmptyClipboard().ok() });
        assert_eq!(got.as_deref(), Some("Olá, José\r\n2.ª linha €"));
    }
}
