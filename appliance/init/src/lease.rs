//! The upstream link's lease (`warden.net=dhcp`), taken once and not
//! renewed, over an ordinary UDP socket: bound to the link, it sends to the
//! broadcast address from a link that has no address, and the replies it
//! asks for are broadcast. So the image needs no packet socket.

use std::ffi::OsString;
use std::io::{self, Read as _};
use std::net::{Ipv4Addr, UdpSocket};
use std::time::{Duration, Instant};

use nix::sys::socket::{setsockopt, sockopt};

use crate::dhcp::{Kind, Reply, Transaction};

const TRIES: u32 = 10;
/// How long a try lasts, from one DISCOVER to the next.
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
    let mut failed = None;
    for _ in 0..TRIES {
        let until = Instant::now() + TRY;
        match attempt(&socket, mac, until) {
            Ok(Some(ack)) => {
                return Ok(Lease {
                    address: ack.address,
                    prefix: ack
                        .prefix
                        .ok_or_else(|| format!("the DHCP lease on {name} has no netmask"))?,
                    router: ack
                        .router
                        .ok_or_else(|| format!("the DHCP lease on {name} has no router"))?,
                });
            }
            Ok(None) => failed = None,
            Err(e) => failed = Some(e),
        }
        std::thread::sleep(until.saturating_duration_since(Instant::now()));
    }
    let why = failed.map_or_else(String::new, |e| format!(": {e}"));
    Err(format!("no DHCP lease on {name} (warden.net=dhcp){why}"))
}

fn open(name: &str) -> io::Result<UdpSocket> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 68))?;
    setsockopt(&socket, sockopt::BindToDevice, &OsString::from(name))?;
    socket.set_broadcast(true)?;
    Ok(socket)
}

/// One try: the ACK, or `None` when none came by `until` or the server
/// refused.
fn attempt(socket: &UdpSocket, mac: [u8; 6], until: Instant) -> io::Result<Option<Reply>> {
    let mut id = [0; 4];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut id)?;
    let us = Transaction { id, mac };
    let server = (Ipv4Addr::BROADCAST, 67);
    socket.send_to(&us.discover(), server)?;
    let Some(offer) = wait(socket, &us, until, |r| r.kind == Kind::Offer)? else {
        return Ok(None);
    };
    socket.send_to(&us.request(&offer), server)?;
    let answer = wait(socket, &us, until, |r| {
        r.kind != Kind::Offer && r.server == offer.server
    })?;
    Ok(answer.filter(|r| r.kind == Kind::Ack))
}

/// The first reply to `us` that is `wanted`, by `until`.
fn wait(
    socket: &UdpSocket,
    us: &Transaction,
    until: Instant,
    wanted: impl Fn(&Reply) -> bool,
) -> io::Result<Option<Reply>> {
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
