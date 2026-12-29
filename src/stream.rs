//! genshin-lab: a packet that the capture missed does not end the reading.
//!
//! The library reads the game's KCP stream like its real receiver: it waits until a missing packet is
//! sent again. But the game has got that packet, only we have not, so nobody sends it, and the library
//! stays silent until the next login. Here the stream gets whole: what will never come is left out
//! together with its message, and the rest is numbered anew.
//!
//! The other side's acknowledgements tell what will never come. After `src/rotation/frames.rs` of
//! <https://github.com/EugW/irminsul> (617e06e, MIT).

use std::collections::BTreeMap;

use crate::capture::PORT_RANGE;

/// conversation 4, the game's own 4, command 1, pieces left 1, window 2, time 4, number 4,
/// acknowledged 4, length 4, the game's own 4.
const HEADER: usize = 32;
const DATA: u8 = 81;
/// Not longer: the packets that begin and end a connection.
const CONTROL: usize = 20;
const LOGIN: [u8; 4] = [0, 0, 0, 0xff];
/// The sender does not go further ahead of what is acknowledged. The library takes no more either.
const WINDOW: u32 = 1024;

/// A packet for the library.
#[derive(Debug, Eq, PartialEq)]
pub struct Packet {
    pub from_server: bool,
    pub ethernet: Vec<u8>,
}

struct Piece {
    left: u8,
    data: Vec<u8>,
}

/// One direction.
#[derive(Default)]
struct Side {
    next: u32,
    /// After the last number seen: more than this can't be acknowledged.
    end: u32,
    early: BTreeMap<u32, Piece>,
    message: Vec<Piece>,
    /// A piece is missed: everything up to the end of a message may belong to it.
    skipping: bool,
    /// The number for the library.
    out: u32,
    missed: u64,
}

impl Side {
    fn add(&mut self, number: u32, piece: Piece) {
        self.end = self.end.max(number.saturating_add(1));
        // An older one is a repeat.
        if number >= self.next {
            self.early.entry(number).or_insert(piece);
        }
    }

    /// Whole messages, in order. The real receiver has everything before `acknowledged`.
    fn take(&mut self, acknowledged: u32) -> Vec<Piece> {
        let acknowledged = acknowledged
            .min(self.end)
            .max(self.end.saturating_sub(WINDOW));
        let mut whole = Vec::new();
        loop {
            while let Some(piece) = self.early.remove(&self.next) {
                self.next += 1;
                let last = piece.left == 0;
                if self.skipping {
                    self.skipping = !last;
                    continue;
                }
                self.message.push(piece);
                if last {
                    whole.append(&mut self.message);
                }
            }
            if self.next >= acknowledged {
                return whole;
            }
            let first = self.early.keys().next().copied();
            let next = first.map_or(acknowledged, |first| first.min(acknowledged));
            self.missed += u64::from(next - self.next);
            self.next = next;
            self.message.clear();
            self.skipping = true;
        }
    }

    fn packets(&mut self, from_server: bool, acknowledged: u32) -> Vec<Packet> {
        let pieces = self.take(acknowledged).into_iter();
        let packets = pieces.map(|piece| {
            let mut segment = vec![0; HEADER];
            segment[8] = DATA;
            segment[9] = piece.left;
            segment[16..20].copy_from_slice(&self.out.to_le_bytes());
            segment[24..28].copy_from_slice(&(piece.data.len() as u32).to_le_bytes());
            segment.extend(piece.data);
            self.out += 1;
            Packet {
                from_server,
                ethernet: ethernet(from_server, &segment),
            }
        });
        packets.collect()
    }
}

#[derive(Default)]
pub struct Stream {
    /// The login is seen. Without it nothing can be read, and the library should say so.
    connected: bool,
    conversation: Option<u32>,
    server: Side,
    client: Side,
}

impl Stream {
    /// Packets of the server since the login that are not read and will not be.
    pub fn missed(&self) -> u64 {
        self.server.missed
    }

