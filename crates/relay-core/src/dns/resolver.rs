//! DNS with I/O: the relay's forwarding of the build's queries to the
//! claim's resolvers (GUEST-15, GUEST-16), its own lookups of upstream
//! hosts through them (GUEST-45), and its servers on port 53 (GUEST-12).
//!
//! Each resolver has 5 s; a query goes over the transport it came on, and
//! a truncated answer over UDP is asked again over TCP (O1), the relay's
//! own lookups included. No resolver off the list is ever asked. Each
//! resolver that fails or times out is logged.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::Duration;

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use super::{Action, TYPE_A, TYPE_AAAA, addresses, handle, query, servfail, truncated, with_id};
use crate::io::{BoxStream, DatagramDialer, Datagrams, Dialer};
use crate::log::{Level, Log};

/// How long one resolver has to answer (GUEST-15).
pub const TIMEOUT: Duration = Duration::from_secs(5);

/// The claim's resolvers, asked in order.
pub struct Resolver {
    servers: Vec<Ipv4Addr>,
    udp: Arc<dyn DatagramDialer>,
    tcp: Arc<dyn Dialer>,
    ids: AtomicU16,
    log: Arc<dyn Log>,
}

/// Reads one length-prefixed DNS message from a TCP stream.
async fn read_tcp(stream: &mut BoxStream) -> std::io::Result<Vec<u8>> {
    let mut len = [0; 2];
    stream.read_exact(&mut len).await?;
    let mut message = vec![0; usize::from(u16::from_be_bytes(len))];
    stream.read_exact(&mut message).await?;
    Ok(message)
}

/// Writes one length-prefixed DNS message to a TCP stream.
async fn write_tcp(stream: &mut BoxStream, message: &[u8]) -> std::io::Result<()> {
    let len = u16::try_from(message.len())
        .map_err(|_| std::io::Error::other("a DNS message over 65535 bytes"))?;
    let mut out = len.to_be_bytes().to_vec();
    out.extend_from_slice(message);
    stream.write_all(&out).await
}

impl Resolver {
    /// The resolvers `servers`, reached over `udp` and `tcp`; `first_id`
    /// starts the IDs of the relay's own queries; each resolver's failure
    /// goes to `log`.
    #[must_use]
    pub fn new(
        servers: Vec<Ipv4Addr>,
        udp: Arc<dyn DatagramDialer>,
        tcp: Arc<dyn Dialer>,
        first_id: u16,
        log: Arc<dyn Log>,
    ) -> Arc<Self> {
        Arc::new(Self {
            servers,
            udp,
            tcp,
            ids: AtomicU16::new(first_id),
            log,
        })
    }

    async fn ask_udp(&self, server: Ipv4Addr, query: &[u8]) -> Result<Vec<u8>, String> {
        let to = SocketAddr::from((server, 53));
        let socket = self.udp.open(to).await.map_err(|e| e.to_string())?;
        socket.send(query, to).await.map_err(|e| e.to_string())?;
        loop {
            let (answer, _) = socket.recv().await.map_err(|e| e.to_string())?;
            if answer.len() >= 2 && answer[..2] == query[..2] {
                return Ok(answer);
            }
        }
    }

    async fn ask_tcp(&self, server: Ipv4Addr, query: &[u8]) -> Result<Vec<u8>, String> {
        let mut stream = self
            .tcp
            .dial(&server.to_string(), 53)
            .await
            .map_err(|e| e.to_string())?;
        write_tcp(&mut stream, query)
            .await
            .map_err(|e| e.to_string())?;
        read_tcp(&mut stream).await.map_err(|e| e.to_string())
    }

    /// One resolver's answer within [`TIMEOUT`]; its failure is logged.
    async fn ask(&self, server: Ipv4Addr, query: &[u8], tcp: bool) -> Result<Vec<u8>, String> {
        let answer = self.asked(server, query, tcp).await;
        if let Err(why) = &answer {
            self.log.event(Level::Warn, &format!("resolver {why}"));
        }
        answer
    }

    async fn asked(&self, server: Ipv4Addr, query: &[u8], tcp: bool) -> Result<Vec<u8>, String> {
        let asked = async {
            if tcp {
                return self.ask_tcp(server, query).await;
            }
            let answer = self.ask_udp(server, query).await?;
            if truncated(&answer) {
                self.ask_tcp(server, query).await
            } else {
                Ok(answer)
            }
        };
        match tokio::time::timeout(TIMEOUT, asked).await {
            Err(_) => Err(format!("{server} did not answer within 5 s")),
            Ok(Err(why)) => Err(format!("{server}: {why}")),
            Ok(Ok(answer)) => Ok(answer),
        }
    }

    /// The reply to the build's `query`: the first resolver's answer, with
    /// the query's ID, or SERVFAIL when none answers.
    pub async fn forward(&self, query: &[u8], tcp: bool) -> Vec<u8> {
        for &server in &self.servers {
            if let Ok(answer) = self.ask(server, query, tcp).await {
                return with_id(&answer, query);
            }
        }
        servfail(query)
    }

    /// The addresses of `host` through the resolvers, IPv4 first; an
    /// address in place of a name is used as it is (GUEST-45).
    ///
    /// # Errors
    ///
    /// When the name does not resolve.
    pub async fn lookup(&self, host: &str) -> Result<Vec<IpAddr>, String> {
        let literal = host
            .strip_prefix('[')
            .and_then(|h| h.strip_suffix(']'))
            .unwrap_or(host);
        if let Ok(ip) = literal.parse::<IpAddr>() {
            return Ok(vec![ip]);
        }
        let mut found = Vec::new();
        for qtype in [TYPE_A, TYPE_AAAA] {
            let id = self.ids.fetch_add(1, Ordering::Relaxed);
            let asked = query(id, host, qtype)?;
            for &server in &self.servers {
                let Ok(answer) = self.ask(server, &asked, false).await else {
                    continue;
                };
                // An answer, even one with no address, ends the search.
                found.extend(addresses(&answer, &asked).unwrap_or_default());
                break;
            }
        }
        found.sort_by_key(IpAddr::is_ipv6);
        if found.is_empty() {
            return Err(format!("{host} does not resolve"));
        }
        Ok(found)
    }

    /// Serves DNS over UDP on `socket` (GUEST-12): the reserved names
    /// answered with `relay`, everything else forwarded. It ends only when
    /// the socket fails to receive, with that error: the platform retries
    /// what is transient inside `recv`.
    pub async fn serve_udp(
        self: Arc<Self>,
        socket: Arc<dyn Datagrams>,
        relay: Ipv4Addr,
    ) -> std::io::Error {
        loop {
            let (message, from) = match socket.recv().await {
                Ok(received) => received,
                Err(e) => return e,
            };
            match handle(&message, relay) {
                Action::Drop => {}
                Action::Reply(reply) => {
                    let _ = socket.send(&reply, from).await;
                }
                Action::Forward => {
                    let resolver = Arc::clone(&self);
                    let socket = Arc::clone(&socket);
                    tokio::spawn(async move {
                        let reply = resolver.forward(&message, false).await;
                        let _ = socket.send(&reply, from).await;
                    });
                }
            }
        }
    }

    /// Serves DNS over one TCP connection to its end.
    pub async fn serve_tcp(&self, mut stream: BoxStream, relay: Ipv4Addr) {
        while let Ok(message) = read_tcp(&mut stream).await {
            let reply = match handle(&message, relay) {
                Action::Drop => continue,
                Action::Reply(reply) => reply,
                Action::Forward => self.forward(&message, true).await,
            };
            if write_tcp(&mut stream, &reply).await.is_err() {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests;
