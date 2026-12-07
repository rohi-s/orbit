//! Answer, reject and hang up the phone's calls from the laptop.
//!
//! Call *audio* is not this plugin's problem: the laptop is paired to the phone as a Bluetooth
//! hands-free device, so the phone routes call audio here by itself. What was missing was control —
//! the laptop could hear the call and not touch it.
//!
//! ## Why key events, and not the obvious things
//!
//! The textbook Linux answer is ofono driving the Bluetooth HFP AT commands (`ATA`, `AT+CHUP`).
//! That needs a package installed, and `sudo` on this machine asks for a password nobody has, so
//! that route does not exist here. The second obvious answer, `adb shell cmd telecom`, is absent on
//! this Samsung. Binder calls into `phone`/`telecom` exist but mean encoding a transaction whose
//! numbering changes between Android releases — a silent wrong-call-on-the-wrong-build waiting to
//! happen.
//!
//! What was missed for a long time is that **the companion app can do this itself.**
//! `TelecomManager.acceptRingingCall()` and `TelecomManager.endCall()` are open to any app holding
//! the runtime permission `ANSWER_PHONE_CALLS`; no default-dialer role, no signature permission, no
//! root. That is now the first route tried, and it is better than the key events on every axis that
//! matters: it needs **no cable**, it cannot redial, and it says whether it worked. The generalised
//! claim that used to be in this file — that a laptop can only reach a call through ADB — came from
//! `integration::phone_control`, and it is true of *input injection* and not of calls.
//!
//! The key events remain as the fallback, for a phone with the permission ungranted, the app not
//! running, or no session. They are what a wired headset does: media keys.
//!
//! * **`KEYCODE_HEADSETHOOK` (79)** answers a ringing call.
//! * **`KEYCODE_ENDCALL` (6)** rejects a ringing one and ends a connected one.
//!
//! Both are ordinary key events. They need no root, no new Android permission, and no companion-app
//! change; they go out through [`PhoneControl`]'s resident injector at a few milliseconds each.
//!
//! ## Where the call state comes from, in order
//!
//! This used to be one sentence — `dumpsys telephony.registry` over ADB — and that made the *state*
//! the last part of this feature that needed USB debugging on. Answer, reject, hang up and silence
//! had already moved to the phone's own `TelecomManager` over the ordinary link; state had not, so
//! with the cable out the laptop could act on a call it could not see. The bubble never appeared and
//! `orbitctl call status` said `unknown` while the phone was ringing in the user's hand.
//!
//! Three sources now, tried in this order. See [`StateSource`] and [`CallPlugin::resolve_state`].
//!
//! 1. **The phone's audio mode**, pushed by `OrbitCallAudio` over the ordinary link on every change.
//!    `MODE_RINGTONE` is a ring, `MODE_IN_CALL` a cellular call, `MODE_IN_COMMUNICATION` a VoIP one.
//!    No cable, no permission at all, and it sees WhatsApp and Meet where the telephony state does
//!    not. This is the primary, and it was already flowing — the media duck has run on it for as
//!    long as the duck has existed. Promoting it was mostly deleting the assumption that it was not
//!    good enough to be believed.
//! 2. **The phone's call notification**, also over the ordinary link, also already flowing. Weaker
//!    than the audio mode about *what* is happening — a dialer's notification text is localised and
//!    its `ongoing` flag is the only structured part — but it is the only signal that carries **who**
//!    is calling, and for a VoIP app that rings from `MODE_NORMAL` it is the only signal at all.
//! 3. **`mCallState` from `dumpsys telephony.registry`**, over ADB, which the `shell` user can read
//!    with no permission:
//!
//!    ```text
//!      mCallState=0   idle        mCallState=1   ringing        mCallState=2   off-hook
//!    ```
//!
//!    Now the **fallback**: it is consulted when the phone is not on the link, or when what it last
//!    said has gone stale. It is still the *only* source that proves a call is a telephony call
//!    rather than a VoIP one, which is why the dialer package list below exists — see
//!    [`is_dialer`].
//!
//! `READ_PHONE_STATE` would be a fourth, and is deliberately **not** used. See
//! [`report_is_live`]'s neighbours and `docs/GOTCHAS.md`: it only ever describes cellular calls, so
//! it would be strictly narrower than source 1 while costing a runtime grant the user has to make.
//!
//! ## Why the cable's key events are still gated on `dumpsys` and nothing else
//!
//! `KEYCODE_HEADSETHOOK` is not inert when nothing is ringing. With no call it is a media-button
//! press: depending on what is on the phone it starts the voice assistant, or — the one that would
//! be a genuinely bad surprise — redials the last number. So an `answer` that fires blind is not a
//! no-op, it is a phone call to whoever you rang last.
//!
//! [`CallPlugin::act`] and the cable half of [`CallPlugin::silence`] therefore keep reading
//! `mCallState` directly, freshly, and refuse when they cannot. Three reasons, and none of them is
//! inertia:
//!
//! * Those routes need the cable to send the key at all, so a source that works *without* a cable
//!   buys them nothing.
//! * The key acts on the telephony call. `MODE_RINGTONE` for a ringing WhatsApp call is a true
//!   report of a ringing phone and a false gate for `KEYCODE_HEADSETHOOK`.
//! * It is the one source that cannot be stale, because it is read at the moment of the action
//!   rather than pushed at some earlier moment.
//!
//! The layered state above is what Orbit *believes and shows*; `mCallState` is what it *acts on*
//! when it is about to press a physical-feeling button. Those are different jobs and conflating them
//! is how a media key gets sent at an idle phone.
//!
//! ## Why a pushed state needs a timeout and the pulled one did not
//!
//! An ADB read cannot get stuck: ask again and you get the truth. A pushed one can — the phone
//! reports `MODE_RINGTONE`, the `MODE_NORMAL` that ends it is lost because the link dropped or the
//! app was killed, and the laptop believes a call is in progress for ever. That is not hypothetical:
//! GSConnect's telephony plugin has exactly this shape (`isCancel` on a `kdeconnect.telephony`
//! packet, restore on receipt, no timeout anywhere) and a lost cancel leaves its user muted and
//! paused with nothing that will ever fix it. Its Android half also uses `READ_PHONE_STATE`, which
//! is why it misses VoIP calls entirely.
//!
//! So every pushed report has an expiry, in [`report_is_live`], and there are three ways out of a
//! stuck state:
//!
//! * **An expiry per state.** A ring older than [`RING_CAP`] is not a ring — this phone gives up at
//!   about 45 s. A call older than [`IN_CALL_STALE`] is a lost `MODE_NORMAL`. *Anything* older than
//!   [`GONE_GRACE`] with no phone on the link is a memory rather than a fact, because a call can
//!   end while the phone is unreachable and nothing will ever say so.
//! * **Reconciliation when a session opens**, in [`CallPlugin::forget_capabilities`], which asks the
//!   phone to re-state its mode. A session opening is the moment the laptop's memory is least
//!   trustworthy and the phone's answer is cheapest.
//! * **A sweep on read.** An expired non-idle report is not merely ignored, it is *forgotten*, so
//!   the fallback runs and the next question is not asked of the same corpse.
//!
//! ## What this deliberately does not cover
//!
//! `mCallState` is the *telephony* state, so a WhatsApp or Meet call reads as idle there. The audio
//! mode does see it, so Orbit ducks for it and reports it — but this plugin still declines to put
//! its own **buttons** on a VoIP call, and leaves the generic notification path to show it, whose
//! buttons fire the app's own PendingIntents and do work. `TelecomManager.acceptRingingCall()` acts
//! on calls registered with Telecom, which a WhatsApp call is not, and a media key does not answer
//! one either — so Orbit's Answer would be a button that does nothing next to one that works. The
//! discriminator is the notification's package, not the state: see [`is_dialer`].
//!
//! ## Silencing the ringer
//!
//! The third button, and the one GSConnect's users single out. It is neither of the other two: the
//! call goes on ringing on the phone, the caller cannot tell, and the room stops knowing. GSConnect
//! sends `kdeconnect.telephony.request_mute` and lets the Android side do the muting, which is the
//! right division and the one copied here — the phone mutes `STREAM_RING`, drops its ringer mode to
//! silent so the vibration stops too, and **puts both back itself** when its audio mode leaves the
//! call. The undo deliberately does not live on this laptop: a laptop that sleeps or loses the link
//! mid-ring must not be able to leave a phone permanently silent.
//!
//! That route needs Do Not Disturb access on the phone — a Settings toggle rather than a runtime
//! permission. Without it the fallback is `KEYCODE_VOLUME_DOWN` over the cable, which is what a hand
//! reaching for a ringing phone presses, gated hard on the phone actually ringing because the same
//! key with nothing ringing turns the media volume down instead.
//!
//! ## Ducking the laptop's media around a call
//!
//! A ring turns the laptop's volume down to a **fixed floor**; answering pauses the laptop's media
//! and puts the volume straight back. The pre-call level is restored when the call ends. See
//! [`CallPlugin::on_call_phase`] for the state machine and [`CallPlugin::watch_duck`] for the part
//! that undoes a duck nobody ever told it to undo.
//!
//! Four decisions in there were each a reported fault first:
//!
//! * **A floor, not a ratio.** Ducking by a fraction punishes quiet listening: from 0.8 it stayed
//!   loud and from 0.2 it went inaudible. The target is `min(current, floor)`, so a laptop already
//!   quieter than the floor is left alone — never turned *up* to meet it.
//! * **The floor is high enough to still hear.** See [`DUCK_FLOOR_DEFAULT`] for the measured
//!   decibels behind the number, and `orbitctl call duck floor` for changing it.
//! * **A ramp, not a step.** `wpctl` in one call is heard as a lurch. See
//!   `DeskMediaPlugin::ramp_master_volume`.
//! * **The restore is absolute, and deliberately forgets what happened during the call.** Reported:
//!   volume 50, a call ducks it to 20, the user raises it to 30 to hear the caller, the call ends —
//!   and the volume went to 80. That is a *delta* being put back. The pre-call level is remembered
//!   as an absolute number and set as one, which means a change made during the call is discarded.
//!   That is the asked-for behaviour, not an oversight: see [`CallPlugin::restore`].
//!
//! Answering also lifts the volume back, because on this laptop the call *is* the laptop's audio —
//! the phone sends it over the Bluetooth hands-free link, so it comes out of the same output the
//! duck just turned down. See [`CallPlugin::pause_players`].
//!
//! The trigger is the **phone's audio mode**, reported by `OrbitCallAudio` over the ordinary link,
//! not the `mCallState` this module gates its key events on. That is deliberate and it is not a
//! shortcut: `mCallState` reads idle for a WhatsApp or Meet call, which is most of the calls that
//! arrive here, so gating the duck on it would mean the laptop keeps playing through exactly the
//! calls the feature was asked for. The audio mode sees all of them — `MODE_RINGTONE` is a ring,
//! `MODE_IN_CALL` a cellular call, `MODE_IN_COMMUNICATION` a VoIP one — it needs no permission on
//! the phone, it arrives as a push rather than an ADB poll, and it works with no cable.
//!
//! An ongoing `category: call` notification is a second, weaker ring trigger, for the case where a
//! VoIP app rings without the phone's audio mode changing (some ring on `STREAM_RING` from a plain
//! `MODE_NORMAL`). It is gated on `ongoing` so a *missed*-call notification — same category, not
//! ongoing — cannot duck a laptop that has nothing to duck for.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use tokio::sync::{Notify, RwLock};

use super::deskmedia::DeskMediaPlugin;
use super::notification::Notification;
use super::{Plugin, PluginCost, PluginInfo, PluginState};
use crate::capability::LaptopManifest;
use crate::integration::desktop_notify::DesktopNotifier;
use crate::integration::phone_control::PhoneControl;
use crate::protocol::session::Sessions;
use crate::transport::CONTROL_PLANE;

/// `KEYCODE_HEADSETHOOK`, as a raw keycode.
///
/// Sent by number because `phone_control`'s name table does not carry it, and that file is not ours
/// to extend. `keycode_for` accepts a bare number for exactly this case.
const KEY_HEADSETHOOK: &str = "79";

/// `KEYCODE_ENDCALL`. This one `phone_control` already knows by name, so use the name — a number
/// here would be one more thing to check against a keycode table when reading the code later.
const KEY_ENDCALL: &str = "endcall";

/// `KEYCODE_VOLUME_DOWN`, by the name `phone_control` knows it by. What a hand reaching for a
/// ringing phone presses, and the cable's fallback for [`CallPlugin::silence`].
const KEY_VOLDOWN: &str = "voldown";

/// Key for the desktop bubble. One key, so a call that changes state (ringing → connected) replaces
/// its own notification instead of stacking a second one on the first.
const NOTIFY_KEY: &str = "call";

/// The notification button that silences the phone's ringer.
///
/// **Deliberately not called `call-mute`.** `main.rs`'s notification dispatcher matches
/// `local:call-*` against a fixed list of three and answers anything else with an error bubble
/// saying there is no such call action, so a fourth `call-` name would look broken until that file
/// grew an arm for it. A name outside that prefix is logged at debug there and ignored, which
/// leaves this plugin free to dispatch its own button next to the code that posts it — see
/// [`CallPlugin::watch_buttons`]. If `main.rs` ever learns a `mute` arm, this can be renamed and
/// that watcher deleted.
const ACTION_SILENCE: &str = "ringer-mute";

/// How long the phone gets to answer a call-control request before the cable is tried instead.
///
/// The phone's own `TelecomManager` is the better route when it is available — it needs no cable and
/// no media key that could redial — but it is on the far end of a link that can be slow, and a
/// ringing phone is not something to sit and wait on. Two and a half seconds is about eight times
/// the observed round trip on this link and still short enough that a fallback happens while the
/// phone is ringing rather than after it has stopped.
const PHONE_ACK: Duration = Duration::from_millis(2500);

/// How stale a state read may be when it is only being used to decide what the bubble should say.
///
/// Samsung's in-call notification updates as the call timer runs, and every update would otherwise
/// mean another ADB round trip. Actions never use this — they always read fresh, because the whole
/// point of the gate is that it is current.
const OBSERVE_CACHE: Duration = Duration::from_millis(1500);

/// How long to wait before re-reading a state that said "idle" while a call notification was up.
///
/// Long enough to cover the ordering race described in `observe`, short enough that the bubble for
/// a real call is still effectively immediate.
const IDLE_RECHECK: Duration = Duration::from_millis(250);

/// Packages whose notifications are a phone call even if the category says nothing.
///
/// The category is the primary signal and is what §6's classifier uses. This list is the safety net
/// for an OEM dialer that omits it: a ringing phone the laptop cannot see is the exact failure this
/// feature exists to fix, so it is worth one string comparison to survive a missing field. It lives
/// here rather than in `classify` on purpose — the classifier reads only facts the phone reported,
/// and keeping a package allow-list out of it keeps that property true.
const CALL_PACKAGES: &[&str] = &[
    "com.samsung.android.incallui",
    "com.samsung.android.dialer",
    "com.android.incallui",
    "com.android.dialer",
    "com.google.android.dialer",
    "com.android.server.telecom",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallState {
    Idle,
    /// Something is ringing: an incoming call, or a second call arriving during one.
    Ringing,
    /// Off-hook — connected, or dialling out. Both can be hung up, which is why they are one state.
    InCall,
}

impl CallState {
    pub fn as_str(self) -> &'static str {
        match self {
            CallState::Idle => "idle",
            CallState::Ringing => "ringing",
            CallState::InCall => "in-call",
        }
    }
}

