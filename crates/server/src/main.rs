use ra_core::secure::{fingerprint, key_digest, Identity};
use std::io::{self, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};

/// A chave tem de se manter entre arranques: é por ela que os clientes reconhecem
/// o servidor. Um ficheiro estragado é um erro, nunca motivo para gerar outra.
fn identity(path: &Path) -> io::Result<Identity> {
    match std::fs::read(path) {
        Ok(b) if b.len() == 64 => Ok(Identity { private: b[..32].to_vec(), public: b[32..].to_vec() }),
        Ok(_) => Err(io::Error::other("o ficheiro da chave está estragado")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let id = Identity::generate();
            let mut o = std::fs::OpenOptions::new();
            o.write(true).create_new(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
            o.open(path)?.write_all(&[&id.private[..], &id.public[..]].concat())?;
            Ok(id)
        }
        Err(e) => Err(e),
    }
}

fn main() {
    let mut port = ra_core::SERVER_PORT;
    let mut key = PathBuf::from("remote-access-server.key");
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let v = args.next();
        match (a.as_str(), v.as_ref().and_then(|v| v.parse().ok()), v) {
            ("--port", Some(p), _) => port = p,
            ("--key", _, Some(v)) => key = v.into(),
            _ => {
                eprintln!("Uso: remote-access-server [--port {}] [--key ficheiro]", ra_core::SERVER_PORT);
                std::process::exit(2);
            }
        }
    }
    let listener = TcpListener::bind(("0.0.0.0", port)).unwrap_or_else(|e| {
        eprintln!("Não foi possível abrir a porta {port}: {e}");
        std::process::exit(1);
    });
    let me = identity(&key).unwrap_or_else(|e| {
        eprintln!("Não foi possível usar a chave {}: {e}", key.display());
        std::process::exit(1);
    });
    println!("Servidor Remote Access à escuta na porta TCP {port}");
    println!("Impressão digital: {}", fingerprint(&key_digest(&me.public)));
    println!("Chave guardada em {}. Faça uma cópia e não a partilhe.", key.display());
    remote_access_server::serve(listener, me);
}
