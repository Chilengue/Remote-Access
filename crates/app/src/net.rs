//! Descoberta, pedidos de ligação e registo no servidor de ID.
use crate::config::{Config, Entry, Store, Trust};
use crate::session::{Info, Session, SessionEvent};
use crate::win::{self, Injector, SystemInjector};
use ra_core::proto::*;
use ra_core::secure::{fingerprint, id_from_key, key_digest, Identity, Secure, PEER, SERVER};
use ra_core::{parse_id, DISCOVERY_PORT, PEER_PORT, SERVER_PORT};
use std::io;
use std::net::*;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, AtomicUsize, Ordering::*};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const CONSENT_TIME: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Online {
    /// Sem servidor configurado.
    LanOnly,
    Connecting,
    Yes,
    Denied,
    /// A chave do servidor não é a que ficou memorizada.
    Untrusted,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Phase {
    Searching,
    Negotiating,
    Waiting { code: String },
}

/// Pedido à espera da decisão da pessoa que está neste computador.
pub struct Request {
    pub id: u32,
    pub name: String,
    pub want: Perms,
    pub code: String,
    /// Já houve uma sessão aceite com esta mesma chave.
    pub known: bool,
    pub fingerprint: String,
    pub since: Instant,
    reply: Mutex<Option<Sender<Option<Perms>>>>,
}

impl Request {
    /// `None` recusa.
    pub fn answer(&self, p: Option<Perms>) {
        if let Some(tx) = self.reply.lock().unwrap().take() {
            let _ = tx.send(p);
        }
    }
    pub fn seconds_left(&self) -> u64 {
        CONSENT_TIME.saturating_sub(self.since.elapsed()).as_secs()
    }
}

pub enum Event {
    Online(Online),
    Incoming(Arc<Request>),
    IncomingGone,
    Phase(Phase),
    Failed(String),
    Started(Arc<Session>),
    Session(SessionEvent),
}

pub type Events = Arc<dyn Fn(Event) + Send + Sync>;

/// Garante uma única sessão ou pedido de cada vez.
pub struct BusyGuard(Arc<AtomicBool>);
impl BusyGuard {
    fn take(b: &Arc<AtomicBool>) -> Option<BusyGuard> {
        (!b.swap(true, SeqCst)).then(|| BusyGuard(b.clone()))
    }
}
impl Drop for BusyGuard {
    fn drop(&mut self) {
        self.0.store(false, SeqCst);
    }
}

/// O que os testes precisam de trocar.
pub struct Options {
    pub port: u16,
    pub save_dir: PathBuf,
    pub injector: fn() -> Box<dyn Injector>,
}

impl Default for Options {
    fn default() -> Self {
        Options { port: PEER_PORT, save_dir: win::downloads(), injector: || Box::new(SystemInjector::default()) }
    }
}

pub struct Engine {
    pub me: Identity,
    pub store: Store,
    pub port: AtomicU16,
    cfg: Mutex<Config>,
    events: Events,
    options: Options,
    busy: Arc<AtomicBool>,
    refused: Mutex<Vec<Instant>>,
    handshakes: AtomicUsize,
    /// Muda sempre que se altera o servidor.
    server_gen: AtomicU32,
    /// Cada tentativa tem um número; cancelar invalida-o.
    attempt: AtomicU32,
    dialing: Mutex<Option<TcpStream>>,
    /// Chave nova de um servidor conhecido, à espera de decisão.
    server_key: Mutex<Option<Vec<u8>>>,
}

const SERVER_CHANGED: &str =
    "A identidade do servidor mudou. Por segurança, a ligação foi interrompida. Veja o menu Segurança.";

fn err(s: &str) -> io::Error {
    io::Error::other(s)
}

fn refusal(r: Refusal) -> &'static str {
    match r {
        Refusal::Declined => "O pedido foi recusado.",
        Refusal::Busy => "O computador remoto está ocupado com outra sessão.",
        Refusal::Timeout => "Ninguém respondeu ao pedido no computador remoto.",
        Refusal::TooMany => "Demasiados pedidos recusados. Tente novamente dentro de alguns minutos.",
        Refusal::Version => "As versões da aplicação são incompatíveis. Atualize os dois computadores.",
    }
}

