use super::*;

#[derive(Default)]
pub(super) struct BrowseState {
    pub(super) mdns: BTreeMap<String, Observation>,
    ble: BTreeMap<DeviceId, Sighting>,
    pub(super) ble_available: bool,
    pub(super) ble_extended: Option<bool>,
}

struct Sighting {
    ad: advertisement::ble::Advertisement,
    last_seen: Instant,
    needs_probe: bool,
}

pub(super) const BLE_TTL: Duration = Duration::from_secs(30);

impl BrowseState {
    pub(super) fn expire(&mut self, now: Instant) {
        self.ble
            .retain(|_, entry| now.saturating_duration_since(entry.last_seen) < BLE_TTL);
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
        let needs_probe = ad.address.is_none()
            && !self.mdns.values().any(|obs| {
                matches!(obs, Observation::Remote(id, device, _)
                if *id == key.id && device.device_type == key.device_type)
            });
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
                    self.mdns.insert(key, status);
                }
            }
            ServiceEvent::ServiceRemoved(_, key) => {
                self.mdns.remove(&key.to_ascii_lowercase());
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

    pub(super) fn candidates(&self) -> Candidates {
        let mut candidates = Candidates::new();
        for observation in self.mdns.values() {
            if let Observation::Remote(id, device, addr) = observation {
                let key = DeviceId {
                    device_type: device.device_type,
                    id: *id,
                };
                let peer = candidates.entry(key).or_insert_with(|| Endpoint {
                    media: MediumSet::from(Medium::Mdns),
                    addr: *addr,
                    kind: PeerKind(device.device_type),
                    name: device.name.clone(),
                });
                if addr.is_ipv4() {
                    peer.addr = *addr;
                }
                if peer.name.is_none() {
                    peer.name.clone_from(&device.name);
                }
            }
        }
        for (id, sighting) in &self.ble {
            if let Some(peer) = candidates.get_mut(id) {
                peer.media.insert(Medium::Ble);
            } else if let Some(addr) = sighting.ad.address {
                candidates.insert(
                    *id,
                    Endpoint {
                        addr: addr.into(),
                        name: sighting.ad.name.clone(),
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
            ..Report::default()
        };
        result.ble_available = self.ble_available;
        result.ble_extended = self.ble_available.then_some(self.ble_extended).flatten();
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
                Observation::NoEndpoint => result.missing_endpoint += 1,
                Observation::Remote(..) => (),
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
