//! Art-Net (ArtDMX) packet build + parse.
//!
//! Ported from stageLX's `stagelx-io::artnet`, trimmed to the pure packet layer.
//! Universe is a flat `u16`; Art-Net's 15-bit PortAddress occupies the low 15
//! bits (low byte + `(>>8) & 0x7F` high byte = Net/Subnet/Universe nibbles).
//! Unlike stageLX, the builder takes a per-universe `sequence` byte.

pub const ARTNET_PORT: u16 = 6454;

/// Build an ArtDMX packet (18-byte header + 512 data bytes).
///
/// `port_address` is the 15-bit Art-Net PortAddress (Net/Subnet/Universe). A
/// non-zero `sequence` lets receivers detect out-of-order packets; pass 0 to
/// disable sequencing for a universe.
pub fn build_artdmx(port_address: u16, sequence: u8, data: &[u8; 512]) -> Vec<u8> {
    let mut pkt = Vec::with_capacity(18 + 512);
    pkt.extend_from_slice(b"Art-Net\0");
    pkt.push(0x00);
    pkt.push(0x50); // OpCode ArtDMX = 0x5000 (little-endian)
    pkt.push(0x00);
    pkt.push(14); // ProtVer 14 (big-endian)
    pkt.push(sequence);
    pkt.push(0); // Physical
    pkt.push((port_address & 0xFF) as u8);
    pkt.push(((port_address >> 8) & 0x7F) as u8);
    pkt.push(0x02);
    pkt.push(0x00); // Length 512 (big-endian)
    pkt.extend_from_slice(data);
    pkt
}

/// Parse an ArtDMX packet. Returns `(port_address, sequence, dmx_data)` or
/// `None` if the buffer is not a valid ArtDMX packet.
pub fn parse_artdmx(buf: &[u8]) -> Option<(u16, u8, &[u8])> {
    if buf.len() < 18 || &buf[..8] != b"Art-Net\0" {
        return None;
    }
    let opcode = u16::from_le_bytes([buf[8], buf[9]]);
    if opcode != 0x5000 {
        return None;
    }
    let sequence = buf[12];
    let port_address = (buf[14] as u16) | ((buf[15] as u16 & 0x7F) << 8);
    let length = u16::from_be_bytes([buf[16], buf[17]]) as usize;
    if length == 0 || buf.len() < 18 + length {
        return None;
    }
    Some((port_address, sequence, &buf[18..18 + length]))
}

/// Build an ArtPoll: asks every node on the network to answer with an
/// ArtPollReply.
pub fn build_artpoll() -> Vec<u8> {
    let mut pkt = header(0x2000);
    pkt.push(0); // Flags: reply once, no diagnostics
    pkt.push(0); // DiagPriority
    pkt
}

/// Build an ArtSync: nodes holding ArtDMX output it all at once on receipt.
pub fn build_artsync() -> Vec<u8> {
    let mut pkt = header(0x5200);
    pkt.extend_from_slice(&[0, 0]); // Aux1, Aux2
    pkt
}

fn header(opcode: u16) -> Vec<u8> {
    let mut pkt = Vec::with_capacity(14);
    pkt.extend_from_slice(b"Art-Net\0");
    pkt.extend_from_slice(&opcode.to_le_bytes());
    pkt.extend_from_slice(&[0, 14]); // ProtVer 14 (big-endian)
    pkt
}

/// A node that answered an ArtPoll.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtNode {
    pub ip: std::net::Ipv4Addr,
    pub short_name: String,
    pub long_name: String,
    /// The 15-bit PortAddress of each port that outputs DMX.
    pub universes: Vec<u16>,
}

