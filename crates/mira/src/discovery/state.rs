use super::*;

#[derive(Default)]
pub(super) struct BrowseState {
    pub(super) mdns: BTreeMap<String, Observation>,
    mdns_hidden_overflow: BTreeMap<String, DeviceId>,
    ble: BTreeMap<DeviceId, Sighting>,
    pub(super) ble_available: bool,
    pub(super) ble_extended: Option<bool>,
    pub(super) ble_scan_mode: Option<BleScanMode>,
    pub(super) mdns_error: bool,
}

struct Sighting {
    ad: advertisement::ble::Advertisement,
    last_seen: Instant,
    needs_probe: bool,
}

pub(super) const BLE_TTL: Duration = Duration::from_secs(30);

impl BrowseState {
    pub(super) fn ble_observed(&self) -> usize {
        self.ble.len()
    }

    pub(super) fn expire(&mut self, now: Instant) {
        self.ble
            .retain(|_, entry| now.saturating_duration_since(entry.last_seen) < BLE_TTL);
    }

    fn has_mdns_endpoint(&self, key: DeviceId) -> bool {
        self.mdns.values().any(|obs| {
            matches!(obs, Observation::Remote { id, device, .. }
            if *id == key.id && device.device_type == key.device_type)
        })
    }

    pub(super) fn defer_ble_probe(&mut self, key: DeviceId) {
        if let Some(sighting) = self.ble.get_mut(&key) {
            sighting.needs_probe = false;
        }
    }

    /// Only changes in presence should raise the query rate. Repeated
    /// identical packets just refresh this source's own expiry.
    pub(super) fn observe_ble(
        &mut self,
        mut ad: advertisement::ble::Advertisement,
        seen: Instant,
        network: &Network,
    ) -> bool {
        let key = DeviceId {
            device_type: ad.kind,
            id: ad.id,
        };
        ad.address = ad.address.filter(|addr| network.allows(*addr, None));
        if self.ble.len() >= MAX_SERVICES && !self.ble.contains_key(&key) {
            return false;
        }
        let previous = self.ble.get(&key);
        if previous.is_some_and(|entry| entry.last_seen > seen) {
            return false;
        }
        let needs_probe = ad.address.is_none() && !self.has_mdns_endpoint(key);
        let hint = needs_probe && previous.is_none_or(|prev| !prev.needs_probe || prev.ad != ad);
        self.ble.insert(
            key,
            Sighting {
                ad,
                last_seen: seen,
                needs_probe,
            },
        );
        hint
    }

    fn hidden_device(observation: &Observation) -> Option<DeviceId> {
        match observation {
            Observation::Remote {
                id,
                device,
                name_hidden: true,
                ..
            } => Some(DeviceId {
                device_type: device.device_type,
                id: *id,
            }),
            Observation::NoEndpoint {
                device,
                name_hidden: true,
            } => Some(*device),
            _ => None,
        }
    }

    fn mdns_table_hidden(&self) -> HashSet<DeviceId> {
        self.mdns.values().filter_map(Self::hidden_device).collect()
    }

    fn record_hidden_overflow(&mut self, key: String, device_id: DeviceId) {
        if let Some(existing) = self.mdns_hidden_overflow.get_mut(&key) {
            *existing = device_id;
            return;
        }
        if self.mdns_hidden_overflow.len() >= MAX_SERVICES {
            let evict = if self.ble.contains_key(&device_id) {
                self.mdns_hidden_overflow
                    .iter()
                    .find(|(_, d)| !self.ble.contains_key(d))
                    .or_else(|| {
                        let table_hidden = self.mdns_table_hidden();
                        self.mdns_hidden_overflow
                            .iter()
                            .find(|(_, d)| table_hidden.contains(d))
                    })
                    .or_else(|| {
                        let mut counts = std::collections::HashMap::<DeviceId, usize>::new();
                        for d in self.mdns_hidden_overflow.values() {
                            *counts.entry(*d).or_insert(0) += 1;
                        }
                        self.mdns_hidden_overflow
                            .iter()
                            .find(|(_, d)| counts.get(d).copied().unwrap_or(0) > 1)
                    })
                    .map(|(k, _)| k.clone())
            } else {
                None
            };
            let Some(evict) = evict else {
                return;
            };
            self.mdns_hidden_overflow.remove(&evict);
        }
        self.mdns_hidden_overflow.insert(key, device_id);
    }

    pub(super) fn observe(&mut self, event: ServiceEvent, local: &HashSet<IpAddr>) {
        match event {
            ServiceEvent::ServiceFound(_, key) => {
                if self.mdns.len() < MAX_SERVICES {
                    self.mdns
                        .entry(key.to_ascii_lowercase())
                        .or_insert(Observation::Pending);
                }
            }
            ServiceEvent::ServiceResolved(service) => {
                let status = classify(
                    service.get_addresses().iter().map(|ip| ip.to_ip_addr()),
                    local,
                    service.get_property_val("AppData").flatten(),
                );
                let key = service.get_fullname().to_ascii_lowercase();
                if self.mdns.len() < MAX_SERVICES || self.mdns.contains_key(&key) {
                    self.mdns_hidden_overflow.remove(&key);
                    if let Observation::Remote { id, device, .. } = &status {
                        let device_id = DeviceId {
                            device_type: device.device_type,
                            id: *id,
                        };
                        if let Some(sighting) = self.ble.get_mut(&device_id) {
                            sighting.needs_probe = false;
                        }
                    }
                    self.mdns.insert(key, status);
                } else if let Some(device_id) = Self::hidden_device(&status) {
                    self.record_hidden_overflow(key, device_id);
                } else {
                    self.mdns_hidden_overflow.remove(&key);
                }
            }
            ServiceEvent::ServiceRemoved(_, key) => {
                let key = key.to_ascii_lowercase();
                self.mdns.remove(&key);
                self.mdns_hidden_overflow.remove(&key);
            }
            _ => {}
        }
    }

