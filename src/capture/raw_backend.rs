//! genshin-lab: capture with what Windows itself has: a raw socket that is given every IPv4 packet
//! of a network card (SIO_RCVALL). Passive, no driver, no Npcap, but it needs admin rights.

use std::collections::HashMap;
use std::ffi::c_void;
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use anyhow::anyhow;
use async_trait::async_trait;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use windows::Win32::NetworkManagement::IpHelper::{
    GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST, GetAdaptersAddresses,
    IF_TYPE_SOFTWARE_LOOPBACK, IP_ADAPTER_ADDRESSES_LH,
};
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows::Win32::Networking::WinSock::{
    AF_INET, IN_ADDR, IPPROTO_IP, SIO_RCVALL, SO_RCVBUF, SO_RCVTIMEO, SOCK_RAW, SOCKADDR,
    SOCKADDR_IN, SOCKET, SOCKET_ERROR, SOL_SOCKET, WSADATA, WSAETIMEDOUT, WSAGetLastError,
    WSAIoctl, WSAStartup, bind, closesocket, recv, setsockopt, socket,
};

use crate::capture::{CaptureBackend, CaptureError, Result, is_game};
use crate::quiet;

/// Everything that reaches the IP level, the card is not switched to promiscuous mode.
const RCVALL_IPLEVEL: u32 = 3;
/// A login is a burst of about 2 MB.
const BUFFER: i32 = 32 * 1024 * 1024;
/// The parser expects a frame, the socket gives packets: an empty Ethernet header of IPv4.
const ETHERNET: [u8; 14] = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x08, 0x00];
/// Wi-Fi, a cable or a VPN may come and go while we listen.
const LOOK_AGAIN: Duration = Duration::from_secs(5);
/// Looks in a row with no card that lets us in. An address that has just come may need a moment.
const GIVE_UP: u32 = 3;

type Packets = UnboundedSender<Result<Vec<u8>>>;

struct Raw(SOCKET);

impl Drop for Raw {
    fn drop(&mut self) {
        unsafe { closesocket(self.0) };
    }
}

fn failed(what: &str) -> anyhow::Error {
    anyhow!("{what}: {:?}", unsafe { WSAGetLastError() })
}

/// IPv4 addresses of every card that works now.
fn addresses() -> Vec<Ipv4Addr> {
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut size = 64 * 1024u32;
    let mut found = Vec::new();
    for _ in 0..3 {
        // u64: the list has pointers in it and must be aligned like one.
        let mut buffer = vec![0u64; size.div_ceil(8) as usize];
        let first = buffer.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        // On ERROR_BUFFER_OVERFLOW `size` says how much it wants.
        let code = unsafe {
            GetAdaptersAddresses(u32::from(AF_INET.0), flags, None, Some(first), &mut size)
        };
        if code != 0 {
            continue;
        }
        let mut card = first.cast_const();
        while let Some(this) = unsafe { card.as_ref() } {
            card = this.Next;
            if this.OperStatus != IfOperStatusUp || this.IfType == IF_TYPE_SOFTWARE_LOOPBACK {
                continue;
            }
            let mut address = this.FirstUnicastAddress.cast_const();
            while let Some(one) = unsafe { address.as_ref() } {
                address = one.Next;
                let socket = one.Address.lpSockaddr.cast::<SOCKADDR_IN>();
                if let Some(ip) = unsafe { socket.as_ref() } {
                    found.push(Ipv4Addr::from(ip.sin_addr));
                }
            }
        }
        break;
    }
    found
}

fn open(address: Ipv4Addr) -> anyhow::Result<Raw> {
    unsafe {
        let raw = Raw(socket(i32::from(AF_INET.0), SOCK_RAW, IPPROTO_IP.0)
            .map_err(|_| failed("raw socket"))?);
        for (option, value) in [(SO_RCVBUF, BUFFER), (SO_RCVTIMEO, 1000)] {
            if setsockopt(raw.0, SOL_SOCKET, option, Some(&value.to_ne_bytes())) == SOCKET_ERROR {
                return Err(failed("socket option"));
            }
        }
        let name = SOCKADDR_IN {
            sin_family: AF_INET,
            sin_port: 0,
            sin_addr: IN_ADDR::from(address),
            sin_zero: [0; 8],
        };
        let size = size_of::<SOCKADDR_IN>() as i32;
        if bind(raw.0, (&raw const name).cast::<SOCKADDR>(), size) == SOCKET_ERROR {
            return Err(failed("bind"));
        }
        let mode = RCVALL_IPLEVEL;
        let mut returned = 0;
        let code = WSAIoctl(
            raw.0,
            SIO_RCVALL,
            Some((&raw const mode).cast::<c_void>()),
            4,
            None,
            0,
            &mut returned,
            None,
            None,
        );
        if code == SOCKET_ERROR {
            return Err(failed("SIO_RCVALL"));
        }
        Ok(raw)
    }
}

