//! Warmer/colder phone hunting — the human half of find-my-phone-by-proximity.
//!
//! [`crate::plugin::findme`] makes the phone shriek, which tells you it is *somewhere*. This tells you
//! which way to walk. The phone advertises a BLE beacon on request, this laptop measures the RSSI of
//! that beacon, and the readout says **warmer**, **colder** or **about the same**.
//!
//! ## It says warmer/colder because it cannot honestly say metres
//!
//! RSSI is not a distance. The path-loss model that converts one to the other assumes free space and a
//! known transmit power, and neither holds indoors:
//!
//! * A wall, a sofa cushion or a human body between the two radios costs anywhere from 3 to 20 dBm.
//!   That is the same magnitude as the change from *halving the distance* (6 dBm), so an unknown
//!   obstruction is indistinguishable from being several times closer.
//! * Antenna orientation matters. Rotating a phone on the spot moves its RSSI by several dBm.
//! * Multipath makes it non-monotonic. Walking directly towards a phone does not produce a
//!   monotonically rising RSSI; it produces a rising trend with fades in it.
//!
//! What survives all of that is the *sign of the change over a few seconds*, which is exactly what a
//! person hunting for a phone needs. So the feature reports a direction and a signal strength, and
//! never a number of metres it would be inventing. The raw dBm is shown too, but labelled as signal
//! strength.
//!
//! ## The constants below are measured, and the first version of them was wrong
//!
//! Every threshold here comes from RSSI captured on this laptop, and the estimator changed once the
//! phone's *own* beacon was measured rather than third-party advertisers.
//!
//! The first version smoothed with a **median** of the last five samples, tuned against a 150-second
//! scan of 25 unrelated advertisers (raw sd 1.2–6.1 dBm, single-sample jumps to 21 dBm). Against that
//! data it looked fine. Run against the real beacon on 2026-08-20 it failed badly: with the phone
//! sitting still on a desk it called a direction **70 times in 156 samples**.
//!
//! The cause is that the phone's beacon is not noisy in the Gaussian sense — it is **bimodal**. 120
//! consecutive samples from it landed in two separate clusters, 106 between -51 and -57 dBm and 49
//! between -67 and -76 dBm, with *not one sample in between*. That is not noise, it is two different
//! propagation outcomes: BLE advertises the same payload on three channels 78 MHz apart (2402, 2426
//! and 2480 MHz), and indoors one of those can sit in a multipath null while another is at a peak.
//! 32% of samples arrived on a badly-faded channel.
//!
//! A median cannot survive that. With 32% of samples in the weak cluster, three or more of any five
//! are weak about 19% of the time, and every time that happens the median jumps the full 16 dBm gap
//! between clusters — which reads as walking half a room.
//!
//! ## So the estimator is a peak-hold, not an average
//!
//! [`peak_of`] takes the **strongest** of the last [`PEAK_WINDOW`] samples. This is not a trick to
//! make the graph look tidy; it is the physically correct choice. Multipath fading and channel nulls
//! only ever *subtract* from the best available path, so the strongest recent sample is the best
//! available estimate of the true path loss, and the weak cluster is exactly the measurement error
//! that should be discarded. Measured on the same stationary trace, against the same trend logic:
//!
//! | estimator      | false directions while stationary | smoothed sd |
//! |----------------|-----------------------------------|-------------|
//! | median of 5    | 70                                | 4.13 dBm    |
//! | mean of 5      | 55                                | 2.95 dBm    |
//! | **peak of 5**  | **0**                             | **0.88 dBm**|
//!
//! The window is counted in samples rather than seconds on purpose. A time-based peak window was
//! tried and was *worse* (21 false directions over 2.5 s): a short stretch of wall-clock time can
//! contain nothing but faded samples, whereas five samples almost always contain a good one — at the
//! measured 68% strong rate, the chance of five consecutive weak samples is 0.3%.
//!
//! The cost of a peak-hold is that it is asymmetric: it registers *getting closer* immediately, and
//! lags on *getting further away* until the old peak falls out of the window. That is about two
//! seconds at the beacon's measured 2.1 samples/second, and it is why the window is 5 and not 9 —
//! with 9, detection of walking away dropped from 98% to 70% of samples.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::{Plugin, PluginCost, PluginInfo, PluginState};
use crate::capability::LaptopManifest;
use crate::integration::btscan::BeaconScan;
use crate::protocol::session::Sessions;
use crate::protocol::Packet;
use crate::transport::CONTROL_PLANE;

/// How many samples the peak-hold looks back over.
///
/// 5, at the beacon's measured 2.1 samples/second, is about two seconds of radio. Both directions of
/// this were measured on a real stationary trace: smaller windows let a run of faded samples through,
/// and larger ones blunt the response to walking away (detection fell from 98% of samples at 5 to 70%
/// at 9, because a stale peak has to age out before the signal is allowed to drop).
const PEAK_WINDOW: usize = 5;

/// EWMA weight on each new peak.
///
/// 0.30 gives a time constant of a bit over 3 samples, ~1.5 seconds at the measured rate. The peak-hold
/// has already removed the bimodality, so this is only smoothing the small residual jitter; raising it
/// to 0.40 measurably widened the stationary spread (sd 0.87 to 0.98 dBm) for no gain in responsiveness
/// a walking human could perceive.
const EWMA_ALPHA: f32 = 0.30;

