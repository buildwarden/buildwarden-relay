//! The appliance's init: the first process of the relay's VM and, with the
//! relay, its only one (docs/running.md, "The appliance"). There is no shell
//! and no other program in the image. It is the trust boundary: nothing in
//! the build environment reaches it.
//!
//! It is a library beside its `main` so that `cargo xtask appliance
//! check-firewall` can set the very rules the image sets, in a network
//! namespace.

#![forbid(unsafe_code)]

pub mod dhcp;
pub mod keys;
pub mod seed;

#[cfg(target_os = "linux")]
pub mod boot;
#[cfg(target_os = "linux")]
mod end;
#[cfg(target_os = "linux")]
pub mod firewall;
#[cfg(target_os = "linux")]
mod lease;
#[cfg(target_os = "linux")]
mod links;
#[cfg(target_os = "linux")]
mod netlink;