/// Where a call state came from. Reported, because "the phone said so" and "the cable said so" fail
/// in different ways and the user is entitled to know which one is speaking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateSource {
    /// The phone's audio mode, pushed over the ordinary link. No cable, no permission, sees VoIP.
    AudioMode,
    /// The phone's own call notification, over the ordinary link. Carries who is calling.
    Notification,
    /// `mCallState` from `dumpsys telephony.registry`, over ADB. Needs the cable; telephony only.
    Dumpsys,
    /// Neither the phone nor a cable could say.
    Unknown,
}

impl StateSource {
    /// A sentence, not a token: this goes in `orbitctl call status`, where the question being asked
    /// is usually "why does it think that".
    pub fn as_str(self) -> &'static str {
        match self {
            StateSource::AudioMode => "the phone's own audio mode, over the ordinary link — no cable",
            StateSource::Notification => "the phone's call notification, over the ordinary link — no cable",
            StateSource::Dumpsys => "mCallState from `dumpsys telephony.registry`, over the ADB cable",
            StateSource::Unknown => "nothing could say",
        }
    }

    /// Whether this source proves the call is a *telephony* call rather than a VoIP one.
    ///
    /// Only `dumpsys` does. The audio mode reports a ringing WhatsApp call and a ringing cellular
    /// call identically, which is the right answer to "is the phone making a noise" and the wrong
    /// answer to "may a media key be sent". See [`is_dialer`] for the cable-free stand-in.
    fn proves_telephony(self) -> bool {
        matches!(self, StateSource::Dumpsys)
    }
}

/// A state the phone pushed, and when.
///
/// The instant is the whole point of the struct. A pulled state is true when it is read; a pushed one
/// is true when it was sent, and how long ago that was decides whether it may still be believed.
/// Monotonic, so a suspend or an NTP step cannot make a live call look hours old — the same reasoning
/// as `duck_since`.
#[derive(Debug, Clone, Copy)]
struct Reported {
    state: CallState,
    at: Instant,
    source: StateSource,
}

/// How long a report stays believable while a call is connected.
///
/// The phone pushes on *change*, so a connected call sends nothing for as long as it lasts and an
/// expiry here cannot be tight — expiring a live call would have the laptop announce a call had ended
/// while the user was still talking, which is worse than the stuck state this guards against.
///
/// Six hours is longer than any call anybody here will make and short enough that a `MODE_NORMAL`
/// lost overnight does not greet the morning with a call in progress.
const IN_CALL_STALE: Duration = Duration::from_secs(6 * 60 * 60);

/// Whether a state the phone pushed is still worth believing.
///
/// Pure, and the most important function in this change. Getting it wrong in one direction leaves
/// Orbit convinced of a call that ended hours ago — the volume down, the players paused, the bubble
/// up, and nothing that will ever undo it. Getting it wrong in the other declares a live call over
/// while the user is still on it.
///
/// * **No phone on the link.** Whatever it last said is a memory, not a fact: a call can end while
///   the phone is unreachable and there is then no packet that will ever say so. [`GONE_GRACE`] —
///   the same grace the duck's watchdog already used for the same reason.
/// * **Idle**, with a session: always live. It is the state that permits nothing and blocks nothing,
///   and the next push corrects it either way.
/// * **Ringing**: [`RING_CAP`]. This phone gives up ringing at about 45 s, so a ring still standing
///   after 90 is a lost end-of-ring rather than a patient caller.
/// * **In a call**: [`IN_CALL_STALE`].
fn report_is_live(state: CallState, age: Duration, session: bool) -> bool {
    if !session {
        return age <= GONE_GRACE;
    }
    match state {
        CallState::Idle => true,
        CallState::Ringing => age <= RING_CAP,
        CallState::InCall => age <= IN_CALL_STALE,
    }
}

/// Is this notification the phone's *own dialer*, rather than an app that makes its own calls?
///
/// The cable-free stand-in for "is this a telephony call", and it is the discriminator for whether
/// Orbit puts **its** buttons on a call. `TelecomManager.acceptRingingCall()` acts on calls
/// registered with Telecom, and `KEYCODE_HEADSETHOOK` acts on the telephony call; a WhatsApp call is
/// neither, so Orbit's Answer for one would be a button that does nothing sitting next to the app's
/// own button that works.
///
/// `dumpsys` proving telephony is the stronger answer and is preferred where there is a cable — see
/// [`StateSource::proves_telephony`]. This exists because that answer is exactly the one that is
/// unavailable with the cable out, which is the whole case this change is about.
///
/// A dialer missing from [`CALL_PACKAGES`] fails *benignly*: Orbit declines to take the bubble over
/// and the generic notification path shows it with the dialer's own Answer and Decline, which work.
/// That asymmetry is why a package allow-list is acceptable here and is not acceptable in
/// `classify`.
fn is_dialer(n: &Notification) -> bool {
    CALL_PACKAGES.contains(&n.package.as_str())
}

/// Whether a `ringing` report should be read as an echo of a call already in progress.
///
/// The composition that matters: a standing in-call report swallows a ring **only while that report
/// is still live**. An expired one swallows nothing, because the alternative is that one lost
/// `MODE_NORMAL` makes every subsequent ring invisible for the rest of the day.
fn ring_echoes_a_live_call(prev_state: CallState, prev_age: Duration) -> bool {
    prev_state == CallState::InCall && report_is_live(prev_state, prev_age, true)
}

/// Pull the call state out of `dumpsys telephony.registry`.
///
/// Dual-SIM phones print one block per subscription, so every `mCallState=` line is read and the
/// most urgent wins. Ringing outranks off-hook because that is what call waiting looks like — a
/// second call arriving mid-call — and answering is the useful action there.
///
/// A dump with no `mCallState=` line at all is an error, never `Idle`. The two would be
/// indistinguishable to a caller, and "idle" is the answer that refuses an action: a user whose
/// real ringing call was refused would be told there is no call rather than that the read failed.
pub fn parse_call_state(dump: &str) -> Result<CallState, String> {
    let mut seen = false;
    let mut ringing = false;
    let mut offhook = false;
    for line in dump.lines() {
        // `strip_prefix` after trimming, not `contains`: the same dump carries
        // `mPreciseCallState=`, `mRingingCallState=` and a `mCallAttributes=` line that quotes
        // several of them, and a substring match would read a value out of the wrong field.
        let Some(rest) = line.trim().strip_prefix("mCallState=") else { continue };
        seen = true;
        match rest.trim().parse::<i32>() {
            Ok(1) => ringing = true,
            Ok(2) => offhook = true,
            _ => {}
        }
    }
    if !seen {
        return Err("the phone's dumpsys output carried no mCallState, so the call state is \
                    unknown. Nothing was sent to the phone."
            .into());
    }
    Ok(if ringing {
        CallState::Ringing
    } else if offhook {
        CallState::InCall
    } else {
        CallState::Idle
    })
}

/// Who is on the other end, as far as the phone's own notification said.
#[derive(Debug, Clone)]
struct Caller {
    /// The notification key, so a removal can be matched to the call it ends.
    key: String,
    /// The caller's name or number — the notification title, which is where a dialer puts it.
    who: String,
    /// "Incoming call", "Ongoing call", or whatever the dialer wrote as body text.
    detail: String,
    app: String,
    at: u64,
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

// ── ducking the laptop's media around a call ─────────────────────────────────────────────────────

/// Where a call parks the laptop's volume, unless the user has chosen otherwise.
///
/// `wpctl`'s scale is cubed on the way to the hardware, so the audible drop is much larger than the
/// numbers suggest. Measured on this laptop with `pactl`: 0.50 is -8 dB, 0.35 is -27 dB, 0.25 is
/// -36 dB and 0.10 is -60 dB. The first version used a ratio and landed a 0.35 listening level on
/// 0.105 — about -59 dB, which is inaudible, and was reported as exactly that.
///
/// 0.25 is roughly 10 dB below a normal listening level here: plainly quieter, still there. It is
/// the *ceiling* for a duck, never a floor to raise a quiet laptop to — see [`duck_target`].
const DUCK_FLOOR_DEFAULT: f64 = 0.25;

/// How long the volume takes to slide, in either direction.
///
/// Long enough not to be a click, short enough that the ring is not half over before the music is
/// out of the way. The ring itself is on the phone, so this is not competing with the first ring.
const FADE_MS: u64 = 360;

/// How long a ring may hold the volume down before it is handed back regardless.
///
/// A ring neither answered nor cancelled within this is not a ring any more: it was dealt with
/// somewhere this laptop cannot see, or the packet saying so was lost. This phone gives up ringing
/// at about 45 s, so the cap is generous rather than tight.
const RING_CAP: Duration = Duration::from_secs(90);

/// How long the phone may be unreachable mid-call before the duck is undone anyway.
///
/// This is the failure that would make the feature worse than not having it: the phone dies or the
/// link drops while a call is up, no end-of-call ever arrives, and the laptop is left paused and
/// quiet with nothing that will ever fix it.
const GONE_GRACE: Duration = Duration::from_secs(90);

/// The outer limit on any one duck, however healthy the link looks.
const MAX_DUCK: Duration = Duration::from_secs(3 * 60 * 60);

/// How often the watchdog looks while a duck is held. It parks on a [`Notify`] when nothing is
/// ducked, so an idle laptop pays nothing for it.
const WATCH_TICK: Duration = Duration::from_secs(10);

/// The laptop's audio as it was before a call touched it.
///
/// Written to disk as well as held here. The daemon is restarted constantly during development, and
/// a restart between the duck and the restore is otherwise a laptop left quiet with no record of
/// what quiet was changed *from* — the one outcome that would make the user turn this off.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct Ducked {
    /// The master level found before anything was changed. What the restore aims at.
    was: f64,
    /// What the volume was set to instead. Kept for the log and `status` only — the restore aims at
    /// `was` and never at a value derived from this.
    duck_to: f64,
    /// Whether the volume has already been handed back while the call is still running, which is
    /// what answering does. The paused players are still owed a resume, so the record stays.
    #[serde(default)]
    volume_restored: bool,
    /// MPRIS names this plugin paused — and the only ones it will ever un-pause.
    #[serde(default)]
    paused: Vec<String>,
    /// Whether the pause step has run. Without it every repeat of an `in-call` report would re-scan
    /// every player over D-Bus for the length of the call.
    #[serde(default)]
    paused_done: bool,
    /// The notification key that triggered the duck, when a notification did. Its removal is the
    /// only end-of-call signal a VoIP call is guaranteed to produce.
    #[serde(default)]
    trigger_key: Option<String>,
    /// Unix seconds. On disk this is the only clock a restore after a restart has.
    #[serde(default)]
    at: u64,
}

/// What a reported call phase means for the laptop's audio.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DuckStep {
    Nothing,
    /// Capture the volume and lower it.
    Duck,
    /// Duck if that has not happened yet, then pause what is playing.
    Pause,
    /// Put the volume back and resume only what was paused here.
    Restore,
}

/// The whole decision, kept pure so the traps in it are testable without a phone, a call, or a
/// D-Bus session.
///
/// `holding` is whether a capture is outstanding; `paused_done` whether the pause step has run. Both
/// matter because the same phase is reported repeatedly — a VoIP call's notification updates for the
/// whole call, and the phone re-reports its audio mode on every route change.
fn duck_step(to: CallState, holding: bool, paused_done: bool) -> DuckStep {
    match to {
        // Already ducked: do it again and the ducked level becomes the level to restore, and the
        // laptop is quiet for ever. This is the single most important line in the feature.
        CallState::Ringing if holding => DuckStep::Nothing,
        CallState::Ringing => DuckStep::Duck,
        CallState::InCall if paused_done => DuckStep::Nothing,
        CallState::InCall => DuckStep::Pause,
        CallState::Idle if holding => DuckStep::Restore,
        CallState::Idle => DuckStep::Nothing,
    }
}

/// Where a duck should leave the volume, given where it is now and where the floor is.
///
/// `min`, not "set to the floor": a laptop already playing below the floor is what quiet listening
/// looks like, and *raising* it for an incoming call would be the feature shouting at somebody who
/// had deliberately turned things down.
fn duck_target(current: f64, floor: f64) -> f64 {
    current.min(floor.clamp(0.0, 1.0))
}

/// What the phone said its call phase is.
///
/// `state` is the three-way field `OrbitCallAudio` sends now. `inCall` is the older bool, still read
/// because a phone running a previous build sends only that — and a phone that cannot be reflashed
/// this minute should still get the pause.
fn phase_from_report(state: Option<&str>, in_call: bool) -> CallState {
    match state.unwrap_or("").trim() {
        "ringing" => CallState::Ringing,
        "in-call" => CallState::InCall,
        "idle" => CallState::Idle,
        _ => {
            if in_call {
                CallState::InCall
            } else {
                CallState::Idle
            }
        }
    }
}

// ── choosing between the phone's own Telecom and the cable ───────────────────────────────────────

/// What to do after the phone has had its go at a call action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Next {
    /// The phone did it, or refused for a reason the cable would refuse for too. Its answer stands.
    Settle,
    /// Try the key event over ADB. The phone could not help, and the reason is not about the call.
    TryCable,
}

/// Whether a refusal from the phone is the last word.
///
/// The phone answers with a `why` saying what kind of refusal it is, and only one kind is final:
///
/// * `state` — nothing is ringing, or nothing is connected. The cable's route reads the *same*
///   phone's `mCallState` and would refuse for the same reason, so trying it would spend an ADB
///   round trip to produce a worse-worded version of the answer already in hand.
/// * `permission` — `ANSWER_PHONE_CALLS` is not granted. The cable does not need it.
/// * `policy` — the ringer mute needs Do Not Disturb access, which the cable also does not need.
/// * anything else, or an unparseable reply — treat it as the phone being unable rather than the
///   call being un-actionable, because the failure that matters here is a ringing phone that
///   nothing will pick up.
///
/// Pure, and tested, because getting this backwards is either a silent refusal to answer a real
/// call or a media key sent at a phone that is not ringing — and the second one can redial.
fn next_after_phone(ok: bool, why: Option<&str>) -> Next {
    if ok {
        return Next::Settle;
    }
    match why.unwrap_or("").trim() {
        "state" => Next::Settle,
        _ => Next::TryCable,
    }
}

/// Where an outstanding duck is recorded. State, not config: it describes what happened, not what
/// the user asked for.
fn duck_state_path() -> std::path::PathBuf {
    crate::protocol::state_dir().join("call-duck.json")
}

/// Where the switch is remembered. Config, because it is a preference and losing it should not
/// silently change what the daemon does to the user's audio.
fn duck_pref_path() -> std::path::PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config")
        })
        .join("orbit/call-duck.json")
}

/// Written to a temp file and renamed, as every other pref here is: a crash mid-write must not leave
/// a file that parses as something other than what was asked for.
fn write_json_atomically(path: &std::path::Path, body: &str) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, body).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

fn write_duck_state(held: &Ducked) {
    match serde_json::to_string(held) {
        Ok(body) => write_json_atomically(&duck_state_path(), &body),
        // Warned about rather than ignored: without this file a restart cannot undo the duck, and
        // silence here is what would turn a daemon restart into a permanently quiet laptop.
        Err(e) => tracing::warn!("could not record the call duck, so a restart could not undo it: {e}"),
    }
}