fn resolve(addr: &str, port: u16) -> io::Result<SocketAddr> {
    let has_port = addr.rsplit_once(':').is_some_and(|(_, p)| p.parse::<u16>().is_ok());
    let mut found = if has_port { addr.to_socket_addrs()? } else { (addr, port).to_socket_addrs()? };
    found.find(|a| a.is_ipv4()).ok_or_else(|| err("Endereço não encontrado."))
}

/// Há dados por ler? Falha se o outro lado fechou. Não bloqueia: no Windows,
/// fechar o socket noutra thread não interrompe uma leitura já em curso.
fn readable(s: &TcpStream) -> io::Result<bool> {
    s.set_nonblocking(true)?;
    let r = s.peek(&mut [0]);
    s.set_nonblocking(false)?;
    match r {
        Ok(0) => Err(io::ErrorKind::UnexpectedEof.into()),
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(false),
        Err(e) => Err(e),
    }
}

impl Engine {
    pub fn start(store: Store, events: Events, options: Options) -> io::Result<Arc<Engine>> {
        let l = TcpListener::bind(("0.0.0.0", options.port)).or_else(|_| TcpListener::bind("0.0.0.0:0"))?;
        let e = Arc::new(Engine {
            me: store.identity()?,
            cfg: Mutex::new(store.config()),
            store,
            port: AtomicU16::new(l.local_addr()?.port()),
            events,
            options,
            busy: Arc::default(),
            refused: Mutex::default(),
            handshakes: AtomicUsize::new(0),
            server_gen: AtomicU32::new(0),
            attempt: AtomicU32::new(0),
            dialing: Mutex::new(None),
            server_key: Mutex::new(None),
        });
        let (a, b, c) = (e.clone(), e.clone(), e.clone());
        thread::spawn(move || {
            for s in l.incoming() {
                match s {
                    Ok(s) => a.accept(s),
                    Err(_) => thread::sleep(Duration::from_millis(100)),
                }
            }
        });
        thread::spawn(move || b.answer_discovery());
        thread::spawn(move || c.server_loop());
        Ok(e)
    }

    pub fn id(&self) -> u32 {
        self.me.id()
    }

    pub fn config(&self) -> Config {
        self.cfg.lock().unwrap().clone()
    }

    pub fn set_config(&self, c: Config) -> io::Result<()> {
        self.store.save_config(&c)?;
        let server = c.server.clone();
        let old = std::mem::replace(&mut *self.cfg.lock().unwrap(), c);
        if old.server != server {
            self.server_gen.fetch_add(1, SeqCst);
        }
        Ok(())
    }

    /// Chave nova apresentada por um servidor já conhecido.
    pub fn changed_server(&self) -> Option<String> {
        self.server_key.lock().unwrap().as_ref().map(|k| fingerprint(&key_digest(k)))
    }

    /// Só por decisão explícita da pessoa, depois de comparar a impressão digital.
    pub fn trust_changed_server(&self) -> io::Result<()> {
        if let Some(k) = self.server_key.lock().unwrap().take() {
            self.store.remember_server(&self.config().server, &k)?;
            self.store.log("nova chave do servidor aceite", &k, &self.config().server);
            self.server_gen.fetch_add(1, SeqCst);
        }
        Ok(())
    }

    // ---------- descoberta na rede local ----------

    fn answer_discovery(&self) {
        // Uma segunda cópia no mesmo computador fica sem descoberta.
        let Ok(u) = UdpSocket::bind(("0.0.0.0", DISCOVERY_PORT)) else { return };
        let ask = [&b"RA1?"[..], &self.id().to_be_bytes()].concat();
        let port = self.port.load(SeqCst).to_be_bytes();
        let reply = [&b"RA1!"[..], &self.id().to_be_bytes(), &port].concat();
        let mut b = [0; 64];
        loop {
            match u.recv_from(&mut b) {
                // Só responde a quem já conhece o ID exato.
                Ok((n, from)) if b[..n] == ask[..] => {
                    let _ = u.send_to(&reply, from);
                }
                Ok(_) => {}
                Err(_) => thread::sleep(Duration::from_millis(20)),
            }
        }
    }

