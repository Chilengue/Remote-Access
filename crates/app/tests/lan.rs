//! Descoberta por ID na rede local (processo à parte, por causa da porta UDP fixa).
use remote_access::config::Store;
use remote_access::net::*;
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[test]
fn finds_id_without_server() {
    let mut nodes = Vec::new();
    for n in 0..2 {
        let dir = std::env::temp_dir().join(format!("ra-lan-{}-{n}", std::process::id()));
        let (tx, rx) = channel();
        let tx = Mutex::new(tx);
        let events = Arc::new(move |e| {
            let _ = tx.lock().unwrap().send(e);
        });
        let options = Options { port: 0, ..Default::default() };
        let e = Engine::start(Store::open(dir.clone()).unwrap(), events, options).unwrap();
        // O primeiro fica com a porta de descoberta.
        std::thread::sleep(Duration::from_millis(300));
        nodes.push((e, rx, dir));
    }
    let target = nodes[0].0.id().to_string();
    nodes[1].0.connect(&target);
    let until = Instant::now() + Duration::from_secs(10);
    let found = loop {
        match nodes[0].1.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok(Event::Incoming(r)) => {
                r.answer(None);
                break r.id == nodes[1].0.id();
            }
            Ok(_) => {}
            Err(_) => break false,
        }
    };
    for n in &nodes {
        let _ = std::fs::remove_dir_all(&n.2);
    }
    assert!(found);
}
