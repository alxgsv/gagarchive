//! Control the same multipart endpoint as the integration tests from check.py.
#[path = "../tests/support/upload.rs"]
mod fixture;

use std::io;
use std::sync::mpsc::channel;
use std::time::Duration;

fn wait_for(command: &str) {
    let mut line = String::new();
    io::stdin().read_line(&mut line).unwrap();
    assert_eq!(line.trim(), command);
}

fn main() {
    let server = fixture::Server::start();
    let (notify, ready) = channel();
    let (release, wait) = channel();
    let mode = std::env::args().nth(1).unwrap();
    match mode.as_str() {
        "normal" => (),
        "disconnect" => server.state.lock().unwrap().lose_part = Some(1),
        "kill" => server.state.lock().unwrap().part_barrier = Some((notify, wait)),
        _ => panic!("unexpected test mode"),
    }
    println!("{}", server.url());
    if mode == "kill" {
        ready.recv_timeout(Duration::from_secs(90)).unwrap();
        println!("accepted");
        wait_for("release");
        release.send(()).unwrap();
    }
    wait_for("finish");
    let state = server.state.lock().unwrap();
    assert_eq!(state.objects.len(), 2);
    let archive = &state.objects["archives/tree.gga"].data;
    let index = &state.objects["archives/tree.ggi"].data;
    assert!(archive.ends_with(index));
    std::fs::write("tree.gga", archive).unwrap();
    std::fs::write("tree.ggi", index).unwrap();
    // The generated archive fits in a single part. Count every extra receipt.
    let mut parts = 0;
    for (key, number) in &state.accepted {
        if key == "archives/tree.gga" {
            assert_eq!(*number, 1);
            parts += 1;
        }
    }
    assert_eq!(parts, if mode == "normal" { 1 } else { 2 });
    println!("{} {}", state.events.len(), (parts - 1) * archive.len());
}
