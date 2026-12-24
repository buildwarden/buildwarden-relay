//! The upstream link's lease (`warden.net=dhcp`), taken once and not
//! renewed, over an ordinary UDP socket: bound to the link, it sends to the
//! broadcast address from a link that has no address, and the replies it
//! asks for are broadcast. So the image needs no packet socket.

use std::ffi::OsString;
use std::io::{self, Read as _};
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use nix::sys::socket::{setsockopt, sockopt};

use crate::dhcp::{Kind, Reply, Transaction};

/// How many DISCOVERs are sent.
const DISCOVERS: u32 = 10;
/// How many times what one OFFER offers is asked for.
const REQUESTS: u32 = 3;
/// How long a message is given before the next is sent. So with no server
/// the init gives up after 20 s, and with one that offers each time and never
/// leases, after 80 s at most.
const TRY: Duration = Duration::from_secs(2);

/// What the link is given.
pub struct Lease {
    pub address: Ipv4Addr,
    pub prefix: u8,
    pub router: Ipv4Addr,
}

/// Takes a lease on the link `name`, whose MAC address is `mac`.
///
/// # Errors
///
/// That no server gave one, or what the lease lacks.
pub fn take(name: &str, mac: [u8; 6]) -> Result<Lease, String> {
    let socket = open(name).map_err(|e| format!("the DHCP socket on {name}: {e}"))?;
    let id = random().map_err(|e| format!("reading /dev/urandom: {e}"))?;
    let server = (Ipv4Addr::BROADCAST, 67).into();
    let ack = exchange(&socket, server, &Transaction { id, mac }, TRY).map_err(|e| {
        let why = e.map_or_else(String::new, |e| format!(": {e}"));
        format!("no DHCP lease on {name} (warden.net=dhcp){why}")
    })?;
    Ok(Lease {
        address: ack.address,
        prefix: ack
            .prefix
            .ok_or_else(|| format!("the DHCP lease on {name} has no netmask"))?,
        router: ack
            .router
            .ok_or_else(|| format!("the DHCP lease on {name} has no router"))?,
    })
}

fn random() -> io::Result<[u8; 4]> {
    let mut id = [0; 4];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut id)?;
    Ok(id)
}

fn open(name: &str) -> io::Result<UdpSocket> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 68))?;
    setsockopt(&socket, sockopt::BindToDevice, &OsString::from(name))?;
    socket.set_broadcast(true)?;
    Ok(socket)
}

/// The ACK, or the last DISCOVER's error, if it had one. All of it is one
/// transaction, `us`: a server slower than `every`, as one that first probes
/// the address it offers can be, answers a message that has been sent again
/// since, and that answer is as good as one to the last.
fn exchange(
    socket: &UdpSocket,
    server: SocketAddr,
    us: &Transaction,
    every: Duration,
) -> Result<Reply, Option<io::Error>> {
    let mut failed = None;
    for _ in 0..DISCOVERS {
        let until = Instant::now() + every;
        match attempt(socket, server, us, every) {
            Ok(Some(ack)) => return Ok(ack),
            Ok(None) => failed = None,
            Err(e) => failed = Some(e),
        }
        // A refusal, or an error, may have come at once.
        std::thread::sleep(until.saturating_duration_since(Instant::now()));
    }
    Err(failed)
}

/// One DISCOVER, and the REQUESTs of the first offer: the ACK, or `None`
/// when no server offers, or the one that did refuses or says no more.
fn attempt(
    socket: &UdpSocket,
    server: SocketAddr,
    us: &Transaction,
    every: Duration,
) -> io::Result<Option<Reply>> {
    socket.send_to(&us.discover(), server)?;
    let Some(offer) = wait(socket, us, every, |r| r.kind == Kind::Offer)? else {
        return Ok(None);
    };
    for _ in 0..REQUESTS {
        socket.send_to(&us.request(&offer), server)?;
        let answer = wait(socket, us, every, |r| {
            r.kind != Kind::Offer && r.server == offer.server
        })?;
        if let Some(answer) = answer {
            return Ok(Some(answer).filter(|r| r.kind == Kind::Ack));
        }
    }
    Ok(None)
}

