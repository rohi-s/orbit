//! The handshake in front of remote-initiated screen mirroring, and the announcement that goes with it.
//!
//! ## The shape of the exchange
//!
//! Either device can ask to see the other's screen, and the device *being captured* decides. Four messages:
//!
//! ```text
//!   asker  --> request { want }                     "show me your screen"
//!   owner  --> challenge { nonce, salt, iterations } "prove you know my passphrase"
//!   asker  --> answer { mac }                        HMAC(PBKDF2(passphrase, salt), nonce)
//!   owner  --> granted | denied { reason }
//! ```
//!
//! There is a fifth reply, and it exists because of a constraint no amount of permission can lift:
//!
//! ```text
//!   owner  --> locked { }                            "nothing can capture this screen yet"
//!   asker  --> unlock { }                            "then raise the unlock prompt"
//! ```
//!
//! **Mutter refuses to create a screencast session while the screen is locked.** One source:
//! `meta_remote_access_controller_inhibit_remote_access`, documented as *"Inhibits remote access
//! sessions from being created and running. Any active remote access session will be terminated."*
//! So a locked laptop cannot be mirrored, whatever the passphrase says, and the honest move is to say
//! so at `request` time rather than let the phone complete the whole handshake and then watch the
//! bulk stream die with nothing to read.
//!
//! `unlock` does not unlock anything. It asks GNOME to drop the screensaver shield, which starts the
//! greeter's PAM conversation, which is where `orbit-unlock-helper` lives — so the phone gets its
//! ordinary fingerprint prompt and the human authorises it exactly as if they had touched the laptop.
//! Two deliberate properties: the daemon never gains a way to unlock the session, and the passphrase
//! guard is untouched, because raising a login prompt is not capturing a screen.
//!
//! The passphrase never crosses the link, and the nonce makes a recorded exchange worthless afterwards.
//! See [`crate::screenguard`] for why the secret lives with the screen it protects rather than with the
//! device doing the asking.
//!
//! ## Why the video does not flow on this plugin
//!
//! `granted` is permission, not data. The video goes over the bulk plane — a second TLS connection with
//! binary framing — because a 6 Mbit/s stream on the control channel would starve every other plugin
//! sharing it. So the last step of a successful exchange is "now open a bulk stream", and the phone is
//! always the side that dials it, matching the existing protocol rather than adding a second listener.
//!
//! ## The announcement is not optional
//!
//! Whenever this machine's screen is being captured, a notification says so and names Orbit. That is
//! deliberate and load-bearing: the passphrase and the master switch can only protect against someone who
//! does not have them, whereas an announcement is what makes capture *visible* even when it was
//! legitimately authorised — or when something has gone wrong.
//!
//! Naming Orbit matters as much as the announcement itself. A capture notification that does not say
//! Orbit means something other than Orbit is capturing, which is a thing worth being able to tell at a
//! glance.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use base64::Engine as _;

use super::{Plugin, PluginCost, PluginInfo, PluginState};
use crate::capability::LaptopManifest;
use crate::integration::desktop_notify::DesktopNotifier;
use crate::protocol::bulk::StreamKind;
use crate::protocol::session::Sessions;

// The lock query and the greeter wake used to live here as local copies. They moved to
// `integration::greeter` once `stream/mod.rs` turned out to need them too — that is where a remote
// mirror of a locked laptop actually fails, several layers below this plugin's request handshake.

use crate::protocol::Packet;
use crate::screenguard::{Guard, PeerSecret};
use crate::transport::CONTROL_PLANE;

/// The notification key, so repeated updates replace rather than stack.
const ANNOUNCE_KEY: &str = "screen-capture";

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn unb64(s: &str) -> Option<Vec<u8>> {
    base64::engine::general_purpose::STANDARD.decode(s).ok()
}

pub struct ScreenMirrorPlugin {
    peers: Arc<Sessions>,
    /// Guards this laptop's screen; consulted when the phone asks to see it.
    guard: Arc<Guard>,
    /// The phone's passphrase, for answering its challenges when we ask to see its screen.
    peer: Arc<PeerSecret>,
    desktop: Arc<DesktopNotifier>,
    /// The laptop's own capture, so "stop" can end it rather than only stop saying it is happening.
    ///
    /// Held here even though the video does not flow on this plugin (see the module note): this is
    /// where *permission* is granted and withdrawn, and a withdrawal that leaves the capture
    /// running is not a withdrawal.
    streams: Arc<crate::stream::Manager>,
    /// True while this laptop's screen is being captured, so the announcement can be withdrawn.
    announcing: AtomicBool,
    granted: AtomicU64,
    denied: AtomicU64,
}