    pub(super) fn notify_if_changed(
        &self,
        previous: &mut Vec<Device>,
        emit: &mut OnChange<'_>,
    ) -> io::Result<()> {
        let current = self.snapshot(0).devices;
        if current != *previous {
            emit(&current)?;
            *previous = current;
        }
        Ok(())
    }

    fn mdns_hidden(&self) -> HashSet<DeviceId> {
        let mut hidden = self.mdns_table_hidden();
        hidden.extend(self.mdns_hidden_overflow.values().copied());
        hidden
    }

    pub(super) fn hidden_names(&self) -> BTreeSet<DeviceId> {
        let mdns_hidden = self.mdns_hidden();
        let mut mdns_public = HashSet::new();
        for observation in self.mdns.values() {
            if let Observation::Remote {
                id,
                device,
                name_hidden: false,
                ..
            } = observation
            {
                let key = DeviceId {
                    device_type: device.device_type,
                    id: *id,
                };
                if !mdns_hidden.contains(&key)
                    && device
                        .name
                        .as_deref()
                        .map(str::trim)
                        .is_some_and(|name| !name.is_empty())
                {
                    mdns_public.insert(key);
                }
            }
        }
        let mut hidden: BTreeSet<DeviceId> = mdns_hidden.into_iter().collect();
        for (id, sighting) in &self.ble {
            if sighting.ad.name_hidden && !mdns_public.contains(id) {
                hidden.insert(*id);
            }
        }
        hidden
    }

    pub(super) fn candidates(&self) -> Candidates {
        let mut candidates = Candidates::new();
        let mdns_hidden = self.mdns_hidden();
        for observation in self.mdns.values() {
            if let Observation::Remote {
                id,
                device,
                addr,
                name_hidden,
            } = observation
            {
                let key = DeviceId {
                    device_type: device.device_type,
                    id: *id,
                };
                let visible_name = (!name_hidden && !mdns_hidden.contains(&key))
                    .then_some(device.name.as_deref())
                    .flatten()
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned);
                let peer = candidates.entry(key).or_insert_with(|| Endpoint {
                    media: MediumSet::from(Medium::Mdns),
                    addr: *addr,
                    kind: PeerKind(device.device_type),
                    name: visible_name.clone(),
                });
                if addr.is_ipv4() {
                    peer.addr = *addr;
                }
                if peer.name.is_none() {
                    peer.name = visible_name;
                }
            }
        }
        for (id, sighting) in &self.ble {
            let hidden = sighting.ad.name_hidden || mdns_hidden.contains(id);
            let ble_name = (!hidden)
                .then_some(sighting.ad.name.as_deref())
                .flatten()
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_owned);
            if let Some(peer) = candidates.get_mut(id) {
                peer.media.insert(Medium::Ble);
                if peer.name.is_none() && !hidden {
                    peer.name = ble_name;
                }
            } else if let Some(addr) = sighting.ad.address {
                candidates.insert(
                    *id,
                    Endpoint {
                        addr: addr.into(),
                        name: ble_name,
                        kind: PeerKind(id.device_type),
                        media: MediumSet::from(Medium::Ble),
                    },
                );
            }
        }
        candidates
    }

    pub(super) fn named_peer(&self, name: &str) -> io::Result<Option<Endpoint>> {
        let mut matches = self
            .candidates()
            .into_values()
            .filter(|peer| peer.name.as_deref() == Some(name));
        let found = matches.next();
        if matches.next().is_some() {
            return Err(io::Error::other("发现同名设备，请先修改设备名称"));
        }
        Ok(found)
    }

    pub(super) fn snapshot(&self, interfaces: usize) -> Report {
        let mut result = Report {
            interfaces,
            mdns_error: self.mdns_error,
            ..Report::default()
        };
        result.ble_available = self.ble_available;
        result.ble_extended = self.ble_extended;
        result.ble_scan_mode = self.ble_available.then_some(self.ble_scan_mode).flatten();
        result.ble_observed = self.ble.len();
        result.ble_endpoints = self
            .ble
            .values()
            .filter(|entry| entry.ad.address.is_some())
            .count();
        for observation in self.mdns.values() {
            match observation {
                Observation::Pending => result.unresolved += 1,
                Observation::Local => result.local += 1,
                Observation::Invalid => result.invalid += 1,
                Observation::NoEndpoint { .. } => result.missing_endpoint += 1,
                Observation::Remote { .. } => (),
            }
        }
        result.devices = self
            .candidates()
            .into_iter()
            .map(|(id, peer)| Device {
                name: peer.name,
                device_type: id.device_type,
            })
            .collect();
        result
    }
}
