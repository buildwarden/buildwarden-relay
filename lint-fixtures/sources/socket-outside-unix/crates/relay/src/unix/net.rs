//! A source-scan fixture: a socket opened where the relay may. Nothing to
//! report.

async fn dial() {
    let _ = tokio::net::TcpStream::connect("192.0.2.1:443").await;
}