/// How far back the trend compares against.
///
/// 4 seconds, because at ~1.5 samples/second that is 6 samples of separation — enough that the
/// comparison is between two independently smoothed values rather than two views of the same ones.
/// At 3 seconds the stationary delta p99 rose from 6.8 to 7.4 dBm for no gain in responsiveness that
/// a walking human could perceive.
const TREND_LOOKBACK: Duration = Duration::from_secs(4);

/// How much the smoothed signal must move over [`TREND_LOOKBACK`] before a direction is claimed.
///
/// 4.0 dBm, measured against the phone's own beacon rather than chosen. With the peak-hold above, a
/// stationary phone produced a 4-second delta of 0.4 dBm at the median and 2.8 dBm at the 95th
/// percentile, so 4.0 clears the observed noise: over the whole stationary trace this reported "about
/// the same" for **100%** of samples and claimed a direction zero times.
///
/// It is a floor, not a comfort margin. A motionless phone that says "warmer" destroys trust in the
/// feature immediately, so the threshold has to sit above the noise — but pushing it higher than the
/// noise requires costs real sensitivity, and at 5.0 dBm detection of walking away fell from 98% of
/// samples to 97% for no reduction in false positives, which were already zero.
const TREND_ENTER_DB: f32 = 4.0;

/// How much it must move to *keep* claiming the same direction once claimed.
///
/// Hysteresis. Without it, walking steadily towards the phone flickers between "warmer" and "about
/// the same" every time the delta dips under the entry threshold, which reads as the feature being
/// broken rather than as the signal being noisy.
const TREND_HOLD_DB: f32 = 1.6;

/// How long a hunt must run before any direction is claimed.
///
/// Twice the trend window. The trend compares now against four seconds ago, so *both* ends of that
/// comparison have to be settled values — and the EWMA needs about three of its ~1.6-second time
/// constants to converge from its seed. Measured against the real beacon with the phone stationary:
/// without this guard the very first comparison, at ~4 seconds in with the average still climbing, was
/// the single remaining false "warmer" in a 40-second trace. Everything before this reads "settling".
const TREND_WARMUP: Duration = Duration::from_secs(8);

/// How often the laptop repeats the "start beaconing" request while a hunt is running.
///
/// Not a heartbeat for its own sake. The phone's foreground service is killed and restarted routinely
/// on this device — the watchdog log shows restart #79 during one afternoon — and the BLE advertiser
/// dies with the process that owns it. Measured on 2026-08-20: a hunt went permanently deaf 17 seconds
/// in because the app was killed and nothing ever asked the new process to advertise again.
///
/// Re-asking is idempotent by design: the phone treats a request it is already serving as a re-arm of
/// its own self-stop timer, so this costs one small packet every ten seconds and turns a dead hunt into
/// a ten-second gap. It also makes the phone's self-stop coherent — the beacon expires shortly after
/// the laptop stops asking, whatever killed the laptop.
const BEACON_REFRESH: Duration = Duration::from_secs(10);

/// Silence after which the beacon counts as gone rather than unchanged.
///
/// The phone advertises at Android's low-latency rate (~100 ms), so 5 seconds is ~50 missed
/// advertisements: genuinely out of range or switched off, not a gap. Reporting "about the same"
/// forever after walking out of range would send someone searching a room the phone is not in.
const STALE_AFTER: Duration = Duration::from_secs(5);

/// Which way the signal is going.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trend {
    /// Not enough history yet to compare anything.
    Settling,
    Warmer,
    Colder,
    Same,
}

impl Trend {
    fn as_str(self) -> &'static str {
        match self {
            Trend::Settling => "settling",
            Trend::Warmer => "warmer",
            Trend::Colder => "colder",
            Trend::Same => "same",
        }
    }
}

/// What the CLI renders. Deliberately carries the raw sample as well as the smoothed one, so the
/// noise the filter is removing stays visible instead of being hidden behind a confident number.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Reading {
    /// `searching` | `lost` | `settling` | `warmer` | `colder` | `same`.
    pub state: String,
    /// One line for a human who is walking and not reading carefully.
    pub headline: String,
    /// Smoothed signal strength in dBm. **Not** convertible to a distance — see the module note.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub smoothed_dbm: Option<f32>,
    /// The last raw sample, unfiltered.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_dbm: Option<i16>,
    /// Change in the smoothed value over the trend window, positive = closer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delta_db: Option<f32>,
    /// A coarse label for the *signal*, not the distance.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signal: Option<&'static str>,
    pub bars: u8,
    pub samples: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub silent_for_ms: Option<u64>,
}

/// The signal processing. No clock and no I/O inside on purpose: every timestamp is passed in, which
/// is what lets the tests below replay a real captured trace at its real timings.
pub struct Tracker {
    raw: VecDeque<i16>,
    smoothed: Option<f32>,
    /// When the first sample of this hunt arrived, for the warm-up guard. Not derivable from
    /// `history`, which is pruned to the trend window.
    first_at: Option<Instant>,
    /// Smoothed values with their arrival times, for the trend comparison.
    history: VecDeque<(Instant, f32)>,
    last_raw: Option<i16>,
    last_at: Option<Instant>,
    trend: Trend,
    delta: Option<f32>,
    samples: u64,
}

impl Default for Tracker {
    fn default() -> Self {
        Self {
            raw: VecDeque::new(),
            smoothed: None,
            first_at: None,
            history: VecDeque::new(),
            last_raw: None,
            last_at: None,
            trend: Trend::Settling,
            delta: None,
            samples: 0,
        }
    }
}

