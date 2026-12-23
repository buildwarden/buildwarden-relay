//! The firewall: the appliance's rules, as one nftables table sent to the
//! kernel in one transaction. Either every rule is in force or none is.
//!
//! In nft's own words, with `eth0` the build link and `eth1` the upstream:
//!
//! ```text
//! table ip relay {
//!   chain forward     { type filter hook forward priority 0; policy drop;
//!                       ct state established,related accept }
//!   chain prerouting  { type nat hook prerouting priority -100;
//!                       iifname eth0 tcp dport 80  redirect
//!                       iifname eth0 tcp dport 443 redirect
//!                       iifname eth0 udp dport 53  redirect
//!                       iifname eth0 tcp dport 53  redirect }
//!   chain input       { type filter hook input priority 0; policy accept;
//!                       iifname eth0 tcp dport 8300 accept
//!                       iifname eth0 tcp dport 8301 drop
//!                       iifname eth0 meta l4proto icmp drop
//!                       iifname eth1 ct state established,related accept
//!                       iifname eth1 tcp dport 8301 ct state new accept
//!                       iifname eth1 drop }
//!   chain postrouting { type nat hook postrouting priority 100;
//!                       oifname eth1 masquerade }
//! }
//! ```
//!
//! They are the rules of the appliance's init script (the Go relay's),
//! with nftables' own matches in place of iptables'.

use crate::netlink::{ACK, APPEND, Bytes, CREATE, Netlink, REQUEST};

const NETLINK_NETFILTER: isize = 12;
const SUBSYS_NFTABLES: u16 = 10;
const BATCH_BEGIN: u16 = 0x10;
const BATCH_END: u16 = 0x11;
const NEWTABLE: u16 = (SUBSYS_NFTABLES << 8) | 0;
const NEWCHAIN: u16 = (SUBSYS_NFTABLES << 8) | 3;
const NEWRULE: u16 = (SUBSYS_NFTABLES << 8) | 6;
const NFPROTO_IPV4: u8 = 2;

const TABLE: &str = "relay";

// Hooks and verdicts.
const PRE_ROUTING: u32 = 0;
const LOCAL_IN: u32 = 1;
const FORWARD: u32 = 2;
const POST_ROUTING: u32 = 4;
const DROP: u32 = 0;
const ACCEPT: u32 = 1;

// Registers, meta and conntrack keys, and comparison operators.
const REG_VERDICT: u32 = 0;
const REG_1: u32 = 1;
const META_IIFNAME: u32 = 6;
const META_OIFNAME: u32 = 7;
const META_L4PROTO: u32 = 16;
const CT_STATE: u32 = 0;
const EQ: u32 = 0;
const NEQ: u32 = 1;
const TRANSPORT_HEADER: u32 = 2;

const ICMP: u8 = 1;
const TCP: u8 = 6;
const UDP: u8 = 17;
// Conntrack's state bits.
const ESTABLISHED: u32 = 1 << 1;
const RELATED: u32 = 1 << 2;
const NEW: u32 = 1 << 3;

/// One expression of a rule: its name and its attributes.
fn expr(name: &str, data: Bytes) -> Bytes {
    // NFTA_LIST_ELEM { NFTA_EXPR_NAME, NFTA_EXPR_DATA }
    Bytes::default().nest(1, Bytes::default().string(1, name).nest(2, data))
}

/// A value, as NFTA_DATA_VALUE in the attribute `kind`.
fn value(kind: u16, bytes: &[u8]) -> Bytes {
    Bytes::default().nest(kind, Bytes::default().attr(1, bytes))
}

/// Loads a meta key into register 1.
fn meta(key: u32) -> Bytes {
    expr("meta", Bytes::default().be32(2, key).be32(1, REG_1))
}

/// Compares register 1 with `bytes`.
fn cmp(op: u32, bytes: &[u8]) -> Bytes {
    let data = Bytes::default().be32(1, REG_1).be32(2, op);
    expr("cmp", Bytes(data.0.into_iter().chain(value(3, bytes).0).collect()))
}

/// The packet came in by (or goes out by) the interface `name`.
fn interface(key: u32, name: &str) -> Vec<Bytes> {
    // An interface name is compared whole: 16 bytes, zero-filled.
    let mut padded = [0; 16];
    padded[..name.len()].copy_from_slice(name.as_bytes());
    vec![meta(key), cmp(EQ, &padded)]
}

fn protocol(protocol: u8) -> Vec<Bytes> {
    vec![meta(META_L4PROTO), cmp(EQ, &[protocol])]
}

/// The destination port, of TCP or UDP: two bytes at offset 2 of the
/// transport header.
fn dport(port: u16) -> Vec<Bytes> {
    let load = Bytes::default()
        .be32(1, REG_1)
        .be32(2, TRANSPORT_HEADER)
        .be32(3, 2)
        .be32(4, 2);
    vec![expr("payload", load), cmp(EQ, &port.to_be_bytes())]
}

/// The connection's state is one of `states`.
fn ct_state(states: u32) -> Vec<Bytes> {
    let load = Bytes::default().be32(1, REG_1).be32(2, CT_STATE);
    let mask = Bytes::default().be32(1, REG_1).be32(2, REG_1).be32(3, 4);
    let mask = Bytes(
        mask.0
            .into_iter()
            .chain(value(4, &states.to_ne_bytes()).0)
            .chain(value(5, &0u32.to_ne_bytes()).0)
            .collect(),
    );
    vec![expr("ct", load), expr("bitwise", mask), cmp(NEQ, &0u32.to_ne_bytes())]
}