    /// What the library should get now, both directions in turn.
    pub fn receive(&mut self, ethernet: Vec<u8>) -> Vec<Packet> {
        let Some((from_server, payload)) = udp(&ethernet) else {
            return Vec::new();
        };
        if payload.starts_with(&LOGIN) && payload.len() <= CONTROL {
            *self = Self {
                connected: true,
                ..Self::default()
            };
        }
        if payload.len() <= CONTROL || !self.connected {
            return vec![Packet {
                from_server,
                ethernet,
            }];
        }

        let mut acknowledged = 0;
        let mut rest = payload;
        while let Some((header, tail)) = rest.split_at_checked(HEADER) {
            let word = |at: usize| u32::from_le_bytes(header[at..at + 4].try_into().unwrap());
            let (conversation, number) = (word(0), word(16));
            let Some((data, tail)) = tail.split_at_checked(word(24) as usize) else {
                break;
            };
            rest = tail;
            let is_data = header[8] == DATA;
            if *self.conversation.get_or_insert(conversation) != conversation {
                // The last packets of the old connection may come after the login to the new one.
                if !is_data || number != 0 {
                    continue;
                }
                *self = Self {
                    connected: true,
                    conversation: Some(conversation),
                    ..Self::default()
                };
                acknowledged = 0;
            }
            acknowledged = acknowledged.max(word(20));
            if is_data {
                let side = if from_server {
                    &mut self.server
                } else {
                    &mut self.client
                };
                let piece = Piece {
                    left: header[9],
                    data: data.to_vec(),
                };
                side.add(number, piece);
            }
        }

        let (this, other) = if from_server {
            (&mut self.server, &mut self.client)
        } else {
            (&mut self.client, &mut self.server)
        };
        let mut packets = this.packets(from_server, 0);
        packets.extend(other.packets(!from_server, acknowledged));
        packets
    }
}

/// Is it from the server, and what is inside.
fn udp(ethernet: &[u8]) -> Option<(bool, &[u8])> {
    let word = |bytes: &[u8], at: usize| {
        let word = bytes.get(at..at + 2)?;
        Some(u16::from_be_bytes([word[0], word[1]]))
    };
    let mut at = 12;
    // VLAN tags.
    while let 0x8100 | 0x88a8 = word(ethernet, at)? {
        at += 4;
    }
    let ip = ethernet.get(at + 2..)?;
    let (protocol, header) = match word(ethernet, at)? {
        0x0800 => (*ip.get(9)?, usize::from(ip.first()? & 0x0f) * 4),
        0x86dd => (*ip.get(6)?, 40),
        _ => return None,
    };
    let udp = ip.get(header..).filter(|_| protocol == 17)?;
    // The frame may be longer: a short one is filled up with zeros.
    let payload = udp.get(8..usize::from(word(udp, 4)?))?;
    let is_game = |port| (PORT_RANGE.0..=PORT_RANGE.1).contains(&port);
    let from_server = is_game(word(udp, 0)?);
    (from_server || is_game(word(udp, 2)?)).then_some((from_server, payload))
}

fn ethernet(from_server: bool, payload: &[u8]) -> Vec<u8> {
    let ports = match from_server {
        true => [PORT_RANGE.0, 50000],
        false => [50000, PORT_RANGE.0],
    };
    let size = 8 + payload.len() as u16;
    let mut packet = vec![0; 12];
    packet.extend([0x08, 0x00, 0x45, 0]);
    packet.extend((20 + size).to_be_bytes());
    packet.extend([0, 0, 0, 0, 64, 17, 0, 0, 10, 0, 0, 1, 10, 0, 0, 2]);
    packet.extend(ports.iter().flat_map(|port| port.to_be_bytes()));
    packet.extend(size.to_be_bytes());
    packet.extend([0, 0]);
    packet.extend(payload);
    packet
}

#[cfg(test)]
mod tests {
    use super::*;

    fn segment(
        conversation: u32,
        number: u32,
        left: u8,
        acknowledged: u32,
        data: &[u8],
    ) -> Vec<u8> {
        let mut segment = vec![0; HEADER];
        segment[..4].copy_from_slice(&conversation.to_le_bytes());
        segment[8] = DATA;
        segment[9] = left;
        segment[16..20].copy_from_slice(&number.to_le_bytes());
        segment[20..24].copy_from_slice(&acknowledged.to_le_bytes());
        segment[24..28].copy_from_slice(&(data.len() as u32).to_le_bytes());
        segment.extend(data);
        segment
    }

    /// A stream after a login.
    fn connected() -> Stream {
        let mut stream = Stream::default();
        let mut login = LOGIN.to_vec();
        login.resize(CONTROL, 0);
        assert_eq!(stream.receive(ethernet(false, &login)).len(), 1);
        stream
    }

