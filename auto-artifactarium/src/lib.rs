//! Parse network packets transmitted between the game and the server
//!
//! Packets are built up in following layers depending on the purpose of the packet:
//!
//! - Packets for connection management ([`GamePacket::Connection`])
//!     - **Ethernet/IP/UDP**, handled using [`etherparse`]
//!     - **[`ConnectionPacket`]**, containing events for connection establishment/disconnection
//! - Packets for game commands ([`GamePacket::Commands`])
//!     - **Ethernet/IP/UDP**, handled using [`etherparse`]
//!     - **KCP**, handled using [`kcp`]
//!         - The KCP header contains an extra field that needs to be removed
//!           to be compatible with the regular KCP protocol
//!     - **[`GameCommand`]**, encrypted using XOR
//!     - **Protobuf**, payload, needs to be parsed into using the types generated in [`gen::proto`]
//!
//! [`GameCommand`]s are encrypted using an XOR-key.
//! One of the first packets sent is a request for a new key from a seed.
//! That key is used for the rest of the packets.
//! This means the recording for packets needs to start before the game starts (train hyperdrive).
//!
//! ## Example
//! ```
//! use auto_artifactarium::{GamePacket, GameSniffer, ConnectionPacket};
//!
//! let packets: Vec<Vec<u8>> = vec![/**/];
//!
//! let mut sniffer = GameSniffer::new();
//! for packet in packets {
//!     match sniffer.receive_packet(packet) {
//!         Some(GamePacket::Connection(ConnectionPacket::Disconnected)) => {
//!             println!("Disconnected!");
//!             break;
//!         }
//!         Some(GamePacket::Commands(commands)) => {
//!             for command in commands {
//!                 println!("{:?}", command);
//!             }
//!         }
//!         _ => {}
//!     }
//! }
//! ```
//!

use std::collections::HashMap;
use std::fmt;
use std::fmt::Write;

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use rsa::RsaPrivateKey;
use rsa::pkcs1::DecodeRsaPrivateKey;
use tracing::{error, info, info_span, instrument, trace, warn};

// use crate::gen::protos::GetPlayerTokenRsp;
use crate::Key::Dispatch;
use crate::connection::parse_connection_packet;
use crate::crypto::{bruteforce, decrypt_command, lookup_initial_key};
use crate::r#gen::protos::PacketHead;
use crate::kcp::KcpSniffer;
pub use crate::unk_util::{
    Achievement, matches_achievement_all_data_notify, matches_avatars_all_data_notify,
    matches_get_player_token_rsp, matches_items_all_data_notify,
};

fn bytes_as_hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut output, b| {
        let _ = write!(output, "{b:02x}");
        output
    })
}

// pub mod command_id;
pub mod r#gen;

mod connection;
mod crypto;
mod cs_rand;
mod kcp;
pub mod oodle;
mod unk_util;

const PORTS: [u16; 2] = [22101, 22102];

/// Top-level packet sent by the game
pub enum GamePacket {
    Connection(ConnectionPacket),
    Commands(Vec<GameCommand>),
}

/// Packet for connection management
pub enum ConnectionPacket {
    HandshakeRequested,
    Disconnected,
    HandshakeEstablished,
    SegmentData(PacketDirection, Vec<u8>),
}

#[repr(u16)]
enum CommandId {
    AvatarDataNotify = 3249,
    PlayerStoreNotify = 28546,
}

/// Game command header.
///
/// Contains the type of the command in `command_id`
/// and the data encoded in protobuf in `proto_data`
///
/// ## Bit Layout
/// | Bit indices     |  Type |  Name |
/// | - | - | - |
/// |   0..2      |  `u16`  |  Header (magic constant) |
/// |   2..4      |  `u16`  |  command_id |
/// |   4..6      |  `u16`  |  header_len (unsure) |
/// |   6..10     |  `u32`  |  data_len |
/// |  10..10+data_len |  variable  |  proto_data |
/// | data_len..data_len+2  |  `u16`  |  Tail (magic constant) |
#[derive(Clone)]
pub struct GameCommand {
    pub command_id: u16,
    #[allow(unused)]
    pub header_len: u16,
    #[allow(unused)]
    pub data_len: u32,
    pub proto_data: Vec<u8>,
}

