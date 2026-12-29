#[cfg(feature = "pcap")]
mod pcap_backend;

#[cfg(windows)]
mod pktmon_backend;
#[cfg(windows)]
mod raw_backend;

use std::fmt::{Debug, Display};

use anyhow::Error;
use async_trait::async_trait;
use clap::ValueEnum;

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

pub type Result<T> = std::result::Result<T, CaptureError>;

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
