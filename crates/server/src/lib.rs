//! Servidor de ID e relay. Só junta dois TCP: o conteúdo da sessão passa
//! cifrado ponta a ponta e o servidor não tem como o ler.
use ra_core::proto::Srv;
use ra_core::secure::{id_from_key, random, Identity, Secure, Writer, SERVER};
use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, Shutdown, TcpListener, TcpStream};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

const MAX_CONNECTIONS: usize = 2000;
const MAX_PER_IP: usize = 64;
const NEW_PER_MINUTE: u32 = 120;
const REQUESTS_PER_MINUTE: u32 = 20;

struct Host {
    key: Vec<u8>,
    writer: Arc<Mutex<Writer>>,
}

#[derive(Default)]
struct Usage {
    open: usize,
    since: Option<Instant>,
    new: u32,
    requests: u32,
}

#[derive(Default)]
struct State {
    hosts: HashMap<u32, Host>,
    waiting: HashMap<[u8; 16], SyncSender<Secure>>,
    ips: HashMap<IpAddr, Usage>,
    open: usize,
}

#[derive(Clone, Default)]
struct Shared(Arc<Mutex<State>>);

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Liberta o lugar ocupado pela ligação, aconteça o que acontecer.
struct Slot(Shared, IpAddr);
impl Drop for Slot {
    fn drop(&mut self) {
        let mut s = self.0.lock();
        s.open -= 1;
        if let Some(u) = s.ips.get_mut(&self.1) {
            u.open -= 1;
        }
    }
}

impl State {
    fn usage(&mut self, ip: IpAddr) -> &mut Usage {
        let minute = Duration::from_secs(60);
        if self.ips.len() > 10_000 {
            self.ips.retain(|_, u| u.open > 0 || u.since.is_some_and(|t| t.elapsed() < minute));
        }
        let u = self.ips.entry(ip).or_default();
        if u.since.is_none_or(|t| t.elapsed() >= minute) {
            *u = Usage { open: u.open, since: Some(Instant::now()), ..Default::default() };
        }
        u
    }
}

pub fn serve(listener: TcpListener) {
    let state = Shared::default();
    let me = Arc::new(Identity::generate());
    for stream in listener.incoming() {
        let Ok(stream) = stream else {
            thread::sleep(Duration::from_millis(50));
            continue;
        };
        let Ok(ip) = stream.peer_addr().map(|a| a.ip()) else { continue };
        {
            let mut s = state.lock();
            let full = s.open >= MAX_CONNECTIONS;
            let u = s.usage(ip);
            u.new += 1;
            if full || u.open >= MAX_PER_IP || u.new > NEW_PER_MINUTE {
                continue;
            }
            u.open += 1;
            s.open += 1;
        }
        let slot = Slot(state.clone(), ip);
        let (state, me) = (state.clone(), me.clone());
        let _ = thread::Builder::new().stack_size(256 * 1024).spawn(move || {
            let _ = client(stream, ip, &state, &me);
            drop(slot);
        });
    }
}

fn client(stream: TcpStream, ip: IpAddr, state: &Shared, me: &Identity) -> io::Result<()> {
    let mut c = Secure::handshake(stream, me, false, SERVER)?;
    match c.reader.recv()? {
        Srv::Register => register(c, state),
        Srv::Connect { id } => connect(c, id, ip, state),
        Srv::Attach { token } => {
            let waiting = state.lock().waiting.remove(&token);
            if let Some(tx) = waiting {
                let _ = tx.try_send(c);
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn register(c: Secure, state: &Shared) -> io::Result<()> {
    // O ID vem da chave com que o cliente acabou de se autenticar.
    let id = id_from_key(&c.remote_key);
    let Secure { mut reader, writer, remote_key, .. } = c;
    let writer = Arc::new(Mutex::new(writer));
    let old = {
        let mut s = state.lock();
        if s.hosts.get(&id).is_some_and(|h| h.key != remote_key) {
            drop(s);
            return writer.lock().unwrap().send(&Srv::Denied);
        }
        s.hosts.insert(id, Host { key: remote_key, writer: writer.clone() })
    };
    if let Some(old) = old {
        if let Ok(w) = old.writer.try_lock() {
            w.close();
        }
    }
    let run = || -> io::Result<()> {
        writer.lock().unwrap().send(&Srv::Registered)?;
        reader.set_timeout(Duration::from_secs(60))?;
        loop {
            match reader.recv()? {
                Srv::Ping => writer.lock().unwrap().send(&Srv::Pong)?,
                _ => return Ok(()),
            }
        }
    };
    let mut run = run;
    let r = run();
    let mut s = state.lock();
    if s.hosts.get(&id).is_some_and(|h| Arc::ptr_eq(&h.writer, &writer)) {
        s.hosts.remove(&id);
    }
    r
}

fn connect(mut c: Secure, id: u32, ip: IpAddr, state: &Shared) -> io::Result<()> {
    let token = random();
    let (tx, rx) = sync_channel(1);
    let host = {
        let mut s = state.lock();
        let u = s.usage(ip);
        u.requests += 1;
        let allowed = u.requests <= REQUESTS_PER_MINUTE;
        let h = s.hosts.get(&id).filter(|_| allowed).map(|h| h.writer.clone());
        if h.is_some() {
            s.waiting.insert(token, tx);
        }
        h
    };
    let peer = host.and_then(|w| {
        w.lock().ok()?.send(&Srv::Incoming { token }).ok()?;
        rx.recv_timeout(Duration::from_secs(10)).ok()
    });
    state.lock().waiting.remove(&token);
    let Some(mut peer) = peer else {
        // Mesma resposta lenta para ID inexistente, offline ou limite atingido.
        thread::sleep(Duration::from_millis(500));
        return c.writer.send(&Srv::Unavailable);
    };
    peer.writer.send(&Srv::Ready)?;
    c.writer.send(&Srv::Ready)?;
    splice(c.into_stream(), peer.into_stream())
}

fn splice(a: TcpStream, b: TcpStream) -> io::Result<()> {
    for s in [&a, &b] {
        s.set_read_timeout(Some(Duration::from_secs(60)))?;
        s.set_write_timeout(Some(Duration::from_secs(30)))?;
    }
    let (mut a2, mut b2) = (a.try_clone()?, b.try_clone()?);
    let pump = |from: &mut TcpStream, to: &mut TcpStream| {
        let _ = io::copy(from, to);
        let _ = from.shutdown(Shutdown::Both);
        let _ = to.shutdown(Shutdown::Both);
    };
    let (mut a, mut b) = (a, b);
    let t = thread::spawn(move || pump(&mut a2, &mut b2));
    pump(&mut b, &mut a);
    let _ = t.join();
    Ok(())
}