impl GameCommand {
    const HEADER_LEN: usize = 10;
    const TAIL_LEN: usize = 2;

    #[instrument(skip(bytes), fields(len = bytes.len()))]
    pub fn try_new(bytes: Vec<u8>) -> Option<Self> {
        let header_overhead = Self::HEADER_LEN + Self::TAIL_LEN;
        if bytes.len() < header_overhead {
            warn!(len = bytes.len(), "game command header incomplete");
            return None;
        }

        if bytes[0] != 0x45
            || bytes[1] != 0x67
            || bytes[bytes.len() - 2] != 0x89
            || bytes[bytes.len() - 1] != 0xAB
        {
            error!("Didn't get magic in try_new!");
            return None;
        }

        // skip header magic const
        let command_id = u16::from_be_bytes(bytes[2..4].try_into().unwrap());
        let header_len = u16::from_be_bytes(bytes[4..6].try_into().unwrap());
        let data_len = u32::from_be_bytes(bytes[6..10].try_into().unwrap());

        let data = bytes[10..10 + data_len as usize + header_len as usize].to_vec();
        Some(GameCommand {
            command_id,
            header_len,
            data_len,
            proto_data: data,
        })
    }

    pub fn parse_proto<T: protobuf::Message>(&self) -> protobuf::Result<T> {
        T::parse_from_bytes(&self.proto_data)
    }

    pub fn is_avatar_data_notify(&self) -> bool {
        self.command_id == CommandId::AvatarDataNotify as u16
    }

    pub fn is_player_store_notify(&self) -> bool {
        self.command_id == CommandId::PlayerStoreNotify as u16
    }
}

impl fmt::Debug for GameCommand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GameCommand")
            .field("command_id", &self.command_id)
            .field("header_len", &self.header_len)
            .field("data_len", &self.data_len)
            .finish()
    }
}

#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq)]
pub enum PacketDirection {
    Sent,
    Received,
}

pub enum Key {
    Dispatch(Vec<u8>),
    Session(Vec<u8>),
}

/// Field of the header: how long the message was before the server compressed it.
const PACKED_FIELD: u32 = 8;

fn unpacked_len(header: &[u8]) -> Option<usize> {
    let header = <PacketHead as protobuf::Message>::parse_from_bytes(header).ok()?;
    match protobuf::Message::unknown_fields(&header).get(PACKED_FIELD)? {
        protobuf::UnknownValueRef::Varint(len) => usize::try_from(len).ok(),
        _ => None,
    }
}

/// Some servers compress their messages, one stream for the whole connection. After a message that
/// can't be unpacked the later ones can't be either.
#[derive(Default)]
enum Unpacker {
    #[default]
    Unused,
    Working(oodle::TcpDecoder),
    Lost,
}

impl Unpacker {
    /// The message as the game would see it. None if it is compressed and can't be unpacked.
    fn unpack(&mut self, mut command: GameCommand) -> Option<GameCommand> {
        let header_len = usize::from(command.header_len);
        let Some((header, body)) = command.proto_data.split_at_checked(header_len) else {
            return Some(command);
        };
        let Some(len) = unpacked_len(header) else {
            return Some(command);
        };
        if let Self::Unused = self {
            info!("the server compresses its messages");
            *self = Self::Working(oodle::TcpDecoder::new());
        }
        let Self::Working(decoder) = self else {
            return None;
        };
        match decoder.decode(body, len) {
            Ok(body) => {
                command.data_len = body.len() as u32;
                command.proto_data.truncate(header_len);
                command.proto_data.extend(body);
                Some(command)
            }
            Err(error) => {
                error!(%error, "a compressed message can't be unpacked, nor can the next ones");
                *self = Self::Lost;
                None
            }
        }
    }
}

