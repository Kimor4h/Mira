use super::*;
use crate::advertisement::ble::COMPANY;
use dbus::{
    arg::{self, PropMap, RefArg, Variant},
    blocking::{
        Connection,
        stdintf::org_freedesktop_dbus::{
            ObjectManager, ObjectManagerInterfacesAdded, ObjectManagerInterfacesRemoved,
            PropertiesPropertiesChanged,
        },
    },
    message::SignalArgs,
};
use std::collections::HashMap;

#[cfg(test)]
#[test]
fn bluez_variants_decode_only_same_signal_fragments() {
    use crate::advertisement::ble::UUID;
    let mut props = PropMap::new();
    let services = HashMap::from([(UUID.to_owned(), Variant(vec![0u8, 0, 1, 1]))]);
    let manufacturers = HashMap::from([(COMPANY, Variant(vec![3u8, 0x12, 2, 3, 4]))]);
    props.insert("ServiceData".into(), Variant(Box::new(services)));
    props.insert("ManufacturerData".into(), Variant(Box::new(manufacturers)));
    let msg = dbus::Message::new_signal("/", DEVICE, "Example")
        .unwrap()
        .append1(props);
    let mut decoded: PropMap = msg.read1().unwrap();
    assert_eq!(fragments(&decoded).decode().unwrap().id, [1, 2, 3, 4]);
    decoded.remove("ServiceData");
    assert!(fragments(&decoded).decode().is_none());
}

const BLUEZ: &str = "org.bluez";
const ADAPTER: &str = "org.bluez.Adapter1";
const LE_ADV_MGR: &str = "org.bluez.LEAdvertisingManager1";
const DEVICE: &str = "org.bluez.Device1";
const TIMEOUT: Duration = Duration::from_millis(750);

fn fragments(props: &PropMap) -> Fragments {
    let mut data = Fragments::default();
    type Manufacturers = HashMap<u16, Variant<Box<dyn RefArg>>>;
    if let Some(map) = arg::prop_cast::<Manufacturers>(props, "ManufacturerData")
        && let Some(payload) = map.get(&COMPANY).and_then(|v| arg::cast::<Vec<u8>>(&*v.0))
    {
        data.add_manufacturer(COMPANY, payload);
    }
    if let Some(map) = arg::prop_cast::<PropMap>(props, "ServiceData") {
        for (uuid, value) in map {
            if let Some(payload) = arg::cast::<Vec<u8>>(&*value.0) {
                data.add_service(uuid, payload);
            }
        }
    }
    data
}

fn wait_for_powered_adapter(
    bus: &Connection,
    handles: &ScanHandles,
    stop: &StopSignal,
) -> Result<ScanOutcome, dbus::Error> {
    let ready = Arc::new(AtomicBool::new(false));
    let added_ready = Arc::clone(&ready);
    bus.add_match(
        ObjectManagerInterfacesAdded::match_rule(None, None).with_sender(BLUEZ),
        move |event: ObjectManagerInterfacesAdded, _, _| {
            if event
                .interfaces
                .get(ADAPTER)
                .and_then(|p| arg::prop_cast::<bool>(p, "Powered"))
                == Some(&true)
            {
                added_ready.store(true, Ordering::Release);
            }
            true
        },
    )?;
    let changed_ready = Arc::clone(&ready);
    bus.add_match(
        PropertiesPropertiesChanged::match_rule(None, None).with_sender(BLUEZ),
        move |event: PropertiesPropertiesChanged, _, _| {
            if event.interface_name == ADAPTER
                && arg::prop_cast::<bool>(&event.changed_properties, "Powered") == Some(&true)
            {
                changed_ready.store(true, Ordering::Release);
            }
            true
        },
    )?;
    // Re-check after subscribing so an adapter powered on during match setup is not missed.
    let objects = bus.with_proxy(BLUEZ, "/", TIMEOUT).get_managed_objects()?;
    if objects.into_values().any(|interfaces| {
        interfaces
            .get(ADAPTER)
            .and_then(|p| arg::prop_cast::<bool>(p, "Powered"))
            == Some(&true)
    }) {
        return Ok(ScanOutcome::RetryNow);
    }
    handles.set_state(ScannerState::Waiting);
    while !ready.load(Ordering::Acquire) {
        if stop.is_stopped() {
            return Ok(ScanOutcome::StoppedByCaller);
        }
        let _ = bus.process(Duration::from_millis(100))?;
    }
    Ok(ScanOutcome::RetryNow)
}

fn adapter_removed(event: &ObjectManagerInterfacesRemoved, path: &dbus::Path<'_>) -> bool {
    event.object == *path
        && event
            .interfaces
            .iter()
            .any(|interface| interface == ADAPTER)
}

fn scan_exit(runtime: Duration, bus_failed: bool) -> ScanOutcome {
    ScanOutcome::Exited {
        reset_backoff: !bus_failed && runtime >= STABLE_SCAN,
    }
}

