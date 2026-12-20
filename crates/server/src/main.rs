use std::net::TcpListener;

fn main() {
    let mut port = ra_core::SERVER_PORT;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match (a.as_str(), args.next().and_then(|v| v.parse().ok())) {
            ("--port", Some(p)) => port = p,
            _ => {
                eprintln!("Uso: remote-access-server [--port {}]", ra_core::SERVER_PORT);
                std::process::exit(2);
            }
        }
    }
    let listener = TcpListener::bind(("0.0.0.0", port)).unwrap_or_else(|e| {
        eprintln!("Não foi possível abrir a porta {port}: {e}");
        std::process::exit(1);
    });
    println!("Servidor Remote Access à escuta na porta TCP {port}");
    remote_access_server::serve(listener);
}
