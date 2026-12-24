//! The firewall: the rules of `appliance/firewall.nft`, encoded as nft
//! encodes them and sent to the kernel in one transaction, so that every
//! rule is in force or none is. That file says what each is for, and `cargo
//! xtask appliance check-firewall` holds this one to it.
//!
//! A rule is a list of expressions, run in turn: one loads a value of the
//! packet's into a register, the next compares it and ends the rule when it
//! differs, and the last gives the verdict.

use netlink_sys::protocols::NETLINK_NETFILTER;

use crate::netlink::{ACK, APPEND, Bytes, CREATE, Netlink, REQUEST};

const SUBSYS_NFTABLES: u16 = 10;
const BATCH_BEGIN: u16 = 0x10;
const BATCH_END: u16 = 0x11;
const NEWTABLE: u16 = SUBSYS_NFTABLES << 8;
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
const EQUAL: u32 = 0;
const NOT_EQUAL: u32 = 1;
const TRANSPORT_HEADER: u32 = 2;

const ICMP: u8 = 1;
const TCP: u8 = 6;
const UDP: u8 = 17;
// Conntrack's state bits.
const ESTABLISHED: u32 = 1 << 1;
const RELATED: u32 = 1 << 2;
const NEW: u32 = 1 << 3;

/// One expression: its name and its attributes.
fn expression(name: &str, attributes: &Bytes) -> Bytes {
    // NFTA_LIST_ELEM { NFTA_EXPR_NAME, NFTA_EXPR_DATA }
    let element = Bytes::new().string(1, name).nest(2, attributes);
    Bytes::new().nest(1, &element)
}

/// A value, as an attribute's `NFTA_DATA_VALUE`.
fn value(bytes: &[u8]) -> Bytes {
    Bytes::new().attr(1, bytes)
}

/// Loads a meta key into register 1.
fn meta(key: u32) -> Bytes {
    expression("meta", &Bytes::new().be32(2, key).be32(1, REG_1))
}

/// Compares register 1 with `bytes`.
fn compare(operator: u32, bytes: &[u8]) -> Bytes {
    let attributes = Bytes::new()
        .be32(1, REG_1)
        .be32(2, operator)
        .nest(3, &value(bytes));
    expression("cmp", &attributes)
}

/// The packet came in by, or goes out by, the interface `name`.
fn interface(key: u32, name: &str) -> Bytes {
    // An interface's name is compared whole: 16 bytes, zero-filled.
    let mut whole = name.as_bytes().to_vec();
    whole.resize(16, 0);
    meta(key).then(&compare(EQUAL, &whole))
}

fn protocol(protocol: u8) -> Bytes {
    meta(META_L4PROTO).then(&compare(EQUAL, &[protocol]))
}

/// TCP's or UDP's destination port: two bytes at offset 2 of its header.
fn to_port(transport: u8, port: u16) -> Bytes {
    let load = Bytes::new()
        .be32(1, REG_1)
        .be32(2, TRANSPORT_HEADER)
        .be32(3, 2)
        .be32(4, 2);
    protocol(transport)
        .then(&expression("payload", &load))
        .then(&compare(EQUAL, &port.to_be_bytes()))
}

/// The connection's state is one of `states`.
fn state(states: u32) -> Bytes {
    let zero = 0u32.to_ne_bytes();
    let load = Bytes::new().be32(1, REG_1).be32(2, CT_STATE);
    // Register 1 = (register 1 & states) ^ 0, of four bytes.
    let mask = Bytes::new()
        .be32(1, REG_1)
        .be32(2, REG_1)
        .be32(3, 4)
        .nest(4, &value(&states.to_ne_bytes()))
        .nest(5, &value(&zero));
    expression("ct", &load)
        .then(&expression("bitwise", &mask))
        .then(&compare(NOT_EQUAL, &zero))
}

fn verdict(code: u32) -> Bytes {
    // NFTA_IMMEDIATE_DATA { NFTA_DATA_VERDICT { NFTA_VERDICT_CODE } }
    let data = Bytes::new().nest(2, &Bytes::new().be32(1, code));
    expression(
        "immediate",
        &Bytes::new().be32(1, REG_VERDICT).nest(2, &data),
    )
}

/// To the relay's own address, at the port the packet names.
fn redirect() -> Bytes {
    expression("redir", &Bytes::new())
}

fn masquerade() -> Bytes {
    expression("masq", &Bytes::new())
}

/// The transaction, as its messages are queued.
struct Batch(Netlink);