    fn find_on_lan(&self, id: u32, attempt: u32) -> Option<SocketAddr> {
        // Um socket por placa de rede: o broadcast sai por todas.
        let host = std::env::var("COMPUTERNAME").unwrap_or_default();
        let mut ips: Vec<IpAddr> =
            (host.as_str(), 0).to_socket_addrs().map(|a| a.map(|a| a.ip()).collect()).unwrap_or_default();
        ips.retain(|i| i.is_ipv4());
        ips.push(Ipv4Addr::UNSPECIFIED.into());
        let open = |ip: IpAddr| -> io::Result<UdpSocket> {
            let u = UdpSocket::bind((ip, 0))?;
            u.set_broadcast(true)?;
            u.set_nonblocking(true)?;
            Ok(u)
        };
        let socks: Vec<UdpSocket> = ips.into_iter().filter_map(|ip| open(ip).ok()).collect();
        let ask = [&b"RA1?"[..], &id.to_be_bytes()].concat();
        let want = [&b"RA1!"[..], &id.to_be_bytes()].concat();
        for _ in 0..3 {
            for u in &socks {
                let _ = u.send_to(&ask, (Ipv4Addr::BROADCAST, DISCOVERY_PORT));
            }
            let until = Instant::now() + Duration::from_millis(400);
            while Instant::now() < until && self.attempt.load(SeqCst) == attempt {
                for u in &socks {
                    let mut b = [0; 64];
                    if let Ok((10, from)) = u.recv_from(&mut b) {
                        if b[..8] == want[..] {
                            return Some(SocketAddr::new(from.ip(), u16::from_be_bytes([b[8], b[9]])));
                        }
                    }
                }
                thread::sleep(Duration::from_millis(5));
            }
        }
        None
    }

    // ---------- servidor de ID / relay ----------

    fn server_loop(self: Arc<Self>) {
        let mut wait = 2;
        loop {
            let gen = self.server_gen.load(SeqCst);
            let same = || self.server_gen.load(SeqCst) == gen;
            let server = self.config().server;
            if server.is_empty() {
                (self.events)(Event::Online(Online::LanOnly));
                while same() {
                    thread::sleep(Duration::from_millis(300));
                }
                continue;
            }
            *self.server_key.lock().unwrap() = None;
            (self.events)(Event::Online(Online::Connecting));
            let began = Instant::now();
            let _ = self.stay_registered(&server, gen);
            if self.server_key.lock().unwrap().is_some() {
                (self.events)(Event::Online(Online::Untrusted));
                while same() {
                    thread::sleep(Duration::from_millis(300));
                }
                continue;
            }
            if began.elapsed() > Duration::from_secs(60) {
                wait = 2;
            }
            if same() {
                (self.events)(Event::Online(Online::Connecting));
            }
            let until = Instant::now() + Duration::from_secs(wait);
            while Instant::now() < until && same() {
                thread::sleep(Duration::from_millis(200));
            }
            wait = if same() { (wait * 2).min(60) } else { 2 };
        }
    }

    fn dial_server(&self, server: &str) -> io::Result<Secure> {
        let s = TcpStream::connect_timeout(&resolve(server, SERVER_PORT)?, Duration::from_secs(8))?;
        let c = Secure::handshake(s, &self.me, true, SERVER)?;
        match self.store.check_server(server, &c.remote_key) {
            Trust::Known => {}
            Trust::New => self.store.remember_server(server, &c.remote_key)?,
            Trust::Changed => {
                self.store.log("chave do servidor mudou", &c.remote_key, server);
                *self.server_key.lock().unwrap() = Some(c.remote_key);
                return Err(err(SERVER_CHANGED));
            }
        }
        Ok(c)
    }

    fn stay_registered(self: &Arc<Self>, server: &str, gen: u32) -> io::Result<()> {
        let mut c = self.dial_server(server)?;
        c.writer.send(&Srv::Register)?;
        if c.reader.recv::<Srv>()? != Srv::Registered {
            (self.events)(Event::Online(Online::Denied));
            thread::sleep(Duration::from_secs(30));
            return Ok(());
        }
        (self.events)(Event::Online(Online::Yes));
        let Secure { mut reader, mut writer, .. } = c;
        reader.set_timeout(Duration::from_secs(50))?;
        let alive = Arc::new(AtomicBool::new(true));
        let (me, up) = (self.clone(), alive.clone());
        thread::spawn(move || {
            let mut last = Instant::now();
            while up.load(SeqCst) && me.server_gen.load(SeqCst) == gen {
                thread::sleep(Duration::from_millis(300));
                if last.elapsed() > Duration::from_secs(20) {
                    last = Instant::now();
                    if writer.send(&Srv::Ping).is_err() {
                        break;
                    }
                }
            }
            writer.close();
        });
        let r = loop {
            match reader.recv::<Srv>() {
                Ok(Srv::Incoming { token }) => {
                    let (me, server) = (self.clone(), server.to_string());
                    thread::spawn(move || {
                        if let Ok(s) = me.attach(&server, token) {
                            me.accept(s);
                        }
                    });
                }
                Ok(_) => {}
                Err(e) => break Err(e),
            }
        };
        alive.store(false, SeqCst);
        r
    }