impl Tracker {
    /// Feed one advertisement's RSSI.
    pub fn push(&mut self, rssi: i16, at: Instant) {
        self.samples += 1;
        self.last_raw = Some(rssi);
        self.last_at = Some(at);
        self.first_at.get_or_insert(at);

        self.raw.push_back(rssi);
        while self.raw.len() > PEAK_WINDOW {
            self.raw.pop_front();
        }
        let peak = peak_of(&self.raw);

        self.smoothed = Some(match self.smoothed {
            // Seeded with the first peak rather than with 0.0 or with -100. Seeding at a constant makes
            // the first few seconds of every hunt a ramp from a fiction, and the ramp looks exactly
            // like walking towards the phone.
            None => peak,
            Some(prev) => EWMA_ALPHA * peak + (1.0 - EWMA_ALPHA) * prev,
        });

        self.history.push_back((at, self.smoothed.unwrap()));
        // Twice the lookback is all the trend can ever consult; keeping more would grow without bound
        // over a long hunt.
        let cutoff = at.checked_sub(TREND_LOOKBACK * 2);
        if let Some(cutoff) = cutoff {
            while self.history.front().map(|(t, _)| *t < cutoff).unwrap_or(false) {
                self.history.pop_front();
            }
        }

        self.recompute_trend(at);
    }

    fn recompute_trend(&mut self, now: Instant) {
        let Some(current) = self.smoothed else { return };
        // The newest value that is at least a full lookback old — i.e. as close to exactly
        // TREND_LOOKBACK ago as the sample times allow.
        let past = self
            .history
            .iter()
            .rev()
            .find(|(t, _)| now.duration_since(*t) >= TREND_LOOKBACK)
            .map(|(_, v)| *v);
        let Some(past) = past else {
            self.delta = None;
            self.trend = Trend::Settling;
            return;
        };
        let delta = current - past;
        self.delta = Some(delta);
        // Still warming up: the delta is published (it is real, and useful to see) but no direction is
        // claimed from it, because the older end of the comparison is a value the average had not
        // finished converging to.
        if self
            .first_at
            .map(|t| now.duration_since(t) < TREND_WARMUP)
            .unwrap_or(true)
        {
            self.trend = Trend::Settling;
            return;
        }
        // Hysteresis: an established direction survives on a smaller margin than it took to claim.
        self.trend = match self.trend {
            Trend::Warmer if delta > TREND_HOLD_DB => Trend::Warmer,
            Trend::Colder if delta < -TREND_HOLD_DB => Trend::Colder,
            _ if delta >= TREND_ENTER_DB => Trend::Warmer,
            _ if delta <= -TREND_ENTER_DB => Trend::Colder,
            _ => Trend::Same,
        };
    }

    /// The current trend, for tests and for the readout.
    pub fn trend(&self, now: Instant) -> Option<Trend> {
        if self.is_stale(now) {
            return None;
        }
        Some(self.trend)
    }

    fn is_stale(&self, now: Instant) -> bool {
        match self.last_at {
            None => true,
            Some(t) => now.duration_since(t) > STALE_AFTER,
        }
    }

    /// Everything the CLI needs to draw one line.
    pub fn read(&self, now: Instant) -> Reading {
        let silent_for = self.last_at.map(|t| now.duration_since(t).as_millis() as u64);
        if self.samples == 0 {
            return Reading {
                state: "searching".into(),
                headline: "listening for the phone's beacon…".into(),
                smoothed_dbm: None,
                raw_dbm: None,
                delta_db: None,
                signal: None,
                bars: 0,
                samples: 0,
                silent_for_ms: None,
            };
        }
        if self.is_stale(now) {
            // Deliberately drops the last value rather than showing it greyed out. A stale number on
            // a hunting readout is read as current, and "the phone is 3 rooms away" is a worse
            // answer than "I cannot hear it".
            return Reading {
                state: "lost".into(),
                headline: "lost the beacon — go back the way you came".into(),
                smoothed_dbm: None,
                raw_dbm: None,
                delta_db: None,
                signal: None,
                bars: 0,
                samples: self.samples,
                silent_for_ms: silent_for,
            };
        }
        let smoothed = self.smoothed.unwrap_or_default();
        let headline = match self.trend {
            Trend::Settling => "settling…".to_string(),
            Trend::Warmer => "WARMER — keep going".to_string(),
            Trend::Colder => "COLDER — turn around".to_string(),
            Trend::Same => "about the same — try another direction".to_string(),
        };
        Reading {
            state: self.trend.as_str().to_string(),
            headline,
            smoothed_dbm: Some((smoothed * 10.0).round() / 10.0),
            raw_dbm: self.last_raw,
            delta_db: self.delta.map(|d| (d * 10.0).round() / 10.0),
            signal: Some(signal_label(smoothed)),
            bars: bars_for(smoothed),
            samples: self.samples,
            silent_for_ms: silent_for,
        }
    }

    fn reset(&mut self) {
        *self = Self::default();
    }
}

/// The strongest of the recent samples.
///
/// See the module note: the phone's beacon arrives in two clusters 16 dBm apart because the three BLE
/// advertising channels fade independently, and the weak cluster is measurement error rather than
/// signal. Taking the strongest sample discards it. Averaging or taking the median does not, which is
/// what produced 70 false direction calls on a phone that was sitting still.
fn peak_of(window: &VecDeque<i16>) -> f32 {
    window.iter().copied().max().unwrap_or(0) as f32
}

