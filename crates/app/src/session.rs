//! Sessão estabelecida. As permissões são sempre verificadas no computador
//! remoto (`host`), seja o que for que o técnico envie.
use crate::capture::Capture;
use crate::encode::{decode, Encoder};
use crate::files;
use crate::net::BusyGuard;
use crate::win::{self, Injector, Monitor};
use ra_core::proto::*;
use ra_core::secure::{Reader, Secure, Writer};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::{Shutdown, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const CHUNK: usize = 48 * 1024;
const WINDOW: u64 = 768 * 1024;
const MAX_OFFERS: usize = 20;
pub const MAX_CHAT: usize = 4000;
/// Tem de caber no limite de mensagem do computador remoto.
const MAX_CLIPBOARD: usize = 100_000;

/// Imagem parcial já descodificada (RGBA).
pub struct Patch {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
    pub rgba: Vec<u8>,
}

pub enum SessionEvent {
    Frame { seq: u32, w: u16, h: u16, patches: Vec<Patch> },
    Cursor(Option<(u16, u16)>),
    Chat(String),
    /// Técnico: resposta a `list_dir`.
    Dir { req: u32, path: String, entries: Vec<DirEntry>, error: Option<String> },
    /// Computador remoto: o técnico pede estas permissões.
    Asked(Perms),
    /// Computador remoto: o técnico abriu esta pasta (vazio = início).
    Browsed(String),
    /// Permissões ou ficheiros mudaram: basta redesenhar.
    Changed,
    Ended(String),
}

pub type Sink = Arc<dyn Fn(SessionEvent) + Send + Sync>;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FileState {
    Offered,
    Active,
    Done,
    Cancelled,
    Failed,
}

#[derive(Clone, Debug)]
pub struct Transfer {
    pub name: String,
    pub size: u64,
    pub done: u64,
    pub outgoing: bool,
    pub state: FileState,
    pub path: PathBuf,
    pub started: Instant,
    pub speed: u64,
}

struct Slot {
    info: Transfer,
    file: Option<File>,
    acks: Option<Sender<u64>>,
    /// Pedido pelo explorador: termina se `browse` for retirado.
    browse: bool,
}

impl Slot {
    fn open(&self) -> bool {
        matches!(self.info.state, FileState::Offered | FileState::Active)
    }
    fn stop(&mut self, state: FileState) {
        self.info.state = state;
        self.acks = None;
        if self.file.take().is_some() {
            let _ = fs::remove_file(part(&self.info.path));
        }
    }
    fn progress(&mut self, done: u64) {
        self.info.done = done;
        self.info.speed = (done as f64 / self.info.started.elapsed().as_secs_f64().max(0.05)) as u64;
    }
}

fn part(p: &Path) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(".part");
    s.into()
}

#[derive(Clone, Copy, PartialEq)]
struct View {
    monitor: usize,
    quality: Quality,
    paused: bool,
}

pub struct Info {
    pub host: bool,
    pub peer_id: u32,
    pub peer_name: String,
    pub os: String,
    pub monitors: Vec<String>,
    pub code: String,
    /// Impressão digital da chave do outro computador.
    pub fingerprint: String,
    pub max_file: u64,
    pub save_dir: PathBuf,
}

pub struct Session {
    pub info: Info,
    pub started: Instant,
    pub rtt_ms: AtomicU32,
    out: Sender<Msg>,
    stream: TcpStream,
    perms: Mutex<Perms>,
    closed: AtomicBool,
    view: Mutex<View>,
    acks: Mutex<Vec<(u32, Instant)>>,
    acked: Condvar,
    files: Mutex<BTreeMap<u32, Slot>>,
    next_file: AtomicU32,
    /// Descargas pedidas pelo técnico: número -> pasta onde guardar.
    wanted: Mutex<HashMap<u32, PathBuf>>,
    next_req: AtomicU32,
    injector: Mutex<Box<dyn Injector>>,
    sink: Sink,
    busy: Mutex<Option<BusyGuard>>,
}

