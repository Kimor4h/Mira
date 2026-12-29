use super::*;
use crate::advertisement::ble::COMPANY;
use dbus::{
    arg::{self, PropMap, RefArg, Variant},
    blocking::{
        Connection,
        stdintf::org_freedesktop_dbus::{
            ObjectManager, ObjectManagerInterfacesAdded, PropertiesPropertiesChanged,
        },
    },
    message::SignalArgs,
};
use std::{collections::HashMap, time::Duration};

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

pub(super) fn scan(
    tx: mpsc::SyncSender<Packet>,
    active: &AtomicBool,
    extended: &AtomicU8,
    stop: mpsc::Receiver<()>,
) -> Result<(), dbus::Error> {
    let bus = Connection::new_system()?;
    let objects = bus.with_proxy(BLUEZ, "/", TIMEOUT).get_managed_objects()?;
    // Never replay cached Device1 properties from GetManagedObjects as live presence.
    let Some((path, interfaces)) = objects.into_iter().find(|(_, interfaces)| {
        interfaces
            .get(ADAPTER)
            .and_then(|p| arg::prop_cast::<bool>(p, "Powered"))
            == Some(&true)
    }) else {
        return Ok(());
    };
    let ext_support = interfaces
        .get(LE_ADV_MGR)
        .and_then(|p| arg::prop_cast::<Vec<String>>(p, "SupportedSecondaryChannels"))
        .map(|channels| !channels.is_empty());
    set_extended(extended, ext_support);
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
    let powered = Arc::new(AtomicBool::new(true));
    let running = powered.clone();
    let adapter_path = path.clone();
    bus.add_match(
        PropertiesPropertiesChanged::match_rule(None, None).with_sender(BLUEZ),
        move |event: PropertiesPropertiesChanged, _, msg| {
            if let Some(source) = msg.path() {
                if event.interface_name == DEVICE && source.starts_with(&prefix) {
                    submit(&tx, fragments(&event.changed_properties));
                }
                if event.interface_name == ADAPTER
                    && source == adapter_path
                    && ["Powered", "Discovering"].iter().any(|k| {
                        arg::prop_cast::<bool>(&event.changed_properties, k) == Some(&false)
                    })
                {
                    running.store(false, Ordering::Release);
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
    if !matches!(stop.try_recv(), Err(mpsc::TryRecvError::Empty)) {
        return Ok(());
    }
    let (): () = adapter.method_call(ADAPTER, "StartDiscovery", ())?;
    active.store(true, Ordering::Release);
    while powered.load(Ordering::Acquire)
        && matches!(stop.try_recv(), Err(mpsc::TryRecvError::Empty))
    {
        if bus.process(Duration::from_millis(100)).is_err() {
            break;
        }
    }
    active.store(false, Ordering::Release);
    let _: Result<(), _> = adapter.method_call(ADAPTER, "StopDiscovery", ());
    Ok(())
}
