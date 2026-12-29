use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use anyhow::anyhow;
use async_trait::async_trait;
use pcap::{Active, Capture, ConnectionStatus, Device};
use tokio::sync::mpsc::{self, UnboundedReceiver};

use crate::capture::{
    CaptureBackend, CaptureError, PORT_RANGE, Packets, Reading, Result, keep_looking, to_ethernet,
};
use crate::quiet;

/// genshin-lab: new cards are noticed, a VPN may start after us.
#[derive(Default)]
struct Cards {
    reading: Reading,
}

impl Cards {
    /// An error is when not one card can be read.
    fn look(&mut self, packets: &Packets) -> anyhow::Result<()> {
        let devices = Device::list()?;
        let names: Vec<_> = devices.iter().map(|d| d.name.as_str()).collect();
        if self.reading.changed(&names, format!("{devices:?}")) {
            self.open_new(devices, packets);
        }
        if self.reading.cards.is_empty() {
            return Err(anyhow!("No capture device available"));
        }
        Ok(())
    }

    fn open_new(&mut self, devices: Vec<Device>, packets: &Packets) {
        // A failed capture is tried again and again, the list is said when it changes.
        let list = format!("{devices:?}");
        let list_is_new = quiet::capture().news("devices", &list).is_some();
        if list_is_new {
            tracing::info!("Found {} available devices", devices.len());
        }
        let filter = format!("udp and portrange {}-{}", PORT_RANGE.0, PORT_RANGE.1);
        for device in devices {
            let about = PcapBackend::get_device_identifier(&device);
            if list_is_new {
                // Without the addresses: people share logs.
                tracing::info!("Available device {about}, {:?}", device.flags);
            }
            if self.reading.cards.contains_key(&device.name) {
                continue;
            }
            if !PcapBackend::should_capture_on_device(&device) {
                if list_is_new {
                    tracing::info!("Excluded device {about} from capture");
                }
                continue;
            }
            let name = device.name.clone();
            // Some are expected to fail, the game is not on them.
            if let Ok((about, capture)) = PcapBackend::setup_device_capture(device, &filter) {
                let stop = Arc::new(AtomicBool::new(false));
                self.reading.cards.insert(name, stop.clone());
                let packets = packets.clone();
                thread::spawn(move || {
                    PcapBackend::packet_loop(capture, packets, about, &stop);
                    stop.store(true, Ordering::Relaxed);
                });
            }
        }
        let mut names: Vec<_> = self.reading.cards.keys().collect();
        names.sort();
        let list = format!("{names:?}");
        if quiet::capture().news("capturing on", &list).is_some() {
            tracing::info!("Capturing on {} devices: {list}", names.len());
        }
    }
}

pub struct PcapBackend {
    packet_rx: UnboundedReceiver<Result<Vec<u8>>>,
}

impl PcapBackend {
    fn get_device_identifier(device: &Device) -> String {
        format!(
            "{} (desc {})",
            device.name,
            device.desc.as_deref().unwrap_or("None")
        )
    }

    fn should_capture_on_device(device: &Device) -> bool {
        device.flags.connection_status == ConnectionStatus::Connected
    }

    pub fn new() -> Result<Self> {
        let (packet_tx, packet_rx) = mpsc::unbounded_channel();
        let mut cards = Cards::default();
        cards
            .look(&packet_tx)
            .map_err(|error| CaptureError::Capture {
                has_captured: false,
                error,
            })?;
        keep_looking("pcap", packet_tx.clone(), move || cards.look(&packet_tx));
        Ok(Self { packet_rx })
    }

    fn setup_device_capture(
        device: Device,
        filter_expression: &str,
    ) -> Result<(String, Capture<Active>)> {
        let device_identifier = Self::get_device_identifier(&device);

        let mut capture = Capture::from_device(device)
            .map_err(|e| CaptureError::Capture {
                has_captured: false,
                error: e.into(),
            })?
            .immediate_mode(true)
            // The loop looks up from time to time: is the card still there?
            .timeout(1000)
            .open()
            .map_err(|e| CaptureError::Capture {
                has_captured: false,
                error: e.into(),
            })?;

        capture
            .filter(filter_expression, true)
            .map_err(|e| CaptureError::Filter(e.into()))?;

        Ok((device_identifier, capture))
    }

    fn packet_loop(
        mut capture: Capture<Active>,
        packet_tx: Packets,
        device_identifier: String,
        stop: &AtomicBool,
    ) {
        let mut has_captured = false;
        let link_type = capture.get_datalink().0;
        let about = format!("packet loop {device_identifier}");
        while !stop.load(Ordering::Relaxed) && !packet_tx.is_closed() {
            match capture.next_packet() {
                Ok(packet) => {
                    if !has_captured {
                        quiet::capture().over(&about);
                    }
                    has_captured = true;
                    let Some(packet) = to_ethernet(link_type, packet.data) else {
                        continue;
                    };
                    if packet_tx.send(Ok(packet)).is_err() {
                        // If the `PcapBackend` is dropped, the receiver side will be dropped, and
                        // `send` will return an error.  This is a signal to terminate this thread.
                        tracing::info!(
                            "Packet loop for device {} ending (has_captured: {}): channel closed",
                            device_identifier,
                            has_captured
                        );
                        break;
                    }
                }
                Err(pcap::Error::TimeoutExpired) => {
                    // No packets arrived within the read timeout window (common on Windows/Npcap
                    // for idle devices); this is expected and not fatal, so keep polling.
                    continue;
                }
                Err(err) => {
                    let news = quiet::capture().news(&about, &err.to_string());
                    if let Some(silent) = news {
                        tracing::info!(
                            "Packet loop for device {} ending (has_captured: {}): capture error: {}{}",
                            device_identifier,
                            has_captured,
                            err,
                            quiet::before(silent)
                        );
                    }
                    let _ = packet_tx.send(Err(CaptureError::Capture {
                        has_captured,
                        error: err.into(),
                    }));
                    break;
                }
            }
        }
    }
}

#[async_trait]
impl CaptureBackend for PcapBackend {
    async fn next_packet(&mut self) -> Result<Vec<u8>> {
        match self.packet_rx.recv().await {
            Some(Ok(packet)) => Ok(packet),
            Some(Err(err)) => Err(err),
            None => Err(CaptureError::CaptureClosed),
        }
    }
}
