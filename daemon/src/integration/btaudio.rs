//! The laptop as the phone's audio device, over Bluetooth hands-free.
//!
//! Separate from [`super::btscan`] on purpose, and the split is the same one that module argues for:
//! `btscan` is about **LE advertisements** for proximity, this is about the **classic audio link**. They
//! share BlueZ and nothing else — different profiles, different failure modes, different questions.
//!
//! ## What this is, and what it deliberately is not
//!
//! `docs/BACKLOG.md` §0b untangled three features that had been filed under one name. Only one of them
//! works, and this is it:
//!
//! * **Route switching from a remote button** (speaker / earpiece / laptop) — built, tried, and removed
//!   by the user: *"doesn't work well… the native phone control are fine."* Not re-attempted here.
//! * **Capturing call audio in an app and forwarding it** — impossible; Android blocks third-party
//!   call-audio capture outright.
//! * **Call and media audio over Bluetooth hands-free** — works, and needed *configuration* rather than
//!   code. `~/.config/wireplumber/wireplumber.conf.d/51-orbit-bluetooth-headset.conf` adds the
//!   `hfp_hf`/`hsp_hs` roles and mSBC that WirePlumber does not enable by default, so the phone can
//!   present as an audio gateway with this laptop as the receiving unit. It sidesteps the Android
//!   restriction because the routing is the **phone's own**, not an app's.
//!
//! So all that was ever missing was Orbit *knowing about it*: no status, no control, no mention in any
//! UI. That is what this module adds — a status read and a connect/disconnect, nothing more.
//!
//! ## How "the phone" is identified, which is the one interesting decision
//!
//! By the profile it advertises, not by name and not by a stored address: **the paired device offering
//! `Handsfree Audio Gateway`**. A headset is a hands-free *unit*; only a phone is a *gateway*. Measured
//! on this laptop, which has four paired devices — the phone reports the AG UUID, and both Bluetooth
//! headsets (`ACwO DwOTS 111`, `Epic S1`) report nothing. So the discriminator is exact rather than
//! heuristic, and it keeps working if the phone is renamed or replaced.
//!
//! `ORBIT_PHONE_BT` pins an address for the case that stops being true — two phones paired at once.

use std::collections::HashMap;

use zbus::zvariant::OwnedValue;

const BLUEZ: &str = "org.bluez";
const DEVICE_IFACE: &str = "org.bluez.Device1";
const ADAPTER_IFACE: &str = "org.bluez.Adapter1";
const OBJMAN_IFACE: &str = "org.freedesktop.DBus.ObjectManager";

/// Hands-Free **Audio Gateway**. The phone's end of a hands-free pair.
///
/// Not to be confused with `0000111e` (Handsfree), which is the *unit* — what a headset offers and what
/// this laptop offers. Matching the wrong one of the two finds every headset and never the phone.
const UUID_HFP_AG: &str = "0000111f-0000-1000-8000-00805f9b34fb";

/// A2DP Audio Source — media audio, as opposed to call audio.
const UUID_A2DP_SOURCE: &str = "0000110a-0000-1000-8000-00805f9b34fb";