/// nfgenmsg: the family, the version 0 and a resource id.
fn header(family: u8, resource: u16) -> Bytes {
    Bytes::new().raw(&[family, 0]).raw(&resource.to_be_bytes())
}

impl Batch {
    fn chain(&mut self, name: &str, kind: &str, hook: u32, priority: i32, policy: u32) {
        let hook = Bytes::new().be32(1, hook).attr(2, &priority.to_be_bytes());
        let body = header(NFPROTO_IPV4, 0)
            .string(1, TABLE)
            .string(3, name)
            .nest(4, &hook)
            .be32(5, policy)
            .string(7, kind);
        self.0.queue(
            NEWCHAIN,
            REQUEST | CREATE | ACK,
            &body,
            &format!("the chain {name}"),
        );
    }

    /// Appends the rule `what`, in nft's words, to the chain: the packet is
    /// each of `matches`, and `then` is done with it.
    fn rule(&mut self, chain: &str, what: &str, matches: &[&Bytes], then: &Bytes) {
        let expressions = matches
            .iter()
            .fold(Bytes::new(), |all, one| all.then(one))
            .then(then);
        let body = header(NFPROTO_IPV4, 0)
            .string(1, TABLE)
            .string(2, chain)
            .nest(4, &expressions);
        self.0.queue(
            NEWRULE,
            REQUEST | CREATE | APPEND | ACK,
            &body,
            &format!("the {chain} rule `{what}`"),
        );
    }
}

/// Sets the firewall for the build link `build` and the upstream link
/// `upstream`.
///
/// # Errors
///
/// The rule or chain the kernel refused, and why: nothing of the table is
/// then in force.
pub fn set(build: &str, upstream: &str) -> Result<(), String> {
    let netlink = Netlink::open(NETLINK_NETFILTER)
        .map_err(|e| format!("the netfilter netlink socket: {e}"))?;
    let mut batch = Batch(netlink);
    let edge = header(0, SUBSYS_NFTABLES);
    batch.0.queue(BATCH_BEGIN, REQUEST, &edge, "");
    let table = header(NFPROTO_IPV4, 0).string(1, TABLE);
    batch
        .0
        .queue(NEWTABLE, REQUEST | CREATE | ACK, &table, "the table");

    let from_build = interface(META_IIFNAME, build);
    let from_upstream = interface(META_IIFNAME, upstream);
    let known = state(ESTABLISHED | RELATED);

    batch.chain("forward", "filter", FORWARD, 0, DROP);
    batch.rule(
        "forward",
        "ct state established,related accept",
        &[&known],
        &verdict(ACCEPT),
    );

    batch.chain("prerouting", "nat", PRE_ROUTING, -100, ACCEPT);
    for (name, transport, port) in [
        ("tcp", TCP, 80),
        ("tcp", TCP, 443),
        ("udp", UDP, 53),
        ("tcp", TCP, 53),
    ] {
        batch.rule(
            "prerouting",
            &format!("iifname {build} {name} dport {port} redirect"),
            &[&from_build, &to_port(transport, port)],
            &redirect(),
        );
    }

    batch.chain("input", "filter", LOCAL_IN, 0, ACCEPT);
    batch.rule(
        "input",
        &format!("iifname {build} tcp dport 8300 accept"),
        &[&from_build, &to_port(TCP, 8300)],
        &verdict(ACCEPT),
    );
    batch.rule(
        "input",
        &format!("iifname {build} tcp dport 8301 drop"),
        &[&from_build, &to_port(TCP, 8301)],
        &verdict(DROP),
    );
    batch.rule(
        "input",
        &format!("iifname {build} meta l4proto icmp drop"),
        &[&from_build, &protocol(ICMP)],
        &verdict(DROP),
    );
    batch.rule(
        "input",
        &format!("iifname {upstream} ct state established,related accept"),
        &[&from_upstream, &known],
        &verdict(ACCEPT),
    );
    batch.rule(
        "input",
        &format!("iifname {upstream} tcp dport 8301 ct state new accept"),
        &[&from_upstream, &to_port(TCP, 8301), &state(NEW)],
        &verdict(ACCEPT),
    );
    batch.rule(
        "input",
        &format!("iifname {upstream} drop"),
        &[&from_upstream],
        &verdict(DROP),
    );

    batch.chain("postrouting", "nat", POST_ROUTING, 100, ACCEPT);
    batch.rule(
        "postrouting",
        &format!("oifname {upstream} masquerade"),
        &[&interface(META_OIFNAME, upstream)],
        &masquerade(),
    );

    batch.0.queue(BATCH_END, REQUEST, &edge, "");
    batch.0.send()
}