    fn attach(&self, server: &str, token: [u8; 16]) -> io::Result<TcpStream> {
        let mut c = self.dial_server(server)?;
        c.writer.send(&Srv::Attach { token })?;
        match c.reader.recv()? {
            Srv::Ready => Ok(c.into_stream()),
            _ => Err(err("relay")),
        }
    }

    // ---------- receber pedidos ----------

    fn accept(self: &Arc<Self>, s: TcpStream) {
        if self.handshakes.fetch_add(1, SeqCst) >= 8 {
            self.handshakes.fetch_sub(1, SeqCst);
            return;
        }
        let me = self.clone();
        thread::spawn(move || {
            let r = me.prepare(s);
            me.handshakes.fetch_sub(1, SeqCst);
            if let Ok((c, code, name, want)) = r {
                if me.ask_user(c, code, name, want).is_err() {
                    (me.events)(Event::IncomingGone);
                }
            }
        });
    }

    fn prepare(&self, s: TcpStream) -> io::Result<(Secure, String, String, Perms)> {
        let mut c = Secure::handshake(s, &self.me, false, PEER)?;
        let code = c.verification_code(false)?;
        match c.reader.recv_msg()? {
            Msg::Hello { version, name, want } if version == VERSION => Ok((c, code, clean_text(&name, 40), want)),
            Msg::Hello { .. } => {
                c.writer.send(&Msg::Refuse(Refusal::Version))?;
                Err(err("versão"))
            }
            _ => Err(err("protocolo")),
        }
    }

    fn too_many_refusals(&self) -> bool {
        let mut r = self.refused.lock().unwrap();
        r.retain(|t| t.elapsed() < Duration::from_secs(300));
        r.len() >= 5
    }

