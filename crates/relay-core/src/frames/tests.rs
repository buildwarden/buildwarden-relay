use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use smoltcp::phy::ChecksumCapabilities;
use smoltcp::wire::{
    IpAddress, IpProtocol, Ipv4Packet, Ipv4Repr, TcpControl, TcpPacket, TcpRepr, TcpSeqNumber,
    UdpPacket, UdpRepr,
};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::sync::mpsc;

use super::{BROADCAST, CONNECTIONS, Link, MAC, Ports, Service};
use crate::claim::BuildLink;
use crate::io::{BoxFuture, Frames};
use crate::log::{Level, Log};

const RELAY: Ipv4Addr = Ipv4Addr::new(10, 100, 0, 1);
const GUEST: Ipv4Addr = Ipv4Addr::new(10, 100, 0, 2);
const GUEST_MAC: [u8; 6] = [0x52, 0x54, 0, 0, 0, 2];
const FAR: Ipv4Addr = Ipv4Addr::new(93, 184, 216, 34);

fn build_link() -> BuildLink {
    BuildLink {
        network: Ipv4Addr::new(10, 100, 0, 0),
        len: 24,
        relay: RELAY,
        guest: GUEST,
    }
}

/// The relay's end of an in-memory frame link.
struct Wire {
    from_guest: tokio::sync::Mutex<mpsc::UnboundedReceiver<Vec<u8>>>,
    to_guest: mpsc::UnboundedSender<Vec<u8>>,
}

impl Frames for Wire {
    fn recv(&self) -> BoxFuture<'_, io::Result<Vec<u8>>> {
        Box::pin(async move {
            self.from_guest
                .lock()
                .await
                .recv()
                .await
                .ok_or_else(|| io::Error::other("the guest is gone"))
        })
    }

    fn send<'a>(&'a self, frame: &'a [u8]) -> BoxFuture<'a, io::Result<()>> {
        Box::pin(async move {
            let _ = self.to_guest.send(frame.to_vec());
            Ok(())
        })
    }
}

#[derive(Default)]
struct Lines(Mutex<Vec<String>>);

impl Log for Lines {
    fn event(&self, _: Level, message: &str) {
        self.0.lock().unwrap().push(message.to_owned());
    }
}

/// The guest's end: what it sends and what it receives.
struct Guest {
    tx: Option<mpsc::UnboundedSender<Vec<u8>>>,
    rx: mpsc::UnboundedReceiver<Vec<u8>>,
}

impl Guest {
    fn send(&self, frame: Vec<u8>) {
        self.tx.as_ref().unwrap().send(frame).unwrap();
    }

    /// The next frame that is not a gratuitous ARP, within 5 s.
    async fn next(&mut self) -> Option<Vec<u8>> {
        loop {
            let frame = tokio::time::timeout(Duration::from_secs(5), self.rx.recv())
                .await
                .ok()??;
            if !is_announcement(&frame) {
                return Some(frame);
            }
        }
    }

    /// The next TCP segment, parsed: its source, destination, control,
    /// sequence and acknowledgement numbers, and payload.
    async fn segment(&mut self) -> Segment {
        let frame = self.next().await.expect("a segment");
        segment(&frame).expect("a TCP frame")
    }
}

#[derive(Debug)]
struct Segment {
    src: (Ipv4Addr, u16),
    dst: (Ipv4Addr, u16),
    control: TcpControl,
    seq: i32,
    ack: Option<i32>,
    payload: Vec<u8>,
}

fn segment(frame: &[u8]) -> Option<Segment> {
    if frame.get(12..14)? != [8, 0] {
        return None;
    }
    let ip = Ipv4Packet::new_checked(&frame[14..]).ok()?;
    let repr = Ipv4Repr::parse(&ip, &ChecksumCapabilities::default()).ok()?;
    if repr.next_header != IpProtocol::Tcp {
        return None;
    }
    let tcp = TcpPacket::new_checked(ip.payload()).ok()?;
    let t = TcpRepr::parse(
        &tcp,
        &IpAddress::Ipv4(repr.src_addr),
        &IpAddress::Ipv4(repr.dst_addr),
        &ChecksumCapabilities::default(),
    )
    .ok()?;
    Some(Segment {
        src: (repr.src_addr, t.src_port),
        dst: (repr.dst_addr, t.dst_port),
        control: t.control,
        seq: t.seq_number.0,
        ack: t.ack_number.map(|a| a.0),
        payload: t.payload.to_vec(),
    })
}

