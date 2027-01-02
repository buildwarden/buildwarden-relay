use std::net::{IpAddr, Ipv4Addr};

use super::{Action, TYPE_A, TYPE_AAAA, addresses, handle, query, servfail, truncated, with_id};

const RELAY: Ipv4Addr = Ipv4Addr::new(10, 100, 0, 1);

fn ask(name: &str, qtype: u16) -> Vec<u8> {
    let mut q = query(0x1234, name, qtype).unwrap();
    // As a stub sends it: RD set, CD set.
    q[3] |= 0x10;
    q
}

#[test]
fn answers_the_reserved_names_itself() {
    for name in ["artifacts", "cwd", "ARTIFACTS", "Cwd."] {
        let q = ask(name, TYPE_A);
        let Action::Reply(r) = handle(&q, RELAY) else {
            panic!("{name}: not answered");
        };
        assert_eq!(r[..2], [0x12, 0x34]);
        assert_eq!(r[2], 0x81, "QR and RD");
        assert_eq!(r[3], 0x10, "CD kept, NOERROR");
        assert_eq!(r[4..12], [0, 1, 0, 1, 0, 0, 0, 0]);
        assert_eq!(r[12..q.len()], q[12..]);
        assert_eq!(
            r[q.len()..],
            [0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 0, 0, 4, 10, 100, 0, 1]
        );
    }
    let q = ask("cwd", TYPE_AAAA);
    let Action::Reply(r) = handle(&q, RELAY) else {
        panic!("not answered");
    };
    assert_eq!((r[3] & 0x0f, &r[4..12]), (0, &[0, 1, 0, 0, 0, 0, 0, 0][..]));
    assert_eq!(r.len(), q.len());
}

#[test]
fn forwards_everything_else() {
    for name in [
        "example.com",
        "artifacts.example",
        "cwd.local",
        "artifactsx",
    ] {
        assert_eq!(handle(&ask(name, TYPE_A), RELAY), Action::Forward, "{name}");
    }
}

#[test]
fn refuses_what_is_not_one_query() {
    assert_eq!(handle(&[0; 11], RELAY), Action::Drop);
    let mut response = ask("cwd", TYPE_A);
    response[2] |= 0x80;
    assert_eq!(handle(&response, RELAY), Action::Drop);
    let rcode = |a: Action| match a {
        Action::Reply(r) => r[3] & 0x0f,
        other => panic!("{other:?}"),
    };
    let mut two = ask("cwd", TYPE_A);
    two[5] = 2;
    assert_eq!(rcode(handle(&two, RELAY)), 1);
    let mut notify = ask("cwd", TYPE_A);
    notify[2] |= 4 << 3;
    assert_eq!(rcode(handle(&notify, RELAY)), 4);
    let mut cut = ask("cwd", TYPE_A);
    cut.truncate(cut.len() - 3);
    assert_eq!(rcode(handle(&cut, RELAY)), 1);
    let mut loop_ = ask("cwd", TYPE_A);
    loop_[12..14].copy_from_slice(&[0xc0, 0x0c]);
    assert_eq!(rcode(handle(&loop_, RELAY)), 1);
}

#[test]
fn fails_and_forwards_with_the_build_id() {
    let q = ask("example.com", TYPE_A);
    let f = servfail(&q);
    assert_eq!(f[..2], [0x12, 0x34]);
    assert_eq!(f[3] & 0x0f, 2);
    assert_eq!(f[12..], q[12..]);
    let mut answer = q.clone();
    answer[..2].copy_from_slice(&[9, 9]);
    answer[2] |= 0x82;
    assert_eq!(with_id(&answer, &q)[..2], [0x12, 0x34]);
    assert!(truncated(&answer));
    assert!(!truncated(&q));
}

fn answer_to(q: &[u8], records: &[(u16, &[u8])]) -> Vec<u8> {
    let mut a = q.to_vec();
    a[2] |= 0x80;
    a[7] = u8::try_from(records.len()).unwrap();
    for (rtype, data) in records {
        a.extend_from_slice(&[0xc0, 0x0c]);
        a.extend_from_slice(&rtype.to_be_bytes());
        a.extend_from_slice(&[0, 1, 0, 0, 0, 60, 0, u8::try_from(data.len()).unwrap()]);
        a.extend_from_slice(data);
    }
    a
}

#[test]
fn reads_the_relays_own_lookups() {
    let q = query(7, "example.com.", TYPE_A).unwrap();
    assert_eq!(q[12..], *b"\x07example\x03com\x00\x00\x01\x00\x01");
    let a = answer_to(
        &q,
        &[
            (5, b"\x03www\xc0\x0c"),
            (TYPE_A, &[192, 0, 2, 1]),
            (TYPE_A, &[192, 0, 2, 2]),
        ],
    );
    assert_eq!(
        addresses(&a, &q).unwrap(),
        [IpAddr::from([192, 0, 2, 1]), IpAddr::from([192, 0, 2, 2])]
    );
    let q6 = query(8, "example.com", TYPE_AAAA).unwrap();
    let a6 = answer_to(
        &q6,
        &[(
            TYPE_AAAA,
            &[0x20, 1, 0xd, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1],
        )],
    );
    assert_eq!(
        addresses(&a6, &q6).unwrap(),
        ["2001:db8::1".parse::<IpAddr>().unwrap()]
    );
    let mut other_id = a.clone();
    other_id[1] = 99;
    assert!(addresses(&other_id, &q).is_err());
    let mut nxdomain = a.clone();
    nxdomain[3] |= 3;
    assert!(
        addresses(&nxdomain, &q)
            .unwrap_err()
            .contains("response code 3")
    );
    let bad = answer_to(&q, &[(TYPE_A, &[1, 2, 3])]);
    assert!(addresses(&bad, &q).is_err());
    let mut cut = a;
    cut.pop();
    assert!(addresses(&cut, &q).is_err());
    for name in [
        "",
        ".",
        "a..b",
        &"a".repeat(64),
        &format!("{}.com", "a.".repeat(130)),
    ] {
        assert!(query(1, name, TYPE_A).is_err(), "{name}");
    }
}