    /// From the server: number for the library, pieces left, data.
    fn got(stream: &mut Stream, from_server: bool, payload: &[u8]) -> Vec<(u32, u8, u8)> {
        let packets = stream.receive(ethernet(from_server, payload)).into_iter();
        packets
            .filter(|packet| packet.from_server)
            .map(|packet| {
                let (_, p) = udp(&packet.ethernet).unwrap();
                let number = u32::from_le_bytes(p[16..20].try_into().unwrap());
                (number, p[9], p[HEADER])
            })
            .collect()
    }

    #[test]
    fn a_missed_packet_costs_its_message() {
        let mut stream = connected();
        let mut server =
            |number, left, data| got(&mut stream, true, &segment(7, number, left, 0, &[data]));
        assert_eq!(server(0, 0, 1), [(0, 0, 1)]);
        assert!(server(1, 2, 2).is_empty());
        // Number 2 is missed.
        assert!(server(3, 0, 2).is_empty());
        assert!(server(4, 1, 3).is_empty());
        assert!(server(5, 0, 3).is_empty(), "number 2 may still come");
        let answer = segment(7, 0, 0, 2, &[9]);
        assert!(got(&mut stream, false, &answer).is_empty());
        let answer = segment(7, 1, 0, 6, &[9]);
        assert_eq!(got(&mut stream, false, &answer), [(1, 1, 3), (2, 0, 3)]);
        assert_eq!(stream.missed(), 1);
    }

    #[test]
    fn a_late_packet_is_not_missed() {
        let mut stream = connected();
        assert!(got(&mut stream, true, &segment(7, 1, 0, 0, &[2])).is_empty());
        assert!(got(&mut stream, false, &segment(7, 0, 0, 0, &[9])).is_empty());
        let late = segment(7, 0, 0, 0, &[1]);
        assert_eq!(got(&mut stream, true, &late), [(0, 0, 1), (1, 0, 2)]);
        assert!(got(&mut stream, true, &late).is_empty(), "a repeat");
        assert_eq!(stream.missed(), 0);
    }

    /// Several acknowledged packets are missed, among them the last one.
    #[test]
    fn a_long_gap_is_left_out_at_once() {
        let mut stream = connected();
        got(&mut stream, true, &segment(7, 0, 0, 0, &[1]));
        got(&mut stream, false, &segment(7, 0, 0, 50, &[9]));
        assert_eq!(stream.missed(), 0, "nobody knows of them yet");
        got(&mut stream, true, &segment(7, 60, 0, 0, &[2]));
        got(&mut stream, false, &segment(7, 1, 0, 61, &[9]));
        assert_eq!(stream.missed(), 59);
        let next = segment(7, 61, 0, 0, &[3]);
        assert_eq!(got(&mut stream, true, &next), [(1, 0, 3)]);
    }

    #[test]
    fn without_the_other_side_the_window_tells_what_is_missed() {
        let mut stream = connected();
        let numbers = 1..3000;
        let read = numbers.flat_map(|n| got(&mut stream, true, &segment(7, n, 0, 0, &[1])));
        // The first one after the gap goes with it.
        assert_eq!(read.count(), 2998);
        assert_eq!(stream.missed(), 1);
        assert!(stream.server.early.is_empty());
    }

    #[test]
    fn the_old_connection_does_not_hide_the_new_one() {
        let mut stream = connected();
        assert!(got(&mut stream, true, &segment(6, 900, 0, 800, &[1])).is_empty());
        let first = segment(7, 0, 0, 0, &[2]);
        assert_eq!(got(&mut stream, true, &first), [(0, 0, 2)]);
        assert!(got(&mut stream, true, &segment(6, 901, 0, 800, &[1])).is_empty());
        assert_eq!(stream.missed(), 0);
    }

    #[test]
    fn without_a_login_everything_goes_to_the_library_as_it_is() {
        let packet = ethernet(true, &segment(7, 5000, 0, 0, &[1]));
        let same = Packet {
            from_server: true,
            ethernet: packet.clone(),
        };
        assert_eq!(Stream::default().receive(packet), [same]);
    }

    #[test]
    fn garbage_is_left_out() {
        let mut stream = connected();
        let mut lie = segment(7, 0, 0, 0, &[1]);
        lie[24] = 200;
        assert!(stream.receive(ethernet(true, &lie)).is_empty());
        let whole = ethernet(true, &segment(7, 0, 0, 0, &[1]));
        for len in 0..whole.len() {
            assert!(stream.receive(whole[..len].to_vec()).is_empty());
        }
        let other = [&whole[..34], &[1, 187, 1, 188], &whole[38..]].concat();
        assert!(stream.receive(other).is_empty());
        assert_eq!(stream.receive(whole).len(), 1);
    }
}