impl Session {
    pub fn start(
        secure: Secure,
        info: Info,
        perms: Perms,
        quality: Quality,
        injector: Box<dyn Injector>,
        busy: BusyGuard,
        sink: Sink,
    ) -> std::io::Result<Arc<Session>> {
        let Secure { mut reader, writer, .. } = secure;
        // O técnico recebe imagens; o computador remoto só recebe mensagens curtas.
        reader.limit = if info.host { 128 * 1024 } else { 64 << 20 };
        reader.set_timeout(Duration::from_secs(15))?;
        let (out, rx) = channel();
        let host = info.host;
        let s = Arc::new(Session {
            started: Instant::now(),
            rtt_ms: AtomicU32::new(0),
            out,
            stream: writer.stream().try_clone()?,
            perms: Mutex::new(perms),
            closed: AtomicBool::new(false),
            view: Mutex::new(View { monitor: 0, quality, paused: false }),
            acks: Mutex::default(),
            acked: Condvar::new(),
            files: Mutex::default(),
            // Cada lado usa a sua paridade, para os números nunca colidirem.
            next_file: AtomicU32::new(host as u32),
            wanted: Mutex::default(),
            next_req: AtomicU32::new(1),
            injector: Mutex::new(injector),
            sink,
            busy: Mutex::new(Some(busy)),
            info,
        });
        let (a, b) = (s.clone(), s.clone());
        thread::spawn(move || a.write_loop(writer, rx));
        thread::spawn(move || b.read_loop(reader));
        if host {
            let c = s.clone();
            thread::spawn(move || c.capture_loop());
        }
        let d = s.clone();
        thread::spawn(move || d.clipboard_loop());
        Ok(s)
    }