impl ScreenMirrorPlugin {
    pub fn new(
        peers: Arc<Sessions>,
        guard: Arc<Guard>,
        peer: Arc<PeerSecret>,
        desktop: Arc<DesktopNotifier>,
        streams: Arc<crate::stream::Manager>,
    ) -> Self {
        Self {
            peers,
            guard,
            peer,
            desktop,
            streams,
            announcing: AtomicBool::new(false),
            granted: AtomicU64::new(0),
            denied: AtomicU64::new(0),
        }
    }

    async fn send(&self, device_id: &str, body: serde_json::Value) -> bool {
        self.peers
            .send_to(device_id, Packet::Plugin { plugin: "screenmirror".into(), body })
            .await
    }

    /// Ask the phone to show its screen. Returns once the request is sent, not once it is granted.
    pub async fn request_phone_screen(&self) -> Result<(), String> {
        if !self.peer.is_known() {
            return Err(
                "the phone's screen passphrase is not known here. Enter it with `orbitctl mirror phone`."
                    .into(),
            );
        }
        let Some(device) = self.peers.any_device_id().await else {
            return Err("no phone is connected".into());
        };
        if !self.send(&device, serde_json::json!({"op": "request", "want": "phone"})).await {
            return Err("could not reach the phone".into());
        }
        Ok(())
    }

    /// Stop whatever capture is running, in either direction.
    pub async fn stop(&self) -> usize {
        // Unconditionally, and before anything that can fail. A mirror session ending with the
        // room's monitor still dark is the one outcome this feature must never produce — the
        // recovery is the physical power button on a machine under a table.
        let _ = crate::integration::stealth::restore().await;
        self.withdraw_announcement().await;
        // This end first, and locally rather than by asking the phone to stop reading. The phone
        // is only the *consumer* of `mirror-out`; what holds Mutter's ScreenCast session open —
        // and with it GNOME's screen-sharing indicator — is this side's pipeline, and a broadcast
        // that a phone with a flaky link never receives must not be the only thing that ends it.
        self.stop_local_capture().await;
        self.peers
            .broadcast(Packet::Plugin {
                plugin: "screenmirror".into(),
                body: serde_json::json!({"op": "stop"}),
            })
            .await
    }

    /// Say, on this machine, that its screen is being captured.
    async fn announce(&self, device_name: &str) {
        self.announcing.store(true, Ordering::Relaxed);
        self.desktop
            .post_local_actions(
                ANNOUNCE_KEY,
                // "Orbit" in the title on purpose. See the module note: the name is the signal.
                "Orbit is presenting this screen",
                &format!(
                    "{device_name} is watching this laptop's screen.\nThis notification stays for as long \
                     as it does."
                ),
                "screencast",
                &[("screen-stop", "Stop")],
                // Urgency 2 and no timeout: an announcement that expires while the capture continues
                // would be worse than none, because its absence would then mean nothing.
                2,
                0,
            )
            .await;
    }

    /// End this laptop's own capture, if one is running.
    ///
    /// The reason this exists as a step of its own: closing the phone's socket does eventually stop
    /// the pipeline, but only once the bulk plane notices the peer is gone — up to the three-second
    /// keep-alive in `protocol::bulk` when the screen is idle and no frames are being encoded — and
    /// for that whole time Mutter is still recording and the top-bar indicator is still up. Someone
    /// who pressed Stop has already decided; they should not then watch it not happen.
    async fn stop_local_capture(&self) {
        if self.streams.stop(StreamKind::MirrorOut).await {
            tracing::info!("stopped this laptop's capture");
        }
    }

    async fn withdraw_announcement(&self) {
        if self.announcing.swap(false, Ordering::Relaxed) {
            self.desktop.close_local(ANNOUNCE_KEY).await;
        }
    }

    pub fn state(&self) -> serde_json::Value {
        serde_json::json!({
            "guard": self.guard.status(),
            "phone_passphrase_known": self.peer.is_known(),
            "announcing": self.announcing.load(Ordering::Relaxed),
            "granted": self.granted.load(Ordering::Relaxed),
            "denied": self.denied.load(Ordering::Relaxed),
        })
    }