#[derive(Default)]
pub struct GameSniffer {
    sent_kcp: Option<KcpSniffer>,
    recv_kcp: Option<KcpSniffer>,
    client_seed: Option<u64>,
    key: Option<Key>,
    initial_keys: HashMap<u16, Vec<u8>>,
    rsa_keys: Vec<RsaPrivateKey>,
    sent_time: Option<u64>,
    possible_seeds: Vec<u64>,
    unpacker: Unpacker,
}

impl GameSniffer {
    pub fn new() -> Self {
        let pem_data_4 = include_str!(concat!(env!("OUT_DIR"), "/private_key_4.pem"));
        let pem_data_5 = include_str!(concat!(env!("OUT_DIR"), "/private_key_5.pem"));

        let rsa_4 = RsaPrivateKey::from_pkcs1_pem(pem_data_4);
        let rsa_5 = RsaPrivateKey::from_pkcs1_pem(pem_data_5);

        GameSniffer {
            rsa_keys: vec![rsa_4, rsa_5]
                .iter()
                .filter_map(|rsa_key| rsa_key.clone().ok())
                .collect(),
            ..Default::default()
        }
    }

    pub fn set_initial_keys(mut self, initial_keys: HashMap<u16, Vec<u8>>) -> Self {
        self.initial_keys = initial_keys;
        self
    }

    #[instrument(skip_all, fields(len = bytes.len()))]
    pub fn receive_packet(&mut self, bytes: Vec<u8>) -> Option<GamePacket> {
        let packet = parse_connection_packet(&PORTS, bytes)?;
        match packet {
            ConnectionPacket::HandshakeRequested => {
                info!("handshake requested, resetting state");
                self.recv_kcp = None;
                self.sent_kcp = None;
                self.key = None;
                self.unpacker = Unpacker::Unused;
                Some(GamePacket::Connection(packet))
            }
            ConnectionPacket::HandshakeEstablished | ConnectionPacket::Disconnected => {
                Some(GamePacket::Connection(packet))
            }

            ConnectionPacket::SegmentData(direction, kcp_seg) => {
                let commands = self.receive_kcp_segment(direction, &kcp_seg);
                match commands {
                    Some(commands) => Some(GamePacket::Commands(commands)),
                    None => Some(GamePacket::Connection(ConnectionPacket::SegmentData(
                        direction, kcp_seg,
                    ))),
                }
            }
        }
    }

    fn receive_kcp_segment(
        &mut self,
        direction: PacketDirection,
        kcp_seg: &[u8],
    ) -> Option<Vec<GameCommand>> {
        let kcp = match direction {
            PacketDirection::Sent => &mut self.sent_kcp,
            PacketDirection::Received => &mut self.recv_kcp,
        };

        if kcp.is_none() {
            let new_kcp = KcpSniffer::try_new(kcp_seg)?;
            *kcp = Some(new_kcp);
        }

        if let Some(kcp) = kcp {
            let commands = kcp
                .receive_segments(kcp_seg)
                .into_iter()
                .filter_map(|data| self.receive_command(direction, data))
                .collect();

            return Some(commands);
        }

        None
    }