fn verdict(code: u32) -> Vec<Bytes> {
    // NFTA_IMMEDIATE_DATA { NFTA_DATA_VERDICT { NFTA_VERDICT_CODE } }
    let data = Bytes::default().be32(1, REG_VERDICT).nest(
        2,
        Bytes::default().nest(2, Bytes::default().be32(1, code)),
    );
    vec![expr("immediate", data)]
}

fn redirect() -> Vec<Bytes> {
    vec![expr("redir", Bytes::default())]
}

fn masquerade() -> Vec<Bytes> {
    vec![expr("masq", Bytes::default())]
}

struct Batch(Netlink);

impl Batch {
    fn family(family: u8, res_id: u16) -> Bytes {
        // nfgenmsg: family, version, resource id (network byte order).
        Bytes::default().raw(&[family, 0]).raw(&res_id.to_be_bytes())
    }

    fn chain(&mut self, name: &str, kind: &str, hook: u32, priority: i32, policy: u32) {
        let body = Self::family(NFPROTO_IPV4, 0)
            .string(1, TABLE)
            .string(3, name)
            .nest(
                4,
                Bytes::default()
                    .be32(1, hook)
                    .attr(2, &priority.to_be_bytes()),
            )
            .be32(5, policy)
            .string(7, kind);
        self.0
            .queue(NEWCHAIN, REQUEST | CREATE | ACK, &body, &format!("the chain {name}"));
    }

    fn rule(&mut self, chain: &str, what: &str, parts: &[Vec<Bytes>]) {
        let mut expressions = Bytes::default();
        for expression in parts.iter().flatten() {
            expressions.0.extend_from_slice(&expression.0);
        }
        let body = Self::family(NFPROTO_IPV4, 0)
            .string(1, TABLE)
            .string(2, chain)
            .nest(4, expressions);
        self.0.queue(
            NEWRULE,
            REQUEST | CREATE | APPEND | ACK,
            &body,
            &format!("the rule \"{what}\" of {chain}"),
        );
    }
}

/// Sets the firewall for the build link `build` and the upstream link
/// `upstream`.
///
/// # Errors
///
/// What the kernel refused: nothing of the table is then in force.
pub fn set(build: &str, upstream: &str) -> Result<(), String> {
    let netlink =
        Netlink::open(NETLINK_NETFILTER).map_err(|e| format!("the netfilter netlink socket: {e}"))?;
    let mut batch = Batch(netlink);
    let begin = Batch::family(0, SUBSYS_NFTABLES);
    batch.0.queue(BATCH_BEGIN, REQUEST, &begin, "");
    let table = Batch::family(NFPROTO_IPV4, 0).string(1, TABLE);
    batch
        .0
        .queue(NEWTABLE, REQUEST | CREATE | ACK, &table, "the table");

    let from_build = || interface(META_IIFNAME, build);
    let from_upstream = || interface(META_IIFNAME, upstream);
    let tcp = |port| [protocol(TCP), dport(port)].concat_parts();

    // Nothing is forwarded for the build: only what belongs to a
    // connection the relay's redirects made.
    batch.chain("forward", "filter", FORWARD, 0, DROP);
    batch.rule(
        "forward",
        "ct state established,related accept",
        &[ct_state(ESTABLISHED | RELATED), verdict(ACCEPT)],
    );

    // What the build sends to any address on these ports comes to the
    // relay's own.
    batch.chain("prerouting", "nat", PRE_ROUTING, -100, ACCEPT);
    for (name, proto, port) in [("tcp", TCP, 80), ("tcp", TCP, 443), ("udp", UDP, 53), ("tcp", TCP, 53)] {
        batch.rule(
            "prerouting",
            &format!("iifname {build} {name} dport {port} redirect"),
            &[from_build(), protocol(proto), dport(port), redirect()],
        );
    }

    batch.chain("input", "filter", LOCAL_IN, 0, ACCEPT);
    // The build may reach the control plane, never the claim port.
    batch.rule(
        "input",
        &format!("iifname {build} tcp dport 8300 accept"),
        &[from_build(), tcp(8300), verdict(ACCEPT)],
    );
    batch.rule(
        "input",
        &format!("iifname {build} tcp dport 8301 drop"),
        &[from_build(), tcp(8301), verdict(DROP)],
    );
    batch.rule(
        "input",
        &format!("iifname {build} icmp drop"),
        &[from_build(), protocol(ICMP), verdict(DROP)],
    );
    // The upstream side reaches the claim port and nothing else, but for
    // the replies to the relay's own connections (GUEST-57).
    batch.rule(
        "input",
        &format!("iifname {upstream} ct state established,related accept"),
        &[from_upstream(), ct_state(ESTABLISHED | RELATED), verdict(ACCEPT)],
    );
    batch.rule(
        "input",
        &format!("iifname {upstream} tcp dport 8301 ct state new accept"),
        &[from_upstream(), tcp(8301), ct_state(NEW), verdict(ACCEPT)],
    );
    batch.rule(
        "input",
        &format!("iifname {upstream} drop"),
        &[from_upstream(), verdict(DROP)],
    );

    batch.chain("postrouting", "nat", POST_ROUTING, 100, ACCEPT);
    batch.rule(
        "postrouting",
        &format!("oifname {upstream} masquerade"),
        &[interface(META_OIFNAME, upstream), masquerade()],
    );

    let end = Batch::family(0, SUBSYS_NFTABLES);
    batch.0.queue(BATCH_END, REQUEST, &end, "");
    batch.0.send()
}

/// Two lists of expressions as one.
trait ConcatParts {
    fn concat_parts(self) -> Vec<Bytes>;
}

impl ConcatParts for [Vec<Bytes>; 2] {
    fn concat_parts(self) -> Vec<Bytes> {
        self.into_iter().flatten().collect()
    }
}
