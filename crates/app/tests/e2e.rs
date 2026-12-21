//! Duas (ou mais) aplicações reais, sem interface, a falar por TCP local.
use ra_core::proto::*;
use ra_core::secure::{Identity, Secure, PEER};
use remote_access::config::Store;
use remote_access::net::*;
use remote_access::session::*;
use remote_access::win::{Injector, Monitor};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

static INJECTED: Mutex<Vec<Input>> = Mutex::new(Vec::new());

/// Regista em vez de mexer no rato de quem corre os testes.
struct Recorder;

/// (texto a «copiar» no técnico, textos recebidos), em vez da área de transferência real.
static COPY: Mutex<Option<String>> = Mutex::new(None);
static PASTED: Mutex<Vec<String>> = Mutex::new(Vec::new());

impl Injector for Recorder {
    fn copied(&mut self, host: bool) -> Option<String> {
        if host { None } else { COPY.lock().unwrap().take() }
    }
    fn paste(&mut self, t: &str) {
        PASTED.lock().unwrap().push(t.into());
    }
    fn inject(&mut self, i: Input, _: &Monitor) {
        INJECTED.lock().unwrap().push(i);
    }
}

struct Node {
    e: Arc<Engine>,
    rx: Receiver<Event>,
    dir: PathBuf,
}

const VIEW: Perms = Perms { view: true, control: false, files: false, chat: false, clipboard: false, browse: false };