/// Parse an ArtPollReply. Returns `None` for anything else.
pub fn parse_artpollreply(buf: &[u8]) -> Option<ArtNode> {
    if buf.len() < 194 || &buf[..8] != b"Art-Net\0" || buf[8..10] != [0x00, 0x21] {
        return None;
    }
    let text = |bytes: &[u8]| {
        let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
        String::from_utf8_lossy(&bytes[..end]).trim().to_string()
    };
    let (net, subnet) = (u16::from(buf[18] & 0x7F), u16::from(buf[19] & 0x0F));
    let ports = usize::from(buf[173]).min(4);
    Some(ArtNode {
        ip: std::net::Ipv4Addr::new(buf[10], buf[11], buf[12], buf[13]),
        short_name: text(&buf[26..44]),
        long_name: text(&buf[44..108]),
        universes: (0..ports)
            .filter(|&port| buf[174 + port] & 0x80 != 0)
            .map(|port| net << 8 | subnet << 4 | u16::from(buf[190 + port] & 0x0F))
            .collect(),
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// An ArtPollReply as a node sends it: one output port per `outputs` entry.
    pub(crate) fn artpollreply(
        ip: [u8; 4],
        name: &str,
        net: u8,
        subnet: u8,
        outputs: &[u8],
    ) -> Vec<u8> {
        let mut pkt = vec![0u8; 239];
        pkt[..8].copy_from_slice(b"Art-Net\0");
        pkt[8..10].copy_from_slice(&[0x00, 0x21]);
        pkt[10..14].copy_from_slice(&ip);
        pkt[14..16].copy_from_slice(&ARTNET_PORT.to_le_bytes());
        pkt[18] = net;
        pkt[19] = subnet;
        pkt[26..26 + name.len()].copy_from_slice(name.as_bytes());
        pkt[44..44 + name.len()].copy_from_slice(name.as_bytes());
        pkt[173] = outputs.len() as u8;
        for (port, universe) in outputs.iter().enumerate() {
            pkt[174 + port] = 0x80; // outputs DMX
            pkt[190 + port] = *universe;
        }
        pkt
    }

    #[test]
    fn artpoll_and_artsync_layouts() {
        assert_eq!(build_artpoll(), b"Art-Net\0\x00\x20\x00\x0e\x00\x00");
        assert_eq!(build_artsync(), b"Art-Net\0\x00\x52\x00\x0e\x00\x00");
    }

    #[test]
    fn artpollreply_gives_the_node_and_its_output_universes() {
        let mut pkt = artpollreply([2, 0, 0, 7], "Pixel Node", 1, 3, &[0, 1, 15]);
        // An input-only fourth port is not an output universe.
        pkt[173] = 4;
        pkt[177] = 0x40;
        let node = parse_artpollreply(&pkt).expect("valid reply");
        assert_eq!(node.ip, std::net::Ipv4Addr::new(2, 0, 0, 7));
        assert_eq!(node.short_name, "Pixel Node");
        assert_eq!(node.universes, [0x130, 0x131, 0x13F]);
        assert!(parse_artpollreply(&build_artpoll()).is_none());
        assert!(parse_artpollreply(&pkt[..100]).is_none());
    }

    #[test]
    fn build_artdmx_layout_is_correct() {
        let mut data = [0u8; 512];
        data[0] = 9;
        data[511] = 5;
        let pkt = build_artdmx(0x0102, 3, &data);

        assert_eq!(pkt.len(), 18 + 512);
        assert_eq!(&pkt[..8], b"Art-Net\0");
        // OpCode ArtDMX 0x5000 LE.
        assert_eq!(&pkt[8..10], &[0x00, 0x50]);
        // ProtVer 14 BE.
        assert_eq!(&pkt[10..12], &[0x00, 14]);
        // Sequence, physical.
        assert_eq!(pkt[12], 3);
        assert_eq!(pkt[13], 0);
        // PortAddress: low byte then high (15-bit).
        assert_eq!(pkt[14], 0x02);
        assert_eq!(pkt[15], 0x01);
        // Length 512 BE.
        assert_eq!(&pkt[16..18], &[0x02, 0x00]);
        // Data.
        assert_eq!(pkt[18], 9);
        assert_eq!(pkt[18 + 511], 5);
    }

    #[test]
    fn high_universe_bit15_is_masked() {
        // 0x8000 sets bit 15, which is not part of the PortAddress.
        let pkt = build_artdmx(0x8123, 0, &[0u8; 512]);
        assert_eq!(pkt[14], 0x23);
        assert_eq!(pkt[15], 0x01); // 0x81 & 0x7F = 0x01
    }

    #[test]
    fn parse_roundtrip() {
        let mut data = [0u8; 512];
        for (i, b) in data.iter_mut().enumerate() {
            *b = (i % 256) as u8;
        }
        let pkt = build_artdmx(300, 11, &data);
        let (addr, seq, parsed) = parse_artdmx(&pkt).expect("valid packet");
        assert_eq!(addr, 300);
        assert_eq!(seq, 11);
        assert_eq!(parsed, &data[..]);
    }

    #[test]
    fn parse_rejects_garbage() {
        assert!(parse_artdmx(&[0u8; 4]).is_none());
        assert!(parse_artdmx(&[0xffu8; 530]).is_none());
    }
}