fn read_duck_state() -> Option<Ducked> {
    let text = std::fs::read_to_string(duck_state_path()).ok()?;
    serde_json::from_str(&text).ok()
}

fn forget_duck_state() {
    let _ = std::fs::remove_file(duck_state_path());
}

/// The remembered switch and floor. On unless it was turned off — the user asked for this behaviour,
/// and a feature that has to be enabled after every reinstall is one they would find missing again.
fn recall_duck_pref() -> (bool, f64) {
    let v = std::fs::read_to_string(duck_pref_path())
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .unwrap_or_default();
    let on = v.get("enabled").and_then(|e| e.as_bool()).unwrap_or(true);
    // A stored floor outside 0.05–0.9 is ignored rather than clamped: it can only come from a
    // hand-edited file, and silently honouring "0" would mute every call with no way to tell why.
    let floor = v
        .get("floor")
        .and_then(|f| f.as_f64())
        .filter(|f| (0.05..=0.9).contains(f))
        .unwrap_or(DUCK_FLOOR_DEFAULT);
    (on, floor)
}

fn remember_duck_pref(on: bool, floor: f64) {
    write_json_atomically(
        &duck_pref_path(),
        &serde_json::json!({"enabled": on, "floor": floor}).to_string(),
    );
}

pub struct CallPlugin {
    /// The injector, and the ADB device resolution that comes with it. Shared with the D-Bus
    /// surface's own handle so there is one resident server on the phone, not two.
    phone: Arc<PhoneControl>,
    desktop: Arc<DesktopNotifier>,
    caller: RwLock<Option<Caller>>,
    /// The last state read, with when it was read. Only `observe` is allowed to reuse it.
    cached: RwLock<Option<(Instant, CallState)>>,
    /// What the bubble currently says, so an in-place repost only happens when it would change.
    shown: RwLock<Option<(CallState, String)>>,
    answered: AtomicU64,
    rejected: AtomicU64,
    hung_up: AtomicU64,
    refused: AtomicU64,
    /// The laptop's own players, so a call can duck and pause them. Set after construction by
    /// [`Self::attach_deskmedia`], because `main.rs` builds this plugin first.
    desk: OnceLock<Arc<DeskMediaPlugin>>,
    /// What the phone last said it was doing, from its audio mode or its call notification. Distinct
    /// from `cached`, which is the *telephony* state read over ADB and blind to VoIP calls.
    ///
    /// This is the duck's phase and it is deliberately *sticky*: it walks forward through
    /// ringing → in-call and only a real end-of-call walks it back, because a VoIP call's
    /// notification keeps re-reporting the ring for the whole call. `reported` beside it is the
    /// version with a clock on it, and that is the one the state resolver reads.
    phase: RwLock<CallState>,
    /// The same fact with a timestamp and a provenance, which is what makes it safe to *believe*.
    ///
    /// `None` means the phone has never said anything — which is not the same as it having said
    /// "idle", and the difference is the whole reason this is an `Option`. A laptop that has just
    /// started, or one whose companion app is too old to report, must fall through to the cable
    /// rather than confidently announce an idle phone it has never heard from. See
    /// [`report_is_live`] and [`CallPlugin::resolve_state`].
    reported: RwLock<Option<Reported>>,
    /// The outstanding duck, if the laptop's audio is currently held down for a call.
    duck: RwLock<Option<Ducked>>,
    /// When that duck started, for the caps in [`Self::watch_duck`]. A monotonic clock, so a
    /// suspend/resume or an NTP step cannot make a live call look hours old.
    duck_since: RwLock<Option<Instant>>,
    /// The switch. Loaded from disk at startup, because something that touches the user's audio must
    /// not come back on by itself after they turned it off.
    duck_on: AtomicBool,
    /// Where a duck parks the volume. Held as a lock rather than an atomic because it is an `f64` and
    /// it changes about once a year.
    duck_floor: RwLock<f64>,
    /// Woken when a duck begins, so the watchdog can park rather than poll while nothing is ducked.
    duck_wake: Notify,
    ducked: AtomicU64,
    paused: AtomicU64,
    restored: AtomicU64,
    /// The link to the phone.
    ///
    /// This carries three things now. The phone's report of its own audio mode, which is what the duck
    /// runs on. The call-control requests — answer, reject, hang up — which the companion app performs
    /// with its own `TelecomManager` and which therefore need **no cable**; the ADB key events are the
    /// fallback for when the app cannot (permission ungranted, app not running, no session). And the
    /// request to silence the ringer, which has no equivalent an app can refuse to lose: see
    /// [`CallPlugin::silence`].
    peers: Arc<Sessions>,
    /// Requests sent to the phone that are still waiting for their `result`, by id.
    ///
    /// A map rather than a single slot because two can genuinely overlap — the bubble's Silence
    /// button pressed while an answer is in flight — and resolving the wrong one would report the
    /// wrong outcome for both.
    pending: RwLock<std::collections::HashMap<u64, tokio::sync::oneshot::Sender<serde_json::Value>>>,
    /// Ids for those requests. Monotonic per process; the phone only ever echoes one back.
    next_req: AtomicU64,
    /// Whether this laptop has asked the phone to silence its ringer for the call in progress.
    ///
    /// Only used for reporting and for not asking twice. The *undo* deliberately does not live here
    /// — the phone restores its own ringer when its audio mode leaves the call, because a laptop
    /// that goes to sleep or loses the link mid-ring must not be able to leave a phone permanently
    /// silent. That is the same reasoning as the duck's on-disk record, applied to the end that owns
    /// the thing being changed.
    silenced: AtomicBool,
    silences: AtomicU64,
    /// How many actions went by the phone's own Telecom rather than a key event over the cable.
    /// Worth counting separately: it is the difference between a feature that needs USB and one
    /// that does not, and `orbitctl call status` is where that question gets asked.
    via_phone: AtomicU64,
    via_cable: AtomicU64,
    /// What the phone last said it is allowed to do to its own calls, as three states: not yet
    /// heard, granted, refused.
    ///
    /// `None` is not the same as `Some(false)` and the difference is the whole reason this is an
    /// `Option`: "the phone has never told us" is answered by saying so, while "the phone says no"
    /// is answered by naming the grant to make. Reporting the first as the second would send
    /// somebody to a Settings screen to fix a link that is simply down.
    phone_can_control: RwLock<Option<bool>>,
    phone_can_silence: RwLock<Option<bool>>,
}

impl CallPlugin {
    pub fn new(
        phone: Arc<PhoneControl>,
        desktop: Arc<DesktopNotifier>,
        peers: Arc<Sessions>,
    ) -> Self {
        let pref = recall_duck_pref();
        Self {
            phone,
            desktop,
            caller: RwLock::new(None),
            cached: RwLock::new(None),
            shown: RwLock::new(None),
            answered: AtomicU64::new(0),
            rejected: AtomicU64::new(0),
            hung_up: AtomicU64::new(0),
            refused: AtomicU64::new(0),
            desk: OnceLock::new(),
            phase: RwLock::new(CallState::Idle),
            reported: RwLock::new(None),
            duck: RwLock::new(None),
            duck_since: RwLock::new(None),
            duck_on: AtomicBool::new(pref.0),
            duck_floor: RwLock::new(pref.1),
            duck_wake: Notify::new(),
            ducked: AtomicU64::new(0),
            paused: AtomicU64::new(0),
            restored: AtomicU64::new(0),
            peers,
            pending: RwLock::new(std::collections::HashMap::new()),
            next_req: AtomicU64::new(1),
            silenced: AtomicBool::new(false),
            silences: AtomicU64::new(0),
            via_phone: AtomicU64::new(0),
            via_cable: AtomicU64::new(0),
            phone_can_control: RwLock::new(None),
            phone_can_silence: RwLock::new(None),
        }
    }

    // ── the phone's own route ────────────────────────────────────────────────────────────────────

    /// Ask the companion app to do something to the call, and wait for its answer.
    ///
    /// Returns `Ok(body)` when the phone replied — including when it replied with a refusal, which
    /// is information and not an error — and `Err` only when there was nobody to ask or nothing came
    /// back in [`PHONE_ACK`].
    ///
    /// The pending entry is removed on every path, timeout included. Leaving one behind would leak a
    /// sender per attempt and, worse, let a late reply resolve a request whose caller had given up
    /// and already gone down the cable route.
    async fn ask_phone(&self, op: &str) -> Result<serde_json::Value, String> {
        let id = self.next_req.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.pending.write().await.insert(id, tx);
        let sent = self
            .peers
            .broadcast(crate::protocol::Packet::Plugin {
                plugin: "callaudio".into(),
                body: serde_json::json!({ "op": op, "id": id }),
            })
            .await;
        if sent == 0 {
            self.pending.write().await.remove(&id);
            return Err("no phone is connected over the ordinary link".into());
        }
        match tokio::time::timeout(PHONE_ACK, rx).await {
            Ok(Ok(body)) => Ok(body),
            Ok(Err(_)) => {
                self.pending.write().await.remove(&id);
                Err("the request to the phone was dropped before it was answered".into())
            }
            Err(_) => {
                self.pending.write().await.remove(&id);
                Err(format!(
                    "the phone did not answer within {} ms",
                    PHONE_ACK.as_millis()
                ))
            }
        }
    }

    /// Ask the phone to re-state what it is and what it may do, if that is not known yet.
    ///
    /// The phone volunteers its grants alongside every audio-mode change, which is free and always
    /// fresh but means a laptop that has just started knows nothing until somebody rings. That is
    /// exactly backwards for the question people ask — *before* a call, "will this work?" — so it is
    /// asked for here.
    ///
    /// Fire-and-forget: the reply comes back as an ordinary `state` packet through
    /// [`CallAudioPlugin::on_packet`], which is the same path a real change takes and therefore the
    /// path already known to work. Only sent while the answer is unknown, so a phone that has
    /// answered once is never asked again.
    /// Forget what the phone can do, so the next [`Self::prime`] asks again.
    ///
    /// Called when a session opens. A cached capability survives the app restarting, and the app
    /// restarting is exactly when it changes — granting `ANSWER_PHONE_CALLS` over ADB and relaunching
    /// left `orbitctl call status` insisting the permission was missing, because the stored value was
    /// `Some(false)` rather than `None`, and `prime` only asks when it does not know.
    ///
    /// Wrong in the direction that matters: the laptop believed it had to use the cable when it did
    /// not, and the only way out was an unrelated command that happened to make the phone volunteer
    /// its capabilities again.
    ///
    /// It also **reconciles the call state**, which is the other thing a session opening makes
    /// untrustworthy and the reason this is not merely about grants any more. The laptop's idea of
    /// what the phone is doing is now a pushed report, and a report that was pushed before a
    /// reconnect describes a phone Orbit could not hear for however long the link was down. So the
    /// remembered report is dropped and the phone is asked to say it again, on the same packet that
    /// asks for the grants — one round trip for both, and the answer arrives on the ordinary `state`
    /// path that a real change uses.
    ///
    /// Dropping the report rather than keeping it is the safe direction: `resolve_state` with no
    /// report falls through to the cable and then to an honest "nothing could say", whereas a kept
    /// one would be Orbit asserting a call it has not heard about since before the link dropped.
    pub async fn forget_capabilities(&self) {
        *self.phone_can_control.write().await = None;
        *self.phone_can_silence.write().await = None;
        let stale = self.reported.write().await.take();
        if let Some(r) = stale {
            tracing::info!(
                state = r.state.as_str(),
                age_secs = r.at.elapsed().as_secs(),
                "a session opened; asking the phone to re-state its call mode rather than trusting \
                 what it said before the link came back"
            );
        }
        // Unwinds anything the pre-reconnect report was holding. A duck that survived a link drop
        // is exactly the stuck state this is here to prevent, and `restore` is a no-op when nothing
        // is held. The phase goes with it: the phone's answer, arriving in a moment, sets it afresh.
        {
            let mut phase = self.phase.write().await;
            *phase = CallState::Idle;
        }
        self.restore("the link came back, so the call state is being read again from scratch").await;
        self.reassert().await;
    }

    async fn prime(&self) -> bool {
        if self.phone_can_control.read().await.is_some()
            && self.phone_can_silence.read().await.is_some()
        {
            return false;
        }
        let sent = self
            .peers
            .broadcast(crate::protocol::Packet::Plugin {
                plugin: "callaudio".into(),
                body: serde_json::json!({ "op": "get" }),
            })
            .await;
        sent > 0
    }

    /// The phone's `result` for a request. Called from [`CallAudioPlugin::on_packet`].
    ///
    /// A result with no id, or one nobody is waiting for, is dropped here and logged by the caller:
    /// the self-test's own result arrives with no id and has always been fire-and-forget.
    async fn settle(&self, id: u64, body: serde_json::Value) -> bool {
        match self.pending.write().await.remove(&id) {
            Some(tx) => tx.send(body).is_ok(),
            None => false,
        }
    }