fn node(server: &str) -> Node {
    // Ocupa a porta de descoberta para que o relay seja mesmo usado.
    static NO_LAN: OnceLock<Option<UdpSocket>> = OnceLock::new();
    NO_LAN.get_or_init(|| UdpSocket::bind("0.0.0.0:47110").ok());
    static N: AtomicU32 = AtomicU32::new(0);
    let dir = std::env::temp_dir().join(format!(
        "ra-test-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ));
    let store = Store::open(dir.clone()).unwrap();
    let mut c = store.config();
    c.server = server.into();
    store.save_config(&c).unwrap();
    let (tx, rx) = channel();
    let tx = Mutex::new(tx);
    let events = Arc::new(move |e| {
        let _ = tx.lock().unwrap().send(e);
    });
    let options = Options { port: 0, save_dir: dir.join("recebidos"), injector: || Box::new(Recorder) };
    Node { e: Engine::start(store, events, options).unwrap(), rx, dir }
}

impl Node {
    fn addr(&self) -> String {
        format!("127.0.0.1:{}", self.e.port.load(Ordering::SeqCst))
    }
    fn wait<T>(&self, what: &str, mut f: impl FnMut(Event) -> Option<T>) -> T {
        let until = Instant::now() + Duration::from_secs(20);
        loop {
            let left = until.saturating_duration_since(Instant::now());
            let e = self.rx.recv_timeout(left).unwrap_or_else(|_| panic!("sem evento: {what}"));
            if let Some(t) = f(e) {
                return t;
            }
        }
    }
    fn incoming(&self) -> Arc<Request> {
        self.wait("pedido", |e| if let Event::Incoming(r) = e { Some(r) } else { None })
    }
    fn started(&self) -> Arc<Session> {
        self.wait("sessão", |e| match e {
            Event::Started(s) => Some(s),
            Event::Failed(m) => panic!("{m}"),
            _ => None,
        })
    }
    fn failed(&self) -> String {
        self.wait("falha", |e| if let Event::Failed(m) = e { Some(m) } else { None })
    }
    fn ended(&self) -> String {
        self.wait("fim", |e| if let Event::Session(SessionEvent::Ended(m)) = e { Some(m) } else { None })
    }
    fn code(&self) -> String {
        self.wait("código", |e| if let Event::Phase(Phase::Waiting { code }) = e { Some(code) } else { None })
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn until(what: &str, mut f: impl FnMut() -> bool) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed() < Duration::from_secs(20), "tempo esgotado: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn join(host: &Node, tech: &Node, target: &str, p: Perms) -> (Arc<Session>, Arc<Session>) {
    tech.e.connect(target);
    let r = host.incoming();
    assert_eq!(r.id, tech.e.id());
    assert_eq!(r.code, tech.code(), "os códigos de verificação têm de coincidir");
    r.answer(Some(p));
    (host.started(), tech.started())
}

/// Espera por uma imagem completa do ecrã.
fn first_frame(tech: &Node, s: &Session) {
    let (seq, w, h, area) = tech.wait("imagem", |e| match e {
        Event::Session(SessionEvent::Frame { seq, w, h, patches }) => {
            Some((seq, w, h, patches.iter().map(|p| p.w as usize * p.h as usize).sum::<usize>()))
        }
        _ => None,
    });
    assert_eq!(area, w as usize * h as usize);
    s.ack_frame(seq);
}

#[test]
fn direct_session_chat_and_end() {
    let (host, tech) = (node(""), node(""));
    let (hs, ts) = join(&host, &tech, &host.addr(), Perms { chat: true, ..VIEW });
    assert_eq!(ts.perms(), Perms { chat: true, ..VIEW });
    first_frame(&tech, &ts);
    ts.chat("olá\u{202e} mundo");
    let t = host.wait("chat", |e| if let Event::Session(SessionEvent::Chat(t)) = e { Some(t) } else { None });
    assert_eq!(t, "olá mundo");

    // Ocupado: um terceiro é recusado sem incomodar o utilizador.
    let third = node("");
    third.e.connect(&host.addr());
    assert!(third.failed().contains("ocupado"));

    hs.end("fim");
    assert!(tech.ended().contains("terminou"));
    until("histórico", || !host.e.store.history().is_empty() && !tech.e.store.history().is_empty());
    assert!(host.e.store.history()[0].hosted);
    // Depois de terminar, pode começar outra.
    join(&host, &tech, &host.addr(), VIEW).1.end("fim");
}

#[test]
fn relay_session_by_id() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let server = l.local_addr().unwrap().to_string();
    std::thread::spawn(move || remote_access_server::serve(l, Identity::generate()));
    let (host, tech) = (node(&server), node(&server));
    for n in [&host, &tech] {
        n.wait("online", |e| matches!(e, Event::Online(Online::Yes)).then_some(()));
    }
    let id = ra_core::format_id(host.e.id());
    let (_hs, ts) = join(&host, &tech, &id, VIEW);
    first_frame(&tech, &ts);
    ts.end("fim");
    host.ended();
    let unknown = if host.e.id() == 999_999_999 { "999999998" } else { "999999999" };
    tech.e.connect(unknown);
    assert!(tech.failed().contains("não está disponível"));
}

#[test]
fn refusal_cancel_and_lockout() {
    let (host, tech) = (node(""), node(""));
    // Só «ver» pode ser a base da sessão: aceitar sem ver equivale a recusar.
    for answer in [None, None, Some(Perms::default()), None] {
        tech.e.connect(&host.addr());
        host.incoming().answer(answer);
        assert!(tech.failed().contains("recusado"));
    }
    tech.e.connect(&host.addr());
    host.incoming();
    tech.e.cancel();
    host.wait("cancelado", |e| matches!(e, Event::IncomingGone).then_some(()));
    // Ao fim de 5 recusas o computador remoto deixa de ser incomodado.
    until("bloqueio", || {
        tech.e.connect(&host.addr());
        tech.failed().contains("Demasiados")
    });
    tech.e.connect(&tech.e.id().to_string());
    assert!(tech.failed().contains("deste computador"));
}

/// Cancelar um pedido que já espera há algum tempo liberta logo os dois lados.
#[test]
fn late_cancel_frees_both_sides() {
    let (host, tech) = (node(""), node(""));
    // 4,5 s: passa por, pelo menos, um sinal de vida (3 s) antes de cancelar.
    for wait in [4500, 0] {
        tech.e.connect(&host.addr());
        host.incoming();
        tech.code();
        std::thread::sleep(Duration::from_millis(wait));
        let t = Instant::now();
        tech.e.cancel();
        host.wait("cancelado", |e| matches!(e, Event::IncomingGone).then_some(()));
        join(&host, &tech, &host.addr(), VIEW).1.end("fim");
        assert!(t.elapsed() < Duration::from_secs(3), "demorou {:?}", t.elapsed());
        host.ended();
        tech.ended();
    }
}

/// Uma chave diferente da memorizada é recusada, no servidor e entre computadores.
#[test]
fn changed_keys_are_rejected() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let server = l.local_addr().unwrap().to_string();
    std::thread::spawn(move || remote_access_server::serve(l, Identity::generate()));
    let n = node(&server);
    n.wait("online", |e| matches!(e, Event::Online(Online::Yes)).then_some(()));
    // Finge que antes se conhecia outra chave e obriga a ligar de novo.
    n.e.store.remember_server(&server, b"outra").unwrap();
    n.e.connect("999999999");
    assert!(n.failed().contains("identidade do servidor mudou"));
    assert!(n.e.changed_server().is_some());
    n.e.trust_changed_server().unwrap();
    n.wait("online de novo", |e| matches!(e, Event::Online(Online::Yes)).then_some(()));

    let (host, tech) = (node(""), node(""));
    tech.e.connect(&host.addr());
    let r = host.incoming();
    assert!(!r.known);
    r.answer(Some(VIEW));
    host.started();
    tech.started().end("fim");
    host.ended();
    tech.ended();
    tech.e.connect(&host.addr());
    let r = host.incoming();
    assert!(r.known, "o segundo pedido é de um computador conhecido");
    r.answer(None);
    tech.failed();

    host.e.store.remember_peer(tech.e.id(), b"outra").unwrap();
    tech.e.connect(&host.addr());
    assert!(tech.failed().contains("recusado"));
    assert!(!host.rx.try_iter().any(|e| matches!(e, Event::Incoming(_))), "nem chega a incomodar");
    tech.e.store.remember_peer(host.e.id(), b"outra").unwrap();
    tech.e.connect(&host.addr());
    assert!(tech.failed().contains("não é a que já conhecia"));
}

/// Copiar e colar só passa com autorização, e os pedidos podem ser desligados.
#[test]
fn clipboard_and_request_switch() {
    let (host, tech) = (node(""), node(""));
    let mut c = host.e.config();
    c.accept_requests = false;
    host.e.set_config(c.clone()).unwrap();
    tech.e.connect(&host.addr());
    assert!(tech.failed().contains("recusado"));
    assert!(!host.rx.try_iter().any(|e| matches!(e, Event::Incoming(_))));
    c.accept_requests = true;
    host.e.set_config(c).unwrap();

    let (hs, ts) = join(&host, &tech, &host.addr(), Perms { clipboard: true, ..VIEW });
    let send = |t: &str| {
        *COPY.lock().unwrap() = Some(t.into());
        until("copiar", || COPY.lock().unwrap().is_none());
    };
    send("um\ndois");
    until("colar", || PASTED.lock().unwrap().iter().any(|t| t == "um\ndois"));
    hs.set_perms(VIEW);
    until("revogar", || !ts.perms().clipboard);
    send("segredo");
    std::thread::sleep(Duration::from_millis(500));
    assert!(!PASTED.lock().unwrap().iter().any(|t| t == "segredo"));
    ts.end("fim");
}

/// Cliente que ignora a nossa aplicação e envia o que quer.
#[test]
fn hostile_client_cannot_exceed_permissions() {
    let host = node("");
    let s = TcpStream::connect(host.addr()).unwrap();
    let mut c = Secure::handshake(s, &Identity::generate(), true, PEER).unwrap();
    c.verification_code(true).unwrap();
    c.writer.send(&Msg::Hello { version: VERSION, name: "x".into(), want: Perms::ALL }).unwrap();
    host.incoming().answer(Some(VIEW));
    let hs = host.started();
    c.reader.limit = 64 << 20;
    let key = |down| Msg::Input(Input::Key { vk: 65, scan: 30, ext: false, down });
    c.writer.send(&key(true)).unwrap();
    c.writer.send(&Msg::Chat("não autorizado".into())).unwrap();
    c.writer.send(&Msg::Clipboard("não autorizado".into())).unwrap();
    c.writer.send(&Msg::FileOffer { id: 0, name: "a.exe".into(), size: 5 }).unwrap();
    // A recusa do ficheiro prova que tudo o que veio antes já foi tratado.
    loop {
        match c.reader.recv_msg().unwrap() {
            Msg::FileCancel(0) => break,
            Msg::FileAccept(_) => panic!("ficheiro aceite sem autorização"),
            _ => {}
        }
    }
    assert!(INJECTED.lock().unwrap().is_empty());
    assert!(hs.transfers().is_empty());
    assert!(!PASTED.lock().unwrap().iter().any(|t| t == "não autorizado"));

    hs.set_perms(Perms { control: true, ..VIEW });
    c.writer.send(&key(true)).unwrap();
    until("tecla", || INJECTED.lock().unwrap().len() == 1);
    hs.set_perms(VIEW);
    // Ao revogar, as teclas premidas são soltas e as seguintes ignoradas.
    assert_eq!(INJECTED.lock().unwrap().last(), Some(&Input::ReleaseAll));
    c.writer.send(&key(true)).unwrap();
    c.writer.send(&Msg::Ping(77)).unwrap();
    while c.reader.recv_msg().unwrap() != Msg::Pong(77) {}
    assert_eq!(INJECTED.lock().unwrap().len(), 2);

    // Dar permissões a si próprio viola o protocolo e termina a sessão.
    c.writer.send(&Msg::Perms(Perms::ALL)).unwrap();
    assert!(host.ended().contains("inválidos"));
    assert_eq!(hs.perms(), VIEW);
}

#[test]
fn files_both_ways_and_revocation() {
    let (host, tech) = (node(""), node(""));
    let (hs, ts) = join(&host, &tech, &host.addr(), Perms { files: true, ..VIEW });
    let data: Vec<u8> = (0..3_000_000u32).map(|i| (i * 7 + i / 251) as u8).collect();
    let src = host.dir.join("relatório.pdf");
    std::fs::write(&src, &data).unwrap();
    for (from, to) in [(&ts, &hs), (&hs, &ts), (&hs, &ts)] {
        let before = to.transfers().len();
        from.offer_file(&src).unwrap();
        until("oferta", || to.transfers().len() == before + 1);
        let find = || to.transfers().into_iter().filter(|t| !t.1.outgoing).next_back().unwrap();
        let (id, t) = find();
        assert_eq!((t.state, t.done), (FileState::Offered, 0));
        to.accept_file(id).unwrap();
        until("ficheiro", || find().1.state == FileState::Done);
        let got = find().1.path;
        assert!(std::fs::read(&got).unwrap() == data);
        let mark = format!("{}:Zone.Identifier", got.display());
        assert!(std::fs::read_to_string(mark).unwrap().contains("ZoneId=3"));
        until("confirmação", || from.transfers().iter().filter(|t| t.1.outgoing).all(|t| t.1.state == FileState::Done));
    }
    let folder = tech.dir.join("recebidos");
    assert!(folder.join("relatório (2).pdf").exists(), "não substitui ficheiros existentes");

    // Revogar a meio cancela e não deixa restos.
    let big = host.dir.join("grande.bin");
    std::fs::File::create(&big).unwrap().set_len(1 << 30).unwrap();
    ts.offer_file(&big).unwrap();
    let last = || hs.transfers().into_iter().find(|t| t.1.name == "grande.bin");
    until("oferta", || last().is_some());
    hs.accept_file(last().unwrap().0).unwrap();
    until("início", || last().unwrap().1.done > 0);
    hs.set_perms(VIEW);
    assert_eq!(last().unwrap().1.state, FileState::Cancelled);
    until("aviso", || ts.offer_file(&src).is_err());
    let left: Vec<_> = std::fs::read_dir(host.dir.join("recebidos")).unwrap().flatten().map(|f| f.file_name()).collect();
    assert_eq!(left.len(), 1, "{left:?}");
    ts.end("fim");
}

fn dir(tech: &Node, s: &Session, path: &str) -> Result<Vec<DirEntry>, String> {
    let want = s.list_dir(path);
    tech.wait("pasta", |e| match e {
        Event::Session(SessionEvent::Dir { req, entries, error, .. }) if req == want => {
            Some(error.map_or(Ok(entries), Err))
        }
        _ => None,
    })
}

#[test]
fn explorer_lists_downloads_uploads_and_asks() {
    let (host, tech) = (node(""), node(""));
    let shared = host.dir.join("partilha");
    std::fs::create_dir_all(shared.join("Pasta")).unwrap();
    let data: Vec<u8> = (0..200_000u32).map(|i| (i * 13) as u8).collect();
    std::fs::write(shared.join("dados.bin"), &data).unwrap();
    let base = shared.display().to_string();

    // Só «ficheiros»: ainda não pode explorar.
    let files = Perms { files: true, ..VIEW };
    let (hs, ts) = join(&host, &tech, &host.addr(), files);
    assert_eq!(dir(&tech, &ts, &base), Err("Não autorizado.".into()));
    let dest = tech.dir.join("destino");
    std::fs::create_dir_all(&dest).unwrap();
    assert!(ts.download(&format!("{base}\\dados.bin"), &dest).is_err());

    // Pede, e só o computador remoto decide.
    ts.ask(Perms { browse: true, ..Perms::default() });
    let asked = host.wait("pedido de permissão", |e| match e {
        Event::Session(SessionEvent::Asked(p)) => Some(p),
        _ => None,
    });
    assert!(asked.browse);
    hs.set_perms(Perms { browse: true, ..files });
    until("permissão", || ts.perms().browse);

    let v = dir(&tech, &ts, &base).unwrap();
    let names: Vec<_> = v.iter().map(|e| (e.name.as_str(), e.dir, e.size)).collect();
    assert_eq!(names, [("Pasta", true, 0), ("dados.bin", false, 200_000)]);
    let seen = host.wait("pasta vista", |e| match e {
        Event::Session(SessionEvent::Browsed(p)) => Some(p),
        _ => None,
    });
    assert_eq!(seen, base, "quem está a ser ajudado vê que pastas foram abertas");
    assert!(dir(&tech, &ts, "").unwrap().iter().any(|e| e.name == "C:\\"));
    assert_eq!(dir(&tech, &ts, &format!("{base}\\..\\x")), Err("Caminho inválido.".into()));

    // Descarregar: sem perguntar outra vez, para a pasta escolhida.
    ts.download(&format!("{base}\\dados.bin"), &dest).unwrap();
    until("descarga", || std::fs::read(dest.join("dados.bin")).is_ok_and(|d| d == data));
    let mark = format!("{}:Zone.Identifier", dest.join("dados.bin").display());
    assert!(std::fs::read_to_string(mark).unwrap().contains("ZoneId=3"));

    // Carregar para uma pasta remota, sem substituir o que lá está.
    let local = tech.dir.join("dados.bin");
    std::fs::write(&local, b"novo").unwrap();
    for _ in 0..2 {
        ts.upload(&local, &format!("{base}\\Pasta")).unwrap();
    }
    until("carregar", || shared.join("Pasta").join("dados (2).bin").exists());
    until("carregar", || std::fs::read(shared.join("Pasta").join("dados.bin")).is_ok_and(|d| d == b"novo"));

    // Pasta inválida ou caminho estranho: recusado sem criar nada.
    ts.upload(&local, "C:\\nao\\existe").unwrap();
    ts.upload(&local, "\\\\?\\C:\\").unwrap();
    until("recusa", || ts.transfers().iter().filter(|t| t.1.state == FileState::Cancelled).count() == 2);

    // Retirar «explorar» volta ao início.
    hs.set_perms(files);
    until("retirada", || !ts.perms().browse);
    assert!(ts.download(&format!("{base}\\dados.bin"), &dest).is_err());
    assert_eq!(dir(&tech, &ts, &base), Err("Não autorizado.".into()));
    ts.end("fim");
}