fn is_announcement(frame: &[u8]) -> bool {
    frame.get(..6) == Some(&BROADCAST[..])
        && frame.get(12..14) == Some(&[8, 6][..])
        && frame.get(20..22) == Some(&[0, 2][..])
}

fn ethernet(dst: [u8; 6], ethertype: [u8; 2], payload: &[u8]) -> Vec<u8> {
    let mut frame = dst.to_vec();
    frame.extend_from_slice(&GUEST_MAC);
    frame.extend_from_slice(&ethertype);
    frame.extend_from_slice(payload);
    frame
}

fn arp_request(for_: Ipv4Addr) -> Vec<u8> {
    let mut arp = vec![0, 1, 8, 0, 6, 4, 0, 1];
    arp.extend_from_slice(&GUEST_MAC);
    arp.extend_from_slice(&GUEST.octets());
    arp.extend_from_slice(&[0; 6]);
    arp.extend_from_slice(&for_.octets());
    ethernet(BROADCAST, [8, 6], &arp)
}

fn ip_frame(src: Ipv4Addr, dst: Ipv4Addr, protocol: IpProtocol, body: &[u8]) -> Vec<u8> {
    let repr = Ipv4Repr {
        src_addr: src,
        dst_addr: dst,
        next_header: protocol,
        payload_len: body.len(),
        hop_limit: 64,
    };
    let mut packet = vec![0; repr.buffer_len() + body.len()];
    let mut ip = Ipv4Packet::new_unchecked(&mut packet[..]);
    repr.emit(&mut ip, &ChecksumCapabilities::default());
    ip.payload_mut().copy_from_slice(body);
    ethernet(MAC, [8, 0], &packet)
}

fn udp_frame(src: (Ipv4Addr, u16), dst: (Ipv4Addr, u16), payload: &[u8]) -> Vec<u8> {
    let mut body = vec![0; 8 + payload.len()];
    let mut udp = UdpPacket::new_unchecked(&mut body[..]);
    UdpRepr {
        src_port: src.1,
        dst_port: dst.1,
    }
    .emit(
        &mut udp,
        &IpAddress::Ipv4(src.0),
        &IpAddress::Ipv4(dst.0),
        payload.len(),
        |b| b.copy_from_slice(payload),
        &ChecksumCapabilities::default(),
    );
    ip_frame(src.0, dst.0, IpProtocol::Udp, &body)
}

fn tcp_frame(
    sport: u16,
    dst: (Ipv4Addr, u16),
    control: TcpControl,
    seq: i32,
    ack: Option<i32>,
    payload: &[u8],
) -> Vec<u8> {
    let repr = TcpRepr {
        src_port: sport,
        dst_port: dst.1,
        control,
        seq_number: TcpSeqNumber(seq),
        ack_number: ack.map(TcpSeqNumber),
        window_len: 65_535,
        window_scale: None,
        max_seg_size: None,
        sack_permitted: false,
        sack_ranges: [None; 3],
        timestamp: None,
        payload,
    };
    let mut body = vec![0; repr.buffer_len()];
    let mut tcp = TcpPacket::new_unchecked(&mut body[..]);
    repr.emit(
        &mut tcp,
        &IpAddress::Ipv4(GUEST),
        &IpAddress::Ipv4(dst.0),
        &ChecksumCapabilities::default(),
    );
    ip_frame(GUEST, dst.0, IpProtocol::Tcp, &body)
}

/// A link on an in-memory wire, its stack running, and the guest's end.
fn wired() -> (Link, Guest, Arc<Lines>, tokio::task::JoinHandle<io::Error>) {
    let (to_relay, from_guest) = mpsc::unbounded_channel();
    let (to_guest, rx) = mpsc::unbounded_channel();
    let wire = Wire {
        from_guest: tokio::sync::Mutex::new(from_guest),
        to_guest,
    };
    let lines = Arc::new(Lines::default());
    let (link, running) = Link::new(Arc::new(wire), Arc::clone(&lines) as Arc<dyn Log>);
    let running = tokio::spawn(running);
    let guest = Guest {
        tx: Some(to_relay),
        rx,
    };
    (link, guest, lines, running)
}