    #[instrument(skip_all, fields(len = data.len()))]
    fn receive_command(
        &mut self,
        direction: PacketDirection,
        mut data: Vec<u8>,
    ) -> Option<GameCommand> {
        let key_r = match &self.key {
            None => {
                let key = lookup_initial_key(&self.initial_keys, &data);
                match key {
                    Some(key) => {
                        self.key = Some(Dispatch(key));
                        self.key.as_ref().unwrap()
                    }
                    None => {
                        error!("No dispatch key found");
                        return None;
                    }
                }
            }
            Some(Dispatch(k)) => {
                let mut test = data.clone();
                decrypt_command(k, &mut test);

                if test[0] == 0x45
                    && test[1] == 0x67
                    && test[test.len() - 2] == 0x89
                    && test[test.len() - 1] == 0xAB
                {
                    self.key.as_ref().unwrap()
                } else {
                    let mut discovered_key: Option<&Key> = None;
                    for &seed in &self.possible_seeds {
                        // First try with a retained client seed.
                        if let Some(client_seed) = self.client_seed
                            && let Some((client_seed, key)) =
                                bruteforce(client_seed, seed, data.clone())
                        {
                            self.client_seed = Some(client_seed);
                            self.key = Some(Key::Session(key));
                            discovered_key = self.key.as_ref();
                            break;
                        }

                        // If that fails, try with a client seed generated from the packet's
                        // `sent_time`
                        if let Some((client_seed, key)) =
                            bruteforce(self.sent_time.unwrap(), seed, data.clone())
                        {
                            self.client_seed = Some(client_seed);
                            self.key = Some(Key::Session(key));
                            discovered_key = self.key.as_ref();
                            break;
                        }
                    }

                    match discovered_key {
                        Some(key) => key,
                        None => {
                            error!("Couldn't bruteforce from deduced keys");
                            return None;
                        }
                    }
                }
            }
            Some(Key::Session(k)) => {
                let mut test = data.clone();
                decrypt_command(k, &mut test);

                if test[0] == 0x45 && test[1] == 0x67 {
                    //|| test[test.len() - 2] == 0x89 && test[test.len() - 1] == 0xAB
                    self.key.as_ref().unwrap()
                } else {
                    warn!("Invalidated session key");
                    self.key = None;
                    error!("Session key dead, relaunch game");
                    return None;
                }
            }
        };

        let key = match key_r {
            Dispatch(k) | Key::Session(k) => k,
        };

        decrypt_command(key, &mut data);

        let mut command = GameCommand::try_new(data)?;
        if let PacketDirection::Received = direction {
            command = self.unpacker.unpack(command)?;
        }

        let span = info_span!("command", ?command);
        let _enter = span.enter();

        info!("received");
        trace!(data = BASE64_STANDARD.encode(&command.proto_data), "data");

        // if !matches!(
        //     command.command_id,
        //     command_id::GET_PLAYER_TOKEN_RSP | command_id::ACHIEVEMENT_ALL_DATA_NOTIFY
        // ) {
        //     return None;
        // }

        if let Some(Dispatch(_)) = self.key {
            if let Some(possible_seeds) =
                matches_get_player_token_rsp(command.proto_data.clone(), self.rsa_keys.clone())
            {
                self.possible_seeds = possible_seeds;
                info!(?self.possible_seeds, "setting new possible session seeds");
                let header_command = command.parse_proto::<PacketHead>().unwrap();
                self.sent_time = Some(header_command.sent_ms);
                info!(?self.sent_time, "setting new send time");
            }
        }

        Some(command)
    }
}

pub fn matches_achievement_packet(game_command: &GameCommand) -> Option<Vec<Achievement>> {
    return matches_achievement_all_data_notify(game_command.proto_data.clone());
}

pub fn matches_item_packet(game_command: &GameCommand) -> Option<Vec<r#gen::protos::Item>> {
    if !game_command.is_player_store_notify() {
        return None;
    }

    return matches_items_all_data_notify(&game_command.proto_data);
}

