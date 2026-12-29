#[cfg(feature = "pcap")]
mod pcap_backend;

#[cfg(windows)]
mod pktmon_backend;
#[cfg(windows)]
mod raw_backend;

#[cfg(any(feature = "pcap", test))]
use std::collections::{HashMap, HashSet};
use std::fmt::{Debug, Display};
#[cfg(any(feature = "pcap", test))]
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
#[cfg(any(windows, feature = "pcap"))]
use std::{thread, time::Duration};

use anyhow::Error;
use async_trait::async_trait;
use clap::ValueEnum;
#[cfg(any(windows, feature = "pcap"))]
use tokio::sync::mpsc::UnboundedSender;

#[cfg(any(windows, feature = "pcap"))]
use crate::quiet;

pub const PORT_RANGE: (u16, u16) = (22101, 22102);

#[derive(Debug)]
#[allow(dead_code)]
pub enum CaptureError {
    Filter(Error),
    Capture { has_captured: bool, error: Error },
    CaptureClosed,
    ChannelClosed,
}

impl Display for CaptureError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CaptureError::Filter(e) => write!(f, "Filter error: {}", e),
            CaptureError::Capture {
                has_captured,
                error,
            } => write!(
                f,
                "Capture error (has_captured = {}): {}",
                has_captured, error
            ),
            CaptureError::CaptureClosed => write!(f, "Capture closed"),
            CaptureError::ChannelClosed => write!(f, "Channel closed"),
        }
    }
}

/// An IPv4 packet: UDP with the game's port on either side.
#[cfg(any(windows, test))]
fn is_game(ip: &[u8]) -> bool {
    let header = usize::from(ip.first().unwrap_or(&0) & 0x0f) * 4;
    ip.get(9) == Some(&17)
        && ip.get(header..header + 4).is_some_and(|ports| {
            [[ports[0], ports[1]], [ports[2], ports[3]]]
                .iter()
                .any(|port| (PORT_RANGE.0..=PORT_RANGE.1).contains(&u16::from_be_bytes(*port)))
        })
}

/// The frame the parser expects: a VPN gives bare IP packets, a loopback puts 4 bytes before them. None:
/// not IP. After the change by SigniorAtif (MIT).
#[cfg(any(feature = "pcap", test))]
fn to_ethernet(link_type: i32, data: &[u8]) -> Option<Vec<u8>> {
    let ip = match link_type {
        // DLT_RAW has two numbers, LINKTYPE_RAW is the third.
        12 | 14 | 101 => data,
        // DLT_NULL and DLT_LOOP.
        0 | 108 => data.get(4..)?,
        _ => return Some(data.to_vec()),
    };
    let kind = match ip.first()? >> 4 {
        4 => [0x08, 0x00],
        6 => [0x86, 0xdd],
        _ => return None,
    };
    Some([&[0; 12], &kind[..], ip].concat())
}

pub type Result<T> = std::result::Result<T, CaptureError>;

#[cfg(any(windows, feature = "pcap"))]
type Packets = UnboundedSender<Result<Vec<u8>>>;

/// Wi-Fi, a cable or a VPN may come and go while we listen.
#[cfg(any(windows, feature = "pcap"))]
const LOOK_AGAIN: Duration = Duration::from_secs(5);
/// Looks in a row with no card that lets us in. An address that has just come may need a moment.
#[cfg(any(windows, feature = "pcap"))]
const GIVE_UP: u32 = 3;

/// The cards that are being read, by name. The flag tells the loop of a card to end, and the loop
/// sets it itself when it has ended.
#[cfg(any(feature = "pcap", test))]
#[derive(Default)]
struct Reading {
    cards: HashMap<String, Arc<AtomicBool>>,
    /// Cards that were read and have not opened again yet: after sleep the first try may be too early.
    lost: HashSet<String>,
    list: String,
}

#[cfg(any(feature = "pcap", test))]
impl Reading {
    /// Is it time to open cards? One that did not open is not tried again until something changes:
    /// the list with all its details, or a loop that has ended. A card that was read before is tried
    /// every time until it opens.
    fn changed(&mut self, names: &[&str], list: String) -> bool {
        let before = self.cards.len();
        self.cards.retain(|name, stop| {
            if !names.contains(&name.as_str()) {
                stop.store(true, Ordering::Relaxed);
            } else if stop.load(Ordering::Relaxed) {
                self.lost.insert(name.clone());
            }
            !stop.load(Ordering::Relaxed)
        });
        self.lost
            .retain(|name| names.contains(&name.as_str()) && !self.cards.contains_key(name));
        let changed = self.list != list || self.cards.len() != before || !self.lost.is_empty();
        self.list = list;
        changed
    }
}

/// Calls `look` again and again while anybody listens. Its errors in a row end the capture.
#[cfg(any(windows, feature = "pcap"))]
fn keep_looking(
    about: &'static str,
    packets: Packets,
    mut look: impl FnMut() -> anyhow::Result<()> + Send + 'static,
) {
    thread::spawn(move || {
        let mut failures = 0;
        while !packets.is_closed() {
            thread::sleep(LOOK_AGAIN);
            let Err(e) = look() else {
                failures = 0;
                quiet::capture().over(about);
                continue;
            };
            failures += 1;
            if failures == GIVE_UP {
                let news = quiet::capture().news(about, &e.to_string());
                if let Some(silent) = news {
                    tracing::error!("{about}: {e}{}", quiet::before(silent));
                }
                let _ = packets.send(Err(CaptureError::CaptureClosed));
                break;
            }
        }
    });
}