fn claimed() -> (Link, Ports, Guest, Arc<Lines>) {
    let (link, guest, lines, _) = wired();
    let ports = link.claim_seeded(build_link(), 7).unwrap();
    (link, ports, guest, lines)
}

fn run(test: impl Future<Output = ()>) {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .unwrap()
        .block_on(test);
}

/// The guest's side of a handshake to `dst` from `sport`: the relay's
/// sequence number after its SYN-ACK.
async fn connect(guest: &mut Guest, sport: u16, dst: (Ipv4Addr, u16)) -> i32 {
    guest.send(tcp_frame(sport, dst, TcpControl::Syn, 1000, None, b""));
    let mut synack = guest.segment().await;
    // What an earlier connection still sends is passed over.
    while synack.dst != (GUEST, sport) {
        synack = guest.segment().await;
    }
    assert_eq!(synack.control, TcpControl::Syn, "{synack:?}");
    assert_eq!(synack.src, dst);
    assert_eq!(synack.dst, (GUEST, sport));
    assert_eq!(synack.ack, Some(1001));
    let theirs = synack.seq.wrapping_add(1);
    guest.send(tcp_frame(
        sport,
        dst,
        TcpControl::None,
        1001,
        Some(theirs),
        b"",
    ));
    theirs
}

#[test]
fn arp_is_answered_for_the_relay_s_address_alone() {
    run(async {
        let (_link, _ports, mut guest, _) = claimed();
        guest.send(arp_request(RELAY));
        let reply = guest.next().await.unwrap();
        assert_eq!(&reply[..6], &GUEST_MAC);
        assert_eq!(&reply[6..12], &MAC);
        assert_eq!(&reply[12..14], &[8, 6]);
        assert_eq!(&reply[20..22], &[0, 2]);
        assert_eq!(&reply[22..28], &MAC);
        assert_eq!(&reply[28..32], &RELAY.octets());
        assert_eq!(&reply[32..38], &GUEST_MAC);
        assert_eq!(&reply[38..42], &GUEST.octets());

        guest.send(arp_request(Ipv4Addr::new(10, 100, 0, 9)));
        guest.send(arp_request(FAR));
        assert_eq!(guest.next().await, None);
    });
}

#[test]
fn nothing_is_answered_before_the_claim() {
    run(async {
        let (link, mut guest, _, _) = wired();
        guest.send(arp_request(RELAY));
        assert_eq!(guest.next().await, None);
        // The frame read before the claim is not answered after it.
        let _ports = link.claim_seeded(build_link(), 7).unwrap();
        assert_eq!(guest.next().await, None);
        assert!(link.claim_seeded(build_link(), 7).is_err());
    });
}

#[test]
fn the_mac_is_learned_from_the_first_frame_and_broadcast_before() {
    run(async {
        let (_link, ports, mut guest, lines) = claimed();
        let to = SocketAddr::from((GUEST, 4000));
        ports.dns.send(b"before", to).await.unwrap();
        let before = guest.next().await.unwrap();
        assert_eq!(&before[..6], &BROADCAST);
        assert!(lines.0.lock().unwrap().is_empty());

        guest.send(arp_request(Ipv4Addr::new(10, 100, 0, 9)));
        tokio::time::sleep(Duration::from_millis(10)).await;
        ports.dns.send(b"after", to).await.unwrap();
        let after = guest.next().await.unwrap();
        assert_eq!(&after[..6], &GUEST_MAC);
        assert_eq!(
            *lines.0.lock().unwrap(),
            ["build environment MAC 52:54:00:00:00:02"]
        );
        // From the relay's address, port 53, to the peer.
        let ip = Ipv4Packet::new_checked(&after[14..]).unwrap();
        assert_eq!((ip.src_addr(), ip.dst_addr()), (RELAY, GUEST));
        let udp = UdpPacket::new_checked(ip.payload()).unwrap();
        assert_eq!((udp.src_port(), udp.dst_port()), (53, 4000));
        assert_eq!(udp.payload(), b"after");
    });
}

