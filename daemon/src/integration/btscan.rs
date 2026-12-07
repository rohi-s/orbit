//! BlueZ LE advertisement scanner — the radio half of find-my-phone-by-proximity.
//!
//! This module does one thing: turn Bluetooth LE advertisements carrying Orbit's beacon UUID into a
//! stream of RSSI numbers. Interpreting those numbers for a human is [`crate::plugin::hunt`]'s job,
//! and the split is deliberate — the signal processing is worth unit testing and BlueZ is not
//! mockable.
//!
//! ## Why the phone has to advertise, rather than us reading the link we already have
//!
//! The laptop is paired to the phone as a hands-free unit and the ACL link is up whenever the phone
//! is in the room, so the obvious implementation is to read the RSSI of *that* link. **Measured on
//! this machine, 2026-08-19/20: that is not possible.** With the phone connected
//! (`Device1.Connected == true`, and PulseAudio holding `bluez_card.F0_65_AE_BA_C7_AF`):
//!
//! * `Device1.RSSI` is *declared* in introspection but carries no value, and reading it fails with
//!   `No such property 'RSSI'`. BlueZ only ever populates that property from inquiry results and
//!   advertising reports — never from an established connection.
//! * Starting discovery does not help. The phone answers no BR/EDR inquiry (Android is only
//!   discoverable while its Bluetooth settings screen is open) and advertises no stable identity, so
//!   it never appears as a discovery result. Verified over a 150-second LE scan: 25 other advertisers
//!   produced RSSI, the paired phone produced none.
//! * The kernel *does* know the number — `Read_RSSI` on the connection handle — but reaching it needs
//!   a privileged mgmt socket. `btmgmt conn-info` returns `status 0x14 (Permission Denied)` as this
//!   user, and granting the daemon `CAP_NET_ADMIN` is not a trade worth making for a convenience
//!   feature.
//!
//! So the phone advertises a beacon on request and the laptop measures *that*. It costs an Android
//! permission and a plugin round trip, and it is the only version of this feature that can work
//! without privilege escalation.
//!
//! ## Why LE-only discovery
//!
//! `SetDiscoveryFilter` pins the transport to `le` before discovery starts. The beacon is LE, so a
//! dual-mode scan would add a periodic BR/EDR *inquiry* that could only ever collect nothing — and
//! inquiry is the part that monopolises the radio, because the controller must hop the full inquiry
//! sequence rather than interleaving scan windows around an existing link.
//!
//! Candour about which half of that is measured: what **was** measured is that LE-only discovery
//! coexists with the hands-free link — a 150-second LE scan ran with the phone connected throughout
//! (`Device1.Connected` true at every poll, PulseAudio's `bluez_card` still present) and the link
//! survived it. That inquiry would *break* that link is reasoning from the spec, not something this
//! module has demonstrated; it is simply not worth testing, since inquiry has no upside here.
//!
//! ## Why the beacon is matched by service UUID and not by address
//!
//! Android's advertiser uses a rotating random address by default, so the `dev_XX_XX_…` object path
//! changes every few minutes and cannot identify the phone. Matching on the advertised service UUID
//! survives the rotation; the cost is that the set of matching object paths has to be tracked as
//! BlueZ discovers them, which is what `matching` below is for.
//!
//! ## Why signals and not polling
//!
//! BlueZ keeps the last RSSI it saw on the device object indefinitely. A poll of
//! `GetManagedObjects` therefore cannot tell "the beacon just reported -62" from "the beacon vanished
//! ten minutes ago and -62 is a fossil". `PropertiesChanged` fires only when an advertisement
//! actually arrives, which is the only way to honestly detect that the phone has gone quiet — and
//! going quiet is the single most important thing to report while someone is walking around looking
//! for it.

use std::collections::HashSet;

use zbus::zvariant::{OwnedObjectPath, OwnedValue};

/// The service UUID the phone advertises while a hunt is running, and the only thing that identifies
/// it. Randomly generated for Orbit; not registered with the Bluetooth SIG because a 128-bit random
/// UUID needs no registry to be collision-free. Must match `OrbitBeacon.BEACON_UUID` on the phone.
pub const BEACON_UUID: &str = "d82d3bc8-ced9-42cb-a474-4f75d7079e64";

