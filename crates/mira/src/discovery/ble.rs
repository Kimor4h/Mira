//! Only fragments reported together may be combined. Never retain a radio
//! address, or join a later scan response to a potentially unrelated device.
use crate::advertisement::ble::Fragments;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, Ordering},
        mpsc,
    },
    time::Instant,
};

#[cfg(windows)]
#[path = "ble/windows.rs"]
mod backend;
#[cfg(target_os = "linux")]
#[path = "ble/linux.rs"]
mod backend;

type Packet = (Instant, Fragments);
const QUEUE: usize = 64;
const EXTENDED_UNKNOWN: u8 = 0;
const EXTENDED_UNSUPPORTED: u8 = 1;
const EXTENDED_SUPPORTED: u8 = 2;

pub(super) struct BleScanner {
    packets: mpsc::Receiver<Packet>,
    available: Arc<AtomicBool>,
    extended: Arc<AtomicU8>,
    stop: mpsc::Sender<()>,
}

impl BleScanner {
    pub(super) fn start() -> Self {
        let (sender, packets) = mpsc::sync_channel(QUEUE);
        let (stop, shutdown) = mpsc::channel();
        let available = Arc::new(AtomicBool::new(false));
        let extended = Arc::new(AtomicU8::new(EXTENDED_UNKNOWN));
        #[cfg(any(windows, target_os = "linux"))]
        {
            let active = available.clone();
            let ext = extended.clone();
            // Bluetooth activation and system bus calls must not extend a CLI deadline.
            let _ = std::thread::Builder::new()
                .name("ble-discovery".into())
                .spawn(move || {
                    let _ = backend::scan(sender, &active, &ext, shutdown);
                    active.store(false, Ordering::Release);
                });
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        drop((sender, shutdown));
        Self {
            packets,
            available,
            extended,
            stop,
        }
    }
    pub(super) fn available(&self) -> bool {
        self.available.load(Ordering::Acquire)
    }
    pub(super) fn extended(&self) -> Option<bool> {
        match self.extended.load(Ordering::Acquire) {
            EXTENDED_SUPPORTED => Some(true),
            EXTENDED_UNSUPPORTED => Some(false),
            _ => None,
        }
    }
    pub(super) fn pending(&self) -> impl Iterator<Item = Packet> + '_ {
        self.packets.try_iter().take(QUEUE)
    }
}

impl Drop for BleScanner {
    fn drop(&mut self) {
        // The worker owns the OS handles and unregisters its callbacks. Late
        // packets can only reach this scanner's disconnected channel.
        let _ = self.stop.send(());
    }
}

#[cfg(any(windows, target_os = "linux"))]
fn set_extended(slot: &AtomicU8, supported: Option<bool>) {
    let encoded = match supported {
        Some(true) => EXTENDED_SUPPORTED,
        Some(false) => EXTENDED_UNSUPPORTED,
        None => EXTENDED_UNKNOWN,
    };
    slot.store(encoded, Ordering::Release);
}

#[cfg(any(windows, target_os = "linux"))]
fn submit(tx: &mpsc::SyncSender<Packet>, data: Fragments) {
    if !data.service.is_empty() || !data.manufacturer.is_empty() {
        let _ = tx.try_send((Instant::now(), data));
    }
}