#[test]
fn the_address_is_announced_every_500_ms_for_60_s() {
    run(async {
        let (_link, _ports, mut guest, _) = claimed();
        let start = tokio::time::Instant::now();
        let mut at = Vec::new();
        while let Ok(Some(frame)) =
            tokio::time::timeout(Duration::from_secs(5), guest.rx.recv()).await
        {
            assert!(is_announcement(&frame), "{frame:?}");
            assert_eq!(&frame[28..32], &RELAY.octets());
            assert_eq!(&frame[38..42], &RELAY.octets());
            at.push(start.elapsed().as_millis());
        }
        assert_eq!(at.len(), 120);
        for (i, ms) in at.iter().enumerate() {
            assert_eq!(*ms, 500 * i as u128);
        }
    });
}

#[test]
fn tcp_to_any_address_and_port_is_served_by_port() {
    run(async {
        let (_link, ports, mut guest, _) = claimed();
        for (sport, dst, service) in [
            (40_000, (FAR, 8080), Service::Proxy),
            (40_001, (FAR, 80), Service::Proxy),
            (40_002, (Ipv4Addr::new(1, 2, 3, 4), 443), Service::Intercept),
            (40_003, (RELAY, 8300), Service::Control),
            (40_004, (RELAY, 53), Service::Dns),
        ] {
            let theirs = connect(&mut guest, sport, dst).await;
            let listener = match service {
                Service::Proxy => &ports.proxy,
                Service::Intercept => &ports.intercept,
                Service::Control => &ports.control,
                Service::Dns => &ports.dns_tcp,
            };
            let mut stream = listener.accept().await.unwrap();
            guest.send(tcp_frame(
                sport,
                dst,
                TcpControl::Psh,
                1001,
                Some(theirs),
                b"ping",
            ));
            let mut got = [0; 4];
            stream.read_exact(&mut got).await.unwrap();
            assert_eq!(&got, b"ping");
            stream.write_all(b"pong").await.unwrap();
            let mut data = guest.segment().await;
            while data.payload.is_empty() {
                data = guest.segment().await;
            }
            assert_eq!(data.src, dst);
            assert_eq!(data.payload, b"pong");
        }
    });
}

