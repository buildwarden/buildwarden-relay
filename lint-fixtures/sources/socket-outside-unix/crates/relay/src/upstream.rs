//! A source-scan fixture: a socket opened in a relay file outside
//! `crates/relay/src/unix`.

async fn dial() {
    let _ = tokio::net::TcpStream::connect("192.0.2.1:443").await;
}
