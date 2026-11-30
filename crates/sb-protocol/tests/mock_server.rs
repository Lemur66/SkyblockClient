use sb_protocol::{conn::*, *};
use std::net::{TcpListener, TcpStream};

#[test]
fn offline_login_with_compression_and_play() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let srv = std::thread::spawn(move || {
        let (s, _) = l.accept().unwrap();
        let mut c = Conn::new(s);
        let (hid, hb) = c.recv().unwrap();
        assert_eq!(hid, 0);
        let mut r = &hb[..];
        assert_eq!(read_varint(&mut r).unwrap(), PROTOCOL_1_8_9);
        let (_, lb) = c.recv().unwrap();
        assert_eq!(read_string(&mut &lb[..], 16).unwrap(), "Tester");
        let mut b = Vec::new();
        write_varint(&mut b, 64).unwrap();
        c.send(0x03, &b).unwrap();
        c.threshold = Some(64);
        let mut b = Vec::new();
        write_string(&mut b, "00000000-0000-0000-0000-000000000000").unwrap();
        write_string(&mut b, "Tester").unwrap();
        c.send(0x02, &b).unwrap();
        // Large chat packet forces the compressed path.
        let big = "x".repeat(500);
        let mut b = Vec::new();
        write_string(&mut b, &big).unwrap();
        b.push(0);
        c.send(0x02, &b).unwrap();
        let mut b = Vec::new();
        write_varint(&mut b, 1234).unwrap();
        c.send(0x00, &b).unwrap();
        let (id, body) = c.recv().unwrap();
        assert_eq!((id, read_varint(&mut &body[..]).unwrap()), (0x00, 1234));
    });
    let mut c = Conn::new(TcpStream::connect(("127.0.0.1", port)).unwrap());
    let res = login_offline(&mut c, "127.0.0.1", port, "Tester").unwrap();
    assert!(matches!(res, LoginResult::Success { ref name, .. } if name == "Tester"));
    assert_eq!(c.threshold, Some(64));
    let (id, body) = c.recv().unwrap();
    match decode_play(id, &body).unwrap() {
        Play::Chat { json, position } => assert_eq!((json.len(), position), (500, 0)),
        p => panic!("{p:?}"),
    }
    let (id, body) = c.recv().unwrap();
    let Play::KeepAlive(k) = decode_play(id, &body).unwrap() else { panic!() };
    c.send(0x00, &keepalive_reply(k).unwrap()).unwrap();
    srv.join().unwrap();
}

#[test]
fn rejects_encryption_request() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let srv = std::thread::spawn(move || {
        let (s, _) = l.accept().unwrap();
        let mut c = Conn::new(s);
        c.recv().unwrap();
        c.recv().unwrap();
        c.send(0x01, &[]).unwrap();
    });
    let mut c = Conn::new(TcpStream::connect(("127.0.0.1", port)).unwrap());
    let e = login_offline(&mut c, "127.0.0.1", port, "T").unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::Unsupported);
    srv.join().unwrap();
}