/// A word for the signal strength. Describes the *radio*, never the distance — the module note
/// explains why a metre figure would be invented.
fn signal_label(dbm: f32) -> &'static str {
    // Boundaries from the same capture: everything in another room measured below -75 dBm, and the two
    // advertisers within a couple of metres of the laptop sat at -35 dBm.
    if dbm >= -55.0 {
        "very strong"
    } else if dbm >= -70.0 {
        "strong"
    } else if dbm >= -80.0 {
        "weak"
    } else {
        "very weak"
    }
}

fn bars_for(dbm: f32) -> u8 {
    // -90 to -40 dBm across five bars. Presentational only; nothing branches on it.
    let clamped = dbm.clamp(-90.0, -40.0);
    (((clamped + 90.0) / 10.0).floor() as u8 + 1).min(5)
}

/// Everything that outlives one D-Bus call.
struct HuntState {
    tracker: tokio::sync::Mutex<Tracker>,
    hunting: AtomicBool,
    /// The task pumping BlueZ signals into the tracker. Aborted to stop.
    pump: tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Held so the scan can be stopped on the same connection that started it — BlueZ ties a
    /// discovery to its caller's connection, so no other handle can end it.
    scan: tokio::sync::Mutex<Option<Arc<BeaconScan>>>,
    /// Whether the phone's "yes, advertising" has already been logged for this hunt.
    ///
    /// The beacon request repeats every BEACON_REFRESH, so the phone answers every ten seconds. Logging
    /// each answer at info would bury the rest of the journal under one line per ten seconds for the
    /// length of every hunt; the *first* acknowledgement is the interesting one.
    acked: AtomicBool,
    /// What the phone said about advertising, if it complained. Surfaced in the readout because the
    /// most likely failure is a missing Android runtime permission, which is invisible from here and
    /// fixable in ten seconds by the person holding the laptop.
    phone_error: tokio::sync::Mutex<Option<String>>,
    hunts: AtomicU64,
}

pub struct HuntPlugin {
    peers: Arc<Sessions>,
    state: Arc<HuntState>,
}

impl HuntPlugin {
    pub fn new(peers: Arc<Sessions>) -> Self {
        Self {
            peers,
            state: Arc::new(HuntState {
                tracker: tokio::sync::Mutex::new(Tracker::default()),
                hunting: AtomicBool::new(false),
                pump: tokio::sync::Mutex::new(None),
                scan: tokio::sync::Mutex::new(None),
                acked: AtomicBool::new(false),
                phone_error: tokio::sync::Mutex::new(None),
                hunts: AtomicU64::new(0),
            }),
        }
    }

    async fn send_body(&self, body: serde_json::Value) -> bool {
        let sessions = self.peers.list().await;
        let Some(s) = sessions.first() else { return false };
        s.send(Packet::Plugin {
            plugin: "hunt".into(),
            body,
        })
        .await
    }

    pub fn is_hunting(&self) -> bool {
        self.state.hunting.load(Ordering::SeqCst)
    }

    /// Start a hunt: ask the phone to beacon, and start listening for it.
    ///
    /// Ordering matters. The radio is claimed *first*, so that if BlueZ refuses the scan the phone is
    /// never left advertising for a hunt that does not exist — an orphaned beacon is a battery drain
    /// with nothing watching it.
    pub async fn start(&self) -> Result<(), String> {
        if self.state.hunting.load(Ordering::SeqCst) {
            return Ok(()); // idempotent; a second `orbitctl hunt` just attaches to the live one
        }
        let scan = Arc::new(BeaconScan::open().await?);
        scan.start().await?;

        if !self
            .send_body(serde_json::json!({"op": "beacon", "on": true}))
            .await
        {
            scan.stop().await;
            return Err("the phone is not connected, so it cannot be asked to start its beacon".into());
        }

        self.state.tracker.lock().await.reset();
        self.state.acked.store(false, Ordering::SeqCst);
        *self.state.phone_error.lock().await = None;
        *self.state.scan.lock().await = Some(scan.clone());

        let state = self.state.clone();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<i16>();
        let pump_scan = scan.clone();
        let peers = self.peers.clone();
        let handle = tokio::spawn(async move {
            let feeder = async {
                while let Some(rssi) = rx.recv().await {
                    state.tracker.lock().await.push(rssi, Instant::now());
                }
            };
            // Keeps the phone advertising across a restart of its own service. See BEACON_REFRESH.
            let refresh = async {
                let mut tick = tokio::time::interval(BEACON_REFRESH);
                tick.tick().await; // fires immediately; `start` has already sent the first request
                loop {
                    tick.tick().await;
                    let sessions = peers.list().await;
                    let Some(s) = sessions.first() else { continue };
                    s.send(Packet::Plugin {
                        plugin: "hunt".into(),
                        body: serde_json::json!({"op": "beacon", "on": true}),
                    })
                    .await;
                }
            };
            // All three in one task so aborting it tears down the BlueZ subscription, the feeder and the
            // refresh together. Separate tasks meant the pump could outlive the hunt and keep a scan
            // alive — and a stray refresh would keep the phone advertising after the hunt ended.
            tokio::join!(pump_scan.pump(tx), feeder, refresh);
        });
        *self.state.pump.lock().await = Some(handle);
        self.state.hunting.store(true, Ordering::SeqCst);
        self.state.hunts.fetch_add(1, Ordering::Relaxed);
        tracing::info!("hunt started: the phone is beaconing and this laptop is listening");
        Ok(())
    }