const BLUEZ: &str = "org.bluez";
const ADAPTER_IFACE: &str = "org.bluez.Adapter1";
const DEVICE_IFACE: &str = "org.bluez.Device1";
const OBJMAN_IFACE: &str = "org.freedesktop.DBus.ObjectManager";

/// A live LE scan bound to one adapter.
pub struct BeaconScan {
    /// The **system** bus. Note this is a different connection from the daemon's session bus: BlueZ
    /// lives on the system bus, and there is no way to reach it from the session one. Opened per hunt
    /// rather than held for the daemon's life — a scanner that is only used when someone has lost
    /// their phone should not keep a system-bus connection open for weeks.
    conn: zbus::Connection,
    adapter: OwnedObjectPath,
}

impl BeaconScan {
    /// Connect to BlueZ and pick a powered adapter.
    ///
    /// The error strings are user-facing on purpose: every one of these failures is something the
    /// person holding the laptop can act on, and "hunt failed" with no reason would send them looking
    /// for a bug instead of switching Bluetooth on.
    pub async fn open() -> Result<Self, String> {
        let conn = zbus::Connection::system()
            .await
            .map_err(|e| format!("cannot reach the system bus, so BlueZ is unreachable: {e}"))?;
        let adapter = first_powered_adapter(&conn).await?;
        Ok(Self { conn, adapter })
    }

    /// Whether this laptop could hunt at all, as a reason string for `Plugin::probe`.
    pub async fn probe() -> Result<(), String> {
        Self::open().await.map(|_| ())
    }

    /// Begin LE-only discovery.
    ///
    /// `DuplicateData` is the load-bearing filter option. Without it BlueZ reports each advertiser
    /// once and then stays silent, which yields exactly one RSSI sample per device — useless for a
    /// trend. With it, every advertisement produces a `PropertiesChanged`.
    pub async fn start(&self) -> Result<(), String> {
        let adapter = self.adapter_proxy().await?;
        let mut filter = std::collections::HashMap::<&str, zbus::zvariant::Value>::new();
        filter.insert("Transport", "le".into());
        filter.insert("DuplicateData", true.into());
        // Take everything the radio hears. Filtering weak advertisements here would clip exactly the
        // samples that matter when the phone is far away, which is the start of every hunt.
        filter.insert("RSSI", (-127i16).into());
        adapter
            .call_method("SetDiscoveryFilter", &(filter,))
            .await
            .map_err(|e| format!("BlueZ rejected the LE discovery filter: {e}"))?;
        adapter
            .call_method("StartDiscovery", &())
            .await
            .map_err(|e| format!("BlueZ would not start scanning: {e}"))?;
        Ok(())
    }

    /// Stop discovery and drop the filter.
    ///
    /// Always called when a hunt ends, including on error paths. A scan left running is not a
    /// cosmetic leak: it keeps the radio busy and drains the laptop battery indefinitely, and BlueZ
    /// ties the discovery to *this connection*, so nothing else will ever clean it up.
    pub async fn stop(&self) {
        let Ok(adapter) = self.adapter_proxy().await else { return };
        if let Err(e) = adapter.call_method("StopDiscovery", &()).await {
            // Routinely "No discovery started" when a hunt is stopped twice. Not worth a warning.
            tracing::debug!("stopping the LE scan: {e}");
        }
    }

    /// Forward every beacon RSSI sample into `tx` until the caller drops the receiver.
    ///
    /// Runs until cancelled — the hunt aborts the task that owns this.
    pub async fn pump(&self, tx: tokio::sync::mpsc::UnboundedSender<i16>) {
        // One match rule for everything BlueZ says, dispatched on member below. Two narrower rules
        // (one for PropertiesChanged, one for InterfacesAdded) would mean two streams and a select!,
        // for no benefit: BlueZ's total signal volume during a scan is a few hundred messages a
        // minute.
        let rule = match zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .sender(BLUEZ)
        {
            Ok(b) => b.build(),
            Err(e) => {
                tracing::warn!("could not build the BlueZ signal match rule: {e}");
                return;
            }
        };
        let mut stream = match zbus::MessageStream::for_match_rule(rule, &self.conn, Some(256)).await
        {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("could not subscribe to BlueZ signals: {e}");
                return;
            }
        };