pub fn matches_avatar_packet(game_command: &GameCommand) -> Option<Vec<r#gen::protos::AvatarInfo>> {
    if !game_command.is_avatar_data_notify() {
        return None;
    }

    return matches_avatars_all_data_notify(&game_command.proto_data);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As it comes in, with the length from before the compression in the header.
    fn packed(len: usize, body: &[u8]) -> GameCommand {
        let mut header = PacketHead::new();
        let fields = protobuf::Message::mut_unknown_fields(&mut header);
        fields.add_varint(PACKED_FIELD, len as u64);
        let mut proto_data = protobuf::Message::write_to_bytes(&header).unwrap();
        let header_len = proto_data.len() as u16;
        proto_data.extend(body);
        GameCommand {
            command_id: 1,
            header_len,
            data_len: body.len() as u32,
            proto_data,
        }
    }

    fn body(command: &GameCommand) -> &[u8] {
        &command.proto_data[command.header_len.into()..]
    }

    /// Encoded by the SDK, the first message of tests/data/oodle/small_messages.
    const RAW: &[u8] = &[
        74, 38, 225, 70, 226, 70, 231, 70, 228, 70, 233, 70, 240, 70, 237, 70, 232, 70, 241, 70,
        234, 70, 235, 70, 247, 70, 133, 71, 251, 70, 253, 70, 255, 70, 145, 71, 242, 70, 151, 71,
        9, 0, 0, 0, 0, 104, 0, 0, 0, 40, 187, 1, 64, 93, 13, 0, 60, 10, 70, 80, 143, 173, 226, 4,
        90, 56, 241, 17, 243, 17, 243, 17, 244, 17, 253, 17, 246, 17, 131, 18, 248, 17, 129, 18,
        131, 18, 133, 18, 252, 17, 253, 17, 254, 17, 141, 18, 128, 18, 161, 18, 164, 18, 149, 18,
        132, 18, 133, 18, 176, 18, 135, 18, 159, 18, 137, 18, 188, 18, 139, 18, 167, 18, 45, 0,
        112, 191, 69, 16, 201, 143, 141, 128, 176, 238, 212, 188, 48, 32, 14, 120, 35, 26, 50, 165,
        45, 168, 45, 169, 45, 168, 45, 169, 45, 175, 45, 183, 45, 172, 45, 189, 45, 174, 45, 175,
        45, 198, 45, 189, 45, 204, 45, 207, 45, 180, 45, 197, 45, 199, 45, 183, 45, 184, 45, 205,
        45, 186, 45, 209, 45, 234, 45, 189, 45,
    ];
    const SENT: &[u8] = &[
        59, 130, 135, 193, 37, 92, 209, 191, 188, 7, 49, 228, 118, 79, 32, 119, 16, 44, 99, 141,
        169, 33, 94, 55, 177, 29, 47, 222, 159, 212, 30, 66, 173, 205, 117, 6, 31, 255, 253, 193,
        207, 166, 240, 36, 144, 96, 185, 146, 215, 156, 192, 156, 34, 62, 139, 218, 87, 98, 109, 2,
        122, 214, 110, 252, 99, 13, 46, 237, 203, 194, 197, 121, 76, 30, 44, 3, 78, 99, 28, 93,
        102, 90, 181, 46, 228, 198, 105, 1, 184, 62, 197, 62, 25, 79, 78, 32, 101, 52, 49, 55, 123,
        181, 213, 62, 251, 111, 1, 14, 20, 163, 56, 43, 133, 78, 44, 160, 218, 101, 63, 203, 175,
        56, 228, 52, 12, 140, 137, 15, 34, 122, 154, 10, 53, 92, 172, 178, 59, 156, 215, 212, 94,
        112, 49, 86, 148, 21, 215, 243, 90, 242, 78, 86, 234, 118, 170, 131, 141, 11, 30, 171, 162,
        52, 193, 229, 171, 235, 76, 81, 29, 22, 181, 25, 29, 120, 184, 56, 108, 247, 153, 128, 36,
        149, 169, 144,
    ];

    #[test]
    fn a_compressed_message_is_unpacked() {
        let command = Unpacker::default().unpack(packed(RAW.len(), SENT)).unwrap();
        assert_eq!(body(&command), RAW);
        assert_eq!(command.data_len as usize, RAW.len());
    }

    #[test]
    fn a_plain_message_stays_as_it_is() {
        let mut plain = packed(0, SENT);
        plain.proto_data.drain(..usize::from(plain.header_len));
        plain.header_len = 0;
        let mut unpacker = Unpacker::default();
        assert_eq!(body(&unpacker.unpack(plain).unwrap()), SENT);
        assert!(matches!(unpacker, Unpacker::Unused));
    }

    #[test]
    fn nothing_compressed_is_read_after_a_broken_message() {
        let mut unpacker = Unpacker::default();
        assert!(unpacker.unpack(packed(SENT.len() - 1, SENT)).is_none());
        assert!(unpacker.unpack(packed(RAW.len(), SENT)).is_none());
    }
}
