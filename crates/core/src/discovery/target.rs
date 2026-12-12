// SPDX-License-Identifier: GPL-3.0-or-later

//! What the user typed to say where the printer is: one address, or one small private network
//! to look through. Nothing but a typed entry reaches a network sweep through here.

use super::sweep::Iface;
use std::net::{IpAddr, Ipv4Addr};

/// The longest network a typed entry may name: a /24.
const SHORTEST_PREFIX: u32 = 24;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// One printer's address.
    Address(IpAddr),
    /// A private IPv4 network of at most 254 hosts, as the sweep's interface form.
    Network(Iface),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetError {
    /// Not an address and not a network in either accepted form.
    Unreadable,
    /// A network outside private ranges, or shorter than a /24.
    Refused(Refusal),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    Public,
    TooWide,
}

impl std::fmt::Display for TargetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TargetError::Unreadable => f.write_str("not an address or a network"),
            TargetError::Refused(Refusal::Public) => {
                f.write_str("only a private network can be searched")
            }
            TargetError::Refused(Refusal::TooWide) => {
                f.write_str("a network wider than a /24 is too large to search")
            }
        }
    }
}

/// `192.168.30.0/24`, `192.168.30.x` or a plain address. A network entry is checked as a
/// network: a plain address is never widened into one.
pub fn parse_target(text: &str) -> Result<Target, TargetError> {
    let text = text.trim();
    if let Some((addr, prefix)) = text.split_once('/') {
        let ip: Ipv4Addr = addr.trim().parse().map_err(|_| TargetError::Unreadable)?;
        let prefix: u32 = prefix.trim().parse().map_err(|_| TargetError::Unreadable)?;
        return network(ip, prefix);
    }
    if let Some(stem) = text.strip_suffix(".x").or_else(|| text.strip_suffix(".X")) {
        let ip: Ipv4Addr = format!("{stem}.0")
            .parse()
            .map_err(|_| TargetError::Unreadable)?;
        return network(ip, SHORTEST_PREFIX);
    }
    text.parse::<IpAddr>()
        .map(Target::Address)
        .map_err(|_| TargetError::Unreadable)
}

fn network(ip: Ipv4Addr, prefix: u32) -> Result<Target, TargetError> {
    if prefix > 30 {
        return Err(TargetError::Unreadable);
    }
    if prefix < SHORTEST_PREFIX {
        return Err(TargetError::Refused(Refusal::TooWide));
    }
    if !ip.is_private() {
        return Err(TargetError::Refused(Refusal::Public));
    }
    let mask = Ipv4Addr::from(u32::MAX << (32 - prefix));
    let net = Ipv4Addr::from(u32::from(ip) & u32::from(mask));
    Ok(Target::Network(Iface { ip: net, mask }))
}
