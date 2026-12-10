//! Syntax stabilized after the Hermit channel (`if let` guards): the build on
//! that channel fails with E0658. Host stable accepts it, which is why the
//! gate builds relay-core on the Hermit channel too.

pub fn case(value: Option<u8>) {
    match value {
        Some(inner) if let Some(next) = inner.checked_add(1) => {
            let _ = next;
        }
        _ => {}
    }
}