fn scan_once(
    tx: &mpsc::SyncSender<Packet>,
    handles: &ScanHandles,
    stop: &StopSignal,
) -> Result<ScanOutcome, dbus::Error> {
    let bus = Connection::new_system()?;
    let objects = bus.with_proxy(BLUEZ, "/", TIMEOUT).get_managed_objects()?;
    // Never replay cached Device1 properties from GetManagedObjects as live presence.
    let Some((path, interfaces)) = objects.into_iter().find(|(_, interfaces)| {
        interfaces
            .get(ADAPTER)
            .and_then(|p| arg::prop_cast::<bool>(p, "Powered"))
            == Some(&true)
    }) else {
        return wait_for_powered_adapter(&bus, handles, stop);
    };
    let ext_support = interfaces
        .get(LE_ADV_MGR)
        .and_then(|p| arg::prop_cast::<Vec<String>>(p, "SupportedSecondaryChannels"))
        .map(|channels| !channels.is_empty());
    handles.set_extended_capability(ext_support);
    let scan_mode = ext_support.map(|supported| {
        if supported {
            BleScanMode::Extended
        } else {
            BleScanMode::Legacy
        }
    });
    let prefix = format!("{path}/");
    let added = tx.clone();
    let devices = prefix.clone();
    bus.add_match(
        ObjectManagerInterfacesAdded::match_rule(None, None).with_sender(BLUEZ),
        move |event: ObjectManagerInterfacesAdded, _, _| {
            if event.object.starts_with(&devices)
                && let Some(props) = event.interfaces.get(DEVICE)
            {
                submit(&added, fragments(props));
            }
            true
        },
    )?;
    let running = Arc::new(AtomicBool::new(true));
    let removed_running = Arc::clone(&running);
    let removed_path = path.clone();
    bus.add_match(
        ObjectManagerInterfacesRemoved::match_rule(None, None).with_sender(BLUEZ),
        move |event: ObjectManagerInterfacesRemoved, _, _| {
            if adapter_removed(&event, &removed_path) {
                removed_running.store(false, Ordering::Release);
            }
            true
        },
    )?;
    let changed_running = Arc::clone(&running);
    let adapter_path = path.clone();
    let changed_tx = tx.clone();
    bus.add_match(
        PropertiesPropertiesChanged::match_rule(None, None).with_sender(BLUEZ),
        move |event: PropertiesPropertiesChanged, _, msg| {
            if let Some(source) = msg.path() {
                if event.interface_name == DEVICE && source.starts_with(&prefix) {
                    submit(&changed_tx, fragments(&event.changed_properties));
                }
                if event.interface_name == ADAPTER
                    && source == adapter_path
                    && ["Powered", "Discovering"].iter().any(|k| {
                        arg::prop_cast::<bool>(&event.changed_properties, k) == Some(&false)
                    })
                {
                    changed_running.store(false, Ordering::Release);
                }
            }
            true
        },
    )?;
    let adapter = bus.with_proxy(BLUEZ, path, TIMEOUT);
    let mut filter = PropMap::new();
    filter.insert("Transport".into(), Variant(Box::new("le".to_owned())));
    filter.insert("DuplicateData".into(), Variant(Box::new(true)));
    let (): () = adapter.method_call(ADAPTER, "SetDiscoveryFilter", (filter,))?;
    if stop.is_stopped() {
        return Ok(ScanOutcome::StoppedByCaller);
    }
    let (): () = adapter.method_call(ADAPTER, "StartDiscovery", ())?;
    let running_since = Instant::now();
    handles.mark_running(scan_mode);
    let outcome = loop {
        if stop.is_stopped() {
            break ScanOutcome::StoppedByCaller;
        }
        let bus_failed = bus.process(Duration::from_millis(100)).is_err();
        if bus_failed || !running.load(Ordering::Acquire) {
            break scan_exit(running_since.elapsed(), bus_failed);
        }
    };
    handles.set_state(ScannerState::Waiting);
    let _: Result<(), _> = adapter.method_call(ADAPTER, "StopDiscovery", ());
    Ok(outcome)
}

#[test]
fn only_the_selected_adapter_removal_ends_discovery() {
    let path = dbus::Path::new("/org/bluez/hci0").unwrap();
    let mut event = ObjectManagerInterfacesRemoved {
        object: dbus::Path::new("/org/bluez/hci1").unwrap(),
        interfaces: vec![ADAPTER.into()],
    };
    assert!(!adapter_removed(&event, &path));
    event.object = path.clone();
    event.interfaces = vec![LE_ADV_MGR.into()];
    assert!(!adapter_removed(&event, &path));
    event.interfaces.push(ADAPTER.into());
    assert!(adapter_removed(&event, &path));
}

#[test]
fn only_stable_scans_without_bus_errors_reset_backoff() {
    let retry = ScanOutcome::Exited {
        reset_backoff: false,
    };
    assert_eq!(scan_exit(Duration::from_millis(1999), false), retry);
    assert_eq!(scan_exit(Duration::from_secs(5), true), retry);
    assert_eq!(
        scan_exit(Duration::from_secs(2), false),
        ScanOutcome::Exited {
            reset_backoff: true
        }
    );
}

pub(super) fn scan(
    tx: &mpsc::SyncSender<Packet>,
    handles: &ScanHandles,
    stop: &StopSignal,
) -> ScanOutcome {
    match scan_once(tx, handles, stop) {
        Ok(outcome) => outcome,
        Err(_) => {
            if stop.is_stopped() {
                ScanOutcome::StoppedByCaller
            } else {
                ScanOutcome::Exited {
                    reset_backoff: false,
                }
            }
        }
    }
}
