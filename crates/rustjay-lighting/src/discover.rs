//! Art-Net node discovery: broadcast an ArtPoll, collect the ArtPollReplies.

use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

use crate::artnet::{ARTNET_PORT, ArtNode, build_artpoll, parse_artpollreply};

/// The Art-Net nodes on the network that answer an ArtPoll within `timeout`.
pub fn discover(timeout: Duration) -> io::Result<Vec<ArtNode>> {
    discover_at(
        SocketAddr::new(Ipv4Addr::BROADCAST.into(), ARTNET_PORT),
        timeout,
    )
}

/// [`discover`], polling `target`. Replies come back to port 6454, where the
/// poll is sent from; a node answering several times (one per bind index)
/// is merged into one.
pub fn discover_at(target: SocketAddr, timeout: Duration) -> io::Result<Vec<ArtNode>> {
    let socket = crate::rx_socket(SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), ARTNET_PORT))?;
    socket.set_broadcast(true)?;
    socket.send_to(&build_artpoll(), target)?;
    let deadline = Instant::now() + timeout;
    let mut nodes: Vec<ArtNode> = Vec::new();
    let mut buf = [0u8; 1024];
    while Instant::now() < deadline {
        match socket.recv_from(&mut buf) {
            Ok((len, _)) => {
                let Some(node) = parse_artpollreply(&buf[..len]) else {
                    continue;
                };
                match nodes.iter_mut().find(|known| known.ip == node.ip) {
                    Some(known) => {
                        for universe in node.universes {
                            if !known.universes.contains(&universe) {
                                known.universes.push(universe);
                            }
                        }
                    }
                    None => nodes.push(node),
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(e) => return Err(e),
        }
    }
    Ok(nodes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::artnet::tests::artpollreply;
    use std::net::UdpSocket;

    #[test]
    fn a_node_answering_the_poll_is_found_once_with_all_its_universes() {
        let node = UdpSocket::bind("127.0.0.1:0").unwrap();
        node.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let address = node.local_addr().unwrap();
        let responder = std::thread::spawn(move || {
            let mut buf = [0u8; 64];
            let (len, poller) = node.recv_from(&mut buf).expect("an ArtPoll");
            assert_eq!(&buf[..len], build_artpoll());
            // Two bind indexes: ports 1–2, then port 3.
            node.send_to(&artpollreply([127, 0, 0, 1], "Node", 0, 0, &[0, 1]), poller)
                .unwrap();
            node.send_to(&artpollreply([127, 0, 0, 1], "Node", 0, 0, &[2]), poller)
                .unwrap();
        });
        let nodes = discover_at(address, Duration::from_millis(400)).unwrap();
        responder.join().unwrap();
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].short_name, "Node");
        assert_eq!(nodes[0].universes, [0, 1, 2]);
    }
}
