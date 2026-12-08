//! MS-CDP v3 UDP presence for an explicitly supplied local peer.

use bridge_core::BridgeError;
use serde::Serialize;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::time::Duration;
use tokio::net::UdpSocket;

const DISCOVERY_PORT: u16 = 5050;
const HEADER_BYTES: usize = 40;
const MAX_PRESENCE_BYTES: usize = 1024;

#[derive(Debug, Serialize)]
pub struct PresenceHint {
    pub device_name: String,
    pub device_type: u16,
}

pub async fn probe_local_peer(address: Ipv4Addr) -> Result<PresenceHint, BridgeError> {
    if !(address.is_private() || address.is_link_local()) {
        return Err(BridgeError::Protocol(
            "MS-CDP requires an explicitly selected local IPv4 peer".into(),
        ));
    }
    // Presence responses can target UDP 5050 rather than the request's source port.
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, DISCOVERY_PORT)).await?;
    probe(
        socket,
        SocketAddrV4::new(address, DISCOVERY_PORT),
        Duration::from_secs(3),
    )
    .await
}

async fn probe(
    socket: UdpSocket,
    peer: SocketAddrV4,
    timeout: Duration,
) -> Result<PresenceHint, BridgeError> {
    tokio::time::timeout(timeout, async {
        socket.connect(peer).await?;
        socket.send(&presence_request()).await?;
        let mut response = [0u8; MAX_PRESENCE_BYTES + 1];
        loop {
            let count = socket.recv(&mut response).await?;
            if let Some(hint) = decode_presence(&response[..count])? {
                return Ok(hint);
            }
        }
    })
    .await
    .map_err(|_| BridgeError::Protocol("MS-CDP presence timed out".into()))?
}

// MS-CDP 2.2.2.1.1 and 4.1.1. Zero session, no flags, one fragment.
fn presence_request() -> [u8; 43] {
    let mut request = [0; 43];
    request[..6].copy_from_slice(&[0x30, 0x30, 0, 43, 3, 1]);
    request[23] = 1;
    request
}

fn malformed() -> BridgeError {
    BridgeError::Protocol("invalid MS-CDP v3 UDP presence response".into())
}

fn frame_parts(packet: &[u8]) -> Result<(&[u8; HEADER_BYTES], &[u8]), BridgeError> {
    let (header, mut remaining) = packet.split_first_chunk().ok_or_else(malformed)?;
    if packet.len() > MAX_PRESENCE_BYTES
        || header[..2] != [0x30, 0x30]
        || u16::from_be_bytes([header[2], header[3]]) as usize != packet.len()
        || header[4] != 3
    {
        return Err(malformed());
    }
    loop {
        let (tag, length) = match remaining {
            [tag, length, ..] => (*tag, *length as usize),
            _ => return Err(malformed()),
        };
        if tag == 0 {
            if length != 0 {
                return Err(malformed());
            }
            return Ok((header, &remaining[2..]));
        }
        remaining = remaining.get(2 + length..).ok_or_else(malformed)?;
    }
}

