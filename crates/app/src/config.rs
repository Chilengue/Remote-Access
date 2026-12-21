//! Preferências, identidade, histórico e registo de segurança (tudo local).
use crate::win;
use ra_core::proto::{clean_text, Quality};
use ra_core::secure::{id_from_key, key_digest, Identity};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub name: String,
    /// `endereço[:porta]` do servidor de ID/relay; vazio = só rede local.
    pub server: String,
    pub quality: Quality,
    pub max_file_mb: u64,
    /// Desligado, os pedidos são recusados sem incomodar.
    pub accept_requests: bool,
    /// ID e nome dos computadores marcados com estrela.
    pub favorites: Vec<(u32, String)>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            name: std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Windows".into()),
            // Pode vir já definido na compilação, para distribuir a aplicação pronta a usar.
            server: option_env!("REMOTE_ACCESS_SERVER").unwrap_or_default().into(),
            quality: Quality::Balanced,
            max_file_mb: 2048,
            accept_requests: true,
            favorites: Vec::new(),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Entry {
    pub when: String,
    pub seconds: u64,
    pub peer: u32,
    pub name: String,
    /// Verdadeiro se este computador foi o que recebeu assistência.
    pub hosted: bool,
    pub result: String,
}

/// Chaves já vistas. Se a de um ID ou de um servidor mudar, alguém se está a fazer passar por ele.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Known {
    pub peers: BTreeMap<u32, String>,
    pub servers: BTreeMap<String, String>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Trust {
    New,
    Known,
    Changed,
}

fn compare(saved: Option<&String>, key: &[u8]) -> Trust {
    match saved {
        None => Trust::New,
        Some(d) if *d == key_digest(key) => Trust::Known,
        Some(_) => Trust::Changed,
    }
}

pub struct Store {
    dir: PathBuf,
    lock: Mutex<()>,
}

/// Escreve ao lado e troca, para uma falha a meio não estragar o ficheiro.
fn replace(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, data)?;
    fs::rename(tmp, path)
}

impl Store {
    pub fn open(dir: PathBuf) -> std::io::Result<Store> {
        fs::create_dir_all(&dir)?;
        Ok(Store { dir, lock: Mutex::new(()) })
    }

    pub fn default_dir() -> PathBuf {
        std::env::var_os("REMOTE_ACCESS_DIR").map(PathBuf::from).unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join("RemoteAccess")
        })
    }

    pub fn config(&self) -> Config {
        fs::read(self.dir.join("config.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save_config(&self, c: &Config) -> std::io::Result<()> {
        let _g = self.lock.lock();
        replace(&self.dir.join("config.json"), &serde_json::to_vec_pretty(c)?)
    }

    /// Chave privada cifrada com DPAPI: só esta conta Windows a consegue ler.
    pub fn identity(&self) -> std::io::Result<Identity> {
        let path = self.dir.join("identity.bin");
        if let Some(b) = fs::read(&path).ok().and_then(|b| win::dpapi(&b, false)).filter(|b| b.len() == 64) {
            return Ok(Identity { private: b[..32].to_vec(), public: b[32..].to_vec() });
        }
        let id = Identity::generate();
        let sealed = win::dpapi(&[&id.private[..], &id.public[..]].concat(), true)
            .ok_or_else(|| std::io::Error::other("DPAPI indisponível"))?;
        replace(&path, &sealed)?;
        Ok(id)
    }

    pub fn known(&self) -> Known {
        fs::read(self.dir.join("known.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn change_known(&self, f: impl FnOnce(&mut Known)) -> std::io::Result<()> {
        let _g = self.lock.lock();
        let mut k = self.known();
        f(&mut k);
        replace(&self.dir.join("known.json"), &serde_json::to_vec_pretty(&k)?)
    }

    pub fn check_peer(&self, id: u32, key: &[u8]) -> Trust {
        compare(self.known().peers.get(&id), key)
    }

    pub fn check_server(&self, addr: &str, key: &[u8]) -> Trust {
        compare(self.known().servers.get(addr), key)
    }

    pub fn remember_peer(&self, id: u32, key: &[u8]) -> std::io::Result<()> {
        self.change_known(|k| drop(k.peers.insert(id, key_digest(key))))
    }

    pub fn remember_server(&self, addr: &str, key: &[u8]) -> std::io::Result<()> {
        self.change_known(|k| drop(k.servers.insert(addr.into(), key_digest(key))))
    }

    pub fn forget_peers(&self) -> std::io::Result<()> {
        self.change_known(|k| k.peers.clear())
    }

    pub fn history(&self) -> Vec<Entry> {
        fs::read(self.dir.join("history.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn add_history(&self, e: Entry) {
        let _g = self.lock.lock();
        let mut h = self.history();
        h.insert(0, e);
        h.truncate(200);
        if let Ok(b) = serde_json::to_vec(&h) {
            let _ = replace(&self.dir.join("history.json"), &b);
        }
    }

    pub fn clear_history(&self) {
        let _g = self.lock.lock();
        let _ = fs::remove_file(self.dir.join("history.json"));
        let _ = fs::remove_file(self.dir.join("security.log"));
        let _ = fs::remove_file(self.dir.join("security.old.log"));
    }

    /// Só metadados: nunca teclas, imagens, mensagens ou ficheiros.
    pub fn log(&self, event: &str, peer_key: &[u8], detail: &str) {
        let _g = self.lock.lock();
        let path = self.dir.join("security.log");
        if fs::metadata(&path).is_ok_and(|m| m.len() > 512 * 1024) {
            let _ = fs::rename(&path, self.dir.join("security.old.log"));
        }
        if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(f, "{} | {event} | {} | {}", win::now(), id_from_key(peer_key), clean_text(detail, 200));
        }
    }
}