    pub fn perms(&self) -> Perms {
        *self.perms.lock().unwrap()
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Relaxed)
    }

    fn send(&self, m: Msg) {
        if !self.is_closed() {
            let _ = self.out.send(m);
        }
    }

    /// Só o computador remoto altera permissões, com efeito imediato.
    pub fn set_perms(&self, p: Perms) {
        if !self.info.host {
            return;
        }
        {
            let mut cur = self.perms.lock().unwrap();
            *cur = p;
            if !(p.control && p.view) {
                self.release_input();
            }
        }
        self.cancel_files_for(p);
        self.send(Msg::Perms(p));
    }

    pub fn send_input(&self, i: Input) {
        if !self.info.host && self.perms().control {
            self.send(Msg::Input(i));
        }
    }

    pub fn set_monitor(&self, m: usize) {
        self.send(Msg::Monitor(m as u8));
    }
    pub fn set_quality(&self, q: Quality) {
        self.send(Msg::Quality(q));
    }
    pub fn set_paused(&self, p: bool) {
        self.send(Msg::Pause(p));
    }
    pub fn ack_frame(&self, seq: u32) {
        self.send(Msg::FrameAck(seq));
    }
    pub fn chat(&self, text: &str) {
        if self.perms().chat {
            self.send(Msg::Chat(clean_text(text, MAX_CHAT)));
        }
    }

    /// Envia o texto copiado depois de a sessão começar, nunca o que já lá estava.
    fn clipboard_loop(&self) {
        while !self.is_closed() {
            let on = self.perms().clipboard;
            let text = self.injector.lock().unwrap().copied(self.info.host);
            if let Some(t) = text.filter(|t| on && !t.is_empty() && t.len() <= MAX_CLIPBOARD) {
                self.send(Msg::Clipboard(t));
            }
            thread::sleep(Duration::from_millis(300));
        }
    }

    fn release_input(&self) {
        self.injector.lock().unwrap().inject(Input::ReleaseAll, &NO_MONITOR);
    }

    /// Termina já deste lado; o aviso ao outro lado segue se a rede deixar.
    pub fn end(&self, reason: &str) {
        if self.closed.swap(true, Relaxed) {
            return;
        }
        let _ = self.out.send(Msg::Bye);
        if self.info.host {
            // Esperar por uma injeção em curso antes de soltar tudo.
            let _p = self.perms.lock().unwrap();
            self.release_input();
        }
        self.acked.notify_all();
        self.cancel_files();
        self.busy.lock().unwrap().take();
        (self.sink)(SessionEvent::Ended(reason.to_string()));
    }

    fn write_loop(&self, mut w: Writer, rx: Receiver<Msg>) {
        let mut ping = Instant::now();
        let stamp = || Msg::Ping(self.started.elapsed().as_millis() as u64);
        loop {
            let m = match rx.recv_timeout(Duration::from_secs(1)) {
                Ok(m) => m,
                Err(RecvTimeoutError::Timeout) => stamp(),
                Err(_) => break,
            };
            let bye = m == Msg::Bye;
            let mut r = w.send(&m);
            if r.is_ok() && !bye && ping.elapsed() > Duration::from_secs(2) {
                ping = Instant::now();
                r = w.send(&stamp());
            }
            if r.is_err() {
                self.end("A ligação foi perdida.");
                break;
            }
            if bye {
                break;
            }
        }
        // Fecha primeiro só a escrita, para o «Bye» chegar ao outro lado.
        let _ = self.stream.shutdown(Shutdown::Write);
        thread::sleep(Duration::from_millis(300));
        w.close();
    }

    fn read_loop(self: &Arc<Self>, mut r: Reader) {
        let reason = loop {
            let m = r.recv_msg();
            if self.is_closed() {
                return;
            }
            match m {
                Ok(Msg::Bye) => break "O outro computador terminou a sessão.",
                Ok(m) => {
                    if !self.handle(m) {
                        break "O outro computador enviou dados inválidos.";
                    }
                }
                Err(_) => break "A ligação foi perdida.",
            }
        };
        self.end(reason);
    }

    /// Devolve `false` se a mensagem violar o protocolo.
    fn handle(self: &Arc<Self>, m: Msg) -> bool {
        let host = self.info.host;
        match m {
            Msg::Ping(t) => self.send(Msg::Pong(t)),
            Msg::Pong(t) => {
                let now = self.started.elapsed().as_millis() as u64;
                self.rtt_ms.store(now.saturating_sub(t).min(60_000) as u32, Relaxed);
            }

            // Só o computador remoto as aceita.
            Msg::Input(i) if host => {
                let monitor = self.view.lock().unwrap().monitor;
                if let Some(m) = win::monitors().get(monitor) {
                    // O cadeado garante que nada é injetado depois de revogar.
                    let p = self.perms.lock().unwrap();
                    if p.control && p.view && !self.is_closed() {
                        self.injector.lock().unwrap().inject(i, m);
                    }
                }
            }
            Msg::Monitor(n) if host => {
                if (n as usize) < self.info.monitors.len() {
                    self.view.lock().unwrap().monitor = n as usize;
                }
            }
            Msg::Quality(q) if host => self.view.lock().unwrap().quality = q,
            Msg::Pause(p) if host => self.view.lock().unwrap().paused = p,
            Msg::FrameAck(n) if host => {
                let mut a = self.acks.lock().unwrap();
                if a.len() < 16 {
                    a.push((n, Instant::now()));
                }
                self.acked.notify_all();
            }

            // Só o técnico as aceita.
            Msg::Perms(p) if !host => {
                *self.perms.lock().unwrap() = p;
                self.cancel_files_for(p);
                (self.sink)(SessionEvent::Changed);
            }
            Msg::Frame { seq, w, h, rects } if !host => {
                if w == 0 || h == 0 || w > 16384 || h > 16384 {
                    return false;
                }
                let mut patches = Vec::with_capacity(rects.len());
                for r in &rects {
                    let Some(rgba) = decode(r, w, h) else { return false };
                    patches.push(Patch { x: r.x, y: r.y, w: r.w, h: r.h, rgba });
                }
                (self.sink)(SessionEvent::Frame { seq, w, h, patches });
            }
            Msg::Cursor(c) if !host => (self.sink)(SessionEvent::Cursor(c)),
            Msg::Dir { req, path, entries, error } if !host => {
                let top = path.is_empty();
                let entries = entries
                    .into_iter()
                    .take(files::MAX_ENTRIES)
                    .map(|e| DirEntry { name: clean_text(&e.name, 1000), label: clean_text(&e.label, 60), ..e })
                    // Dentro de uma pasta, só nomes simples.
                    .filter(|e| !e.name.is_empty() && (top || !e.name.contains(['\\', '/', ':'])))
                    .collect();
                let error = error.map(|e| clean_text(&e, 200));
                (self.sink)(SessionEvent::Dir { req, path, entries, error });
            }

            Msg::ListDir { req, path } if host => {
                let p = self.perms();
                if !(p.files && p.browse) {
                    let error = Some("Não autorizado.".to_string());
                    self.send(Msg::Dir { req, path, entries: Vec::new(), error });
                } else {
                    (self.sink)(SessionEvent::Browsed(path.clone()));
                    // Uma unidade de rede lenta não pode atrasar o rato.
                    let me = self.clone();
                    thread::spawn(move || {
                        let (entries, error) = match files::list(&path) {
                            Ok(v) => (v, None),
                            Err(e) => (Vec::new(), Some(e)),
                        };
                        if me.perms().browse {
                            me.send(Msg::Dir { req, path, entries, error });
                        }
                    });
                }
            }
            Msg::Ask(p) if host => {
                if p != Perms::default() {
                    (self.sink)(SessionEvent::Asked(p));
                }
            }

            Msg::Chat(t) => {
                if self.perms().chat {
                    (self.sink)(SessionEvent::Chat(clean_text(&t, MAX_CHAT)));
                }
            }
            Msg::Clipboard(t) => {
                // Com o cadeado das permissões: nada entra depois de revogar.
                let p = self.perms.lock().unwrap();
                if p.clipboard && t.len() <= MAX_CLIPBOARD && !self.is_closed() {
                    self.injector.lock().unwrap().paste(&t);
                }
            }
            Msg::FileOffer { .. }
            | Msg::FileAccept(_)
            | Msg::FileCancel(_)
            | Msg::FileChunk { .. }
            | Msg::FileAck { .. } => self.handle_file(m),
            Msg::FilePut { .. } | Msg::FileGet { .. } if host => self.handle_file(m),
            _ => return false,
        }
        true
    }

    // ---------- ficheiros ----------

    pub fn transfers(&self) -> Vec<(u32, Transfer)> {
        self.files.lock().unwrap().iter().map(|(k, v)| (*k, v.info.clone())).collect()
    }

    /// Oferece um ficheiro: o outro lado decide se o aceita.
    pub fn offer_file(&self, path: &Path) -> Result<(), String> {
        self.offer(path, None)
    }

    /// Técnico: põe um ficheiro numa pasta do computador remoto (precisa de `browse`).
    pub fn upload(&self, path: &Path, remote_dir: &str) -> Result<(), String> {
        if self.info.host || !self.perms().browse {
            return Err("Não está autorizado a explorar os ficheiros do outro computador.".into());
        }
        self.offer(path, Some(remote_dir.to_string()))
    }

    fn offer(&self, path: &Path, dir: Option<String>) -> Result<(), String> {
        if !self.perms().files {
            return Err("A transferência de ficheiros não foi autorizada.".into());
        }
        let meta = fs::metadata(path).map_err(|_| "Não foi possível abrir o ficheiro.")?;
        if !meta.is_file() {
            return Err("Só é possível enviar ficheiros, não pastas.".into());
        }
        if meta.len() > self.info.max_file {
            return Err("O ficheiro ultrapassa o tamanho máximo definido.".into());
        }
        let name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
        let id = self.next_file.fetch_add(2, Relaxed);
        let mut slot = new_slot(name.clone(), meta.len(), true, path.to_path_buf());
        slot.browse = dir.is_some();
        self.files.lock().unwrap().insert(id, slot);
        let size = meta.len();
        self.send(match dir {
            Some(dir) => Msg::FilePut { id, name, size, dir },
            None => Msg::FileOffer { id, name, size },
        });
        Ok(())
    }

    /// Técnico: pede um ficheiro do computador remoto, para guardar em `to`.
    pub fn download(&self, remote: &str, to: &Path) -> Result<(), String> {
        let p = self.perms();
        if self.info.host || !(p.files && p.browse) {
            return Err("Não está autorizado a explorar os ficheiros do outro computador.".into());
        }
        if !to.is_dir() {
            return Err("A pasta de destino não existe.".into());
        }
        let id = self.next_file.fetch_add(2, Relaxed);
        self.wanted.lock().unwrap().insert(id, to.to_path_buf());
        self.send(Msg::FileGet { id, path: remote.to_string() });
        Ok(())
    }

    /// Técnico: pede o conteúdo de uma pasta remota; a resposta chega em `SessionEvent::Dir`.
    pub fn list_dir(&self, path: &str) -> u32 {
        let req = self.next_req.fetch_add(1, Relaxed);
        self.send(Msg::ListDir { req, path: path.to_string() });
        req
    }

    /// Técnico: pede mais permissões ao computador remoto.
    pub fn ask(&self, p: Perms) {
        if !self.info.host {
            self.send(Msg::Ask(p));
        }
    }

    /// Aceita receber: só agora é criado algum ficheiro em disco.
    pub fn accept_file(&self, id: u32) -> Result<(), String> {
        let mut files = self.files.lock().unwrap();
        let Some(s) = files.get_mut(&id).filter(|s| !s.info.outgoing && s.info.state == FileState::Offered) else {
            return Ok(());
        };
        self.receive_into(id, s, &self.info.save_dir.clone())
    }

    fn receive_into(&self, id: u32, s: &mut Slot, dir: &Path) -> Result<(), String> {
        let created = fs::create_dir_all(dir).ok().and_then(|_| {
            let path = free_path(dir, &s.info.name);
            let f = File::options().write(true).create_new(true).open(part(&path)).ok()?;
            Some((path, f))
        });
        let Some((path, f)) = created else {
            s.stop(FileState::Failed);
            self.send(Msg::FileCancel(id));
            return Err("Não foi possível criar o ficheiro na pasta escolhida.".into());
        };
        s.info.path = path;
        s.info.state = FileState::Active;
        s.info.started = Instant::now();
        s.file = Some(f);
        self.send(Msg::FileAccept(id));
        if s.info.size == 0 {
            finish_file(s);
        }
        Ok(())
    }

    pub fn cancel_file(&self, id: u32) {
        if let Some(s) = self.files.lock().unwrap().get_mut(&id).filter(|s| s.open()) {
            s.stop(FileState::Cancelled);
            self.send(Msg::FileCancel(id));
        }
    }

    fn cancel_files(&self) {
        self.cancel_where(|_| true);
    }

    /// Sem `files` pára tudo; sem `browse` pára o que veio do explorador.
    fn cancel_files_for(&self, p: Perms) {
        if !p.files {
            self.cancel_files();
        } else if !p.browse {
            self.wanted.lock().unwrap().clear();
            self.cancel_where(|s| s.browse);
        }
    }

    fn cancel_where(&self, f: impl Fn(&Slot) -> bool) {
        for (id, s) in self.files.lock().unwrap().iter_mut().filter(|(_, s)| s.open() && f(s)) {
            s.stop(FileState::Cancelled);
            self.send(Msg::FileCancel(*id));
        }
    }

    fn handle_file(self: &Arc<Self>, m: Msg) {
        let p = self.perms();
        let allowed = p.files;
        let mut files = self.files.lock().unwrap();
        let pending = files.values().filter(|s| s.open()).count();
        match m {
            Msg::FilePut { id, name, size, dir } => {
                // Com `browse` o técnico já pode pôr ficheiros: aceita-se sem perguntar,
                // sem nunca substituir nada, e fica à vista na lista do painel.
                let theirs = id % 2 != self.info.host as u32;
                let dir = files::plain_path(&dir).filter(|d| d.is_dir()).map(Path::to_path_buf);
                let ok = allowed && p.browse && theirs && !files.contains_key(&id) && pending < MAX_OFFERS;
                match dir.filter(|_| ok && size <= self.info.max_file) {
                    Some(dir) => {
                        let mut slot = new_slot(safe_file_name(&name), size, false, PathBuf::new());
                        slot.browse = true;
                        let s = files.entry(id).or_insert(slot);
                        let _ = self.receive_into(id, s, &dir);
                    }
                    None => self.send(Msg::FileCancel(id)),
                }
            }
            Msg::FileGet { id, path } => {
                let theirs = id % 2 != self.info.host as u32;
                let ok = allowed && p.browse && theirs && !files.contains_key(&id) && pending < MAX_OFFERS;
                let file = files::plain_path(&path).filter(|_| ok).and_then(|f| Some((f, fs::metadata(f).ok()?)));
                match file.filter(|(_, m)| m.is_file()) {
                    Some((f, m)) => {
                        let name = f.file_name().unwrap_or_default().to_string_lossy().to_string();
                        let mut slot = new_slot(name.clone(), m.len(), true, f.to_path_buf());
                        slot.browse = true;
                        files.insert(id, slot);
                        self.send(Msg::FileOffer { id, name, size: m.len() });
                    }
                    None => self.send(Msg::FileCancel(id)),
                }
            }
            Msg::FileOffer { id, name, size } => {
                let theirs = id % 2 != self.info.host as u32;
                let asked = self.wanted.lock().unwrap().remove(&id);
                // Uma descarga pedida tem o número deste lado; uma oferta, o do outro.
                let ours_ok = asked.is_some() && p.browse;
                let ok = allowed
                    && ((theirs && asked.is_none()) || ours_ok)
                    && !files.contains_key(&id)
                    && pending < MAX_OFFERS
                    && size <= self.info.max_file;
                if ok {
                    let mut slot = new_slot(safe_file_name(&name), size, false, PathBuf::new());
                    slot.browse = asked.is_some();
                    let s = files.entry(id).or_insert(slot);
                    if let Some(dir) = asked {
                        let _ = self.receive_into(id, s, &dir);
                    }
                } else {
                    self.send(Msg::FileCancel(id));
                }
            }
            Msg::FileAccept(id) => {
                let Some(s) = files.get_mut(&id).filter(|s| s.info.outgoing && s.info.state == FileState::Offered)
                else {
                    return;
                };
                s.info.started = Instant::now();
                if s.info.size == 0 {
                    s.info.state = FileState::Done;
                } else {
                    let (tx, rx) = channel();
                    s.acks = Some(tx);
                    s.info.state = FileState::Active;
                    let (me, path, size) = (self.clone(), s.info.path.clone(), s.info.size);
                    thread::spawn(move || {
                        if me.send_file(id, &path, size, rx).is_none() {
                            if let Some(s) = me.files.lock().unwrap().get_mut(&id).filter(|s| s.open()) {
                                s.stop(FileState::Failed);
                                me.send(Msg::FileCancel(id));
                            }
                            (me.sink)(SessionEvent::Changed);
                        }
                    });
                }
            }
            Msg::FileCancel(id) => {
                self.wanted.lock().unwrap().remove(&id);
                if let Some(s) = files.get_mut(&id).filter(|s| s.open()) {
                    s.stop(FileState::Cancelled);
                }
            }
            Msg::FileAck { id, received } => {
                let Some(s) = files.get_mut(&id).filter(|s| s.info.outgoing && s.open()) else { return };
                if received > s.info.size {
                    return;
                }
                s.progress(received);
                if let Some(a) = &s.acks {
                    let _ = a.send(received);
                }
                if received == s.info.size {
                    s.info.state = FileState::Done;
                }
            }
            Msg::FileChunk { id, data } => {
                let Some(s) = files.get_mut(&id).filter(|s| !s.info.outgoing && s.info.state == FileState::Active)
                else {
                    return;
                };
                let done = s.info.done + data.len() as u64;
                let ok = allowed
                    && !data.is_empty()
                    && done <= s.info.size
                    && s.file.as_mut().is_some_and(|f| f.write_all(&data).is_ok());
                if ok {
                    s.progress(done);
                    if done == s.info.size {
                        finish_file(s);
                    }
                } else {
                    s.stop(FileState::Failed);
                }
                if s.info.state == FileState::Failed {
                    self.send(Msg::FileCancel(id));
                } else {
                    self.send(Msg::FileAck { id, received: done });
                }
            }
            _ => {}
        }
        drop(files);
        (self.sink)(SessionEvent::Changed);
    }

    /// Janela limitada para o ficheiro não atrasar a imagem nem o rato.
    fn send_file(&self, id: u32, path: &Path, size: u64, acks: Receiver<u64>) -> Option<()> {
        let mut f = File::open(path).ok()?.take(size);
        let (mut sent, mut acked) = (0u64, 0u64);
        let mut buf = vec![0; CHUNK];
        while acked < size {
            if sent < size && sent - acked < WINDOW {
                let n = f.read(&mut buf).ok()?;
                if n == 0 {
                    return None; // o ficheiro encolheu
                }
                self.send(Msg::FileChunk { id, data: buf[..n].to_vec() });
                sent += n as u64;
                while let Ok(a) = acks.try_recv() {
                    acked = a;
                }
            } else {
                acked = acks.recv_timeout(Duration::from_secs(30)).ok()?;
            }
        }
        Some(())
    }

    // ---------- captura (computador remoto) ----------

    fn capture_loop(&self) {
        let mut enc = Encoder::default();
        let mut cap: Option<(usize, Vec<Monitor>, Capture)> = None;
        let mut flight: VecDeque<(u32, Instant)> = VecDeque::new();
        let (mut seq, mut level) = (0u32, 1usize);
        let mut cursor = None;
        let mut last_half = None;
        let mut last_frame = Instant::now();
        let mut last_level = Instant::now();
        let mut check = Instant::now();
        let mut mons = win::monitors();
        while !self.is_closed() {
            {
                let mut a = self.acks.lock().unwrap();
                if a.is_empty() && flight.len() >= 2 {
                    a = self.acked.wait_timeout(a, Duration::from_millis(30)).unwrap().0;
                }
                for (n, at) in a.drain(..) {
                    while flight.front().is_some_and(|f| f.0 <= n) {
                        let (_, sent) = flight.pop_front().unwrap();
                        let lag = at.saturating_duration_since(sent).as_millis() as u32;
                        let rtt = self.rtt_ms.load(Relaxed);
                        // Adapta à rede: desce depressa, sobe devagar.
                        if lag > rtt + 220 && last_level.elapsed() > Duration::from_millis(400) {
                            level = (level + 1).min(4);
                            last_level = Instant::now();
                        } else if lag < rtt + 80 && last_level.elapsed() > Duration::from_millis(1500) {
                            level = level.saturating_sub(1);
                            last_level = Instant::now();
                        }
                    }
                }
            }
            if check.elapsed() > Duration::from_secs(1) {
                check = Instant::now();
                mons = win::monitors();
                win::keep_window_visible();
            }
            let view = *self.view.lock().unwrap();
            if view.paused || !self.perms().view {
                enc.reset();
                cap = None;
                thread::sleep(Duration::from_millis(60));
                continue;
            }
            let Some(m) = mons.get(view.monitor).or(mons.first()).copied() else {
                thread::sleep(Duration::from_millis(200));
                continue;
            };
            if !cap.as_ref().is_some_and(|c| c.0 == view.monitor && c.1 == mons) {
                cap = None; // liberta o DXGI antes de o voltar a abrir
                cap = cap.or_else(|| Some((view.monitor, mons.clone(), Capture::new(m))));
                enc.reset();
            }
            let now = win::cursor_on(&m);
            if cursor != Some(now) {
                cursor = Some(now);
                self.send(Msg::Cursor(now));
            }
            if flight.len() >= 2 {
                continue;
            }
            let pace = Duration::from_millis(if view.quality == Quality::Fast { 25 } else { 33 });
            thread::sleep(pace.saturating_sub(last_frame.elapsed()));

            let c = &mut cap.as_mut().unwrap().2;
            let fresh = c.grab(Duration::from_millis(50));
            let (q, half) = match view.quality {
                Quality::Best => ([90, 85, 75, 60, 45][level], false),
                Quality::Balanced => ([80, 70, 55, 42, 32][level], false),
                Quality::Fast => ([65, 55, 42, 32, 25][level], true),
            };
            // Ao mudar de escala é preciso reenviar mesmo com o ecrã parado.
            let rescale = last_half != Some(half) || enc.w == 0;
            let mut rects = Vec::new();
            if (fresh || rescale) && !c.buf.is_empty() {
                last_half = Some(half);
                rects = enc.encode(&c.buf, c.w, c.h, half, q);
            }
            if !rects.is_empty() {
                last_frame = Instant::now();
            } else if enc.has_soft()
                && view.quality != Quality::Fast
                && flight.is_empty()
                && last_frame.elapsed() > Duration::from_millis(400)
            {
                rects = enc.refine();
            }
            // Confirmar de novo: a autorização pode ter sido retirada entretanto.
            let p = self.perms.lock().unwrap();
            if p.view && !rects.is_empty() {
                seq = seq.wrapping_add(1);
                flight.push_back((seq, Instant::now()));
                self.send(Msg::Frame { seq, w: enc.w as u16, h: enc.h as u16, rects });
            }
        }
    }
}