#[async_trait]
pub trait CaptureBackend: Send {
    async fn next_packet(&mut self) -> Result<Vec<u8>>;
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, ValueEnum)]
#[allow(unused)]
pub enum BackendType {
    Pktmon,
    Pcap,
    /// genshin-lab: what Windows has itself, without Npcap.
    Raw,
}

#[cfg(windows)]
pub const DEFAULT_CAPTURE_BACKEND_TYPE: BackendType = BackendType::Pktmon;
#[cfg(not(windows))]
pub const DEFAULT_CAPTURE_BACKEND_TYPE: BackendType = BackendType::Pcap;

pub fn create_capture(backend: BackendType) -> Result<Box<dyn CaptureBackend>> {
    match backend {
        BackendType::Pktmon => {
            #[cfg(windows)]
            {
                Ok(Box::new(pktmon_backend::PktmonBackend::new()?))
            }
            #[cfg(not(windows))]
            {
                Err(CaptureError::Capture {
                    has_captured: false,
                    error: anyhow::anyhow!("Pktmon capture not supported on this operating system"),
                })
            }
        }

        BackendType::Raw => {
            #[cfg(windows)]
            {
                Ok(Box::new(raw_backend::RawBackend::new()?))
            }
            #[cfg(not(windows))]
            {
                Err(CaptureError::Capture {
                    has_captured: false,
                    error: anyhow::anyhow!("Raw capture not supported on this operating system"),
                })
            }
        }

        BackendType::Pcap => {
            #[cfg(feature = "pcap")]
            {
                Ok(Box::new(pcap_backend::PcapBackend::new()?))
            }
            #[cfg(not(feature = "pcap"))]
            {
                Err(CaptureError::Capture {
                    has_captured: false,
                    error: anyhow::anyhow!("Pktmon capture not supported on this build"),
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(protocol: u8, words: u8, from: u16, to: u16) -> Vec<u8> {
        let mut ip = vec![0; usize::from(words) * 4];
        ip[0] = 0x40 | words;
        ip[9] = protocol;
        ip.extend(from.to_be_bytes());
        ip.extend(to.to_be_bytes());
        ip
    }

    #[test]
    fn a_vpn_has_no_ethernet() {
        let ip = packet(17, 5, 22101, 50000);
        let frame = [&[0; 12], &[0x08, 0x00][..], &ip].concat();
        for vpn in [12, 14, 101] {
            assert_eq!(to_ethernet(vpn, &ip).as_ref(), Some(&frame));
        }
        let loopback = [&[2, 0, 0, 0], &ip[..]].concat();
        assert_eq!(to_ethernet(0, &loopback).as_ref(), Some(&frame));
        assert_eq!(to_ethernet(1, &frame).as_ref(), Some(&frame));
        let v6 = to_ethernet(12, &[0x60, 1]).unwrap();
        assert_eq!(v6[12..], [0x86, 0xdd, 0x60, 1]);
        for (link_type, garbage) in [(12, &[][..]), (12, &[0x10]), (0, &[2, 0])] {
            assert_eq!(to_ethernet(link_type, garbage), None);
        }
    }

    #[test]
    fn cards_come_and_go() {
        let mut reading = Reading::default();
        let open = |reading: &mut Reading, name: &str| {
            let stop = Arc::new(AtomicBool::new(false));
            reading.cards.insert(name.into(), stop.clone());
            stop
        };
        assert!(reading.changed(&["cable", "refused"], "1".into()));
        let cable = open(&mut reading, "cable");
        assert!(!reading.changed(&["cable", "refused"], "1".into()));

        assert!(reading.changed(&["cable", "refused", "vpn"], "2".into()));
        let vpn = open(&mut reading, "vpn");
        assert!(reading.changed(&["cable", "refused"], "3".into()));
        assert!(vpn.load(Ordering::Relaxed), "its loop should end");
        assert!(!cable.load(Ordering::Relaxed));

        cable.store(true, Ordering::Relaxed);
        assert!(reading.changed(&["cable", "refused"], "3".into()));
        assert!(reading.cards.is_empty(), "to be opened again");
        assert!(
            reading.changed(&["cable", "refused"], "3".into()),
            "the first try was too early"
        );
        open(&mut reading, "cable");
        assert!(!reading.changed(&["cable", "refused"], "3".into()));
    }

    #[test]
    fn only_the_game_is_kept() {
        assert!(is_game(&packet(17, 5, 22101, 50000)));
        assert!(is_game(&packet(17, 5, 50000, 22102)));
        assert!(is_game(&packet(17, 7, 50000, 22101)), "with IP options");
        assert!(!is_game(&packet(6, 5, 22101, 50000)), "TCP");
        assert!(!is_game(&packet(17, 5, 443, 50000)));
        assert!(!is_game(&packet(17, 5, 22101, 50000)[..21]));
        assert!(!is_game(&[]));
    }
}