    fn ask_user(self: &Arc<Self>, mut c: Secure, code: String, name: String, want: Perms) -> io::Result<()> {
        let key = c.remote_key.clone();
        if !self.config().accept_requests {
            self.store.log("pedido recusado: pedidos desligados", &key, &name);
            return c.writer.send(&Msg::Refuse(Refusal::Declined));
        }
        let Some(busy) = BusyGuard::take(&self.busy) else {
            self.store.log("pedido recusado: ocupado", &key, &name);
            let _ = c.writer.send(&Msg::Refuse(Refusal::Busy));
            return Ok(());
        };
        if self.too_many_refusals() {
            self.store.log("pedido bloqueado: demasiadas recusas", &key, &name);
            return c.writer.send(&Msg::Refuse(Refusal::TooMany));
        }
        // Duas chaves com o mesmo ID só acontecem se alguém a tiver fabricado.
        let trust = self.store.check_peer(id_from_key(&key), &key);
        if trust == Trust::Changed {
            self.store.log("pedido bloqueado: chave diferente da conhecida", &key, &name);
            return c.writer.send(&Msg::Refuse(Refusal::Declined));
        }
        let (tx, rx) = channel();
        let req = Arc::new(Request {
            id: id_from_key(&key),
            name: name.clone(),
            want,
            code: code.clone(),
            known: trust == Trust::Known,
            fingerprint: fingerprint(&key_digest(&key)),
            since: Instant::now(),
            reply: Mutex::new(Some(tx)),
        });
        self.store.log("pedido recebido", &key, &name);
        (self.events)(Event::Incoming(req.clone()));
        let mut ping = Instant::now();
        let answer = loop {
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(a) => break a.filter(|p| p.view).ok_or(Refusal::Declined),
                Err(RecvTimeoutError::Disconnected) => break Err(Refusal::Declined),
                Err(_) if req.since.elapsed() > CONSENT_TIME => break Err(Refusal::Timeout),
                Err(_) => {}
            }
            // O técnico não envia nada enquanto espera: se há dados ou fim, desistiu.
            let gone = !matches!(readable(c.writer.stream()), Ok(false));
            let dead = ping.elapsed() > Duration::from_secs(3) && {
                ping = Instant::now();
                c.writer.send(&Msg::Ping(0)).is_err()
            };
            if gone || dead {
                self.refused.lock().unwrap().push(Instant::now());
                self.store.log("pedido cancelado pelo técnico", &key, &name);
                (self.events)(Event::IncomingGone);
                return Ok(());
            }
        };
        let perms = match answer {
            Ok(p) => p.and(want),
            Err(why) => {
                self.refused.lock().unwrap().push(Instant::now());
                let what = if why == Refusal::Timeout { "pedido sem resposta" } else { "pedido recusado" };
                self.store.log(what, &key, &name);
                (self.events)(Event::IncomingGone);
                return c.writer.send(&Msg::Refuse(why));
            }
        };
        self.refused.lock().unwrap().clear();
        let monitors: Vec<String> =
            win::monitors().iter().enumerate().map(|(i, m)| format!("Ecrã {} ({}×{})", i + 1, m.w, m.h)).collect();
        let (me, os) = (self.config().name, win::os_name());
        c.writer.send(&Msg::Accept { perms, name: me, os, monitors: monitors.clone() })?;
        self.store.log("sessão aceite", &key, &format!("{name} {perms:?}"));
        self.begin(c, true, (name, String::new(), monitors, code), perms, busy)
    }

    fn begin(
        self: &Arc<Self>,
        c: Secure,
        host: bool,
        (peer_name, os, monitors, code): (String, String, Vec<String>, String),
        perms: Perms,
        busy: BusyGuard,
    ) -> io::Result<()> {
        let cfg = self.config();
        let key = c.remote_key.clone();
        let info = Info {
            host,
            peer_id: id_from_key(&key),
            peer_name: peer_name.clone(),
            os,
            monitors,
            code,
            fingerprint: fingerprint(&key_digest(&key)),
            max_file: cfg.max_file_mb.saturating_mul(1 << 20),
            save_dir: self.options.save_dir.clone(),
        };
        self.store.remember_peer(info.peer_id, &key)?;
        let (me, began) = (self.clone(), Instant::now());
        // Os eventos da sessão só seguem depois de a interface saber que começou.
        let gate = Arc::new(Mutex::new(()));
        let wait = gate.clone();
        let hold = gate.lock().unwrap();
        let sink = Arc::new(move |e: SessionEvent| {
            drop(wait.lock());
            if let SessionEvent::Ended(reason) = &e {
                me.store.add_history(Entry {
                    when: win::now(),
                    seconds: began.elapsed().as_secs(),
                    peer: id_from_key(&key),
                    name: peer_name.clone(),
                    hosted: host,
                    result: reason.clone(),
                });
                me.store.log("sessão terminada", &key, reason);
            }
            (me.events)(Event::Session(e));
        });
        let s = Session::start(c, info, perms, cfg.quality, (self.options.injector)(), busy, sink)?;
        if !host {
            s.set_quality(cfg.quality);
        }
        (self.events)(Event::Started(s));
        drop(hold);
        Ok(())
    }

    // ---------- fazer pedidos ----------

    pub fn cancel(&self) {
        self.attempt.fetch_add(1, SeqCst);
        if let Some(s) = self.dialing.lock().unwrap().take() {
            let _ = s.shutdown(Shutdown::Both);
        }
    }

    /// `target` é um ID ou um endereço `ip[:porta]` / nome do computador.
    pub fn connect(self: &Arc<Self>, target: &str) {
        self.cancel();
        let attempt = self.attempt.load(SeqCst);
        let (me, target) = (self.clone(), target.trim().to_string());
        thread::spawn(move || {
            if let Err(e) = me.dial(&target, attempt) {
                if me.attempt.load(SeqCst) == attempt {
                    let text = if e.kind() == io::ErrorKind::Other {
                        e.to_string()
                    } else {
                        "A ligação falhou. Verifique a rede e tente novamente.".into()
                    };
                    (me.events)(Event::Failed(text));
                }
            }
        });
    }

    fn phase(&self, attempt: u32, p: Phase) -> io::Result<()> {
        if self.attempt.load(SeqCst) != attempt {
            return Err(err("cancelado"));
        }
        (self.events)(Event::Phase(p));
        Ok(())
    }

    /// Guarda o TCP em curso para `cancel` o poder fechar.
    fn track(&self, attempt: u32, s: &TcpStream) -> io::Result<()> {
        let mut d = self.dialing.lock().unwrap();
        if self.attempt.load(SeqCst) != attempt {
            return Err(err("cancelado"));
        }
        *d = Some(s.try_clone()?);
        Ok(())
    }

    fn reach(&self, target: &str, id: Option<u32>, attempt: u32) -> io::Result<TcpStream> {
        let Some(id) = id else {
            let a = resolve(target, PEER_PORT)
                .map_err(|_| err("Introduza um ID de 9 dígitos ou um endereço válido."))?;
            return TcpStream::connect_timeout(&a, Duration::from_secs(6))
                .map_err(|_| err("O computador não respondeu nesse endereço."));
        };
        // Primeiro ligação direta na rede local; só depois o relay.
        if let Some(a) = self.find_on_lan(id, attempt) {
            if let Ok(s) = TcpStream::connect_timeout(&a, Duration::from_secs(3)) {
                return Ok(s);
            }
        }
        let server = self.config().server;
        if server.is_empty() {
            return Err(err(
                "ID não encontrado na rede local. Para ligar pela Internet, indique um servidor nas Definições.",
            ));
        }
        let mut c = self.dial_server(&server).map_err(|e| {
            let changed = e.to_string() == SERVER_CHANGED;
            err(if changed { SERVER_CHANGED } else { "O servidor de ligação não está disponível." })
        })?;
        self.track(attempt, c.writer.stream())?;
        c.writer.send(&Srv::Connect { id })?;
        c.reader.set_timeout(Duration::from_secs(20))?;
        match c.reader.recv()? {
            Srv::Ready => Ok(c.into_stream()),
            _ => Err(err("O computador com esse ID não está disponível.")),
        }
    }

    fn dial(self: &Arc<Self>, target: &str, attempt: u32) -> io::Result<()> {
        let id = parse_id(target);
        if id == Some(self.id()) {
            return Err(err("Esse é o ID deste computador."));
        }
        // Uma tentativa acabada de cancelar pode demorar uns segundos a largar a vez.
        let until = Instant::now() + Duration::from_secs(7);
        let busy = loop {
            if let Some(b) = BusyGuard::take(&self.busy) {
                break b;
            }
            if Instant::now() > until || self.attempt.load(SeqCst) != attempt {
                return Err(err("Já existe um pedido ou uma sessão em curso."));
            }
            thread::sleep(Duration::from_millis(20));
        };
        self.phase(attempt, Phase::Searching)?;
        let s = self.reach(target, id, attempt)?;
        self.track(attempt, &s)?;
        self.phase(attempt, Phase::Negotiating)?;
        let mut c = Secure::handshake(s, &self.me, true, PEER)?;
        // O ID deriva da chave: um servidor ou uma máquina na rede não o pode fingir.
        if id.is_some_and(|id| id != id_from_key(&c.remote_key)) {
            self.store.log("identidade não corresponde ao ID", &c.remote_key, target);
            return Err(err("A identidade do computador remoto não corresponde ao ID. Ligação interrompida."));
        }
        if self.store.check_peer(id_from_key(&c.remote_key), &c.remote_key) == Trust::Changed {
            self.store.log("chave diferente da conhecida", &c.remote_key, target);
            return Err(err("A chave deste computador não é a que já conhecia. Ligação interrompida por segurança."));
        }
        let code = c.verification_code(true)?;
        c.writer.send(&Msg::Hello { version: VERSION, name: self.config().name, want: Perms::ALL })?;
        self.phase(attempt, Phase::Waiting { code: code.clone() })?;
        c.reader.set_timeout(Duration::from_secs(15))?;
        let mut heard = Instant::now();
        loop {
            while !readable(c.writer.stream())? {
                if self.attempt.load(SeqCst) != attempt {
                    return Err(err("cancelado"));
                }
                if heard.elapsed() > Duration::from_secs(15) {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                thread::sleep(Duration::from_millis(30));
            }
            heard = Instant::now();
            match c.reader.recv_msg()? {
                Msg::Ping(_) => {}
                Msg::Refuse(r) => return Err(err(refusal(r))),
                Msg::Accept { perms, name, os, monitors } => {
                    self.dialing.lock().unwrap().take();
                    self.phase(attempt, Phase::Negotiating)?;
                    let monitors = monitors.iter().take(16).map(|m| clean_text(m, 40)).collect();
                    let who = (clean_text(&name, 40), clean_text(&os, 60), monitors, code);
                    return self.begin(c, false, who, perms, busy);
                }
                _ => return Err(err("O computador remoto enviou uma resposta inválida.")),
            }
        }
    }
}
