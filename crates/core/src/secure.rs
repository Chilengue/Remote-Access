//! Canal cifrado sobre TCP: Noise XX (X25519, ChaCha20-Poly1305, BLAKE2s).
//! O contador implícito de cada mensagem impede repetição e reordenação.
use crate::proto::Msg;
use serde::{de::DeserializeOwned, Serialize};
use sha2::{Digest, Sha256};
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::Arc;
use std::time::Duration;

const PATTERN: &str = "Noise_XX_25519_ChaChaPoly_BLAKE2s";
const CHUNK: usize = 65535 - 16 - 1;
pub const PEER: &[u8] = b"remote-access/1 peer";
pub const SERVER: &[u8] = b"remote-access/1 server";

pub fn bad(e: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, e.to_string())
}

pub fn random<const N: usize>() -> [u8; N] {
    let mut b = [0; N];
    getrandom::fill(&mut b).expect("gerador aleatório do sistema indisponível");
    b
}

/// Par de chaves permanente da instalação.
#[derive(Clone)]
pub struct Identity {
    pub private: Vec<u8>,
    pub public: Vec<u8>,
}

impl Identity {
    pub fn generate() -> Identity {
        let k = snow::Builder::new(PATTERN.parse().unwrap()).generate_keypair().unwrap();
        Identity { private: k.private, public: k.public }
    }
    pub fn id(&self) -> u32 {
        id_from_key(&self.public)
    }
}

/// O ID deriva da chave pública, por isso ninguém se regista com um ID à escolha.
pub fn id_from_key(public: &[u8]) -> u32 {
    let h = Sha256::new().chain_update(b"remote-access id").chain_update(public).finalize();
    (u64::from_be_bytes(h[..8].try_into().unwrap()) % 900_000_000) as u32 + 100_000_000
}

/// SHA-256 da chave pública: é isto que se memoriza para reconhecer alguém.
pub fn key_digest(public: &[u8]) -> String {
    let h = Sha256::new().chain_update(b"remote-access key").chain_update(public).finalize();
    h.iter().map(|b| format!("{b:02X}")).collect()
}

/// Forma curta (128 bits) para duas pessoas compararem.
pub fn fingerprint(digest: &str) -> String {
    let d: Vec<char> = digest.chars().take(32).collect();
    d.chunks(4).map(|c| c.iter().collect::<String>()).collect::<Vec<_>>().join(" ")
}

pub struct Reader {
    stream: TcpStream,
    noise: Arc<snow::StatelessTransportState>,
    nonce: u64,
    /// Tamanho máximo aceite para uma mensagem completa.
    pub limit: usize,
}

pub struct Writer {
    stream: TcpStream,
    noise: Arc<snow::StatelessTransportState>,
    nonce: u64,
}

pub struct Secure {
    pub reader: Reader,
    pub writer: Writer,
    pub remote_key: Vec<u8>,
    hash: Vec<u8>,
}

fn write_packet(s: &mut TcpStream, data: &[u8]) -> io::Result<()> {
    let mut b = Vec::with_capacity(data.len() + 2);
    b.extend_from_slice(&(data.len() as u16).to_be_bytes());
    b.extend_from_slice(data);
    s.write_all(&b)
}

fn read_packet(s: &mut TcpStream) -> io::Result<Vec<u8>> {
    let mut l = [0; 2];
    s.read_exact(&mut l)?;
    let mut b = vec![0; u16::from_be_bytes(l) as usize];
    s.read_exact(&mut b)?;
    Ok(b)
}

impl Secure {
    /// `context` separa as ligações ao servidor das ligações entre computadores.
    pub fn handshake(
        mut stream: TcpStream,
        me: &Identity,
        initiator: bool,
        context: &[u8],
    ) -> io::Result<Secure> {
        stream.set_nodelay(true)?;
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        stream.set_write_timeout(Some(Duration::from_secs(15)))?;
        let b = snow::Builder::new(PATTERN.parse().unwrap())
            .local_private_key(&me.private)
            .prologue(context);
        let mut hs = if initiator { b.build_initiator() } else { b.build_responder() }.map_err(bad)?;
        let mut buf = vec![0; 1024];
        let mut my_turn = initiator;
        while !hs.is_handshake_finished() {
            if my_turn {
                let n = hs.write_message(&[], &mut buf).map_err(bad)?;
                write_packet(&mut stream, &buf[..n])?;
            } else {
                let p = read_packet(&mut stream)?;
                hs.read_message(&p, &mut buf).map_err(bad)?;
            }
            my_turn = !my_turn;
        }
        let remote_key = hs.get_remote_static().ok_or_else(|| bad("sem chave remota"))?.to_vec();
        let hash = hs.get_handshake_hash().to_vec();
        let noise = Arc::new(hs.into_stateless_transport_mode().map_err(bad)?);
        Ok(Secure {
            reader: Reader { stream: stream.try_clone()?, noise: noise.clone(), nonce: 0, limit: 64 * 1024 },
            writer: Writer { stream, noise, nonce: 0 },
            remote_key,
            hash,
        })
    }