const NO_MONITOR: Monitor = Monitor { handle: 0, x: 0, y: 0, w: 1, h: 1, primary: false };

fn new_slot(name: String, size: u64, outgoing: bool, path: PathBuf) -> Slot {
    let state = FileState::Offered;
    let info = Transfer { name, size, done: 0, outgoing, state, path, started: Instant::now(), speed: 0 };
    Slot { info, file: None, acks: None, browse: false }
}

fn free_path(dir: &Path, name: &str) -> PathBuf {
    let p = Path::new(name);
    let stem = p.file_stem().unwrap_or_default().to_string_lossy().to_string();
    let ext = p.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    (1..)
        .map(|n| dir.join(if n == 1 { name.to_string() } else { format!("{stem} ({n}){ext}") }))
        .find(|p| !p.exists() && !part(p).exists())
        .unwrap()
}

/// Dá o nome final e marca o ficheiro como vindo da Internet, para o Windows
/// avisar antes de o abrir. A aplicação nunca o abre nem executa.
fn finish_file(s: &mut Slot) {
    drop(s.file.take());
    let (tmp, to) = (part(&s.info.path), &s.info.path);
    if to.exists() || fs::rename(&tmp, to).is_err() {
        let _ = fs::remove_file(&tmp);
        s.info.state = FileState::Failed;
        return;
    }
    let mut mark = to.as_os_str().to_owned();
    mark.push(":Zone.Identifier");
    let _ = fs::write(mark, "[ZoneTransfer]\r\nZoneId=3\r\n");
    s.info.state = FileState::Done;
}