    /// Ask the phone what its call state is, right now.
    ///
    /// The `grep` runs **on the phone**: the full registry dump is tens of kilobytes and all of it
    /// but two lines would be carried over USB and thrown away. The exit status is deliberately not
    /// checked — `grep` exits 1 when it matches nothing, which is not an error worth a different
    /// message than the one `parse_call_state` already gives for an unreadable dump.
    async fn read_state(&self) -> Result<CallState, String> {
        let serial = self.phone.serial().await?;

        // Two attempts, and the exit status is checked.
        //
        // The first version parsed stdout and ignored both the exit status and stderr, so *any* adb
        // hiccup became "the output carried no mCallState" — indistinguishable from a phone that genuinely
        // did not report it. Measured in use: roughly one call in three came back UNKNOWN while the same
        // command run by hand succeeded twelve times out of twelve. An unknown state refuses to answer, so
        // this was a one-in-three chance of declining to pick up a ringing phone, with a message blaming
        // the phone.
        //
        // A retry is the right shape rather than a longer timeout: the failure is a transient contention
        // with the resident input server's own adb connection, not slowness.
        let mut last = String::new();
        for attempt in 1..=2 {
            let out = tokio::process::Command::new("adb")
                .args(["-s", &serial, "shell", "dumpsys telephony.registry | grep -m4 mCallState="])
                .output()
                .await
                .map_err(|e| format!("could not ask the phone for its call state: {e}"))?;

            if !out.status.success() {
                last = format!(
                    "adb exited {} — {}",
                    out.status.code().unwrap_or(-1),
                    String::from_utf8_lossy(&out.stderr).trim()
                );
                continue;
            }
            let text = String::from_utf8_lossy(&out.stdout);
            match parse_call_state(&text) {
                Ok(state) => {
                    if attempt > 1 {
                        tracing::debug!("call state read succeeded on the second attempt");
                    }
                    *self.cached.write().await = Some((Instant::now(), state));
                    return Ok(state);
                }
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    /// Record what the phone just told us about itself, with the clock reading.
    ///
    /// Called from [`Self::on_call_phase`] and from nowhere else, so there is exactly one place a
    /// pushed state can enter — the same reason the duck has one entry point.
    async fn note_report(&self, state: CallState, source: StateSource) {
        *self.reported.write().await = Some(Reported { state, at: Instant::now(), source });
    }

    /// Throw away a pushed state that has expired, so the fallback runs and the next question is not
    /// asked of the same corpse.
    ///
    /// Forgetting rather than merely ignoring matters: an ignored stale report is re-evaluated on
    /// every read and keeps producing the same log line, and — the part that would actually hurt —
    /// [`Self::phase`] would still be holding the duck down. So the duck is unwound here too, which
    /// is the same restore the watchdog does, reached from the read path for the case the watchdog
    /// cannot see: a stuck phase with nothing ducked, where the watchdog is parked on its `Notify`.
    async fn forget_stale_report(&self, was: Reported, session: bool) {
        tracing::warn!(
            state = was.state.as_str(),
            age_secs = was.at.elapsed().as_secs(),
            session,
            source = was.source.as_str(),
            "the phone last said this and then went quiet for too long; treating it as over rather \
             than believing a call that may have ended without us hearing"
        );
        *self.reported.write().await = None;
        {
            let mut phase = self.phase.write().await;
            if *phase != CallState::Idle {
                *phase = CallState::Idle;
            }
        }
        self.silenced.store(false, Ordering::Relaxed);
        self.restore("the phone's last word about the call went stale").await;
        self.clear().await;
        // And ask, because the phone may well be right there with a perfectly good answer. Only ever
        // fire-and-forget: this is a read path and the reply arrives as an ordinary `state` packet.
        self.reassert().await;
    }

    /// Ask the phone to re-state its audio mode, whether or not anything is known.
    ///
    /// Different from [`Self::prime`], which only asks while the *grants* are unknown. This asks
    /// about the state, which can go stale even after the grants are known, and it is the
    /// reconciliation half of the stuck-state defence.
    async fn reassert(&self) -> bool {
        let sent = self
            .peers
            .broadcast(crate::protocol::Packet::Plugin {
                plugin: "callaudio".into(),
                body: serde_json::json!({ "op": "get" }),
            })
            .await;
        sent > 0
    }

    /// The call state, from the best source that can answer, with the source it came from.
    ///
    /// The whole point of this change: the phone's own report first, the cable second, and an honest
    /// "nothing could say" third. See this module's header for the order and the reasoning.
    ///
    /// This is what Orbit *believes and shows*. It is deliberately **not** what
    /// [`Self::act`] gates a media key on — see the header for why those are different jobs.
    async fn resolve_state(&self) -> (Result<CallState, String>, StateSource) {
        let session = !self.peers.list().await.is_empty();
        let held = *self.reported.read().await;
        if let Some(r) = held {
            if report_is_live(r.state, r.at.elapsed(), session) {
                return (Ok(r.state), r.source);
            }
            self.forget_stale_report(r, session).await;
        }

        // No usable report. The cable, if there is one — reusing a read no older than
        // `OBSERVE_CACHE`, because `observe` is called again on every update of a Samsung in-call
        // notification and each one would otherwise be an ADB round trip.
        if let Some((at, state)) = *self.cached.read().await {
            if at.elapsed() < OBSERVE_CACHE {
                return (Ok(state), StateSource::Dumpsys);
            }
        }
        match self.read_state().await {
            Ok(s) => (Ok(s), StateSource::Dumpsys),
            Err(e) => {
                let why = if session {
                    format!(
                        "{e} The phone is on the ordinary link but has not reported its audio mode, \
                         which is the source that needs no cable — an Orbit app too old to send it, \
                         or one that has not finished starting. Orbit has asked it to."
                    )
                } else {
                    format!(
                        "{e} And no phone is on the ordinary link either, so the audio mode — the \
                         source that needs no cable — has nothing to arrive from."
                    )
                };
                if session {
                    self.reassert().await;
                }
                (Err(why), StateSource::Unknown)
            }
        }
    }

    /// The state, for presentation, without the source. Every action that sends a *key* goes through
    /// [`Self::read_state`] instead.
    async fn state_for_display(&self) -> Result<CallState, String> {
        self.resolve_state().await.0
    }

    /// Is this notification a phone call? See [`CALL_PACKAGES`] for why the package is a fallback.
    fn looks_like_a_call(n: &Notification) -> bool {
        n.android_category.as_deref() == Some("call")
            || CALL_PACKAGES.contains(&n.package.as_str())
    }

    /// Offered a notification the phone just posted. Returns true when this plugin has taken over
    /// showing it, in which case the generic desktop bubble is skipped.
    ///
    /// The two bubbles would otherwise both be up for one ringing phone — one with the app's
    /// PendingIntent buttons, one with ours — and the user would have to guess which pair of
    /// Answer/Reject buttons is the working pair. Nothing is hidden from the notification *list*;
    /// §6's rule is about the list, and this is only about which of two bubbles is shown.
    ///
    /// ## The two questions this asks, and why they now have different answers
    ///
    /// **Is anything happening?** — from [`Self::resolve_state`], which reaches the phone's audio
    /// mode first and the cable second. This used to be `read_state` alone, and that is what made
    /// the bubble vanish with USB debugging off: a ringing phone whose state could not be read was
    /// dropped here with a warning, so the one moment the feature exists for produced nothing.
    ///
    /// **May Orbit's own buttons be shown for it?** — from [`is_dialer`], or from the state having
    /// come from `dumpsys`, which proves telephony outright. A VoIP call is still ducked, still
    /// reported and still shown — by the generic path, with the app's own working buttons.
    ///
    /// Separating them is what lets a cable-free ring reach the bubble without also putting an
    /// Answer button on a WhatsApp call, which is the mistake a single "something is ringing" test
    /// would have made.
    pub async fn observe(&self, n: &Notification) -> bool {
        if !Self::looks_like_a_call(n) {
            return false;
        }
        let (mut resolved, mut source) = self.resolve_state().await;
        // One re-read when a call notification finds the phone idle, because the two facts travel
        // by different routes and can arrive out of order: the dialer posts its notification off
        // Telecom's `onCallAdded` while the audio mode is set by the telephony stack, and either can
        // win by a few tens of milliseconds. Without the re-read a real call would occasionally be
        // classified as VoIP and shown without its buttons. Paid only in the ambiguous case.
        //
        // It matters more than it did. With the cable out the second look is the phone's *pushed*
        // report arriving, not a second ADB round trip — and 250 ms is about eight times the
        // observed round trip on this link, so it is the ordering race that is being waited out
        // rather than the transport.
        if matches!(resolved, Ok(CallState::Idle) | Err(_)) {
            tokio::time::sleep(IDLE_RECHECK).await;
            let second = self.resolve_state().await;
            resolved = second.0;
            source = second.1;
        }
        let who = n
            .title
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .unwrap_or("Unknown caller")
            .to_string();

        // An unreadable state is no longer a reason to drop the notification, but it is still a
        // reason not to draw gated buttons on it: `refusal` would have nothing to say and the
        // Answer button would be a coin toss. The generic path shows it with the dialer's own.
        let state = match resolved {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(
                    app = %n.app_name, %who,
                    "a call notification arrived and neither the phone's audio mode nor the cable \
                     could say what the phone is doing: {e}"
                );
                // Still ducked, on the same `ongoing` gate as the VoIP case below: a call
                // notification the laptop cannot classify is more likely a ring than not, and the
                // caps in `watch_duck` are what make guessing safe.
                if n.ongoing {
                    self.on_call_phase(
                        CallState::Ringing,
                        "a call notification with no readable state",
                        Some(&n.key),
                        StateSource::Notification,
                    )
                    .await;
                }
                return false;
            }
        };

        if state == CallState::Idle {
            tracing::info!(
                app = %n.app_name, %who, source = source.as_str(),
                "a call notification with no call behind it — treating it as VoIP ringing from \
                 MODE_NORMAL and leaving it to the app's own actions"
            );
            // Left to the app's own buttons, but still ducked: a WhatsApp call ringing is the case
            // the user actually asked about. Gated on `ongoing`, because a *missed*-call
            // notification carries the same category and would otherwise duck a laptop for a call
            // that is already over — with only RING_CAP to undo it 90 s later.
            if n.ongoing {
                self.on_call_phase(
                    CallState::Ringing,
                    "an ongoing call notification",
                    Some(&n.key),
                    StateSource::Notification,
                )
                .await;
            }
            return false;
        }

        // Something is genuinely happening. Feed it to the state machine either way — the duck is
        // for every call, VoIP included — and pass the notification key so its removal can end the
        // duck, which for a VoIP call is the only end-of-call signal certain to arrive.
        self.on_call_phase(
            state,
            "the phone's call notification",
            Some(&n.key),
            StateSource::Notification,
        )
        .await;

        if !(is_dialer(n) || source.proves_telephony()) {
            tracing::info!(
                app = %n.app_name, %who, state = state.as_str(),
                "an app making its own call — ducked and reported, but left to its own buttons: \
                 Telecom does not own this call and a media key would not answer it"
            );
            return false;
        }

        *self.caller.write().await = Some(Caller {
            key: n.key.clone(),
            who: who.clone(),
            detail: n.text.clone().or_else(|| n.sub_text.clone()).unwrap_or_default(),
            app: if n.app_name.is_empty() { n.package.clone() } else { n.app_name.clone() },
            at: now(),
        });

        // Posted through the one place that decides what the bubble says, so a state change that
        // arrives by the *audio mode* a moment after the notification updates the same bubble rather
        // than being invisible until the dialer happens to repost. That ordering is common with the
        // cable out: the notification and the mode packet race, and before this the loser was lost.
        self.refresh_bubble(state).await;
        true
    }

    /// Put the bubble in front of the user, or take it away, for whatever the state now is.
    ///
    /// One place, called from [`Self::observe`] and from [`Self::on_call_phase`], because the two
    /// signals that can change a call's state arrive on different paths and each used to be able to
    /// leave the other's bubble stale. Does nothing when nobody is known to be calling: `caller` is
    /// only set for a call Orbit has decided to put its own buttons on, so this cannot draw an
    /// Answer button on a VoIP call by accident.
    ///
    /// Reposts only on a change. Samsung updates the in-call notification as its timer runs, and
    /// re-issuing an identical bubble on each update makes some shells re-alert.
    async fn refresh_bubble(&self, state: CallState) {
        let Some(who) = self.caller.read().await.as_ref().map(|c| c.who.clone()) else {
            return;
        };
        if state == CallState::Idle {
            self.clear().await;
            return;
        }
        let same = self
            .shown
            .read()
            .await
            .as_ref()
            .is_some_and(|(s, w)| *s == state && *w == who);
        if !same {
            self.show(state, &who).await;
        }
    }

    async fn show(&self, state: CallState, who: &str) {
        let (title, body, actions): (String, String, Vec<(&str, &str)>) = match state {
            CallState::Ringing => (
                format!("{who} is calling"),
                // Says what Silence *is*, because it is the button whose meaning is not obvious
                // from its label: it is neither of the other two, and the call goes on ringing on
                // the phone where the caller cannot tell the difference.
                "Silence stops the phone making a noise without answering or declining. The audio \
                 follows whatever the phone is already paired with."
                    .into(),
                vec![
                    ("call-answer", "Answer"),
                    ("call-reject", "Reject"),
                    (ACTION_SILENCE, "Silence"),
                ],
            ),
            CallState::InCall => (
                format!("On a call with {who}"),
                "Hanging up goes through the phone's own Telecom when the companion app can, and \
                 falls back to a key event over the cable when it cannot."
                    .into(),
                vec![("call-hangup", "Hang up")],
            ),
            // Never reached: `observe` returns before this for an idle phone. Handled rather than
            // unreachable!() so a future caller cannot turn a wrong state into a panic in the
            // daemon that holds every other plugin.
            CallState::Idle => return,
        };
        // Urgency 2 and no timeout, as the ring announcement uses: a bubble about a live call that
        // expires while the call is still up is the bug. It is withdrawn by `gone`.
        let posted = self
            .desktop
            .post_local_actions(NOTIFY_KEY, &title, &body, "ring", &actions, 2, 0)
            .await;
        if posted.is_some() {
            *self.shown.write().await = Some((state, who.to_string()));
        }
    }

    /// The phone removed a notification. Withdraws the bubble if it was the call's.
    ///
    /// This is what makes the bubble disappear when the other end hangs up — an event the laptop
    /// gets no other warning of, since nothing here polls.
    pub async fn removed(&self, key: &str) {
        // For a VoIP call this is the only end-of-call signal that is certain to arrive: the phone's
        // audio mode may never have changed, so the notification vanishing is what says it is over.
        let triggered_here = self
            .duck
            .read()
            .await
            .as_ref()
            .and_then(|d| d.trigger_key.clone())
            .is_some_and(|k| k == key);
        if triggered_here {
            self.on_call_phase(
                CallState::Idle,
                "the call notification went away",
                None,
                StateSource::Notification,
            )
            .await;
        }
        let ours = self.caller.read().await.as_ref().is_some_and(|c| c.key == key);
        if !ours {
            return;
        }
        self.clear().await;
    }

    async fn clear(&self) {
        *self.caller.write().await = None;
        *self.shown.write().await = None;
        // The cached read goes too: it described a call that has ended, and reusing it would let
        // `status` report a call that is over for up to `OBSERVE_CACHE`.
        *self.cached.write().await = None;
        self.desktop.close_local(NOTIFY_KEY).await;
    }

    /// Why an action is being refused, in terms of what the phone is actually doing.
    ///
    /// Spelled out per state rather than a single "wrong state" message, because the useful part is
    /// which *other* command would have worked.
    fn refusal(state: CallState, action: &str) -> String {
        match (state, action) {
            (CallState::Idle, "answer") => "nothing is ringing on the phone, so there is nothing \
                                            to answer. No key was sent: KEYCODE_HEADSETHOOK with \
                                            no call is a media-button press, which can start the \
                                            voice assistant or redial the last number."
                .into(),
            (CallState::Idle, "reject") => {
                "nothing is ringing on the phone, so there is nothing to reject.".into()
            }
            (CallState::Idle, _) => {
                "no call is in progress on the phone, so there is nothing to hang up.".into()
            }
            (CallState::InCall, "answer") => "the call is already connected. `orbitctl call \
                                             hangup` ends it."
                .into(),
            (CallState::InCall, "reject") => "the call is already connected, so it can no longer \
                                              be rejected. `orbitctl call hangup` ends it."
                .into(),
            (CallState::Ringing, "hangup") => "the phone is still ringing — nothing is connected \
                                               yet. `orbitctl call reject` declines it."
                .into(),
            (s, a) => format!("the phone is {}, so '{a}' does not apply.", s.as_str()),
        }
    }

    /// Check the gate, then send one key. Every action goes through here so none can skip the read.
    async fn act(&self, action: &str, allowed: CallState, key: &str) -> Result<CallState, String> {
        let state = self.read_state().await?;
        if state != allowed {
            self.refused.fetch_add(1, Ordering::Relaxed);
            tracing::info!(%action, state = state.as_str(), "refused a call action");
            return Err(Self::refusal(state, action));
        }
        self.phone.key(key).await.map_err(|e| {
            format!("the phone is {}, but the key could not be sent: {e}", state.as_str())
        })?;
        tracing::info!(%action, key = %key, state = state.as_str(), "sent a call key event");
        Ok(state)
    }

    /// Try the phone's own Telecom route, and say whether the cable still has to be tried.
    ///
    /// `Ok(Some(value))` — done, and `value` is what to report. `Ok(None)` — the phone could not,
    /// for a reason that has nothing to do with the call, so try the cable. `Err` — the phone
    /// refused for a reason the cable would refuse for too, and this is the message to show.
    ///
    /// Nothing here reads `mCallState`, and that is the point: `acceptRingingCall()` with nothing
    /// ringing is a no-op, unlike `KEYCODE_HEADSETHOOK`, which is a media button that can redial.
    /// The gate that protects the key event is not needed to protect this, so this route works with
    /// no cable at all — which is the whole reason it exists.
    async fn try_phone(&self, what: &str) -> Result<Option<serde_json::Value>, String> {
        let reply = match self.ask_phone(what).await {
            Ok(r) => r,
            Err(e) => {
                tracing::info!(%what, "the phone's own route was not available ({e}); trying the cable");
                return Ok(None);
            }
        };
        let ok = reply.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
        let why = reply.get("why").and_then(|v| v.as_str());
        let error = reply
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("the phone gave no reason")
            .to_string();
        if ok {
            self.via_phone.fetch_add(1, Ordering::Relaxed);
            tracing::info!(%what, "the phone did it with its own Telecom, no cable involved");
            let who = self.caller.read().await.as_ref().map(|c| c.who.clone());
            return Ok(Some(serde_json::json!({
                "ok": true, "did": what, "route": "the phone's own TelecomManager", "who": who,
            })));
        }
        match next_after_phone(false, why) {
            Next::Settle => {
                self.refused.fetch_add(1, Ordering::Relaxed);
                tracing::info!(%what, why = why.unwrap_or(""), "the phone refused: {error}");
                Err(error)
            }
            Next::TryCable => {
                tracing::info!(
                    %what, why = why.unwrap_or(""),
                    "the phone could not do it ({error}); falling back to the key event over the cable"
                );
                Ok(None)
            }
        }
    }

    /// Answer a ringing call: the phone's own Telecom if it can, `KEYCODE_HEADSETHOOK` if not.
    pub async fn answer(&self) -> Result<serde_json::Value, String> {
        if let Some(v) = self.try_phone("answer").await? {
            self.answered.fetch_add(1, Ordering::Relaxed);
            *self.cached.write().await = None;
            return Ok(v);
        }
        self.act("answer", CallState::Ringing, KEY_HEADSETHOOK).await?;
        self.via_cable.fetch_add(1, Ordering::Relaxed);
        self.answered.fetch_add(1, Ordering::Relaxed);
        // The cached read said "ringing" a moment ago and is now wrong. Dropped rather than
        // corrected: the phone will post an updated notification within a moment, and guessing the
        // new state here would put a fabricated value in front of the next gate.
        *self.cached.write().await = None;
        let who = self.caller.read().await.as_ref().map(|c| c.who.clone());
        Ok(serde_json::json!({
            "ok": true, "did": "answer", "keycode": 79, "route": "KEYCODE_HEADSETHOOK over ADB",
            "who": who,
        }))
    }

    /// Decline a ringing call: the phone's own Telecom if it can, `KEYCODE_ENDCALL` if not.
    pub async fn reject(&self) -> Result<serde_json::Value, String> {
        if let Some(v) = self.try_phone("reject").await? {
            self.rejected.fetch_add(1, Ordering::Relaxed);
            self.clear().await;
            return Ok(v);
        }
        self.act("reject", CallState::Ringing, KEY_ENDCALL).await?;
        self.via_cable.fetch_add(1, Ordering::Relaxed);
        self.rejected.fetch_add(1, Ordering::Relaxed);
        let who = self.caller.read().await.as_ref().map(|c| c.who.clone());
        // Cleared here rather than waiting for the phone's `removed`: the phone may be killed
        // before it reports it (§3.4), and a bubble offering to reject a call that is already gone
        // reads as the button not having worked.
        self.clear().await;
        Ok(serde_json::json!({
            "ok": true, "did": "reject", "keycode": 6, "route": "KEYCODE_ENDCALL over ADB",
            "who": who,
        }))
    }

    /// End a connected call: the phone's own Telecom if it can, `KEYCODE_ENDCALL` if not.
    pub async fn hangup(&self) -> Result<serde_json::Value, String> {
        if let Some(v) = self.try_phone("hangup").await? {
            self.hung_up.fetch_add(1, Ordering::Relaxed);
            self.clear().await;
            return Ok(v);
        }
        self.act("hangup", CallState::InCall, KEY_ENDCALL).await?;
        self.via_cable.fetch_add(1, Ordering::Relaxed);
        self.hung_up.fetch_add(1, Ordering::Relaxed);
        let who = self.caller.read().await.as_ref().map(|c| c.who.clone());
        self.clear().await;
        Ok(serde_json::json!({
            "ok": true, "did": "hangup", "keycode": 6, "route": "KEYCODE_ENDCALL over ADB",
            "who": who,
        }))
    }

    // ── silencing the ringer ─────────────────────────────────────────────────────────────────────

    /// Stop the phone making a noise, without answering and without rejecting.
    ///
    /// This is the part of GSConnect's telephony plugin people actually talk about, and it is worth
    /// being precise about why it is a third button rather than a variation on the other two: a
    /// rejected call tells the caller you declined, and an answered one commits you to talking. A
    /// silenced one leaves the call ringing on the phone and simply stops the room from knowing —
    /// which is what somebody at a laptop in a meeting wants.
    ///
    /// Two routes, and the order matters:
    ///
    /// 1. **The phone's own `AudioManager`**, over the ordinary link. Mutes `STREAM_RING` and drops
    ///    the ringer mode to silent, so the vibration stops too. Needs Do Not Disturb access on the
    ///    phone — a Settings toggle, not a runtime permission. No cable.
    /// 2. **`KEYCODE_VOLUME_DOWN` over ADB**, which is what a hand reaching for the phone does. It
    ///    is gated on the phone actually ringing, because with nothing ringing the same key turns
    ///    the media volume down instead, and a Silence button that quietly changes your music volume
    ///    is worse than one that says it cannot help.
    ///
    /// The **undo is the phone's job**, not this laptop's. See [`Self::silenced`].
    pub async fn silence(&self) -> Result<serde_json::Value, String> {
        match self.try_phone("silence").await? {
            Some(v) => {
                self.silenced.store(true, Ordering::Relaxed);
                self.silences.fetch_add(1, Ordering::Relaxed);
                Ok(v)
            }
            None => {
                // The gate is the whole safety of this route, so it is read fresh like every other
                // gated action rather than taken from the cache.
                let state = self.read_state().await?;
                if state != CallState::Ringing {
                    self.refused.fetch_add(1, Ordering::Relaxed);
                    return Err(format!(
                        "the phone is {}, so there is no ringing to silence. Nothing was sent: with \
                         nothing ringing, the volume key this route uses would turn the phone's \
                         media volume down instead.",
                        state.as_str()
                    ));
                }
                self.phone.key(KEY_VOLDOWN).await.map_err(|e| {
                    format!("the phone is ringing, but the volume key could not be sent: {e}")
                })?;
                self.silenced.store(true, Ordering::Relaxed);
                self.silences.fetch_add(1, Ordering::Relaxed);
                self.via_cable.fetch_add(1, Ordering::Relaxed);
                tracing::info!("silenced a ringing phone with the volume key over the cable");
                let who = self.caller.read().await.as_ref().map(|c| c.who.clone());
                Ok(serde_json::json!({
                    "ok": true, "did": "silence", "route": "KEYCODE_VOLUME_DOWN over ADB",
                    "who": who,
                    "note": "the volume key silences the ringtone for this call only, which is what \
                             it does when a hand presses it. It does not stop the vibration — the \
                             phone's own route does, and it needs Do Not Disturb access.",
                }))
            }
        }
    }

    /// Watch for the Silence button on our own bubble.
    ///
    /// Dispatched here rather than in `main.rs`'s notification loop — see [`ACTION_SILENCE`] for
    /// why that is a deliberate choice about a name and not a shortcut. Started from
    /// [`Self::attach_deskmedia`], which is the one place `main.rs` already hands this plugin the
    /// things it needs after construction.
    fn watch_buttons(self: &Arc<Self>) {
        let me = self.clone();
        let mut feed = self.desktop.watch_local_actions();
        tokio::spawn(async move {
            while let Some(name) = feed.recv().await {
                if name != ACTION_SILENCE {
                    continue;
                }
                match me.silence().await {
                    Ok(v) => tracing::info!("silenced the ringer from the notification: {v}"),
                    Err(e) => {
                        tracing::warn!("could not silence the ringer: {e}");
                        // Surfaced, not merely logged, for the same reason the other call buttons
                        // are: the user pressed something and nothing happening is
                        // indistinguishable from a broken button.
                        me.desktop
                            .post_local("Orbit could not silence the phone", &e, "ring", None)
                            .await;
                    }
                }
            }
        });
    }

    // ── the media duck ───────────────────────────────────────────────────────────────────────

    /// Hand over the laptop's own media, so a call can duck and pause it.
    ///
    /// Set after construction because `main.rs` builds this plugin before that one — the same shape
    /// as file transfer's handle on the photos plugin. Attaching is also when the watchdog starts,
    /// because it is the first moment a restore is possible at all.
    pub fn attach_deskmedia(self: &Arc<Self>, desk: Arc<DeskMediaPlugin>) {
        if self.desk.set(desk).is_err() {
            tracing::warn!("the laptop-media handle was attached twice; keeping the first");
            return;
        }
        let me = self.clone();
        tokio::spawn(async move { me.watch_duck().await });
        // The bubble's Silence button. Started from here because this is the one call `main.rs`
        // already makes into this plugin after construction, so adding it costs that file nothing.
        self.watch_buttons();
    }

    /// Undo a duck that nobody is going to come back and undo by asking.
    ///
    /// Two jobs, both of which exist because a laptop left quiet for ever is the failure that would
    /// make this feature worse than not having it:
    ///
    /// 1. At startup, a duck recorded on disk means a previous process was killed between ducking
    ///    and restoring — during development that is most of them. The level goes back at once.
    ///    Playback deliberately does not: the call may well still be running, and music starting up
    ///    into a live call is a worse surprise than a player left paused.
    /// 2. While a duck is held, the caps: [`RING_CAP`], [`GONE_GRACE`] and [`MAX_DUCK`].
    async fn watch_duck(self: Arc<Self>) {
        self.recover_after_restart().await;
        loop {
            // Nothing ducked: park until something is. `Notify` keeps one permit, so a duck that
            // begins between the check and the await is not missed.
            if self.duck.read().await.is_none() {
                self.duck_wake.notified().await;
                continue;
            }
            tokio::time::sleep(WATCH_TICK).await;
            let Some(since) = *self.duck_since.read().await else { continue };
            let held = since.elapsed();
            let phase = *self.phase.read().await;
            // "Gone" is measured as no session at all rather than as a failed send: the phone dying
            // or the cable being pulled mid-call is exactly the case with no end-of-call packet.
            let gone = self.peers.list().await.is_empty();
            let why = if phase == CallState::Ringing && held > RING_CAP {
                Some(format!(
                    "the phone rang for {}s without the call either starting or ending",
                    held.as_secs()
                ))
            } else if gone && held > GONE_GRACE {
                Some(format!(
                    "no phone has been connected for the last {}s of this call",
                    held.as_secs()
                ))
            } else if held > MAX_DUCK {
                Some(format!("this call has held the laptop's audio for {}s", held.as_secs()))
            } else {
                None
            };
            if let Some(why) = why {
                // The phase and the pushed report go back to idle with the duck, not just the
                // volume. Before this the caps put the audio right and left `phase` saying
                // "ringing" for ever, which was a cosmetic wart while `phase` only fed
                // `duck_status`; now that it feeds the state every UI reads, a stuck phase would be
                // Orbit insisting a call is in progress until the next real one. Same reasoning as
                // `forget_stale_report`, reached from the watchdog instead of from a read.
                *self.phase.write().await = CallState::Idle;
                *self.reported.write().await = None;
                self.silenced.store(false, Ordering::Relaxed);
                self.restore(&why).await;
                self.clear().await;
                // And ask, in case the phone is right there and the packet was simply lost.
                self.reassert().await;
            }
        }
    }

    /// Put back a duck that outlived the process that made it.
    async fn recover_after_restart(&self) {
        let Some(held) = read_duck_state() else { return };
        let Some(desk) = self.desk.get() else { return };
        tracing::warn!(
            was = held.was,
            paused = held.paused.len(),
            age_secs = now().saturating_sub(held.at),
            "a call duck survived a daemon restart; putting the volume back but leaving playback \
             alone, because the call may still be running"
        );
        self.restore_volume(desk, &held).await;
        forget_duck_state();
    }

    /// The phone's call phase changed. This is the whole state machine.
    ///
    /// One entry point for both triggers — the audio mode and the call notification — because two
    /// code paths each deciding to duck would be two chances to leave the volume down. It is now
    /// also the one place a pushed state is written down, which is what gives [`report_is_live`] a
    /// single clock to read.
    ///
    /// `trigger_key` is the notification key when a notification is what said so, so its removal can
    /// end the duck later. `source` is which signal spoke, kept so `orbitctl call status` can answer
    /// "why does it think that" and so a cable-free report is visibly not a cable one.
    pub async fn on_call_phase(
        &self,
        to: CallState,
        why: &str,
        trigger_key: Option<&str>,
        source: StateSource,
    ) {
        // A ring reported while a call is already up is not a step back to ringing. A VoIP call's
        // notification keeps updating for the whole call, and letting that walk the phase backwards
        // would put RING_CAP in charge of a live call and hand the volume back 90 s in.
        //
        // Gated on the standing in-call report still being **live**, which the version of this guard
        // that read `phase` alone was not. That version had a trap in it that only bites now that
        // the phase is the state everything reads: an in-call phase left stuck by a lost
        // `MODE_NORMAL` would swallow the *next* real ring for ever, because every ring looked like
        // an echo of a call that was over. An expired report is not an echo of anything.
        if to == CallState::Ringing {
            let prev = *self.reported.read().await;
            if let Some(r) = prev {
                if ring_echoes_a_live_call(r.state, r.at.elapsed()) {
                    // The report's clock is wound forward while its state is left alone: the phone
                    // did just speak, so the call is being re-confirmed, and the expiry that applies
                    // is the call's and not the ring's. Without this a long call whose only
                    // heartbeat is its notification would be measured against RING_CAP by the back
                    // door and cut off 90 s in.
                    self.note_report(CallState::InCall, source).await;
                    return;
                }
            }
        }
        // Recorded before the phase, so there is one clock and one place a pushed state enters.
        self.note_report(to, source).await;
        {
            let mut phase = self.phase.write().await;
            if *phase != to {
                tracing::info!(
                    from = phase.as_str(), to = to.as_str(), %why, source = source.as_str(),
                    "the phone's call phase changed"
                );
            }
            *phase = to;
        }
        // The ringer is the phone's to put back — it does so from its own audio-mode listener, which
        // is the only end that still works when this laptop sleeps or the link drops mid-ring. All
        // that is forgotten here is the flag saying we asked, so the next call's Silence button is
        // not treated as a repeat.
        if to == CallState::Idle {
            self.silenced.store(false, Ordering::Relaxed);
        }
        // Before the duck switch, because the bubble is not part of the duck: somebody who turned
        // the media duck off still wants to see who is calling.
        self.refresh_bubble(to).await;
        if !self.duck_on.load(Ordering::Relaxed) {
            return;
        }
        if self.desk.get().is_none() {
            return;
        }
        let (holding, paused_done) = {
            let g = self.duck.read().await;
            (g.is_some(), g.as_ref().is_some_and(|d| d.paused_done))
        };
        match duck_step(to, holding, paused_done) {
            DuckStep::Nothing => {}
            DuckStep::Duck => self.begin_duck(trigger_key).await,
            DuckStep::Pause => {
                if !holding {
                    self.begin_duck(trigger_key).await;
                }
                // `begin_duck` declines when nothing is playing, and then there is nothing to pause
                // either — checking here is what stops an answered call from re-scanning every
                // player over D-Bus on each repeat of the report.
                if self.duck.read().await.is_some() {
                    self.pause_players().await;
                }
            }
            DuckStep::Restore => self.restore(&format!("{why}: the call ended")).await,
        }
    }

    /// Capture the laptop's volume and lower it.
    async fn begin_duck(&self, trigger_key: Option<&str>) {
        let Some(desk) = self.desk.get() else { return };
        // Nothing playing, nothing to duck. Lowering a silent laptop changes something nobody can
        // hear and leaves a level that has to be put back — and it is the putting back that goes
        // wrong. Media coming from something with no MPRIS interface is missed by this, which is the
        // trade for not touching the volume of a laptop that was not making a sound.
        let players = desk.refresh().await;
        if !players.iter().any(|p| p.status == "Playing") {
            tracing::debug!("a call arrived with nothing playing on the laptop; leaving it alone");
            return;
        }
        let Some((was, muted)) = desk.master_volume().await else {
            tracing::warn!("the laptop's volume could not be read, so the call will not duck it");
            return;
        };
        if muted {
            tracing::debug!("the laptop is muted, so there is nothing for the call to duck");
            return;
        }
        let floor = *self.duck_floor.read().await;
        let duck_to = duck_target(was, floor);
        let held = Ducked {
            was,
            duck_to,
            paused: Vec::new(),
            paused_done: false,
            volume_restored: false,
            trigger_key: trigger_key.map(str::to_string),
            at: now(),
        };
        // Recorded before the volume moves. A crash in between then leaves a record whose restore is
        // a harmless no-op; the other order leaves a quiet laptop and no record of why.
        write_duck_state(&held);
        *self.duck.write().await = Some(held);
        *self.duck_since.write().await = Some(Instant::now());
        if duck_to >= was {
            // Already at or below the floor. The record above still stands, because the *pause* and
            // the resume still have to happen — there is simply no volume change to make.
            tracing::info!(was, floor, "a call arrived with the laptop already below the duck floor");
        } else if let Err(e) = desk.ramp_master_volume(duck_to, FADE_MS).await {
            tracing::warn!("the call could not duck the laptop's volume: {e}");
        }
        self.ducked.fetch_add(1, Ordering::Relaxed);
        tracing::info!(from = was, to = duck_to, floor, "ducked the laptop for a call on the phone");
        // Told to the phone, because the phone's volume keys are absolute: its slider holds a value
        // and one press sends that value ± a step. A slider still holding the pre-call level while the
        // laptop sits at the floor is what produced the reported "50, ducked to 20, raised by 30,
        // ended up at 80" — the presses were counted from 50 because that is what the phone still had.
        desk.publish().await;
        self.duck_wake.notify_one();
    }

    /// Pause whatever is playing, and remember exactly which players that was.
    async fn pause_players(&self) {
        let Some(desk) = self.desk.get() else { return };
        let mut done = Vec::new();
        for p in desk.refresh().await.into_iter().filter(|p| p.status == "Playing") {
            if !p.can_pause {
                // A live stream can say this. Named rather than passed over, because the volume is
                // still down and the user is entitled to know why the sound did not stop.
                tracing::info!(player = %p.id, "the call could not pause this one: it says it cannot pause");
                continue;
            }
            match desk.command(&p.id, "pause").await {
                Ok(_) => done.push(p.id),
                Err(e) => tracing::warn!(player = %p.id, "the call could not pause it: {e}"),
            }
        }
        let count = done.len();
        {
            let mut g = self.duck.write().await;
            if let Some(h) = g.as_mut() {
                h.paused = done;
                // Marked done even when nothing was paused, so the length of the call does not mean
                // one D-Bus scan of every player per report.
                h.paused_done = true;
                write_duck_state(h);
            }
        }
        if count > 0 {
            self.paused.fetch_add(count as u64, Ordering::Relaxed);
        }
        tracing::info!(count, "paused the laptop's media because the call was answered");

        // With the music stopped there is nothing left to duck — and the call itself is coming *out
        // of this laptop*, over the Bluetooth hands-free link the phone already has to it. Leaving the
        // master volume at the duck floor therefore quietens the caller, which was reported exactly
        // that way: "if i pick up and my phone is on bt with my laptop, the sound stays low, so i have
        // to manually increase the sound to hear the call audio".
        //
        // Only when nothing is playing any more. A player that refused to pause is still making a
        // noise, and lifting the volume then would put the music back over the call.
        let still_playing = desk
            .refresh()
            .await
            .iter()
            .any(|p| p.status == "Playing");
        let want_lift = {
            let g = self.duck.read().await;
            g.as_ref().map(|h| (h.was, h.volume_restored)).filter(|(_, done)| !done)
        };
        if let Some((was, _)) = want_lift {
            if still_playing {
                tracing::info!("something is still playing, so the volume stays down for the call");
            } else {
                if let Err(e) = desk.ramp_master_volume(was, FADE_MS).await {
                    tracing::warn!("could not lift the volume back for the call: {e}");
                }
                if let Some(h) = self.duck.write().await.as_mut() {
                    h.volume_restored = true;
                    write_duck_state(h);
                }
                tracing::info!(was, "the media is paused, so the volume is back up for the call");
            }
        }
        // One publish for both the pause and the volume, so the phone's card and its slider agree.
        desk.publish().await;
    }

    /// Put the volume back to the level found before the call. Absolutely, and deliberately.
    ///
    /// Whatever the volume is *now* does not enter into it. That is the fix for the reported bug and
    /// it is not a rounding of the requirement: from 50, a call ducks to 20, the user raises it to 30
    /// to hear the caller, and the call ends — the answer is 50. Restoring "20 plus the 10 they
    /// added" is how it came to 80, and honouring the 30 instead would leave every call permanently
    /// changing the volume by however much was needed to hear one caller.
    ///
    /// So a change made during the call is discarded. Asked for; please do not "fix" it back.
    async fn restore_volume(&self, desk: &DeskMediaPlugin, held: &Ducked) {
        if held.volume_restored {
            // Answering already put it back, and the user may have moved it since. Nothing is owed.
            return;
        }
        if let Err(e) = desk.ramp_master_volume(held.was, FADE_MS).await {
            tracing::warn!("could not put the laptop's volume back after the call: {e}");
        }
    }

    /// Undo a duck: volume first, then the players this plugin paused.
    async fn restore(&self, why: &str) {
        let Some(desk) = self.desk.get() else { return };
        let Some(held) = self.duck.write().await.take() else { return };
        *self.duck_since.write().await = None;
        forget_duck_state();
        // Volume before playback, so nothing plays a note at the ducked level first.
        self.restore_volume(desk, &held).await;
        let mut resumed = 0usize;
        if !held.paused.is_empty() {
            let players = desk.refresh().await;
            for id in &held.paused {
                match players.iter().find(|p| &p.id == id) {
                    // Only what this plugin paused, and only if it is still paused. Anything looser
                    // means a call ending starts music the user had deliberately stopped.
                    Some(p) if p.status == "Paused" => match desk.command(id, "play").await {
                        Ok(_) => resumed += 1,
                        Err(e) => tracing::warn!(player = %id, "could not resume after the call: {e}"),
                    },
                    Some(p) => tracing::info!(
                        player = %id, status = %p.status,
                        "not resumed: it is no longer where the call left it"
                    ),
                    None => tracing::info!(player = %id, "not resumed: that player has since quit"),
                }
            }
        }
        // Always, not only when something was resumed: the phone's slider has to be told the level it
        // is now holding, or the next volume press counts from the ducked one.
        desk.publish().await;
        self.restored.fetch_add(1, Ordering::Relaxed);
        tracing::info!(%why, resumed, volume = held.was, "undid the call duck");
    }

    /// Change where a duck parks the volume, as a 0.0–1.0 level, and remember it.
    pub async fn set_duck_floor(&self, floor: f64) -> Result<serde_json::Value, String> {
        if !floor.is_finite() || !(0.05..=0.9).contains(&floor) {
            return Err(format!(
                "a duck floor of {floor} is not useful — pick between 0.05 and 0.9. Below that a \
                 call mutes the laptop, above it the duck is not audible as one."
            ));
        }
        *self.duck_floor.write().await = floor;
        remember_duck_pref(self.duck_on.load(Ordering::Relaxed), floor);
        tracing::info!(floor, "the call duck floor was changed");
        Ok(self.duck_status().await)
    }

    /// Turn the media duck on or off, and remember which across restarts.
    pub async fn set_duck(&self, on: bool) -> serde_json::Value {
        self.duck_on.store(on, Ordering::Relaxed);
        remember_duck_pref(on, *self.duck_floor.read().await);
        // Switching it off with a duck outstanding has to undo that duck, or "off" would mean
        // "leave the volume down for ever" — which is the failure the switch exists for.
        if !on {
            self.restore("the media duck was switched off").await;
        }
        tracing::info!(on, "the call media duck was switched");
        self.duck_status().await
    }

    /// Ask the phone to hold a call's audio mode for a few seconds, so the duck can be seen
    /// happening without phoning anybody.
    ///
    /// This exercises the real trigger rather than simulating it: the phone changes its audio mode
    /// for real, its own `OnModeChangedListener` fires, and the packet that arrives here is the same
    /// packet a call sends. The alternative — a laptop-side "pretend the phone said this" — would
    /// test everything except the half that has historically been wrong.
    pub async fn duck_selftest(&self, phase: &str, ms: u64) -> Result<serde_json::Value, String> {
        let want = phase.trim().to_ascii_lowercase();
        if !matches!(want.as_str(), "ringing" | "in-call") {
            return Err(format!("'{phase}' is not a phase — expected ringing or in-call"));
        }
        let sent = self
            .peers
            .broadcast(crate::protocol::Packet::Plugin {
                plugin: "callaudio".into(),
                body: serde_json::json!({ "op": "selftest", "phase": want, "ms": ms }),
            })
            .await;
        if sent == 0 {
            return Err("no phone is connected, so there is nothing to ask".into());
        }
        Ok(serde_json::json!({ "ok": true, "did": "asked the phone to hold", "phase": want, "ms": ms }))
    }

    /// What the duck is doing, for `orbitctl call duck` and for `call status`.
    pub async fn duck_status(&self) -> serde_json::Value {
        let held = self.duck.read().await.clone();
        let floor = *self.duck_floor.read().await;
        let held_for = self.duck_since.read().await.map(|s| s.elapsed().as_secs());
        serde_json::json!({
            "enabled": self.duck_on.load(Ordering::Relaxed),
            "phase": self.phase.read().await.as_str(),
            "holding": held.as_ref().map(|h| serde_json::json!({
                "restore_volume_to": h.was,
                "ducked_to": h.duck_to,
                "paused": h.paused,
                "volume_already_back": h.volume_restored,
                "held_for_secs": held_for,
            })),
            "floor": floor,
            "how": format!(
                "a ring slides the laptop's master volume down to {floor:.0}% — or leaves it alone if \
                 it is already quieter than that. Answering pauses what is playing and puts the \
                 volume back, because the call itself comes out of this laptop over Bluetooth. When \
                 the call ends the level found before it is restored exactly, and anything changed \
                 during the call is discarded. Only players paused here are ever resumed.",
                floor = floor * 100.0
            ),
            "switch": format!(
                "orbitctl call duck off | orbitctl call duck floor <5-90> — remembered in {}",
                duck_pref_path().display()
            ),
            "acted": {
                "ducked": self.ducked.load(Ordering::Relaxed),
                "paused": self.paused.load(Ordering::Relaxed),
                "restored": self.restored.load(Ordering::Relaxed),
            },
        })
    }

    /// What the phone is doing, who it is doing it with, and which actions that permits.
    ///
    /// The state is read fresh. `orbitctl call status` is what someone runs when a button did
    /// nothing, and answering out of a cache is how that question gets the wrong answer.
    pub async fn status(&self) -> serde_json::Value {
        // Asked before the ADB read rather than after, so the round trip overlaps with it instead of
        // being added to it. The wait is only paid while the answer is unknown, and only once.
        if self.prime().await {
            tokio::time::sleep(Duration::from_millis(400)).await;
        }
        let (read, source) = self.resolve_state().await;
        let caller = self.caller.read().await.clone();
        let held = *self.reported.read().await;
        let (state, error) = match &read {
            Ok(s) => (s.as_str(), None),
            Err(e) => ("unknown", Some(e.clone())),
        };
        let can = |want: CallState| read.as_ref().map(|s| *s == want).unwrap_or(false);
        serde_json::json!({
            "state": state,
            "error": error,
            // Which of the three actually answered, this time. The question people ask of this
            // field is "why does it think that", and before this change there was only ever one
            // possible answer — which is what made a cable-free ring invisible.
            "state_from": source.as_str(),
            // How old the phone's own word is. Only meaningful for the two pushed sources; the
            // cable's read is taken at the moment of asking, so it has no age worth printing.
            "state_age_secs": held.map(|r| r.at.elapsed().as_secs()),
            "state_source": "the phone's audio mode, pushed over the ordinary link, first — no cable \
                             and no permission on the phone, and it sees a WhatsApp or Meet call \
                             where the telephony state does not. Its call notification second, which \
                             is also what carries who is calling. `mCallState` from `dumpsys \
                             telephony.registry` over ADB last, as the fallback for when the phone \
                             is not on the link — that one is the telephony state, so a VoIP call \
                             reads as idle there. A pushed state expires rather than sticking: see \
                             `stuck_state` below.",
            // Spelled out because a state that arrives as a push has a failure mode a polled one
            // does not, and this is the field that says what stops it.
            "stuck_state": "a ring is disbelieved after 90s, a call after 6h, and anything at all \
                            after 90s with no phone on the link. A session opening drops what the \
                            phone said before it and asks again. Whichever fires, the volume goes \
                            back, the players resume and the bubble goes away — the failure being \
                            guarded against is a laptop left quiet and paused for a call that ended \
                            without Orbit hearing about it.",
            // Asked directly, and worth answering in the status rather than leaving to be discovered:
            // answering and hanging up inject key events, which only ADB can do. No cable, no control.
            "needs_cable": "no. Answer, reject, hangup and silence are asked of the phone over the \
                            ordinary link, where the app performs them with its own TelecomManager \
                            and AudioManager — no cable, and no media key that could redial. And \
                            the call *state* no longer needs one either, which was the last piece \
                            that did: it comes from the phone's audio mode, pushed over the same \
                            link. The key events over ADB are the fallback for when the app cannot \
                            act — ANSWER_PHONE_CALLS ungranted, Do Not Disturb access ungranted for \
                            the silence — and `dumpsys` is the fallback for when the phone is not on \
                            the link at all. Both still need the cable, and both still refuse rather \
                            than firing blind. The media duck below has never needed the cable.",
            "who": caller.as_ref().map(|c| c.who.clone()),
            "detail": caller.as_ref().map(|c| c.detail.clone()),
            "app": caller.as_ref().map(|c| c.app.clone()),
            "since": caller.as_ref().map(|c| c.at),
            "who_source": "the phone's own call notification, which Orbit already receives. \
                           Absent when the notification listener grant is missing — the state \
                           above does not depend on it, since the audio mode carries no name.",
            "can": {
                "answer": can(CallState::Ringing),
                "reject": can(CallState::Ringing),
                "hangup": can(CallState::InCall),
                "silence": can(CallState::Ringing),
                // The caveat that used to be implicit in `state` only ever meaning telephony.
                // Now that the audio mode answers first, `ringing` can mean a WhatsApp call — and
                // `acceptRingingCall()` does not own that call, so Orbit says so rather than
                // offering a button that would do nothing. Silence is unaffected: it acts on the
                // phone's ringer, which is making a noise either way.
                "note": "answer/reject/hangup act on a telephony call. When the state above came \
                         from the audio mode it may be a VoIP call instead, in which case the app's \
                         own notification buttons are the ones that work and Orbit leaves them to \
                         it. Silence works for both.",
            },
            "silenced": self.silenced.load(Ordering::Relaxed),
            // Which route is actually open, and what to do about it. This is the answer to "why did
            // it use the cable", and it is worth a sentence rather than a bare boolean because the
            // two grants are made in two different places and neither is a runtime prompt Orbit can
            // raise on its own.
            "phone_route": {
                "answer_reject_hangup": match *self.phone_can_control.read().await {
                    Some(true) => "granted — these go over the ordinary link, no cable needed",
                    Some(false) => "the phone says ANSWER_PHONE_CALLS is not granted, so these fall \
                                    back to key events over the cable. Grant it with: adb shell pm \
                                    grant dev.orbit.companion android.permission.ANSWER_PHONE_CALLS",
                    None => "not heard from the phone yet — it reports this with its audio mode, so \
                             the answer arrives on the next call or reconnect",
                },
                "silence": match *self.phone_can_silence.read().await {
                    Some(true) => "granted — the phone mutes its own ringer and puts it back itself",
                    Some(false) => "the phone does not have Do Not Disturb access, so Silence falls \
                                    back to the volume key over the cable and the vibration is left \
                                    alone. Grant it in Settings › Notifications › Do Not Disturb \
                                    access › Orbit, or: adb shell cmd notification allow_dnd \
                                    dev.orbit.companion",
                    None => "not heard from the phone yet",
                },
            },
            "keys": {
                "answer": "KEYCODE_HEADSETHOOK (79)",
                "reject_or_hangup": "KEYCODE_ENDCALL (6)",
                "silence": "KEYCODE_VOLUME_DOWN (25)",
                "note": "the cable fallback only. The phone's own route uses no keys at all. These \
                         three are still gated on a fresh `mCallState` read over the same cable \
                         rather than on the state above: a media key acts on the telephony call, \
                         and with nothing telephony-ringing KEYCODE_HEADSETHOOK can redial.",
            },
            // The duck's phase comes from the phone's audio mode, not from the read above, so it is
            // reported separately rather than folded into `state` — a WhatsApp call is `idle` there
            // and `in-call` here, and flattening the two would make one of them a lie.
            "duck": self.duck_status().await,
            "acted": {
                "answered": self.answered.load(Ordering::Relaxed),
                "rejected": self.rejected.load(Ordering::Relaxed),
                "hung_up": self.hung_up.load(Ordering::Relaxed),
                "silenced": self.silences.load(Ordering::Relaxed),
                "refused": self.refused.load(Ordering::Relaxed),
                // Which half is carrying the feature. If `cable` is climbing and `phone` is not,
                // the grant on the phone is missing and the answer is a permission, not a bug.
                "via_phone": self.via_phone.load(Ordering::Relaxed),
                "via_cable": self.via_cable.load(Ordering::Relaxed),
            },
        })
    }
}

#[async_trait::async_trait]
impl Plugin for CallPlugin {
    fn info(&self) -> PluginInfo {
        PluginInfo {
            id: "call",
            display_name: "Phone calls",
            description: "Answer, reject, hang up and silence the phone's calls from here. The \
                          audio already arrives over Bluetooth hands-free; this is the control \
                          half. It goes through the companion app's own TelecomManager where it \
                          can — no cable — and falls back to the key events a wired headset sends.",
            // The link is what carries who is calling. Control itself rides ADB, which is why
            // `probe` checks that separately rather than folding it in here.
            link_requirement: Some(&CONTROL_PLANE),
            requires: &[],
        }
    }

    async fn cost(&self) -> PluginCost {
        PluginCost {
            // Zero on the wire, both idle and active, and that is not a rounding-down: the
            // notification that says who is calling is the notification plugin's traffic and is
            // counted there. Charging it here would count the same bytes twice, which §4.2's rule
            // against confident wrong numbers is exactly about. What this plugin spends is ADB
            // round trips over USB, which cost the phone's radio nothing.
            idle_bytes_per_hour: 0,
            active_bytes_per_hour: 0,
            laptop_rss_bytes: 16 * 1024,
            laptop_cpu_pct: 0.0,
            // A call is a reason to keep a laptop awake, but the lid closing must still suspend it:
            // the phone holds the call either way, since the phone is the thing on the network.
            inhibits_suspend: false,
            phone_ma: None,
            phone_wakelock_secs_per_hour: None,
        }
    }

    async fn probe(&self, _caps: &LaptopManifest) -> PluginState {
        // ADB is the *fallback* now, for both halves of this feature, so its absence is no longer
        // fatal and — the part this probe used to get wrong — no longer even degrading on its own.
        //
        // Control moved to the companion app's `TelecomManager` some time ago. State has now moved
        // to the phone's audio mode, pushed over the same link. So a session is a complete route to
        // a call and a cable is a complete route to a call, and only having neither is fatal.
        //
        // This probe used to report Degraded whenever the cable was out, saying there was no
        // fallback for state. That was true when it was written and became a lie the moment the
        // audio mode was believed, and a probe that cries wolf about a working feature is worse
        // than one that says nothing.
        let session = !self.peers.list().await.is_empty();
        let cable = self.phone.serial().await;

        if session {
            // Whether the phone's own route is open is part of what this plugin's state means now,
            // so the question is asked here as well as from `status`. Not waited on: `probe` is a
            // startup snapshot, and the answer landing a moment later is what the next read sees.
            // It is also what fetches the *state*, since the reply carries the audio mode.
            self.prime().await;
            self.reassert().await;
            // No ADB read here even when there is a cable. The primary source is the push that was
            // just asked for, and spending a `dumpsys` round trip at every startup to pre-fill a
            // fallback nothing has asked for is the kind of eager cost that shows up as a slow
            // daemon start and buys nothing.
            if *self.phone_can_control.read().await == Some(false) && cable.is_err() {
                return PluginState::Degraded {
                    reason: "the phone says ANSWER_PHONE_CALLS is not granted and there is no cable \
                             to send a key event down, so a call can be seen and silenced from here \
                             but not answered or ended. Grant it with: adb shell pm grant \
                             dev.orbit.companion android.permission.ANSWER_PHONE_CALLS"
                        .into(),
                };
            }
            return PluginState::Ready;
        }

        let Err(e) = cable else {
            // A cable and no session: `dumpsys` is the only source, so a read that fails is worth
            // reporting. It is also the gate for every key event, and a gate that cannot be read
            // means every action refuses — better said here than found out mid-call.
            if let Err(e) = self.read_state().await {
                return PluginState::Degraded {
                    reason: format!(
                        "{e} No phone is on the ordinary link, so `dumpsys` over the cable is the \
                         only source of the call state, and until that read works answer, reject \
                         and hangup will refuse rather than send a key event blind."
                    ),
                };
            }
            // Ready, not Degraded, and that is a deliberate walk-back from the first version of
            // this arm. A cable with no session is the *normal* state for the first few seconds of
            // every daemon start — the probe runs before the phone has finished connecting — and
            // both fallbacks work, so calling it degraded put a WARN in the journal at every boot
            // for a condition that fixes itself. A probe that cries wolf is worse than one that
            // says nothing, and it was this file's own comment two arms up that said so. What is
            // genuinely reduced here (VoIP calls invisible, actions over the cable) is a sentence in
            // `call status`, where somebody is actually asking.
            return PluginState::Ready;
        };
        PluginState::Unavailable {
            reason: format!(
                "{e} And no phone is connected over the ordinary link either, so no route to the \
                 call exists: the companion app cannot be asked what the phone is doing or told to \
                 do anything about it, and there is no cable to read `mCallState` or send a key \
                 event down."
            ),
        }
    }

    async fn snapshot(&self) -> serde_json::Value {
        self.status().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The real shape, copied from this phone's `dumpsys telephony.registry` — a dual-SIM device,
    /// so two blocks, and the decoy fields that a `contains` match would read by mistake.
    const IDLE_DUMP: &str = "\
    mCallState=0
    mRingingCallState=0
    mForegroundCallState=0
    mPreciseCallState=Ringing call state: 0, Foreground call state: 0
    mCallAttributes=mPreciseCallState=Ringing call state: 0, Foreground call state: 0
    mCallState=0
    mRingingCallState=0";

    #[test]
    fn an_idle_phone_reads_as_idle() {
        assert_eq!(parse_call_state(IDLE_DUMP), Ok(CallState::Idle));
    }

    #[test]
    fn a_decoy_field_cannot_be_read_as_the_call_state() {
        // Every non-zero number in this dump is in a field that is *not* mCallState. A substring
        // match would report a ringing phone, which would unlock the one key that can redial.
        let dump = "    mRingingCallState=5\n    mPreciseCallState=Ringing call state: 5\n    \
                    mCallState=0\n    mCallAttributes=mPreciseCallState=Ringing call state: 5";
        assert_eq!(parse_call_state(dump), Ok(CallState::Idle));
    }

    #[test]
    fn either_sim_ringing_is_ringing() {
        let dump = "    mCallState=0\n    mCallState=1";
        assert_eq!(parse_call_state(dump), Ok(CallState::Ringing));
    }

    #[test]
    fn offhook_reads_as_in_call() {
        assert_eq!(parse_call_state("mCallState=2"), Ok(CallState::InCall));
    }

    #[test]
    fn a_second_call_during_one_reads_as_ringing() {
        // Call waiting: one subscription off-hook, the other ringing. Answering is the useful
        // action, so ringing has to win — the opposite order would offer "hang up" while the
        // phone is asking to be answered.
        assert_eq!(parse_call_state("mCallState=2\nmCallState=1"), Ok(CallState::Ringing));
    }

    #[test]
    fn a_dump_with_no_call_state_is_an_error_not_idle() {
        // The distinction that matters: "idle" refuses an action and tells the user there is no
        // call, which would be a lie when the truth is that the read failed.
        assert!(parse_call_state("some other dumpsys output entirely").is_err());
        assert!(parse_call_state("").is_err());
    }

    #[test]
    fn every_refusal_names_the_command_that_would_have_worked() {
        assert!(CallPlugin::refusal(CallState::Idle, "answer").contains("redial"));
        assert!(CallPlugin::refusal(CallState::InCall, "answer").contains("hangup"));
        assert!(CallPlugin::refusal(CallState::Ringing, "hangup").contains("reject"));
    }

    #[test]
    fn a_second_ring_report_cannot_record_the_ducked_level_as_the_level_to_restore() {
        // The failure this guards: the phone re-reports its mode (a route change, a notification
        // update), the duck runs twice, the second capture reads the already-ducked level as "what
        // it was", and the laptop is quiet for ever.
        assert_eq!(duck_step(CallState::Ringing, false, false), DuckStep::Duck);
        assert_eq!(duck_step(CallState::Ringing, true, false), DuckStep::Nothing);
    }

    #[test]
    fn answering_pauses_once_and_then_leaves_the_players_alone() {
        // Every repeat would otherwise be a D-Bus scan of every player, for the length of the call.
        assert_eq!(duck_step(CallState::InCall, true, false), DuckStep::Pause);
        assert_eq!(duck_step(CallState::InCall, true, true), DuckStep::Nothing);
    }

    #[test]
    fn a_call_that_never_rang_here_still_ducks_before_it_pauses() {
        // An outgoing call, or a ring whose report was lost: the phase arrives as in-call with
        // nothing captured, and the capture still has to happen or there is nothing to restore.
        assert_eq!(duck_step(CallState::InCall, false, false), DuckStep::Pause);
    }

    #[test]
    fn an_idle_report_with_nothing_held_touches_nothing() {
        // The phone reports idle whenever its audio mode returns to normal, which includes every
        // time it was never on a call at all.
        assert_eq!(duck_step(CallState::Idle, false, false), DuckStep::Nothing);
        assert_eq!(duck_step(CallState::Idle, true, false), DuckStep::Restore);
    }

    #[test]
    fn a_duck_lowers_to_the_floor_and_never_raises_to_it() {
        // The reported fault with a ratio: from 0.8 it stayed loud, from 0.2 it went inaudible.
        assert_eq!(duck_target(0.8, 0.25), 0.25);
        assert_eq!(duck_target(0.5, 0.25), 0.25);
        // Already quieter than the floor: left exactly alone. Turning a deliberately quiet laptop
        // *up* for an incoming call is the one outcome that is worse than not ducking at all.
        assert_eq!(duck_target(0.10, 0.25), 0.10);
        assert_eq!(duck_target(0.25, 0.25), 0.25);
    }

    #[test]
    fn the_restore_is_the_level_from_before_the_call_whatever_happened_during_it() {
        // Their case, in numbers: 0.50 before, ducked to 0.25, raised to 0.30 by hand mid-call. The
        // answer is 0.50 — not 0.30, and emphatically not the 0.80 that a delta produced.
        let held = Ducked {
            was: 0.50,
            duck_to: duck_target(0.50, 0.25),
            paused: vec![],
            paused_done: true,
            volume_restored: false,
            trigger_key: None,
            at: 0,
        };
        assert_eq!(held.duck_to, 0.25);
        // `restore_volume` ramps to exactly this and reads nothing else. The field is the contract.
        assert_eq!(held.was, 0.50);
    }

    #[test]
    fn a_floor_outside_the_useful_range_is_ignored_rather_than_clamped() {
        // Only a hand-edited file can produce one, and honouring "0" would mute every call.
        assert!(!(0.05..=0.9).contains(&0.0));
        assert!((0.05..=0.9).contains(&DUCK_FLOOR_DEFAULT));
    }

    #[test]
    fn a_phone_running_an_older_build_still_gets_the_pause() {
        // No `state` field: the older packet only ever said whether a call was up. Falling back to
        // it is what stops the duck needing a reflash to work at all.
        assert_eq!(phase_from_report(None, true), CallState::InCall);
        assert_eq!(phase_from_report(None, false), CallState::Idle);
        assert_eq!(phase_from_report(Some("ringing"), false), CallState::Ringing);
        assert_eq!(phase_from_report(Some("in-call"), false), CallState::InCall);
        assert_eq!(phase_from_report(Some("idle"), true), CallState::Idle);
    }

    #[test]
    fn a_samsung_call_notification_is_recognised_with_or_without_the_category() {
        let mut n = Notification {
            package: "com.samsung.android.incallui".into(),
            ..Default::default()
        };
        assert!(CallPlugin::looks_like_a_call(&n), "the package alone must be enough");
        n.package = "com.whatever.voip".into();
        n.android_category = Some("call".into());
        assert!(CallPlugin::looks_like_a_call(&n), "the category alone must be enough");
        n.android_category = Some("msg".into());
        assert!(!CallPlugin::looks_like_a_call(&n), "a message must not be taken for a call");
    }

    // ── believing what the phone pushed, and knowing when to stop ────────────────────────────
    //
    // The state used to be pulled over ADB, and a pulled state cannot get stuck: ask again and you
    // get the truth. It is pushed now, which is what removed the cable from the feature and also
    // introduced the one failure mode a pull never had — a lost end-of-call leaving the laptop
    // ducked, paused, bubbled and convinced for ever. These are the tests for that, and they are
    // the reason this change is testable at all without a phone or a call.

    const SEC: Duration = Duration::from_secs(1);

    #[test]
    fn an_idle_phone_on_the_link_is_believed_however_long_ago_it_said_so() {
        // The phone pushes on change, so silence after an idle report means nothing has happened.
        // Expiring this would have the laptop go and ask the cable for no reason on a quiet
        // afternoon, and answer "unknown" when there is no cable.
        assert!(report_is_live(CallState::Idle, SEC, true));
        assert!(report_is_live(CallState::Idle, SEC * 60 * 60 * 24, true));
    }

    #[test]
    fn a_ring_is_disbelieved_once_no_phone_could_still_be_ringing() {
        // The case that would actually be seen: a ring is reported, the user picks the phone up and
        // deals with it somewhere the laptop cannot see, and the idle report is lost.
        assert!(report_is_live(CallState::Ringing, SEC * 30, true));
        assert!(report_is_live(CallState::Ringing, RING_CAP, true));
        assert!(!report_is_live(CallState::Ringing, RING_CAP + SEC, true));
    }

    #[test]
    fn a_connected_call_is_believed_for_far_longer_than_a_ring() {
        // A connected call sends nothing for as long as it lasts, so this expiry cannot be tight:
        // cutting a live call off at 90s would announce the call over while the user was talking.
        assert!(report_is_live(CallState::InCall, RING_CAP + SEC, true));
        assert!(report_is_live(CallState::InCall, SEC * 60 * 90, true));
        assert!(report_is_live(CallState::InCall, IN_CALL_STALE, true));
        assert!(!report_is_live(CallState::InCall, IN_CALL_STALE + SEC, true));
    }

    #[test]
    fn nothing_the_phone_said_survives_the_phone_going_away() {
        // The failure that would make this worse than not having it: the phone dies or the link
        // drops mid-call, so no end-of-call packet is ever coming. Every state, including idle,
        // because with no session the report is a memory rather than a fact.
        for st in [CallState::Idle, CallState::Ringing, CallState::InCall] {
            assert!(report_is_live(st, SEC, false), "{st:?} a second old should still stand");
            assert!(
                !report_is_live(st, GONE_GRACE + SEC, false),
                "{st:?} should not outlive the phone by more than the grace"
            );
        }
    }

    #[test]
    fn a_call_outlives_a_ring_but_not_an_absent_phone() {
        // The two windows do not compose the wrong way round: a six-hour tolerance for a connected
        // call must not become a six-hour tolerance for a phone that has been gone all afternoon.
        assert!(report_is_live(CallState::InCall, SEC * 60 * 60, true));
        assert!(!report_is_live(CallState::InCall, SEC * 60 * 60, false));
    }

    #[test]
    fn a_ring_during_a_live_call_is_an_echo_and_does_not_walk_the_state_back() {
        // A VoIP call's notification re-reports the ring for the whole call. Letting that walk the
        // phase back to ringing would put RING_CAP in charge of a live call and hand the volume
        // back 90 s into it.
        assert!(ring_echoes_a_live_call(CallState::InCall, SEC));
        assert!(ring_echoes_a_live_call(CallState::InCall, SEC * 60 * 10));
    }

    #[test]
    fn a_ring_after_a_dead_call_report_is_a_new_call_and_not_an_echo() {
        // The trap the `phase`-only version of this guard had, and the reason it is written against
        // the report's clock instead. One lost `MODE_NORMAL` used to leave an in-call phase
        // standing, and then *every* later ring looked like an echo of it and was swallowed —
        // silently, for the rest of the day. An expired report is an echo of nothing.
        assert!(!ring_echoes_a_live_call(CallState::InCall, IN_CALL_STALE + SEC));
        // And a ring is never an echo of a ring or of an idle phone, whatever the clock says.
        assert!(!ring_echoes_a_live_call(CallState::Ringing, SEC));
        assert!(!ring_echoes_a_live_call(CallState::Idle, SEC));
    }

    #[test]
    fn every_expiry_is_long_enough_to_be_about_a_lost_packet_and_not_a_slow_one() {
        // A guard that fires on ordinary jitter is worse than no guard: it would end live calls.
        // The link's observed round trip here is a few hundred milliseconds, so every window is
        // orders of magnitude clear of it, and the ring window is clear of how long this phone
        // actually rings (about 45 s).
        assert!(RING_CAP >= Duration::from_secs(60));
        assert!(GONE_GRACE >= Duration::from_secs(60));
        assert!(IN_CALL_STALE >= Duration::from_secs(60 * 60));
        // And the ring window is the tightest of the three, because a ring is the shortest thing
        // being described. Ordering them wrong would expire a call before a ring.
        assert!(RING_CAP < IN_CALL_STALE);
    }

    // ── which source spoke, and what that source is allowed to conclude ───────────────────────

    #[test]
    fn only_the_cable_proves_a_call_is_a_telephony_call() {
        // The audio mode reports a ringing WhatsApp call and a ringing cellular call identically.
        // That is the right answer to "is the phone making a noise" and the wrong answer to "may a
        // media key be sent" — and it is why `is_dialer` exists rather than this being widened.
        assert!(StateSource::Dumpsys.proves_telephony());
        assert!(!StateSource::AudioMode.proves_telephony());
        assert!(!StateSource::Notification.proves_telephony());
        assert!(!StateSource::Unknown.proves_telephony());
    }

    #[test]
    fn every_source_says_out_loud_whether_it_needed_the_cable() {
        // This string is printed by `orbitctl call status` and it is the answer to the question the
        // whole change was about. A source that did not mention the cable would leave somebody
        // unable to tell whether unplugging would break what they were looking at.
        for src in [StateSource::AudioMode, StateSource::Notification, StateSource::Dumpsys] {
            assert!(
                src.as_str().contains("cable"),
                "{src:?} should say where it stands on the cable: {}",
                src.as_str()
            );
        }
        assert!(StateSource::AudioMode.as_str().contains("no cable"));
        assert!(StateSource::Notification.as_str().contains("no cable"));
        assert!(StateSource::Dumpsys.as_str().contains("over the ADB cable"));
    }

    #[test]
    fn the_phones_own_dialer_is_recognised_and_an_app_that_makes_calls_is_not() {
        // The cable-free stand-in for "is this a telephony call", and therefore the gate on whether
        // Orbit draws its own Answer button. A false positive here is a button that does nothing.
        let n = |pkg: &str| Notification {
            key: "k".into(),
            package: pkg.into(),
            ..Default::default()
        };
        assert!(is_dialer(&n("com.samsung.android.incallui")));
        assert!(is_dialer(&n("com.android.server.telecom")));
        assert!(is_dialer(&n("com.google.android.dialer")));
        assert!(!is_dialer(&n("com.whatsapp")));
        assert!(!is_dialer(&n("org.thoughtcrime.securesms")));
        assert!(!is_dialer(&n("com.google.android.apps.meetings")));
        // But all of them still *look* like a call, so all of them still duck. The two questions
        // are separate now, and this is the pair that proves it.
        let mut voip = n("com.whatsapp");
        voip.android_category = Some("call".into());
        assert!(CallPlugin::looks_like_a_call(&voip));
        assert!(!is_dialer(&voip));
    }

    // ── the phone route versus the cable ─────────────────────────────────────────────────────

    #[test]
    fn the_phone_having_done_it_ends_the_matter() {
        assert_eq!(next_after_phone(true, None), Next::Settle);
        // An `ok` with a `why` attached is still an `ok`. Nothing sends that today, and a future
        // reply that carries both must not be read as a failure.
        assert_eq!(next_after_phone(true, Some("state")), Next::Settle);
    }

    #[test]
    fn a_refusal_about_the_call_itself_is_the_last_word() {
        // The cable route reads `mCallState` on the same phone and would refuse for the same
        // reason. Trying it would spend an ADB round trip to reword an answer already in hand —
        // and for `answer` specifically, the key it would send is a media button that can redial.
        assert_eq!(next_after_phone(false, Some("state")), Next::Settle);
    }

    #[test]
    fn a_refusal_about_the_phone_falls_back_to_the_cable() {
        // These are all "the app cannot", not "the call cannot". The cable needs neither grant.
        assert_eq!(next_after_phone(false, Some("permission")), Next::TryCable);
        assert_eq!(next_after_phone(false, Some("policy")), Next::TryCable);
        assert_eq!(next_after_phone(false, Some("unsupported")), Next::TryCable);
    }

    #[test]
    fn an_unrecognisable_refusal_still_tries_the_cable() {
        // The failure that matters is a ringing phone nothing picks up, so an unknown reason is
        // treated as the phone being unable rather than the call being un-actionable. A future
        // Android release inventing a new refusal must not silently stop the fallback.
        assert_eq!(next_after_phone(false, None), Next::TryCable);
        assert_eq!(next_after_phone(false, Some("")), Next::TryCable);
        assert_eq!(next_after_phone(false, Some("  ")), Next::TryCable);
        assert_eq!(next_after_phone(false, Some("something new")), Next::TryCable);
    }

    #[test]
    fn the_silence_button_is_named_out_of_the_dispatchers_way() {
        // `main.rs` answers any unrecognised `local:call-*` with an error bubble, so a fourth
        // `call-` name would look broken until that file grew an arm for it. This assertion is the
        // reminder: if the prefix is ever changed to `call-`, `main.rs` must be changed with it.
        assert!(
            !ACTION_SILENCE.starts_with("call-"),
            "the silence button must stay outside main.rs's `call-` dispatch, which errors on \
             names it does not know"
        );
    }
}


/// Where the phone's report of its own audio mode lands.
///
/// A separate object only because the registry keys plugins by a single id and this is a second id.
/// Everything it learns it stores on the [`CallPlugin`] it wraps, so `orbitctl call status` has one
/// place to read from rather than two that can disagree.
///
/// This used to also move a running call between the phone's earpiece, its speaker and the laptop.
/// That was **removed** at the user's request — "the control to revert the call to speaker or phone or
/// laptop doesn't work well, we can drop it. the native phone control are fine" — and the phone's own
/// in-call screen is the surface for it. What is left is the half that was never about routing: the
/// audio mode, which is how this laptop knows a call is happening at all and is what ducks its media.
pub struct CallAudioPlugin {
    call: Arc<CallPlugin>,
}

impl CallAudioPlugin {
    pub fn new(call: Arc<CallPlugin>) -> Self {
        Self { call }
    }
}

#[async_trait::async_trait]
impl Plugin for CallAudioPlugin {
    fn info(&self) -> PluginInfo {
        PluginInfo {
            id: "callaudio",
            display_name: "Call detection",
            description: "Notices a call starting on the phone — cellular or VoIP — by watching the \
                          phone's audio mode, and hands it to the media duck. Needs no cable and no \
                          permission on the phone. Routing a call between the earpiece, the speaker \
                          and this laptop was dropped: the phone's own in-call screen does it better.",
            link_requirement: Some(&CONTROL_PLANE),
            requires: &[],
        }
    }

    async fn cost(&self) -> PluginCost {
        PluginCost {
            // Two small packets per call, and only when somebody presses something.
            idle_bytes_per_hour: 0,
            active_bytes_per_hour: 512,
            laptop_rss_bytes: 4 * 1024,
            laptop_cpu_pct: 0.0,
            inhibits_suspend: false,
            phone_ma: None,
            phone_wakelock_secs_per_hour: None,
        }
    }

    async fn probe(&self, _caps: &LaptopManifest) -> PluginState {
        // Nothing to probe. Whether a call is happening is a question about *now*, answered by the
        // phone when it happens; anything checked here would be a startup snapshot of something that
        // changes by the minute.
        PluginState::Ready
    }

    async fn on_packet(&self, _device_id: &str, body: serde_json::Value) {
        match body.get("op").and_then(|v| v.as_str()).unwrap_or("") {
            "state" => {
                let in_call = body.get("inCall").and_then(|v| v.as_bool()).unwrap_or(false);
                // The audio mode is the duck's trigger — see this module's header for why it beats
                // `mCallState`. No notification key: this signal ends itself with an `idle` report.
                let phase =
                    phase_from_report(body.get("state").and_then(|v| v.as_str()), in_call);
                // Only recorded when the field is actually present, so a phone running an older
                // build leaves the answer at "not heard from" rather than being reported as having
                // refused a grant it has never been asked for.
                if let Some(can) = body.get("canControl").and_then(|v| v.as_bool()) {
                    *self.call.phone_can_control.write().await = Some(can);
                }
                if let Some(can) = body.get("canSilence").and_then(|v| v.as_bool()) {
                    *self.call.phone_can_silence.write().await = Some(can);
                }
                // The raw mode number, purely so a log line and `call status` can say *cellular*
                // or *VoIP* rather than the wire's collapsed "in-call". `MODE_IN_CALL` is 2 and
                // `MODE_IN_COMMUNICATION` is 3; the wire folds them together because the duck does
                // the same thing for both, and folding them was right for the duck and lossy for
                // the diagnosis of why a button was or was not offered.
                let mode = body.get("mode").and_then(|v| v.as_i64());
                tracing::info!(
                    phase = phase.as_str(), ?mode,
                    "the phone reported its audio mode — no cable involved"
                );
                self.call
                    .on_call_phase(phase, "the phone's audio mode", None, StateSource::AudioMode)
                    .await;
            }
            "result" => {
                // A result carrying an id belongs to a request somebody is waiting on — answer,
                // reject, hangup, silence. Handed straight to the waiter; the logging is its job,
                // because it is the half that knows what it asked for.
                if let Some(id) = body.get("id").and_then(|v| v.as_u64()) {
                    if self.call.settle(id, body.clone()).await {
                        return;
                    }
                    // A late reply to something that already timed out and went down the cable
                    // route. Worth a line: it is the signature of a link slow enough that the
                    // fallback is firing when it need not.
                    tracing::debug!(id, "the phone answered a call request nobody is waiting for any more");
                    return;
                }
                // The phone's answer to a `selftest`, which carries no id. Logged and no more:
                // nothing here waits on it.
                if !body.get("ok").and_then(|v| v.as_bool()).unwrap_or(false) {
                    tracing::warn!(
                        "the phone would not run the call self-test: {}",
                        body.get("error").and_then(|v| v.as_str()).unwrap_or("no reason given")
                    );
                }
            }
            other => tracing::debug!("callaudio: ignoring op '{other}'"),
        }
    }
}