    /// Código de verificação de 6 dígitos, igual nos dois ecrãs apenas se não
    /// houver ninguém no meio. O compromisso prévio impede que um intermediário
    /// procure por tentativa valores que façam coincidir os códigos.
    pub fn verification_code(&mut self, initiator: bool) -> io::Result<String> {
        let mine: [u8; 32] = random();
        let commit = |n: &[u8; 32]| -> [u8; 32] {
            Sha256::new().chain_update(b"commit").chain_update(n).finalize().into()
        };
        let (a, b): ([u8; 32], [u8; 32]);
        if initiator {
            self.writer.send(&commit(&mine))?;
            b = self.reader.recv()?;
            self.writer.send(&mine)?;
            a = mine;
        } else {
            let c: [u8; 32] = self.reader.recv()?;
            self.writer.send(&mine)?;
            a = self.reader.recv()?;
            if commit(&a) != c {
                return Err(bad("verificação da ligação falhou"));
            }
            b = mine;
        }
        let h = Sha256::new()
            .chain_update(b"code")
            .chain_update(&self.hash)
            .chain_update(a)
            .chain_update(b)
            .finalize();
        let n = u64::from_be_bytes(h[..8].try_into().unwrap()) % 1_000_000;
        Ok(format!("{:03} {:03}", n / 1000, n % 1000))
    }

    /// Abandona esta camada e devolve o TCP (depois de `Srv::Ready`).
    pub fn into_stream(self) -> TcpStream {
        self.writer.stream
    }
}

impl Writer {
    pub fn send<T: Serialize>(&mut self, m: &T) -> io::Result<()> {
        let data = postcard::to_stdvec(m).map_err(bad)?;
        let mut out = Vec::with_capacity(data.len() + data.len() / CHUNK * 19 + 32);
        let mut plain = Vec::with_capacity(data.len().min(CHUNK) + 1);
        let mut rest = &data[..];
        loop {
            let (now, later) = rest.split_at(rest.len().min(CHUNK));
            plain.clear();
            plain.push(!later.is_empty() as u8);
            plain.extend_from_slice(now);
            let at = out.len();
            out.resize(at + 2 + plain.len() + 16, 0);
            let n = self.noise.write_message(self.nonce, &plain, &mut out[at + 2..]).map_err(bad)?;
            out[at..at + 2].copy_from_slice(&(n as u16).to_be_bytes());
            self.nonce += 1;
            rest = later;
            if rest.is_empty() {
                break;
            }
        }
        self.stream.write_all(&out)
    }
    pub fn stream(&self) -> &TcpStream {
        &self.stream
    }
    pub fn close(&self) {
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

impl Reader {
    pub fn recv<T: DeserializeOwned>(&mut self) -> io::Result<T> {
        let mut data = Vec::new();
        let mut buf = vec![0; 65535];
        loop {
            let p = read_packet(&mut self.stream)?;
            let n = self.noise.read_message(self.nonce, &p, &mut buf).map_err(bad)?;
            self.nonce += 1;
            if n == 0 || data.len() + n > self.limit {
                return Err(bad("mensagem inválida"));
            }
            data.extend_from_slice(&buf[1..n]);
            if buf[0] == 0 {
                return postcard::from_bytes(&data).map_err(bad);
            }
        }
    }
    pub fn recv_msg(&mut self) -> io::Result<Msg> {
        self.recv()
    }
    pub fn set_timeout(&self, d: Duration) -> io::Result<()> {
        self.stream.set_read_timeout(Some(d))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::thread;

    fn pair() -> (TcpStream, TcpStream) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let a = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        (a, l.accept().unwrap().0)
    }

    fn secure_pair() -> (Secure, Secure) {
        let (a, b) = pair();
        let t = thread::spawn(move || Secure::handshake(b, &Identity::generate(), false, PEER).unwrap());
        (Secure::handshake(a, &Identity::generate(), true, PEER).unwrap(), t.join().unwrap())
    }

    #[test]
    fn large_messages_and_matching_codes() {
        let (mut a, mut b) = secure_pair();
        let t = thread::spawn(move || (b.verification_code(false).unwrap(), b));
        let code = a.verification_code(true).unwrap();
        let (other, mut b) = t.join().unwrap();
        assert_eq!(code, other);
        b.reader.limit = 1 << 20;
        let m = Msg::FileChunk { id: 1, data: vec![7; 300_000] };
        let m2 = m.clone();
        let t = thread::spawn(move || a.writer.send(&m2).unwrap());
        assert_eq!(b.reader.recv_msg().unwrap(), m);
        t.join().unwrap();
    }

    #[test]
    fn oversized_message_is_rejected() {
        let (mut a, mut b) = secure_pair();
        thread::spawn(move || {
            let _ = a.writer.send(&Msg::Chat("x".repeat(200_000)));
            a
        });
        assert!(b.reader.recv_msg().is_err());
    }

    #[test]
    fn tampering_is_detected() {
        let (a, mut b) = secure_pair();
        let mut raw = a.writer.stream.try_clone().unwrap();
        write_packet(&mut raw, &[0; 40]).unwrap();
        assert!(b.reader.recv_msg().is_err());
    }

    #[test]
    fn man_in_the_middle_gets_different_codes() {
        let (a, ma) = pair();
        let (mb, b) = pair();
        let ta = thread::spawn(move || {
            Secure::handshake(a, &Identity::generate(), true, PEER).unwrap().verification_code(true).unwrap()
        });
        let tb = thread::spawn(move || {
            Secure::handshake(b, &Identity::generate(), false, PEER).unwrap().verification_code(false).unwrap()
        });
        let evil = Identity::generate();
        let e2 = evil.clone();
        let t = thread::spawn(move || {
            Secure::handshake(ma, &e2, false, PEER).unwrap().verification_code(false)
        });
        let _ = Secure::handshake(mb, &evil, true, PEER).unwrap().verification_code(true);
        let _ = t.join();
        assert_ne!(ta.join().unwrap(), tb.join().unwrap());
    }

    #[test]
    fn wrong_context_fails() {
        let (a, b) = pair();
        let t = thread::spawn(move || Secure::handshake(b, &Identity::generate(), false, PEER).is_err());
        assert!(Secure::handshake(a, &Identity::generate(), true, SERVER).is_err());
        assert!(t.join().unwrap());
    }
}