// Accept the proximal, unfragmented discovery profile. Identity tails are
// intentionally opaque because a discovery name or salted ID is unauthenticated.
fn decode_presence(packet: &[u8]) -> Result<Option<PresenceHint>, BridgeError> {
    let (header, body) = frame_parts(packet)?;
    if header[5..8] != [1, 0, 0] || header[20..24] != [0, 0, 0, 1] || header[24..40] != [0; 16] {
        return Err(malformed());
    }
    // A peer performing its own discovery may use the same UDP port.
    if body == [0] {
        return Ok(None);
    }
    let [1, 0, mode @ 0..=2, device_hi, device_lo, name_hi, name_lo, fields @ ..] = body else {
        return Err(malformed());
    };
    let name_len = u16::from_be_bytes([*name_hi, *name_lo]) as usize;
    let wire_name = fields.get(..name_len).ok_or_else(malformed)?;
    let (name, tail) = match wire_name.strip_suffix(&[0]) {
        Some(name) => (name, &fields[name_len..]),
        None if fields.get(name_len) == Some(&0) => (wire_name, &fields[name_len + 1..]),
        None => return Err(malformed()),
    };
    let name = std::str::from_utf8(name).map_err(|_| malformed())?;
    if tail.len() < 8 || name.is_empty() || name.chars().any(char::is_control) {
        return Err(malformed());
    }
    if *mode != 1 {
        return Ok(None);
    }
    Ok(Some(PresenceHint {
        device_name: name.to_owned(),
        device_type: u16::from_be_bytes([*device_hi, *device_lo]),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn response() -> Vec<u8> {
        let name = b"QA-Peer";
        let mut packet = presence_request()[..42].to_vec();
        packet.extend_from_slice(&[1, 0, 1, 0, 9, 0, name.len() as u8]);
        packet.extend_from_slice(name);
        packet.extend_from_slice(&[0; 37]); // Terminator, salt and the example's 32-byte hash.
        let size = packet.len() as u16;
        packet[2..4].copy_from_slice(&size.to_be_bytes());
        packet
    }

    #[test]
    fn proximal_connect_examples_use_the_common_frame() {
        // MS-CDP §4.2.1 and §4.2.2 show only the coordinate prefixes.
        // Zero-fill the omitted bytes to check framing, without using them as keys.
        for (session, subtype, nonce, x, y) in [
            (
                1u64,
                [0, 0],
                0x991a_f3cc_7de3_4182u64,
                0x83b5_2da8_f506_d301u64,
                0xa563_f510_30e1_5eb9u64,
            ),
            (
                0x1_8000_0001,
                [1, 1],
                0x188a_cbe0_9f20_3b71,
                0x66d5_2e11_99b2_a491,
                0xb413_faaa_671e_e592,
            ),
        ] {
            let mut packet = [0; 128];
            packet[..6].copy_from_slice(&[0x30, 0x30, 0, 0x80, 3, 2]);
            packet[23] = 1;
            packet[24..32].copy_from_slice(&session.to_be_bytes());
            packet[42..44].copy_from_slice(&[0, 1]); // Proximal connection mode.
            packet[44..46].copy_from_slice(&subtype);
            packet[46..48].copy_from_slice(&[0, 32]);
            packet[48..56].copy_from_slice(&nonce.to_be_bytes());
            packet[56..60].copy_from_slice(&16_384u32.to_be_bytes());
            packet[60..62].copy_from_slice(&[0, 32]);
            packet[62..70].copy_from_slice(&x.to_be_bytes());
            packet[94..96].copy_from_slice(&[0, 32]);
            packet[96..104].copy_from_slice(&y.to_be_bytes());

            let (header, body) = frame_parts(&packet).unwrap();
            assert_eq!(&header[24..32], &session.to_be_bytes());
            assert_eq!(&body[..6], &[0, 1, subtype[0], subtype[1], 0, 32]);
            assert_eq!(&body[6..14], &nonce.to_be_bytes());
            assert_eq!(&body[14..18], &16_384u32.to_be_bytes());
            assert_eq!(&body[18..20], &[0, 32]);
            assert_eq!(&body[52..54], &[0, 32]);
            assert_eq!(body.len(), 86);
            assert!(decode_presence(&packet).is_err());
            assert!(frame_parts(&packet[..127]).is_err());
        }
    }

    #[tokio::test]
    async fn receives_a_proximal_hint_after_other_peer_discovery_messages() {
        let peer = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let std::net::SocketAddr::V4(address) = peer.local_addr().unwrap() else {
            unreachable!()
        };
        let client = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let respond = async {
            let mut request = [255; 64];
            let (length, client) = peer.recv_from(&mut request).await.unwrap();
            assert_eq!(&request[..8], &[48, 48, 0, 43, 3, 1, 0, 0]);
            assert_eq!(length, 43);
            assert_eq!(
                &request[20..length],
                &[0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
            );
            peer.send_to(&presence_request(), client).await.unwrap();
            for mode in [0, 2, 1] {
                let mut datagram = response();
                datagram[44] = mode;
                peer.send_to(&datagram, client).await.unwrap();
            }
        };
        let (found, _) = tokio::join!(
            probe(client, address, Duration::from_secs(1)),
            tokio::time::timeout(Duration::from_secs(1), respond)
        );
        let found = found.unwrap();
        assert_eq!(found.device_name, "QA-Peer");
        assert_eq!(found.device_type, 9);
    }

    #[tokio::test]
    async fn silent_peer_has_a_deadline_and_public_addresses_are_rejected() {
        let silent = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let std::net::SocketAddr::V4(address) = silent.local_addr().unwrap() else {
            unreachable!()
        };
        let client = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        assert!(probe(client, address, Duration::from_millis(30))
            .await
            .unwrap_err()
            .to_string()
            .contains("timed out"));
        assert!(probe_local_peer(Ipv4Addr::new(203, 0, 113, 4))
            .await
            .is_err());
    }

    #[test]
    fn malformed_datagrams_cannot_create_hints() {
        let packet = response();
        for end in 0..packet.len() {
            assert!(decode_presence(&packet[..end]).is_err());
        }
        for (index, value) in [(4, 2), (23, 2), (40, 0xff), (44, 3), (49, 0xff)] {
            let mut damaged = packet.clone();
            damaged[index] = value;
            assert!(decode_presence(&damaged).is_err());
        }
    }
}
