//! genshin-lab: the decoder of the game's traffic, but a broken packet does not end the program.
//!
//! The library trusts the lengths written inside a packet and panics when they lie, and anybody in the
//! network can send such a packet. Without a window that is the end of the process, and the stash comes
//! only after the next login.

use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind};

use auto_artifactarium::{GamePacket, GameSniffer};

use crate::quiet::{Repeats, before};
use crate::stream::Stream;

pub struct Decoder {
    stream: Stream,
    sniffer: GameSniffer,
    said: Repeats,
}

impl Decoder {
    pub fn new(sniffer: GameSniffer) -> Self {
        Self {
            stream: Stream::default(),
            sniffer,
            said: Repeats::default(),
        }
    }

    /// Packets of the server that the capture missed since the login.
    pub fn missed(&self) -> u64 {
        self.stream.missed()
    }

    /// Is it from the server, and what is in it. One packet may let several go that waited for it; a
    /// packet that waits itself counts as one that can't be read.
    pub fn receive(&mut self, packet: Vec<u8>) -> Vec<(bool, GamePacket)> {
        let packets = self.stream.receive(packet);
        if packets.is_empty() {
            return vec![(false, GamePacket::Commands(Vec::new()))];
        }
        let packets = packets.into_iter();
        packets
            .filter_map(|p| Some((p.from_server, self.read(p.ethernet)?)))
            .collect()
    }

    /// A broken packet counts as one that can't be read: many in a row, and the status says so.
    /// The sniffer stays, because a new one has no session key and could read nothing until the
    /// next login.
    fn read(&mut self, packet: Vec<u8>) -> Option<GamePacket> {
        let sniffer = &mut self.sniffer;
        catch_unwind(AssertUnwindSafe(|| sniffer.receive_packet(packet))).unwrap_or_else(|panic| {
            if let Some(silent) = self.said.news("packet", reason(&*panic)) {
                tracing::warn!("a broken packet is skipped{}", before(silent));
            }
            Some(GamePacket::Commands(Vec::new()))
        })
    }
}

/// Only to tell one kind of failure from another; it is not written, bytes of the packet may be in it.
fn reason(panic: &(dyn Any + Send)) -> &str {
    let text = panic.downcast_ref::<String>().map(String::as_str);
    let text = text.or_else(|| panic.downcast_ref::<&str>().copied());
    // The numbers differ from packet to packet.
    text.unwrap_or_default()
        .split(|c: char| c.is_ascii_digit())
        .next()
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use auto_artifactarium::ConnectionPacket;

    use super::*;

    fn from_game(payload: &[u8]) -> Vec<u8> {
        let udp = 8 + payload.len() as u16;
        let mut packet = vec![0; 12];
        packet.extend([0x08, 0x00, 0x45, 0]);
        packet.extend((20 + udp).to_be_bytes());
        packet.extend([0, 0, 0, 0, 64, 17, 0, 0, 10, 0, 0, 1, 10, 0, 0, 2]);
        packet.extend(22101u16.to_be_bytes());
        packet.extend(50000u16.to_be_bytes());
        packet.extend(udp.to_be_bytes());
        packet.extend([0, 0]);
        packet.extend(payload);
        packet
    }

    #[test]
    fn a_broken_packet_is_one_that_cannot_be_read() {
        let mut decoder = Decoder::new(GameSniffer::new());
        // Too short for a handshake; a length that points past the end.
        for broken in [&[1u8, 2][..], &[0xff; 40]] {
            let packet = from_game(broken);
            assert!(
                catch_unwind(|| GameSniffer::new().receive_packet(packet.clone())).is_err(),
                "the library has learnt it: this file is not needed any more"
            );
            assert!(matches!(
                &decoder.receive(packet)[..],
                [(_, GamePacket::Commands(commands))] if commands.is_empty()
            ));
        }
    }

    #[test]
    fn a_login_is_seen_after_any_garbage() {
        let mut decoder = Decoder::new(GameSniffer::new());
        for len in 0..200 {
            for byte in [0, 1, 0x45, 0xff] {
                decoder.receive(from_game(&vec![byte; len]));
            }
        }
        let mut handshake = [0; 20];
        handshake[3] = 0xff;
        assert!(matches!(
            decoder.receive(from_game(&handshake))[..],
            [(
                _,
                GamePacket::Connection(ConnectionPacket::HandshakeRequested)
            )]
        ));
    }
}