#[test]
fn a_4_tuple_is_served_again_right_after_its_close() {
    run(async {
        let (_link, ports, mut guest, _) = claimed();
        let dst = (FAR, 80);
        // The guest closes first, then the relay does (its side in
        // TIME-WAIT); each time the same 4-tuple connects again at once.
        for relay_first in [false, true, false] {
            let theirs = connect(&mut guest, 41_000, dst).await;
            let mut stream = ports.proxy.accept().await.unwrap();
            if relay_first {
                drop(stream);
                let fin = guest.segment().await;
                assert_eq!(fin.control, TcpControl::Fin, "{fin:?}");
                let ack = Some(fin.seq.wrapping_add(1));
                guest.send(tcp_frame(41_000, dst, TcpControl::Fin, 1001, ack, b""));
                let last = guest.segment().await;
                assert_eq!((last.control, last.ack), (TcpControl::None, Some(1002)));
            } else {
                let ack = Some(theirs);
                guest.send(tcp_frame(41_000, dst, TcpControl::Fin, 1001, ack, b""));
                let mut rest = Vec::new();
                stream.read_to_end(&mut rest).await.unwrap();
                assert_eq!(rest, b"");
                drop(stream);
                let mut fin = guest.segment().await;
                while fin.control != TcpControl::Fin {
                    fin = guest.segment().await;
                }
                let ack = Some(fin.seq.wrapping_add(1));
                guest.send(tcp_frame(41_000, dst, TcpControl::None, 1002, ack, b""));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });
}

#[test]
fn only_udp_53_at_the_relay_and_67_are_served_and_other_ethertypes_dropped() {
    run(async {
        let (_link, ports, mut guest, _) = claimed();
        guest.send(udp_frame((GUEST, 5000), (FAR, 53), b"far"));
        guest.send(udp_frame((GUEST, 5000), (RELAY, 54), b"port"));
        guest.send(udp_frame((GUEST, 5000), (RELAY, 53), b"dns"));
        guest.send(udp_frame(
            (Ipv4Addr::UNSPECIFIED, 68),
            (Ipv4Addr::BROADCAST, 67),
            b"lease",
        ));
        // IPv6, and an EtherType of no protocol: nothing.
        guest.send(ethernet(MAC, [0x86, 0xdd], &[0x60; 40]));
        guest.send(ethernet(MAC, [0x88, 0xb5], b"x"));
        let (dns, from) = ports.dns.recv().await.unwrap();
        assert_eq!(
            (dns.as_slice(), from),
            (&b"dns"[..], SocketAddr::from((GUEST, 5000)))
        );
        let (lease, from) = ports.lease.recv().await.unwrap();
        assert_eq!(
            (lease.as_slice(), from),
            (&b"lease"[..], SocketAddr::from((Ipv4Addr::UNSPECIFIED, 68)))
        );
        assert_eq!(guest.next().await, None);
        let more = tokio::time::timeout(Duration::from_secs(1), ports.dns.recv()).await;
        assert!(more.is_err());
    });
}

#[test]
fn the_lease_is_served_over_frames() {
    run(async {
        let (_link, ports, mut guest, _) = claimed();
        tokio::spawn(crate::dhcp::serve(Arc::clone(&ports.lease), build_link()));
        let mut discover = vec![0u8; 236];
        discover[0] = 1;
        discover[4..8].copy_from_slice(&[1, 2, 3, 4]);
        discover[28..34].copy_from_slice(&GUEST_MAC);
        discover.extend_from_slice(&[99, 130, 83, 99, 53, 1, 1, 255]);
        guest.send(udp_frame(
            (Ipv4Addr::UNSPECIFIED, 68),
            (Ipv4Addr::BROADCAST, 67),
            &discover,
        ));
        // To the MAC address it came from, though its IP address is the
        // broadcast address (GUEST-4).
        let offer = guest.next().await.unwrap();
        assert_eq!(&offer[..6], &GUEST_MAC);
        let ip = Ipv4Packet::new_checked(&offer[14..]).unwrap();
        assert_eq!((ip.src_addr(), ip.dst_addr()), (RELAY, Ipv4Addr::BROADCAST));
        let udp = UdpPacket::new_checked(ip.payload()).unwrap();
        assert_eq!((udp.src_port(), udp.dst_port()), (67, 68));
        assert_eq!(&udp.payload()[16..20], &GUEST.octets());
    });
}

#[test]
fn a_syn_past_the_bound_gets_a_rst() {
    run(async {
        let (_link, _ports, mut guest, _) = claimed();
        for i in 0..CONNECTIONS {
            let sport = 20_000 + u16::try_from(i).unwrap();
            guest.send(tcp_frame(sport, (FAR, 80), TcpControl::Syn, 1, None, b""));
            assert_eq!(guest.segment().await.control, TcpControl::Syn);
        }
        guest.send(tcp_frame(19_999, (FAR, 80), TcpControl::Syn, 1, None, b""));
        let refused = guest.segment().await;
        assert_eq!(refused.control, TcpControl::Rst);
        assert_eq!(refused.dst, (GUEST, 19_999));
    });
}

#[test]
fn a_link_that_fails_ends_the_stack_with_its_error() {
    run(async {
        let (_link, mut guest, _, running) = wired();
        guest.tx = None;
        let e = running.await.unwrap();
        assert_eq!(e.to_string(), "the guest is gone");
    });
}

#[test]
fn what_the_relay_writes_before_it_lets_go_arrives_whole() {
    run(async {
        let (_link, ports, mut guest, _) = claimed();
        let dst = (FAR, 80);
        connect(&mut guest, 42_000, dst).await;
        let mut stream = ports.proxy.accept().await.unwrap();
        let body: Vec<u8> = (0..70_001u32).map(|i| (i % 251) as u8).collect();
        let sent = body.clone();
        tokio::spawn(async move {
            stream.write_all(&sent).await.unwrap();
            stream.shutdown().await.unwrap();
        });
        let mut got = Vec::new();
        let mut next: Option<i32> = None;
        loop {
            let s = guest.segment().await;
            let start = *next.get_or_insert(s.seq);
            if s.seq == start {
                got.extend_from_slice(&s.payload);
                next = Some(start.wrapping_add(i32::try_from(s.payload.len()).unwrap()));
            }
            let fin = s.control == TcpControl::Fin && s.seq == start;
            let ack = next.unwrap().wrapping_add(i32::from(fin));
            guest.send(tcp_frame(
                42_000,
                dst,
                TcpControl::None,
                1001,
                Some(ack),
                b"",
            ));
            if fin {
                break;
            }
        }
        assert_eq!(got.len(), body.len());
        assert_eq!(got, body);
    });
}
