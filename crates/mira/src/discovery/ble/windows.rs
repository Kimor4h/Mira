use super::*;
use crate::advertisement::ble::{COMPANY, MAX_PACKET, SERVICE, UUID};
use std::time::Duration;
use windows::{
    Devices::Bluetooth::{
        Advertisement::{
            BluetoothLEAdvertisementReceivedEventArgs as Received,
            BluetoothLEAdvertisementWatcher as Watcher,
            BluetoothLEAdvertisementWatcherStatus as Status, BluetoothLEScanningMode,
        },
        BluetoothAdapter,
    },
    Foundation::TypedEventHandler,
    Storage::Streams::{DataReader, IBuffer},
    core::Result,
};

fn bytes(buffer: IBuffer) -> Result<Vec<u8>> {
    let len = buffer.Length()? as usize;
    if len > MAX_PACKET {
        return Ok(Vec::new());
    }
    let mut out = vec![0; len];
    DataReader::FromBuffer(&buffer)?.ReadBytes(&mut out)?;
    Ok(out)
}

fn fragments(event: &Received) -> Result<Fragments> {
    let ad = event.Advertisement()?;
    let mut data = Fragments::default();
    let manufacturers = ad.ManufacturerData()?;
    for i in 0..manufacturers.Size()? {
        let item = manufacturers.GetAt(i)?;
        if item.CompanyId()? == COMPANY {
            data.add_manufacturer(COMPANY, &bytes(item.Data()?)?);
        }
    }
    let sections = ad.DataSections()?;
    for i in 0..sections.Size()? {
        let item = sections.GetAt(i)?;
        match item.DataType()? {
            0x16 => {
                let value = bytes(item.Data()?)?;
                if let Some((prefix, payload)) = value.split_first_chunk()
                    && u16::from_le_bytes(*prefix) == SERVICE
                {
                    data.add_service(UUID, payload);
                }
            }
            0x21 => {
                let value = bytes(item.Data()?)?;
                if let Some((prefix, payload)) = value.split_first_chunk()
                    && u128::from_le_bytes(*prefix) == 0x0000fcc0_0000_1000_8000_00805f9b34fb
                {
                    data.add_service(UUID, payload);
                }
            }
            _ => (),
        }
    }
    Ok(data)
}

fn run_watcher(
    tx: &mpsc::SyncSender<Packet>,
    active: &AtomicBool,
    stop: &mpsc::Receiver<()>,
    extended: bool,
) -> Result<bool> {
    let watcher = Watcher::new()?;
    watcher.SetScanningMode(BluetoothLEScanningMode::Active)?;
    if extended {
        watcher.SetAllowExtendedAdvertisements(true)?;
    }
    let sender = tx.clone();
    let handler = TypedEventHandler::<Watcher, Received>::new(move |_, event| {
        if let Some(event) = event.as_ref()
            && let Ok(data) = fragments(event)
        {
            submit(&sender, data);
        }
        Ok(())
    });
    let token = watcher.Received(&handler)?;
    let mut stopped_by_caller = false;
    if matches!(stop.try_recv(), Err(mpsc::TryRecvError::Empty)) && watcher.Start().is_ok() {
        let started_at = Instant::now();
        loop {
            match watcher.Status() {
                Ok(Status::Started) => active.store(true, Ordering::Release),
                Ok(Status::Created) if started_at.elapsed() < Duration::from_secs(2) => {}
                _ => break,
            }
            if !matches!(
                stop.recv_timeout(Duration::from_millis(100)),
                Err(mpsc::RecvTimeoutError::Timeout)
            ) {
                stopped_by_caller = true;
                break;
            }
        }
        let _ = watcher.Stop();
    }
    active.store(false, Ordering::Release);
    let _ = watcher.RemoveReceived(token);
    Ok(stopped_by_caller)
}

fn supports_extended_advertising() -> Option<bool> {
    let adapter = BluetoothAdapter::GetDefaultAsync().ok()?.get().ok()?;
    adapter.IsExtendedAdvertisingSupported().ok()
}

pub(super) fn scan(
    tx: mpsc::SyncSender<Packet>,
    active: &AtomicBool,
    extended: &AtomicU8,
    stop: mpsc::Receiver<()>,
) -> Result<()> {
    let ext_support = supports_extended_advertising();
    set_extended(extended, ext_support);
    if ext_support == Some(false) {
        let _ = run_watcher(&tx, active, &stop, false);
        return Ok(());
    }
    // Adapters without Bluetooth 5 extended advertising fail or abort immediately
    // when AllowExtendedAdvertisements is enabled; retry with legacy scanning.
    if !run_watcher(&tx, active, &stop, true).unwrap_or(false)
        && matches!(stop.try_recv(), Err(mpsc::TryRecvError::Empty))
    {
        set_extended(extended, Some(false));
        let _ = run_watcher(&tx, active, &stop, false);
    }
    Ok(())
}