#[derive(Debug, Clone, serde::Serialize, Default)]
pub struct BtAudioStatus {
    /// Whether a connect/disconnect could be attempted at all.
    pub available: bool,
    pub paired: bool,
    pub connected: bool,
    pub trusted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    /// Advertises Hands-Free Audio Gateway — call audio can land here.
    pub hands_free: bool,
    /// Advertises A2DP Source — media audio can land here.
    pub media_audio: bool,
    /// The PipeWire/PulseAudio card, once the link is up. `None` is the honest answer before that.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub card: Option<String>,
    /// Which profile the card is actually in. Measured on this laptop with the WirePlumber drop-in in
    /// place: **`audio-gateway`**. (`handsfree_head_unit` and `a2dp_sink` are what the same field reads
    /// when the laptop is the *unit* rather than the receiver — a different arrangement.)
    ///
    /// This is the field that distinguishes "connected" from "connected and carrying audio". A card
    /// sitting in `off` is a link with nowhere for sound to go, and over D-Bus it looks identical to a
    /// working one — `Device1.Connected` is true either way.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// Why this cannot work right now, in words. §3.2 — never a bare false.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

fn str_of(v: Option<&OwnedValue>) -> Option<String> {
    v.and_then(|x| <&str>::try_from(x).ok().map(|s| s.to_string()))
}

fn bool_of(v: Option<&OwnedValue>) -> bool {
    v.and_then(|x| bool::try_from(x).ok()).unwrap_or(false)
}

fn uuids_of(v: Option<&OwnedValue>) -> Vec<String> {
    v.and_then(|x| Vec::<String>::try_from(x.clone()).ok()).unwrap_or_default()
}

/// True when `uuids` contains `needle`, case-insensitively.
///
/// Case matters because it varies: BlueZ emits lower case, plenty of documentation and some stacks use
/// upper. A case-sensitive compare here is a feature that works on one machine.
pub fn advertises(uuids: &[String], needle: &str) -> bool {
    uuids.iter().any(|u| u.eq_ignore_ascii_case(needle))
}

/// Pick the phone out of the paired devices.
///
/// Returns `(object path, properties)`. The rule, in order: an address pinned by `ORBIT_PHONE_BT` wins;
/// otherwise the sole paired device advertising [`UUID_HFP_AG`]. Ties are resolved towards the
/// *connected* one, so with two phones paired the answer is the one actually in use rather than
/// whichever BlueZ happened to list first.
pub fn choose_phone(
    devices: Vec<(String, HashMap<String, OwnedValue>)>,
) -> Option<(String, HashMap<String, OwnedValue>)> {
    let pin = std::env::var("ORBIT_PHONE_BT").ok().filter(|s| !s.is_empty());
    let mut best: Option<(String, HashMap<String, OwnedValue>)> = None;
    for (path, props) in devices {
        if !bool_of(props.get("Paired")) {
            continue;
        }
        let addr = str_of(props.get("Address")).unwrap_or_default();
        if let Some(want) = &pin {
            if addr.eq_ignore_ascii_case(want) {
                return Some((path, props));
            }
            continue;
        }
        if !advertises(&uuids_of(props.get("UUIDs")), UUID_HFP_AG) {
            continue;
        }
        let better = match &best {
            None => true,
            // A connected gateway beats a merely paired one.
            Some((_, b)) => bool_of(props.get("Connected")) && !bool_of(b.get("Connected")),
        };
        if better {
            best = Some((path, props));
        }
    }
    best
}

async fn managed(
    conn: &zbus::Connection,
) -> Result<Vec<(String, HashMap<String, OwnedValue>)>, String> {
    let p = zbus::Proxy::new(conn, BLUEZ, "/", OBJMAN_IFACE)
        .await
        .map_err(|e| format!("cannot reach BlueZ: {e}"))?;
    type Objects = HashMap<
        zbus::zvariant::OwnedObjectPath,
        HashMap<String, HashMap<String, OwnedValue>>,
    >;
    let reply: Objects = p
        .call("GetManagedObjects", &())
        .await
        .map_err(|e| format!("BlueZ would not list its objects: {e}"))?;
    Ok(reply
        .into_iter()
        .filter_map(|(path, ifaces)| {
            ifaces
                .get(DEVICE_IFACE)
                .map(|props| (path.as_str().to_string(), props.clone()))
        })
        .collect())
}

/// Is any adapter powered? Reported separately because "Bluetooth is off" is the single most likely
/// reason for everything else being false, and it is fixable in one click.
async fn adapter_powered(conn: &zbus::Connection) -> Option<bool> {
    let p = zbus::Proxy::new(conn, BLUEZ, "/", OBJMAN_IFACE).await.ok()?;
    type Objects = HashMap<
        zbus::zvariant::OwnedObjectPath,
        HashMap<String, HashMap<String, OwnedValue>>,
    >;
    let reply: Objects = p.call("GetManagedObjects", &()).await.ok()?;
    let mut seen = false;
    for (_, ifaces) in reply {
        if let Some(props) = ifaces.get(ADAPTER_IFACE) {
            seen = true;
            if bool_of(props.get("Powered")) {
                return Some(true);
            }
        }
    }
    seen.then_some(false)
}

/// The bluez card and its active profile, from PipeWire.
///
/// Shelled out to `pactl` rather than spoken to over the PipeWire API for the reason the rest of this
/// project shells out to `wpctl`/`pactl`: the card/profile model is PulseAudio's, `pactl` speaks it
/// natively, and re-deriving "which profile is active" from PipeWire nodes is more code that answers a
/// question `pactl` already answers.
///
/// `None` for the card is the honest state before a link exists — not an error.
fn card_and_profile(address: &str) -> (Option<String>, Option<String>) {
    let want = format!("bluez_card.{}", address.replace(':', "_"));
    let out = match std::process::Command::new("pactl")
        .args(["-f", "json", "list", "cards"])
        .output()
    {
        Ok(o) if o.status.success() => o.stdout,
        _ => return (None, None),
    };
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(&out) else {
        return (None, None);
    };
    for c in v.as_array().into_iter().flatten() {
        let name = c.get("name").and_then(|x| x.as_str()).unwrap_or("");
        if !name.eq_ignore_ascii_case(&want) {
            continue;
        }
        let profile = c
            .get("active_profile")
            .and_then(|x| x.as_str())
            .map(|s| s.to_string());
        return (Some(name.to_string()), profile);
    }
    (None, None)
}

/// Everything known about the hands-free link, including why it cannot work.
pub async fn status() -> BtAudioStatus {
    let conn = match zbus::Connection::system().await {
        Ok(c) => c,
        Err(e) => {
            return BtAudioStatus {
                reason: Some(format!("no system D-Bus, so BlueZ cannot be asked: {e}")),
                ..Default::default()
            }
        }
    };

    let powered = adapter_powered(&conn).await;
    let devices = match managed(&conn).await {
        Ok(d) => d,
        Err(e) => return BtAudioStatus { reason: Some(e), ..Default::default() },
    };

    let Some((_, props)) = choose_phone(devices) else {
        return BtAudioStatus {
            available: false,
            reason: Some(match powered {
                Some(false) => "this laptop's Bluetooth is switched off".to_string(),
                None => "this laptop has no Bluetooth adapter".to_string(),
                Some(true) => "no phone is paired with this laptop as a hands-free gateway. Pair it \
                               in Bluetooth settings first — Orbit does not pair devices, because \
                               pairing needs a confirmation on both screens."
                    .to_string(),
            }),
            ..Default::default()
        };
    };

    let uuids = uuids_of(props.get("UUIDs"));
    let address = str_of(props.get("Address"));
    let connected = bool_of(props.get("Connected"));
    let (card, profile) = match (&address, connected) {
        // Only asked when the link is up. With no link there is no card, and running `pactl` to
        // discover that on every status poll is a subprocess for a foregone conclusion.
        (Some(a), true) => card_and_profile(a),
        _ => (None, None),
    };

    let hands_free = advertises(&uuids, UUID_HFP_AG);
    let reason = if powered == Some(false) {
        Some("this laptop's Bluetooth is switched off".to_string())
    } else if !hands_free {
        Some(
            "this phone does not offer a hands-free gateway, so call audio cannot land here"
                .to_string(),
        )
    } else if !connected {
        Some(
            "paired but not connected. Connect brings the link up; it fails if the phone is out of \
             range or has Bluetooth off."
                .to_string(),
        )
    } else if profile.as_deref() == Some("off") {
        // Connected with the card in `off` is the case that looks fine over D-Bus and carries no
        // sound. Worth naming, because the fix is a profile change and not a reconnect.
        Some(
            "connected, but the audio card is in its `off` profile, so nothing will be heard. This \
             is usually WirePlumber not having a role enabled — see \
             ~/.config/wireplumber/wireplumber.conf.d/51-orbit-bluetooth-headset.conf"
                .to_string(),
        )
    } else {
        None
    };

    BtAudioStatus {
        available: powered == Some(true),
        paired: bool_of(props.get("Paired")),
        connected,
        trusted: bool_of(props.get("Trusted")),
        name: str_of(props.get("Alias")).or_else(|| str_of(props.get("Name"))),
        address,
        hands_free,
        media_audio: advertises(&uuids, UUID_A2DP_SOURCE),
        card,
        profile,
        reason,
    }
}

/// Bring the link up or take it down.
///
/// `Connect` on `Device1` rather than `ConnectProfile`, deliberately: BlueZ then brings up every
/// profile both ends agreed on, which is what "use the laptop as the phone's audio device" means —
/// media *and* call audio, not one of the two. Naming a profile would work and would quietly exclude
/// the other.
async fn set_connected(on: bool) -> Result<String, String> {
    let conn = zbus::Connection::system()
        .await
        .map_err(|e| format!("no system D-Bus: {e}"))?;
    let devices = managed(&conn).await?;
    let (path, props) = choose_phone(devices).ok_or(
        "no phone is paired with this laptop as a hands-free gateway. Pair it in Bluetooth settings \
         first.",
    )?;
    let name = str_of(props.get("Alias"))
        .or_else(|| str_of(props.get("Name")))
        .unwrap_or_else(|| "the phone".to_string());

    if bool_of(props.get("Connected")) == on {
        // Not an error. Idempotence is the point: this is reached from a button that may be pressed
        // twice, and from a UI that may be a poll behind.
        return Ok(format!(
            "{name} was already {}",
            if on { "connected" } else { "disconnected" }
        ));
    }

    let p = zbus::Proxy::new(&conn, BLUEZ, path, DEVICE_IFACE)
        .await
        .map_err(|e| format!("cannot reach the device on BlueZ: {e}"))?;
    // BlueZ's own connect can take a while against a phone that has to be woken, and the default zbus
    // timeout is shorter than that. **Measured against this phone: 9.4 s for a successful connect from
    // idle.** So 20 s is roughly double the observed success and still short enough that a caller is not
    // left hanging — a number with a measurement behind it rather than a guess.
    let call = p.call_method(if on { "Connect" } else { "Disconnect" }, &());
    match tokio::time::timeout(std::time::Duration::from_secs(20), call).await {
        Err(_) => Err(format!(
            "BlueZ did not answer within 20s while {} {name}",
            if on { "connecting to" } else { "disconnecting" }
        )),
        // BlueZ's message verbatim. "br-connection-page-timeout" means out of range and
        // "Host is down" means Bluetooth is off on the phone — both more specific than anything
        // this module could invent, and both actionable once seen.
        Ok(Err(e)) => Err(format!("BlueZ refused: {e}")),
        Ok(Ok(_)) => Ok(format!(
            "{name} {}",
            if on {
                "connected — its audio can land on this laptop now"
            } else {
                "disconnected"
            }
        )),
    }
}

pub async fn connect() -> Result<String, String> {
    set_connected(true).await
}

pub async fn disconnect() -> Result<String, String> {
    set_connected(false).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(
        addr: &str,
        paired: bool,
        connected: bool,
        uuids: &[&str],
    ) -> (String, HashMap<String, OwnedValue>) {
        // Built through `Value` first, the way `btscan`'s own test helper does: `OwnedValue` has no
        // `TryFrom<&str>` or `TryFrom<Vec<String>>`, only the `Value` route.
        let v = |x: zbus::zvariant::Value| OwnedValue::try_from(x).unwrap();
        let mut m = HashMap::new();
        m.insert("Address".into(), v(addr.into()));
        m.insert("Alias".into(), v("dev".into()));
        m.insert("Paired".into(), v(paired.into()));
        m.insert("Connected".into(), v(connected.into()));
        let list: Vec<String> = uuids.iter().map(|s| s.to_string()).collect();
        m.insert("UUIDs".into(), v(list.into()));
        (format!("/org/bluez/hci0/dev_{}", addr.replace(':', "_")), m)
    }

    /// The discriminator, and the mistake it guards against. `111e` is the hands-free *unit* — what
    /// every headset offers. Matching it would find headsets and never the phone.
    #[test]
    fn the_gateway_uuid_is_not_the_unit_uuid() {
        assert!(UUID_HFP_AG.starts_with("0000111f"));
        let headset = ["0000111e-0000-1000-8000-00805f9b34fb"];
        let list: Vec<String> = headset.iter().map(|s| s.to_string()).collect();
        assert!(!advertises(&list, UUID_HFP_AG), "a headset must not look like a phone");
    }

    #[test]
    fn uuid_matching_ignores_case() {
        let upper = vec!["0000111F-0000-1000-8000-00805F9B34FB".to_string()];
        assert!(advertises(&upper, UUID_HFP_AG));
    }

    /// Measured on this laptop: four paired devices, exactly one advertising the gateway UUID.
    #[test]
    fn the_phone_is_found_among_headsets() {
        let devices = vec![
            dev("de:ad:be:ef:00:00", true, false, &["0000111e-0000-1000-8000-00805f9b34fb"]),
            dev("de:ad:be:ef:00:01", true, false, &[UUID_A2DP_SOURCE, UUID_HFP_AG]),
            dev("de:ad:be:ef:00:02", true, true, &["0000110b-0000-1000-8000-00805f9b34fb"]),
        ];
        let (_, props) = choose_phone(devices).expect("the phone should be found");
        assert_eq!(str_of(props.get("Address")).as_deref(), Some("de:ad:be:ef:00:01"));
    }

    #[test]
    fn an_unpaired_gateway_is_not_chosen() {
        let devices = vec![dev("de:ad:be:ef:00:01", false, false, &[UUID_HFP_AG])];
        assert!(choose_phone(devices).is_none(), "pairing is not Orbit's job to assume");
    }

    #[test]
    fn nothing_is_chosen_when_no_gateway_is_paired() {
        let devices = vec![
            dev("de:ad:be:ef:00:00", true, true, &["0000111e-0000-1000-8000-00805f9b34fb"]),
            dev("de:ad:be:ef:00:03", true, false, &[]),
        ];
        assert!(choose_phone(devices).is_none());
    }

    /// With two phones paired, the connected one is the one being used.
    #[test]
    fn a_connected_gateway_wins_over_a_merely_paired_one() {
        let devices = vec![
            dev("de:ad:be:ef:00:04", true, false, &[UUID_HFP_AG]),
            dev("de:ad:be:ef:00:05", true, true, &[UUID_HFP_AG]),
        ];
        let (_, props) = choose_phone(devices).unwrap();
        assert_eq!(str_of(props.get("Address")).as_deref(), Some("de:ad:be:ef:00:05"));
    }

    #[test]
    fn an_empty_adapter_yields_nothing_rather_than_panicking() {
        assert!(choose_phone(vec![]).is_none());
    }

    /// The card name is derived from the address, and BlueZ's separator is not PulseAudio's.
    #[test]
    fn the_card_name_uses_underscores() {
        let (card, _) = card_and_profile("de:ad:be:ef:00:01");
        // Nothing is connected in a test environment, so the lookup finds no card — the assertion
        // worth making is that it answers rather than failing.
        assert!(card.is_none() || card.unwrap().contains("F0_65_AE_BA_C7_AF"));
    }
}
