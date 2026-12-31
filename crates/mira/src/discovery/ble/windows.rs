use super::*;
use crate::advertisement::ble::{COMPANY, MAX_PACKET, SERVICE, UUID};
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
    handles: &ScanHandles,
    stop: &StopSignal,
    mode: BleScanMode,
) -> Result<ModeAttemptOutcome> {
    let watcher = Watcher::new()?;
    watcher.SetScanningMode(BluetoothLEScanningMode::Active)?;
    if mode == BleScanMode::Extended {
        watcher.SetAllowExtendedAdvertisements(true)?;
    }
    let sender = tx.clone();
    let attempt_alive = Arc::new(AtomicBool::new(true));
    let callback_alive = Arc::clone(&attempt_alive);
    let handler = TypedEventHandler::<Watcher, Received>::new(move |_, event| {
        if callback_alive.load(Ordering::Acquire)
            && let Some(event) = event.as_ref()
            && let Ok(data) = fragments(event)
        {
            submit(&sender, data);
        }
        Ok(())
    });
    let token = watcher.Received(&handler)?;
    let mut stopped_by_caller = false;
    let mut runtime = None;
    if !stop.is_stopped() {
        if watcher.Start().is_ok() {
            let started_at = Instant::now();
            let mut running_since = None;
            loop {
                match watcher.Status() {
                    Ok(Status::Started) => {
                        running_since.get_or_insert_with(Instant::now);
                        handles.mark_running(Some(mode));
                    }
                    Ok(Status::Created) if started_at.elapsed() < Duration::from_secs(2) => {}
                    _ => break,
                }
                if stop.wait_timeout(Duration::from_millis(100)) {
                    stopped_by_caller = true;
                    break;
                }
            }
            runtime = running_since.map(|start| start.elapsed());
            let _ = watcher.Stop();
        }
    } else {
        stopped_by_caller = true;
    }
    attempt_alive.store(false, Ordering::Release);
    handles.set_state(ScannerState::Waiting);
    let _ = watcher.RemoveReceived(token);
    Ok(if stopped_by_caller {
        ModeAttemptOutcome::StoppedByCaller
    } else if let Some(duration) = runtime {
        ModeAttemptOutcome::Ended(duration)
    } else {
        ModeAttemptOutcome::Failed
    })
}

fn supports_extended_advertising() -> Option<bool> {
    let adapter = BluetoothAdapter::GetDefaultAsync().ok()?.get().ok()?;
    adapter.IsExtendedAdvertisingSupported().ok()
}

pub(super) fn scanner()
-> impl FnMut(&mpsc::SyncSender<Packet>, &ScanHandles, &StopSignal) -> ScanOutcome {
    let mut short_runs = 0;
    move |tx, handles, stop| {
        run_extended_with_fallback(
            &mut short_runs,
            supports_extended_advertising(),
            handles,
            || stop.is_stopped(),
            |mode| run_watcher(tx, handles, stop, mode).unwrap_or(ModeAttemptOutcome::Failed),
        )
    }
}