/// Reads one card until told to [`stop`](AtomicBool), then sets it itself: the card is not read any more.
fn read(raw: Raw, address: Ipv4Addr, stop: &AtomicBool, packets: &Packets) {
    let about = format!("raw read {address}");
    let mut has_read = false;
    let mut buffer = vec![0u8; 65_536];
    while !stop.load(Ordering::Relaxed) && !packets.is_closed() {
        let size = unsafe { recv(raw.0, &mut buffer, Default::default()) };
        match usize::try_from(size) {
            Ok(size) => {
                let ip = &buffer[..size];
                if is_game(ip) {
                    if !has_read {
                        has_read = true;
                        quiet::capture().over(&about);
                    }
                    let _ = packets.send(Ok([&ETHERNET, ip].concat()));
                }
            }
            Err(_) if unsafe { WSAGetLastError() } == WSAETIMEDOUT => (),
            Err(_) => {
                let e = failed("a network card is not read any more").to_string();
                let news = quiet::capture().news(&about, &e);
                if let Some(silent) = news {
                    tracing::info!("{e}{}", quiet::before(silent));
                }
                break;
            }
        }
    }
    stop.store(true, Ordering::Relaxed);
}

/// The cards that are being read.
#[derive(Default)]
struct Cards {
    open: HashMap<Ipv4Addr, Arc<AtomicBool>>,
    refused: HashMap<Ipv4Addr, String>,
}

impl Cards {
    /// No network at all is not a failure: it will come. An error is when there are cards, and not one lets us in.
    fn look(&mut self, packets: &Packets) -> anyhow::Result<()> {
        let now = addresses();
        self.open.retain(|address, stop| {
            if !now.contains(address) {
                stop.store(true, Ordering::Relaxed);
            }
            !stop.load(Ordering::Relaxed)
        });
        self.refused.retain(|address, _| now.contains(address));
        for address in now {
            if self.open.contains_key(&address) {
                continue;
            }
            match open(address) {
                Ok(raw) => {
                    let stop = Arc::new(AtomicBool::new(false));
                    self.refused.remove(&address);
                    self.open.insert(address, stop.clone());
                    let refusals = quiet::capture().over(&format!("raw refused {address}"));
                    let first = quiet::capture().news(&format!("raw open {address}"), "");
                    if refusals.is_some() || first.is_some() {
                        let before = quiet::before(refusals.unwrap_or(0));
                        let count = self.open.len();
                        tracing::info!("raw socket: {count} network cards are read{before}");
                    }
                    let packets = packets.clone();
                    thread::spawn(move || read(raw, address, &stop, &packets));
                }
                Err(e) => {
                    let e = e.to_string();
                    // Said once, not every [`LOOK_AGAIN`]. The address itself stays out of the log.
                    let news = quiet::capture().news(&format!("raw refused {address}"), &e);
                    if let Some(silent) = news {
                        let before = quiet::before(silent);
                        tracing::info!("raw socket: a network card is not read: {e}{before}");
                    }
                    self.refused.insert(address, e);
                }
            }
        }
        match self.refused.values().next() {
            Some(e) if self.open.is_empty() => Err(anyhow!("{e}")),
            _ => Ok(()),
        }
    }
}

pub struct RawBackend {
    packet_rx: UnboundedReceiver<Result<Vec<u8>>>,
}

impl RawBackend {
    pub fn new() -> Result<Self> {
        let failure = |error| CaptureError::Capture {
            has_captured: false,
            error,
        };
        unsafe {
            let mut data = WSADATA::default();
            if WSAStartup(0x0202, &mut data) != 0 {
                return Err(failure(anyhow!("no Winsock")));
            }
        }
        let (packets, packet_rx) = mpsc::unbounded_channel();
        let mut cards = Cards::default();
        cards.look(&packets).map_err(failure)?;
        thread::spawn(move || {
            let mut failures = 0;
            while !packets.is_closed() {
                thread::sleep(LOOK_AGAIN);
                let Err(e) = cards.look(&packets) else {
                    failures = 0;
                    quiet::capture().over("raw");
                    continue;
                };
                failures += 1;
                if failures == GIVE_UP {
                    let news = quiet::capture().news("raw", &e.to_string());
                    if let Some(silent) = news {
                        tracing::error!("raw socket: {e}{}", quiet::before(silent));
                    }
                    let _ = packets.send(Err(CaptureError::CaptureClosed));
                    break;
                }
            }
        });
        Ok(Self { packet_rx })
    }
}

#[async_trait]
impl CaptureBackend for RawBackend {
    async fn next_packet(&mut self) -> Result<Vec<u8>> {
        self.packet_rx
            .recv()
            .await
            .unwrap_or(Err(CaptureError::CaptureClosed))
    }
}