        // Device object paths known to be carrying our beacon UUID. Needed because
        // `PropertiesChanged` for an RSSI update contains *only* RSSI — the UUID list that identifies
        // the phone arrived earlier, in `InterfacesAdded` or in the sweep below.
        let mut matching: HashSet<String> = HashSet::new();
        for path in self.already_known_beacons().await {
            matching.insert(path);
        }
        if !matching.is_empty() {
            tracing::debug!(count = matching.len(), "beacon already known to BlueZ from a previous scan");
        }

        while let Some(Ok(msg)) = futures_util::StreamExt::next(&mut stream).await {
            let header = msg.header();
            let member = header.member().map(|m| m.as_str().to_string()).unwrap_or_default();
            match member.as_str() {
                "InterfacesAdded" => {
                    let Ok((path, ifaces)) = msg.body().deserialize::<(
                        OwnedObjectPath,
                        std::collections::HashMap<String, std::collections::HashMap<String, OwnedValue>>,
                    )>() else {
                        continue;
                    };
                    let Some(dev) = ifaces.get(DEVICE_IFACE) else { continue };
                    if !advertises_beacon(dev) {
                        continue;
                    }
                    let p = path.as_str().to_string();
                    // Logged at info because the address rotating mid-hunt is a thing that happens and
                    // is confusing to debug from the outside.
                    tracing::info!(path = %p, "beacon in range");
                    matching.insert(p);
                    if let Some(rssi) = dev.get("RSSI").and_then(as_i16) {
                        let _ = tx.send(rssi);
                    }
                }
                "PropertiesChanged" => {
                    let Ok((iface, changed, _)) = msg.body().deserialize::<(
                        String,
                        std::collections::HashMap<String, OwnedValue>,
                        Vec<String>,
                    )>() else {
                        continue;
                    };
                    if iface != DEVICE_IFACE {
                        continue;
                    }
                    let Some(path) = header.path().map(|p| p.as_str().to_string()) else { continue };
                    // A device BlueZ already knew about can reveal the beacon UUID later, when the
                    // advertisement is parsed. Without this branch a phone that was already in
                    // BlueZ's cache would never be recognised for the whole hunt.
                    if !matching.contains(&path) && advertises_beacon(&changed) {
                        tracing::info!(path = %path, "beacon identified on a device BlueZ already knew");
                        matching.insert(path.clone());
                    }
                    if !matching.contains(&path) {
                        continue;
                    }
                    if let Some(rssi) = changed.get("RSSI").and_then(as_i16) {
                        if tx.send(rssi).is_err() {
                            return; // the hunt ended
                        }
                    }
                }
                _ => {}
            }
        }
    }

    async fn adapter_proxy(&self) -> Result<zbus::Proxy<'_>, String> {
        zbus::Proxy::new(&self.conn, BLUEZ, self.adapter.clone(), ADAPTER_IFACE)
            .await
            .map_err(|e| format!("cannot talk to the Bluetooth adapter: {e}"))
    }

    /// Device paths already carrying our beacon UUID when the scan starts.
    ///
    /// BlueZ caches devices between scans, so the phone may be recognisable immediately rather than
    /// after its next advertisement. Worth the one call: it removes a startup delay from the readout.
    async fn already_known_beacons(&self) -> Vec<String> {
        let Ok(om) = zbus::Proxy::new(&self.conn, BLUEZ, "/", OBJMAN_IFACE).await else {
            return Vec::new();
        };
        let Ok(objs) = om
            .call_method("GetManagedObjects", &())
            .await
            .and_then(|m| {
                m.body().deserialize::<std::collections::HashMap<
                    OwnedObjectPath,
                    std::collections::HashMap<String, std::collections::HashMap<String, OwnedValue>>,
                >>()
            })
        else {
            return Vec::new();
        };
        objs.into_iter()
            .filter(|(_, ifaces)| {
                ifaces.get(DEVICE_IFACE).map(advertises_beacon).unwrap_or(false)
            })
            .map(|(p, _)| p.as_str().to_string())
            .collect()
    }
}