    async fn handle(&self, device_id: &str, body: serde_json::Value) {
        let op = body.get("op").and_then(|v| v.as_str()).unwrap_or("");
        match op {
            // The phone wants to see this laptop's screen.
            "request" => {
                let want = body.get("want").and_then(|v| v.as_str()).unwrap_or("");
                if want != "laptop" {
                    // A request for the phone's own screen is not ours to answer.
                    tracing::debug!(%want, "ignoring a request that is not for this screen");
                    return;
                }
                // Asked before the challenge, not after. A locked screen cannot be captured by
                // anyone holding any passphrase, so making the phone complete the handshake first
                // would be collecting a credential in order to refuse it — and the refusal would
                // arrive as a bulk stream that dies, which is the opaque failure this replaces.
                if crate::integration::greeter::locked().await == Some(true) {
                    tracing::info!(
                        from = %device_id,
                        "refused a capture: the screen is locked, and Mutter inhibits screencast while it is",
                    );
                    self.send(
                        device_id,
                        serde_json::json!({
                            "op": "locked",
                            "reason": "the laptop's screen is locked, and nothing can capture it until \
                                       it is unlocked",
                        }),
                    )
                    .await;
                    return;
                }

                match self.guard.challenge_full() {
                    Ok((nonce, salt, iterations)) => {
                        tracing::info!(from = %device_id, "challenging a request to capture this screen");
                        self.send(
                            device_id,
                            serde_json::json!({
                                "op": "challenge",
                                "nonce": b64(&nonce),
                                "salt": b64(&salt),
                                "iterations": iterations,
                            }),
                        )
                        .await;
                    }
                    Err(reason) => {
                        self.denied.fetch_add(1, Ordering::Relaxed);
                        tracing::warn!(from = %device_id, %reason, "refused a capture request");
                        self.send(device_id, serde_json::json!({"op": "denied", "reason": reason}))
                            .await;
                    }
                }
            }

            // "I cannot get in — wake the login screen for me."
            //
            // Deliberately not behind the screen-capture passphrase: that guard protects the screen's
            // *contents* and this reveals none of them. It produces a login prompt, which is what
            // anyone standing at the laptop gets by touching a key. The authorisation that matters is
            // unchanged — a fingerprint on the phone, verified against a root-owned key, rate-limited
            // by the unlock plugin at 3 prompts per 60 s.
            "wake-greeter" => {
                // Refused when the screen is not locked, and this is a correctness guard rather than
                // a policy one. The helper presses Escape and Space; on a *locked* screen that wakes
                // the greeter, and on an unlocked one it types a space into whatever has focus. A
                // button the user can press at any time must therefore be inert at any time it is
                // not needed, or it is a button that edits your documents.
                let lock_state = crate::integration::greeter::locked().await;
                if lock_state != Some(true) {
                    // `info`, not `debug`: this is the whole of a failed remote unlock as the user
                    // experiences it, and at debug it was invisible. `None` here means the lock
                    // state could not be determined at all, which is a different problem from an
                    // unlocked screen and used to be indistinguishable in the logs.
                    tracing::info!(
                        from = %device_id, locked = ?lock_state,
                        "dropping wake-greeter: screen reported not locked (None = could not tell)"
                    );
                    self.send(device_id, serde_json::json!({"op": "already-unlocked"})).await;
                    return;
                }
                match crate::integration::greeter::wake().await {
                    Ok(()) => {
                        tracing::info!(from = %device_id, "woke the greeter; PAM raises the phone prompt");
                        self.send(device_id, serde_json::json!({"op": "greeter-woken"})).await;
                    }
                    Err(reason) => {
                        tracing::warn!(from = %device_id, %reason, "could not wake the greeter");
                        self.send(device_id, serde_json::json!({"op": "denied", "reason": reason}))
                            .await;
                    }
                }
            }

            // Blank the monitor in the room while the phone keeps watching, and put it back.
            //
            // Behind the passphrase guard is tempting and wrong: hiding the screen is the *safe*
            // direction, and someone who has lost access to the room's monitor should not need a
            // secret to darken it. Restoring is likewise never refused — a monitor stuck dark is the
            // failure this feature must not have.
            "stealth" => {
                let on = body.get("on").and_then(|v| v.as_bool()).unwrap_or(false);
                let r = if on {
                    crate::integration::stealth::hide().await
                } else {
                    crate::integration::stealth::restore().await
                };
                match r {
                    Ok(()) => {
                        self.send(
                            device_id,
                            serde_json::json!({
                                "op": "stealth",
                                "hidden": crate::integration::stealth::hidden(),
                            }),
                        )
                        .await;
                    }
                    Err(reason) => {
                        tracing::warn!(from = %device_id, %reason, "stealth failed");
                        self.send(device_id, serde_json::json!({"op": "denied", "reason": reason}))
                            .await;
                    }
                }
            }

            // The phone's answer to our challenge.
            "answer" => {
                let Some(mac) = body.get("mac").and_then(|v| v.as_str()).and_then(unb64) else {
                    self.send(
                        device_id,
                        serde_json::json!({"op": "denied", "reason": "unreadable answer"}),
                    )
                    .await;
                    return;
                };
                match self.guard.verify(&mac) {
                    Ok(()) => {
                        self.granted.fetch_add(1, Ordering::Relaxed);
                        tracing::info!(from = %device_id, "granted a capture of this screen");
                        // Announced before granting, not after. If the notification failed to post we
                        // would rather find out before the capture starts than after.
                        self.announce(device_id).await;
                        self.send(
                            device_id,
                            serde_json::json!({"op": "granted", "stream": "mirror-out"}),
                        )
                        .await;
                    }
                    Err(reason) => {
                        self.denied.fetch_add(1, Ordering::Relaxed);
                        tracing::warn!(from = %device_id, %reason, "denied a capture of this screen");
                        self.send(device_id, serde_json::json!({"op": "denied", "reason": reason}))
                            .await;
                    }
                }
            }

            // The phone is challenging *us*, because we asked to see its screen.
            "challenge" => {
                let nonce = body.get("nonce").and_then(|v| v.as_str()).and_then(unb64);
                let salt = body.get("salt").and_then(|v| v.as_str()).and_then(unb64);
                let iterations = body
                    .get("iterations")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0) as u32;
                let (Some(nonce), Some(salt)) = (nonce, salt) else {
                    tracing::warn!("the phone sent an unreadable challenge");
                    return;
                };
                match self.peer.answer(&nonce, &salt, iterations) {
                    Ok(mac) => {
                        self.send(device_id, serde_json::json!({"op": "answer", "mac": b64(&mac)}))
                            .await;
                    }
                    Err(e) => tracing::warn!("cannot answer the phone's challenge: {e}"),
                }
            }

            "granted" => {
                tracing::info!(from = %device_id, "the phone granted a capture of its screen");
            }

            "denied" => {
                let reason = body
                    .get("reason")
                    .and_then(|v| v.as_str())
                    .unwrap_or("no reason given");
                tracing::warn!(from = %device_id, %reason, "the phone refused");
                // Surfaced rather than logged only: the person who typed a passphrase is waiting for an
                // answer, and silence is indistinguishable from a lost message.
                self.desktop
                    .post_local(
                        "Orbit could not mirror the phone",
                        reason,
                        "screencast",
                        None,
                    )
                    .await;
            }

            "stop" => {
                tracing::info!(from = %device_id, "the peer stopped the capture");
                self.withdraw_announcement().await;
                // The phone's End button lands here. It is the only way this laptop can be *told*
                // to stop rather than left to infer it from a socket that went quiet, which is what
                // "there is no end button on the phone to end the laptop stream" was about.
                self.stop_local_capture().await;
            }

            other => tracing::debug!("screenmirror: ignoring op '{other}'"),
        }
    }
}