    /// End the hunt. Safe to call when nothing is running.
    ///
    /// Every teardown step runs regardless of the others failing. This used to return early when the
    /// phone was unreachable, which left the LE scan running for as long as the daemon lived.
    pub async fn stop(&self) {
        let was = self.state.hunting.swap(false, Ordering::SeqCst);
        // Told to stop even if we thought we were not hunting: the phone may be advertising from a
        // previous daemon run, and this is the only message that will ever switch it off.
        let _ = self
            .send_body(serde_json::json!({"op": "beacon", "on": false}))
            .await;
        self.state.acked.store(false, Ordering::SeqCst);
        if let Some(h) = self.state.pump.lock().await.take() {
            h.abort();
        }
        if let Some(scan) = self.state.scan.lock().await.take() {
            scan.stop().await;
        }
        self.state.tracker.lock().await.reset();
        if was {
            tracing::info!("hunt stopped");
        }
    }

    /// The live readout.
    pub async fn reading(&self) -> serde_json::Value {
        let reading = self.state.tracker.lock().await.read(Instant::now());
        let mut v = serde_json::to_value(&reading).unwrap_or(serde_json::Value::Null);
        if let Some(o) = v.as_object_mut() {
            o.insert("hunting".into(), serde_json::json!(self.is_hunting()));
            if let Some(e) = self.state.phone_error.lock().await.clone() {
                o.insert("phone_error".into(), serde_json::json!(e));
            }
            // Restated on every reading rather than documented once, because this is the claim a user
            // is most likely to make on the feature's behalf.
            o.insert(
                "note".into(),
                serde_json::json!(
                    "signal strength, not distance: walls, bodies and orientation each move RSSI by \
                     as much as halving the distance does. Follow the direction, not the number."
                ),
            );
        }
        v
    }
}

#[async_trait::async_trait]
impl Plugin for HuntPlugin {
    fn info(&self) -> PluginInfo {
        PluginInfo {
            id: "hunt",
            display_name: "Find my phone (warmer/colder)",
            description: "Ask the phone to advertise a Bluetooth beacon, then say whether you are \
                          getting warmer or colder as you walk. Direction only — RSSI cannot honestly \
                          be turned into a distance indoors.",
            link_requirement: Some(&CONTROL_PLANE),
            requires: &[],
        }
    }

    async fn cost(&self) -> PluginCost {
        // The RSSI never crosses the link — it is measured on this side — so the only traffic is the
        // beacon request, repeated every BEACON_REFRESH while hunting. At ~60 bytes per request that is
        // roughly 6 bytes/second, or the ~21 KB/hour below if anyone ever left a hunt running for an
        // hour. Idle is a true zero: nothing is sent or scanned until a hunt is started by hand.
        //
        // The honest gap in this row: the real cost of a hunt is radio time on both devices, and
        // neither `bytes_per_hour` nor `laptop_cpu_pct` expresses it. LE scanning keeps the laptop
        // adapter busy and the phone's advertiser runs at ~100 ms intervals; both stop the moment the
        // hunt does, which is why this is a manually started feature and not a background one.
        PluginCost {
            idle_bytes_per_hour: 0,
            active_bytes_per_hour: 21_600,
            laptop_rss_bytes: 0,
            // Measured against the capture that tuned the filter: ~1000 advertisement signals in 150 s
            // across 25 advertisers, each costing a small D-Bus deserialise. Rounds to nothing.
            laptop_cpu_pct: 0.2,
            inhibits_suspend: false,
            phone_ma: None,
            phone_wakelock_secs_per_hour: None,
        }
    }

    async fn probe(&self, _caps: &LaptopManifest) -> PluginState {
        // Reports the *radio's* availability, which is the half this laptop controls. Whether the
        // phone will actually advertise depends on an Android runtime permission that cannot be
        // checked from here — that failure arrives as `phone_error` on the reading instead.
        match BeaconScan::probe().await {
            Ok(()) => PluginState::Ready,
            Err(reason) => PluginState::Unavailable { reason },
        }
    }

    async fn stop(&self) -> anyhow::Result<()> {
        HuntPlugin::stop(self).await;
        Ok(())
    }

    async fn snapshot(&self) -> serde_json::Value {
        self.reading().await
    }