/// The first adapter that exists and is switched on.
async fn first_powered_adapter(conn: &zbus::Connection) -> Result<OwnedObjectPath, String> {
    let om = zbus::Proxy::new(conn, BLUEZ, "/", OBJMAN_IFACE)
        .await
        .map_err(|e| format!("BlueZ is not running, so proximity hunting is unavailable: {e}"))?;
    let objs = om
        .call_method("GetManagedObjects", &())
        .await
        .and_then(|m| {
            m.body().deserialize::<std::collections::HashMap<
                OwnedObjectPath,
                std::collections::HashMap<String, std::collections::HashMap<String, OwnedValue>>,
            >>()
        })
        .map_err(|e| format!("could not list Bluetooth adapters: {e}"))?;

    let mut found_any = false;
    // Sorted so hci0 wins over hci1 deterministically; iteration order of the map is arbitrary and a
    // laptop with a dongle plugged in should not switch adapters between hunts.
    let mut adapters: Vec<_> = objs
        .into_iter()
        .filter_map(|(p, ifaces)| ifaces.get(ADAPTER_IFACE).map(|a| (p, a.clone())))
        .collect();
    adapters.sort_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
    for (path, props) in adapters {
        found_any = true;
        if props.get("Powered").and_then(as_bool).unwrap_or(false) {
            return Ok(path);
        }
    }
    Err(if found_any {
        "Bluetooth is switched off on this laptop, so the phone's beacon cannot be heard".into()
    } else {
        "this laptop has no Bluetooth adapter".into()
    })
}

/// Does this `Device1` property set include Orbit's beacon UUID?
fn advertises_beacon(props: &std::collections::HashMap<String, OwnedValue>) -> bool {
    // BlueZ reports advertised 16/32/128-bit service UUIDs in `UUIDs`, always expanded to the full
    // 128-bit form and always lowercase. Compared case-insensitively anyway — the cost is nothing and
    // the failure it prevents (a whole feature silently never matching) is invisible from outside.
    let Some(v) = props.get("UUIDs") else { return false };
    let Ok(list) = Vec::<String>::try_from(v.clone()) else { return false };
    list.iter().any(|u| u.eq_ignore_ascii_case(BEACON_UUID))
}

fn as_i16(v: &OwnedValue) -> Option<i16> {
    i16::try_from(v).ok()
}

fn as_bool(v: &OwnedValue) -> Option<bool> {
    bool::try_from(v).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn props(uuids: &[&str]) -> HashMap<String, OwnedValue> {
        let mut m = HashMap::new();
        let list: Vec<String> = uuids.iter().map(|s| s.to_string()).collect();
        m.insert(
            "UUIDs".to_string(),
            OwnedValue::try_from(zbus::zvariant::Value::from(list)).unwrap(),
        );
        m
    }

    #[test]
    fn the_beacon_uuid_is_recognised() {
        assert!(advertises_beacon(&props(&[BEACON_UUID])));
    }

    #[test]
    fn a_beacon_among_other_advertised_services_is_still_recognised() {
        // Android appends nothing of its own, but a future version of the phone app might advertise a
        // second UUID and this must not start failing if it does.
        assert!(advertises_beacon(&props(&[
            "0000180f-0000-1000-8000-00805f9b34fb",
            BEACON_UUID,
        ])));
    }

    #[test]
    fn case_does_not_decide_whether_the_feature_works() {
        assert!(advertises_beacon(&props(&[&BEACON_UUID.to_uppercase()])));
    }

    #[test]
    fn other_peoples_advertisers_are_ignored() {
        // The measured reality this guards: a 150s LE scan in this flat saw 25 unrelated advertisers.
        // Matching any of them would put a stranger's fridge on the readout.
        assert!(!advertises_beacon(&props(&[
            "0000fe9f-0000-1000-8000-00805f9b34fb"
        ])));
        assert!(!advertises_beacon(&HashMap::new()));
    }
}