#[async_trait::async_trait]
impl Plugin for ScreenMirrorPlugin {
    fn info(&self) -> PluginInfo {
        PluginInfo {
            id: "screenmirror",
            display_name: "Screen mirroring",
            description: "Either device can ask to see the other's screen. The device being captured \
                          holds the passphrase and decides, and says so on screen while it happens.",
            link_requirement: Some(&CONTROL_PLANE),
            // Nothing beyond the link: the guard is pure computation and the announcement is a
            // notification, both of which work on any machine.
            requires: &[],
        }
    }

    async fn cost(&self) -> PluginCost {
        PluginCost {
            // Idle costs nothing: the handshake is four short messages and then silence. The video itself
            // travels on the bulk plane and is accounted for there, so charging it here would count the
            // same bytes twice.
            idle_bytes_per_hour: 0,
            active_bytes_per_hour: 2 * 1024,
            // The PBKDF2 derivation is deliberately expensive, but it runs for a fraction of a second per
            // request rather than continuously.
            laptop_rss_bytes: 96 * 1024,
            laptop_cpu_pct: 0.0,
            // A capture must be allowed to end because the lid closed; holding suspend open would turn a
            // forgotten mirror into a flat battery.
            inhibits_suspend: false,
            // `None`, not zero. The phone's real cost here is the capture itself, which its own media
            // plugin reports — claiming zero would put a confident wrong number in the matrix, and the
            // matrix exists precisely to avoid that.
            phone_ma: None,
            phone_wakelock_secs_per_hour: None,
        }
    }

    async fn probe(&self, _caps: &LaptopManifest) -> PluginState {
        if !self.guard.has_passphrase() {
            return PluginState::Degraded {
                reason: "no passphrase protects this laptop's screen yet, so the phone cannot be allowed \
                         to capture it. Set one with `orbitctl screen passphrase`."
                    .into(),
            };
        }
        if !self.guard.allows_remote() {
            return PluginState::Degraded {
                reason: "the phone may not start a capture of this screen. That is the safe default; \
                         `orbitctl screen allow on` opens it."
                    .into(),
            };
        }
        PluginState::Ready
    }

    async fn on_packet(&self, device_id: &str, body: serde_json::Value) {
        self.handle(device_id, body).await;
    }

    async fn snapshot(&self) -> serde_json::Value {
        self.state()
    }
}