/// The first reply to `us` that is `wanted`, within `time`.
fn wait(
    socket: &UdpSocket,
    us: &Transaction,
    time: Duration,
    wanted: impl Fn(&Reply) -> bool,
) -> io::Result<Option<Reply>> {
    let until = Instant::now() + time;
    let mut buffer = [0; 1500];
    loop {
        let left = until.saturating_duration_since(Instant::now());
        // A zero timeout would be none at all.
        if left.is_zero() {
            return Ok(None);
        }
        socket.set_read_timeout(Some(left))?;
        match socket.recv(&mut buffer) {
            Ok(len) => {
                if let Some(reply) = us.reply(&buffer[..len]).filter(&wanted) {
                    return Ok(Some(reply));
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) => {}
            Err(e) => return Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A reply of `kind` (2 an OFFER, 5 an ACK, 6 a NAK) to `asked`.
    fn reply(asked: &[u8], kind: u8) -> Vec<u8> {
        let mut m = asked[..240].to_vec();
        m[0] = 2;
        m[16..20].copy_from_slice(&[10, 0, 2, 15]);
        m.extend_from_slice(&[53, 1, kind, 54, 4, 10, 0, 2, 2, 255]);
        m
    }

    /// Runs the exchange against a server that is sent the messages whose
    /// types `script` lists and, on each, sends the reply it gives: to the
    /// message of that index, of that type. Any other message fails it.
    fn against(
        every: Duration,
        script: &[(u8, Option<(usize, u8)>)],
    ) -> Result<Reply, Option<io::Error>> {
        let local = (Ipv4Addr::LOCALHOST, 0);
        let server = UdpSocket::bind(local).unwrap();
        let client = UdpSocket::bind(local).unwrap();
        // A message that never comes fails the test, and does not hang it.
        let long = Some(Duration::from_secs(20));
        server.set_read_timeout(long).unwrap();
        let us = Transaction {
            id: [1, 2, 3, 4],
            mac: [0x52, 0x54, 0, 0, 0, 2],
        };
        std::thread::scope(|s| {
            let to = server.local_addr().unwrap();
            let got = s.spawn(move || exchange(&client, to, &us, every));
            let mut asked = Vec::new();
            for (kind, answer) in script {
                let mut m = [0; 1500];
                let (len, from) = server.recv_from(&mut m).unwrap();
                assert_eq!(m[242], *kind, "message {}", asked.len());
                asked.push(m[..len].to_vec());
                if let Some((at, kind)) = answer {
                    server.send_to(&reply(&asked[*at], *kind), from).unwrap();
                }
            }
            got.join().unwrap()
        })
    }

    /// Long enough that a reply sent at once is not late on a slow machine.
    const SOON: Duration = Duration::from_millis(500);

    /// The server answers each first message only once it has been sent the
    /// second, as one slower than a try does: both late answers count.
    #[test]
    fn a_server_slower_than_a_try_gives_its_lease() {
        let ack = against(
            SOON,
            &[(1, None), (1, Some((0, 2))), (3, None), (3, Some((2, 5)))],
        );
        assert_eq!(ack.unwrap().address, Ipv4Addr::new(10, 0, 2, 15));
    }

    /// A server that refuses, and one that offers and then says no more, is
    /// asked again from the start.
    #[test]
    fn a_refused_or_unanswered_request_starts_again() {
        let ack = against(
            SOON,
            &[
                (1, Some((0, 2))),
                (3, Some((1, 6))),
                (1, Some((2, 2))),
                (3, None),
                (3, None),
                (3, None),
                (1, Some((6, 2))),
                (3, Some((7, 5))),
            ],
        );
        assert_eq!(ack.unwrap().kind, Kind::Ack);
    }

    #[test]
    fn with_no_server_it_ends() {
        let script = [(1, None); DISCOVERS as usize];
        let ended = against(Duration::from_millis(10), &script);
        assert!(matches!(ended, Err(None)), "{ended:?}");
    }
}
