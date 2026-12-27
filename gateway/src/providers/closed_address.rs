//! For tests: an address where nothing listens, for as long as it is held.
//!
//! A port that is only looked up and let go can be given to a test running at
//! the same time, which then answers. So the port is kept, by a socket that is
//! bound to it and connected somewhere else. (A socket that is only bound would
//! not do: BSD systems, macOS among them, leave a connection to it unanswered.)

use std::net::SocketAddr;
use tokio::net::{TcpListener, TcpSocket, TcpStream};

/// Refuses every connection until it is dropped. Keep it until the test ends.
#[must_use = "the address is let go as soon as this is dropped"]
pub(crate) struct ClosedAddress {
    pub(crate) addr: SocketAddr,
    _held: TcpStream,
    _elsewhere: TcpListener,
}

impl ClosedAddress {
    pub(crate) async fn new() -> ClosedAddress {
        let elsewhere = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let socket = TcpSocket::new_v4().unwrap();
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let addr = socket.local_addr().unwrap();
        let held = socket.connect(elsewhere.local_addr().unwrap()).await.unwrap();
        ClosedAddress { addr, _held: held, _elsewhere: elsewhere }
    }

    /// `http://` and the address, without a path.
    pub(crate) fn url(&self) -> String {
        format!("http://{}", self.addr)
    }
}

#[tokio::test]
async fn the_address_cannot_be_taken_and_refuses_while_it_is_held() {
    let closed = ClosedAddress::new().await;
    assert!(TcpListener::bind(closed.addr).await.is_err(), "another listener took {}", closed.addr);
    let second = TcpSocket::new_v4().unwrap();
    assert!(second.bind(closed.addr).is_err(), "another socket took {}", closed.addr);
    let asked = std::time::Instant::now();
    let answer = tokio::time::timeout(std::time::Duration::from_secs(20), TcpStream::connect(closed.addr)).await;
    let refused = answer.expect("no answer at all").expect_err("something answered");
    assert_eq!(refused.kind(), std::io::ErrorKind::ConnectionRefused, "{refused}");
    // Windows asks a few times before it gives up, about two seconds.
    assert!(asked.elapsed() < std::time::Duration::from_secs(10), "{:?}", asked.elapsed());
}