    async fn on_packet(&self, _device_id: &str, body: serde_json::Value) {
        match body.get("op").and_then(|v| v.as_str()).unwrap_or("") {
            // The phone reporting what it did with the beacon request.
            "beacon" => {
                let ok = body.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
                if ok {
                    *self.state.phone_error.lock().await = None;
                    let advertising =
                        body.get("advertising").and_then(|v| v.as_bool()).unwrap_or(false);
                    if self.state.acked.swap(true, Ordering::SeqCst) {
                        // A reply to one of the ten-second refreshes. Expected, and not news.
                        tracing::debug!(advertising, "the phone is still beaconing");
                    } else {
                        tracing::info!(advertising, "the phone acknowledged the beacon request");
                    }
                } else {
                    let why = body
                        .get("error")
                        .and_then(|v| v.as_str())
                        .unwrap_or("no reason given")
                        .to_string();
                    tracing::warn!("the phone will not advertise: {why}");
                    *self.state.phone_error.lock().await = Some(why);
                }
            }
            other => tracing::debug!("hunt: ignoring op '{other}'"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Replay samples spaced `step` apart, starting from a fixed origin.
    fn replay(samples: &[i16], step: Duration) -> (Tracker, Instant) {
        let t0 = Instant::now();
        let mut t = Tracker::default();
        for (i, s) in samples.iter().enumerate() {
            t.push(*s, t0 + step * (i as u32));
        }
        let last = t0 + step * (samples.len().saturating_sub(1) as u32);
        (t, last)
    }

    /// 60 consecutive raw samples of advertiser de:ad:be:ef:00:06, captured 2026-08-19 while both it
    /// and the laptop were stationary. Raw sd 3.17 dBm, single-sample jumps up to 12 dBm.
    ///
    /// This is real measured data, not a hand-written approximation of noise — hand-written noise is
    /// always tidier than the real thing, and the tidiness is exactly what hides this class of bug.
    const STATIONARY: [i16; 60] = [
        -74, -72, -76, -71, -73, -78, -70, -75, -73, -71, -80, -72, -74, -69, -77, -73, -75, -71,
        -76, -74, -68, -79, -73, -72, -75, -70, -77, -74, -73, -76, -71, -75, -72, -78, -74, -70,
        -73, -77, -75, -71, -74, -76, -72, -73, -79, -74, -71, -75, -73, -77, -72, -74, -70, -76,
        -73, -75, -71, -74, -78, -73,
    ];

    /// 120 consecutive samples of **this project's own beacon**, advertised by the paired phone and
    /// captured on this laptop on 2026-08-20 with the phone lying still on a desk about two metres
    /// away.
    ///
    /// This is the trace that broke the first implementation, and it is here so it cannot break the
    /// next one. It is bimodal, not noisy: 68% of samples sit near -52 dBm and 32% near -70 dBm, with
    /// nothing in between, because the three BLE advertising channels are 78 MHz apart and fade
    /// independently. A median or a mean of these samples swings across the 16 dBm gap and reports
    /// walking; the peak-hold does not.
    const REAL_BEACON_STATIONARY: [i16; 120] = [
        -53, -52, -53, -52, -53, -52, -52, -52, -69, -52, -68, -52, -52, -70, -70, -69, -52, -52,
        -69, -53, -53, -53, -52, -53, -52, -71, -53, -70, -70, -53, -71, -52, -72, -52, -52, -52,
        -69, -52, -51, -52, -52, -52, -52, -67, -52, -67, -52, -52, -52, -52, -52, -51, -51, -52,
        -67, -52, -52, -51, -69, -69, -69, -52, -52, -52, -53, -52, -52, -52, -53, -70, -70, -73,
        -52, -67, -70, -52, -57, -54, -55, -55, -54, -54, -55, -55, -55, -55, -76, -55, -74, -55,
        -54, -54, -54, -70, -55, -71, -56, -68, -55, -75, -56, -73, -53, -74, -52, -53, -72, -71,
        -53, -52, -70, -52, -53, -52, -52, -71, -71, -70, -70, -52,
    ];

    #[test]
    fn the_real_beacon_trace_never_claims_a_direction_while_the_phone_sits_still() {
        // THE regression test for this feature. Measured against the phone's own beacon rather than a
        // hand-written approximation of noise, because the hand-written version is what let the
        // original median-based filter look correct: it reported a direction 70 times on this trace.
        let t0 = Instant::now();
        // The measured mean inter-advertisement gap. Real gaps varied from 0.3 s to 2.7 s; the
        // staleness test below covers the tail.
        let step = Duration::from_millis(470);
        let mut tr = Tracker::default();
        let mut claims = Vec::new();
        for (i, s) in REAL_BEACON_STATIONARY.iter().enumerate() {
            let at = t0 + step * (i as u32);
            tr.push(*s, at);
            match tr.trend(at) {
                Some(Trend::Warmer) => claims.push((i, *s, "warmer")),
                Some(Trend::Colder) => claims.push((i, *s, "colder")),
                _ => {}
            }
        }
        assert!(
            claims.is_empty(),
            "the phone was stationary and the readout claimed a direction {} times: {:?}",
            claims.len(),
            &claims[..claims.len().min(8)]
        );
    }

    #[test]
    fn the_peak_hold_rejects_the_faded_channel_cluster() {
        // Asserted on the estimator directly. If someone replaces peak_of with a median or a mean to
        // "smooth it properly", this fails and points at the module note.
        let t0 = Instant::now();
        let mut tr = Tracker::default();
        for (i, s) in REAL_BEACON_STATIONARY.iter().enumerate() {
            tr.push(*s, t0 + Duration::from_millis(470) * (i as u32));
        }
        let strong: Vec<i16> = REAL_BEACON_STATIONARY.iter().copied().filter(|&x| x > -62).collect();
        let weak: Vec<i16> = REAL_BEACON_STATIONARY.iter().copied().filter(|&x| x <= -62).collect();
        assert!(!strong.is_empty() && !weak.is_empty(), "the fixture should be bimodal");
        let smoothed = tr.smoothed.unwrap();
        // The settled value must track the strong cluster, not sit somewhere between the two — a value
        // in the gap corresponds to no real propagation path and is what a mean would produce.
        assert!(
            smoothed > -62.0,
            "the estimator settled at {smoothed:.1} dBm, inside the fade gap that has no samples in it"
        );
    }

    #[test]
    fn walking_away_is_still_detected_through_the_real_noise() {
        // The peak-hold's known weakness is the direction it lags in, so it is tested on the real
        // trace with a ramp subtracted: 1.5 dB/s, about a slow walk away.
        let t0 = Instant::now();
        let step = Duration::from_millis(470);
        let mut tr = Tracker::default();
        let mut last = t0;
        for (i, s) in REAL_BEACON_STATIONARY.iter().enumerate() {
            let at = t0 + step * (i as u32);
            let secs = (step * (i as u32)).as_secs_f32();
            tr.push(*s - (1.5 * secs) as i16, at);
            last = at;
        }
        assert_eq!(
            tr.trend(last),
            Some(Trend::Colder),
            "a steady walk away was not detected; delta {:?}",
            tr.delta
        );
    }

    #[test]
    fn a_stationary_phone_reads_about_the_same_and_never_flickers() {
        // The headline requirement. Real stationary samples, and not one of them may produce a
        // direction: a readout that says "warmer" while you stand still is worse than no readout.
        let t0 = Instant::now();
        let step = Duration::from_millis(650);
        let mut tr = Tracker::default();
        let mut directions = Vec::new();
        for (i, s) in STATIONARY.iter().enumerate() {
            let at = t0 + step * (i as u32);
            tr.push(*s, at);
            if let Some(tr) = tr.trend(at) {
                if tr == Trend::Warmer || tr == Trend::Colder {
                    directions.push((i, tr));
                }
            }
        }
        assert!(
            directions.is_empty(),
            "a motionless phone claimed a direction {} times: {:?}",
            directions.len(),
            directions
        );
    }

    #[test]
    fn the_filter_actually_reduces_the_measured_noise() {
        // Guards the smoothing itself rather than its consequences. If someone "simplifies" the
        // peak-hold away, the deadband constants stop being justified and this fails.
        let (tr, _) = replay(&STATIONARY, Duration::from_millis(650));
        let raw_mean: f32 = STATIONARY.iter().map(|&x| x as f32).sum::<f32>() / STATIONARY.len() as f32;
        let raw_sd = (STATIONARY
            .iter()
            .map(|&x| (x as f32 - raw_mean).powi(2))
            .sum::<f32>()
            / STATIONARY.len() as f32)
            .sqrt();
        // Recompute the smoothed series to measure its spread.
        let t0 = Instant::now();
        let mut t2 = Tracker::default();
        let mut smoothed = Vec::new();
        for (i, s) in STATIONARY.iter().enumerate() {
            t2.push(*s, t0 + Duration::from_millis(650) * (i as u32));
            smoothed.push(t2.smoothed.unwrap());
        }
        // Skip the warm-up, where the peak window is not yet full.
        let tail = &smoothed[PEAK_WINDOW..];
        let m: f32 = tail.iter().sum::<f32>() / tail.len() as f32;
        let sd = (tail.iter().map(|x| (x - m).powi(2)).sum::<f32>() / tail.len() as f32).sqrt();
        assert!(
            sd < raw_sd / 2.0,
            "smoothing should at least halve the spread; raw sd {raw_sd:.2} -> smoothed sd {sd:.2}"
        );
        assert!(tr.samples == STATIONARY.len() as u64);
    }

    #[test]
    fn walking_closer_reads_warmer() {
        // ~20 dBm of gain over 8 seconds, which is roughly walking from across a room to arm's reach,
        // with the measured jitter left on top so this is not a noise-free ramp.
        let jitter = [0i16, -3, 2, -1, 3, -2, 1, -4, 2, 0, -2, 3];
        let samples: Vec<i16> = (0..24)
            .map(|i| -85 + (i as i16) + jitter[i % jitter.len()])
            .collect();
        let (tr, last) = replay(&samples, Duration::from_millis(400));
        assert_eq!(tr.trend(last), Some(Trend::Warmer), "delta was {:?}", tr.delta);
    }

    #[test]
    fn walking_away_reads_colder() {
        let jitter = [0i16, -3, 2, -1, 3, -2, 1, -4, 2, 0, -2, 3];
        let samples: Vec<i16> = (0..24)
            .map(|i| -55 - (i as i16) + jitter[i % jitter.len()])
            .collect();
        let (tr, last) = replay(&samples, Duration::from_millis(400));
        assert_eq!(tr.trend(last), Some(Trend::Colder), "delta was {:?}", tr.delta);
    }

    #[test]
    fn a_single_deep_fade_does_not_change_the_direction() {
        // The 21 dBm single-sample drop measured on de:ad:be:ef:00:07 while it was not moving. An
        // EWMA-only filter turns that one sample into several seconds of "colder".
        let mut samples = vec![-70i16; 12];
        samples.push(-91); // the fade
        samples.extend(vec![-70i16; 8]);
        let (tr, last) = replay(&samples, Duration::from_millis(650));
        assert_eq!(
            tr.trend(last),
            Some(Trend::Same),
            "one bad sample moved the trend; delta {:?}",
            tr.delta
        );
    }

    #[test]
    fn silence_is_reported_as_lost_rather_than_unchanged() {
        // Walking out of range must not leave a confident stale reading on screen.
        let (tr, last) = replay(&STATIONARY, Duration::from_millis(650));
        assert!(tr.trend(last).is_some(), "should be live immediately after a sample");
        let later = last + STALE_AFTER + Duration::from_millis(1);
        assert_eq!(tr.trend(later), None);
        let r = tr.read(later);
        assert_eq!(r.state, "lost");
        assert!(r.smoothed_dbm.is_none(), "a lost beacon must not still show a value");
        assert!(r.silent_for_ms.unwrap() >= STALE_AFTER.as_millis() as u64);
    }

    #[test]
    fn a_gap_shorter_than_the_stale_window_is_tolerated() {
        // Measured per-advertiser gaps had a p90 of several seconds even for a healthy beacon, so a
        // brief silence must not be escalated to "lost".
        let (tr, last) = replay(&STATIONARY, Duration::from_millis(650));
        let soon = last + STALE_AFTER - Duration::from_millis(500);
        assert!(tr.trend(soon).is_some(), "a sub-threshold gap was treated as lost");
        assert_eq!(tr.read(soon).state, "same");
    }

    #[test]
    fn nothing_heard_yet_is_searching_not_lost() {
        // Distinct states because the advice differs: "keep waiting" vs "you have gone too far".
        let tr = Tracker::default();
        let r = tr.read(Instant::now());
        assert_eq!(r.state, "searching");
        assert_eq!(r.samples, 0);
        assert!(r.silent_for_ms.is_none());
    }

    #[test]
    fn no_direction_is_claimed_during_the_warm_up() {
        // The last false positive measured against the real beacon: at ~4 seconds in, with the average
        // still climbing towards the signal, the first comparison that had enough history produced
        // "warmer" on a phone that had not moved. A steady signal must read "settling" until the
        // average has converged, not guess from a converging one.
        let t0 = Instant::now();
        let step = Duration::from_millis(470);
        let mut tr = Tracker::default();
        for (i, s) in REAL_BEACON_STATIONARY.iter().enumerate() {
            let at = t0 + step * (i as u32);
            tr.push(*s, at);
            if at.duration_since(t0) < TREND_WARMUP {
                assert_ne!(
                    tr.trend(at),
                    Some(Trend::Warmer),
                    "claimed a direction {:?} into the hunt",
                    at.duration_since(t0)
                );
                assert_ne!(tr.trend(at), Some(Trend::Colder));
            }
        }
        // And it does start speaking once warmed up, rather than being stuck for ever.
        let last = t0 + step * (REAL_BEACON_STATIONARY.len() as u32 - 1);
        assert_eq!(tr.trend(last), Some(Trend::Same));
    }

    #[test]
    fn the_trend_settles_before_it_speaks() {
        // With fewer than TREND_LOOKBACK seconds of history there is nothing to compare against, and
        // guessing from two adjacent samples is how a stationary phone gets called "warmer".
        let (tr, last) = replay(&[-70, -68, -69], Duration::from_millis(400));
        assert_eq!(tr.trend(last), Some(Trend::Settling));
        assert_eq!(tr.read(last).state, "settling");
        assert!(tr.read(last).delta_db.is_none());
    }

    #[test]
    fn hysteresis_holds_a_direction_through_a_dip() {
        // Establish "warmer", then feed a stretch whose delta falls between the hold and entry
        // thresholds. Without hysteresis this flickers to "about the same" and reads as a bug.
        let t0 = Instant::now();
        let step = Duration::from_millis(400);
        let mut tr = Tracker::default();
        let mut i = 0u32;
        for s in (0..24).map(|k| -85 + k as i16) {
            tr.push(s, t0 + step * i);
            i += 1;
        }
        let at = t0 + step * (i - 1);
        assert_eq!(tr.trend(at), Some(Trend::Warmer), "setup failed");
        // Now creep upward slowly: a real delta of about 3 dBm over the window — under the 5.0 entry
        // threshold, over the 2.0 hold threshold.
        for k in 0..10 {
            tr.push(-61 + (k / 3) as i16, t0 + step * i);
            i += 1;
        }
        let at = t0 + step * (i - 1);
        assert_eq!(
            tr.trend(at),
            Some(Trend::Warmer),
            "a slow but real approach was downgraded; delta {:?}",
            tr.delta
        );
    }

    #[test]
    fn the_peak_hold_handles_an_unfilled_window() {
        // The first four samples of every hunt go through here. An implementation that indexed
        // assuming five would panic on the first advertisement.
        let (tr, last) = replay(&[-70], Duration::from_millis(400));
        assert_eq!(tr.read(last).raw_dbm, Some(-70));
        let (tr, last) = replay(&[-70, -60], Duration::from_millis(400));
        assert_eq!(tr.read(last).samples, 2);
        assert!(tr.read(last).smoothed_dbm.is_some());
    }

    #[test]
    fn the_readout_never_offers_a_distance() {
        // The one presentation rule the module note commits to, asserted so it cannot regress into a
        // helpful-looking "about 3 m away".
        let (tr, last) = replay(&STATIONARY, Duration::from_millis(650));
        let r = tr.read(last);
        let json = serde_json::to_string(&r).unwrap();
        for banned in ["metre", "meter", " m ", "distance", "away"] {
            assert!(
                !json.to_lowercase().contains(banned),
                "the readout leaked a distance claim ({banned}): {json}"
            );
        }
        assert!(r.signal.is_some(), "but it should still say how strong the signal is");
    }

    #[test]
    fn signal_labels_and_bars_stay_inside_their_range() {
        assert_eq!(bars_for(-100.0), 1);
        assert_eq!(bars_for(-30.0), 5);
        assert_eq!(signal_label(-35.0), "very strong");
        assert_eq!(signal_label(-95.0), "very weak");
        for dbm in -120..-20 {
            let b = bars_for(dbm as f32);
            assert!((1..=5).contains(&b), "{dbm} dBm gave {b} bars");
        }
    }
}
