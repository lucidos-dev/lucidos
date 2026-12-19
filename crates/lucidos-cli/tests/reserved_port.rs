#[path = "support/connect.rs"]
mod connect;

use connect::{listen_anywhere, serve_once, unused_address};
use std::collections::HashSet;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::thread;

#[test]
fn no_port_is_handed_out_twice_in_one_process() {
    let mut seen = HashSet::new();
    for _ in 0..1000 {
        assert!(
            seen.insert(unused_address().port()),
            "port handed out twice"
        );
    }
    for _ in 0..50 {
        assert!(seen.insert(listen_anywhere().local_addr().unwrap().port()));
    }
}

#[test]
fn serve_once_answers_a_client() {
    let listener = listen_anywhere();
    let address = listener.local_addr().unwrap();
    let server = thread::spawn(move || serve_once(listener, b"HTTP/1.1 204 No Content\r\n\r\n"));
    let mut stream = TcpStream::connect(address).unwrap();
    stream.write_all(b"GET / HTTP/1.1\r\n\r\n").unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    server.join().unwrap();
    assert!(reply.starts_with("HTTP/1.1 204"), "{reply}");
}
