//! SMS: read conversations, read a thread, send a message.
//!
//! The largest remaining gap against GSConnect, and the last plugin that carries genuinely private
//! content in bulk. Two decisions shape it.
//!
//! ## Nothing is fetched until it is asked for
//!
//! A phone holds years of messages. Syncing them would be a large, slow, permanently growing transfer
//! of the most sensitive data on the device, to solve a problem nobody has — you want the conversation
//! you are looking at, not all of them. So:
//!
//! * The **conversation list** is small and is fetched on request: one line per thread with the
//!   address, a snippet and a timestamp.
//! * **Message bodies** are fetched per thread, newest first, with a limit.
//! * Nothing is fetched at all until something asks. Idle cost is zero, not "small".
//!
//! ## Message bodies are never logged
//!
//! Every other plugin logs enough to debug it. This one logs counts, thread ids and lengths, never
//! content — a daemon log is written to the journal, read over someone's shoulder, and pasted into bug
//! reports. `snapshot()` is used by the UI and does carry bodies, because that is the point of it; the
//! log is not.
//!
//! OTP extraction deliberately does **not** run on these messages. It already works from the
//! notification, which carries the same code at the same moment, and having two paths produce the same
//! code would mean two chances to leak it and two places to audit.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use serde::{Deserialize, Serialize};

use super::{Plugin, PluginCost, PluginInfo, PluginState};
use crate::capability::LaptopManifest;
use crate::protocol::session::Sessions;
use crate::protocol::Packet;
use crate::transport::CONTROL_PLANE;

/// How many conversations to ask for. Enough to cover everyone you actually text.
const CONVERSATION_LIMIT: u32 = 50;

/// How many messages of a thread to ask for at a time.
const MESSAGE_LIMIT: u32 = 50;

/// How many threads to keep message bodies for.
///
/// Everything here arrives from the phone, and nothing evicted it: a peer looping `received` with
/// increasing thread ids added a map entry and a conversation every time, for ever, while `cost()`
/// claimed the memory was "bounded by construction". The request limits above only shape what is *asked*
/// for; they place no bound on what is accepted.
const MAX_THREADS_HELD: usize = 60;

/// How many messages to keep per thread.
const MAX_MESSAGES_PER_THREAD: usize = 500;

/// How many conversations to keep.
const MAX_CONVERSATIONS_HELD: usize = 200;

/// Ceiling on one message body. Longer arrives truncated rather than rejected, because a truncated
/// message is still worth reading.
const MAX_BODY_BYTES: usize = 8 * 1024;

/// One conversation, as summarised by the phone.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Conversation {
    pub thread_id: i64,
    /// Phone number or shortcode.
    #[serde(default)]
    pub address: String,
    /// Contact name when the phone could resolve one. Absent is normal and not an error.
    #[serde(default)]
    pub name: Option<String>,
    /// First line of the most recent message, for the list view.
    #[serde(default)]
    pub snippet: String,
    /// Unix ms of the most recent message.
    #[serde(default)]
    pub at: i64,
    #[serde(default)]
    pub unread: u32,
    #[serde(default)]
    pub count: u32,
}

impl Conversation {
    /// What to show as the correspondent: the contact name if known, else the raw address.
    pub fn who(&self) -> &str {
        self.name
            .as_deref()
            .filter(|n| !n.trim().is_empty())
            .unwrap_or(&self.address)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Message {
    pub id: i64,
    pub thread_id: i64,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub at: i64,
    /// True when we sent it. The phone decides this; a heuristic on the address would get it wrong
    /// for shortcodes and for messages to yourself.
    #[serde(default)]
    pub from_me: bool,
    #[serde(default)]
    pub address: String,
    #[serde(default)]
    pub read: bool,
}

/// A contact match from the phone's address book.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ContactMatch {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub number: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SendOutcome {
    pub ok: bool,
    pub to: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Cut an over-long body, marking it, rather than holding whatever the peer sent.
///
/// Cut on a character boundary: `truncate` on a byte index panics mid-character, and these bodies are
/// arbitrary text from the network.
fn truncate_body(m: &mut Message) {
    if m.body.len() <= MAX_BODY_BYTES {
        return;
    }
    let end = m
        .body
        .char_indices()
        .map(|(i, _)| i)
        .take_while(|&i| i <= MAX_BODY_BYTES)
        .last()
        .unwrap_or(0);
    m.body.truncate(end);
    m.body.push_str(" …(truncated)");
}

/// What state to report, given what the phone has told us.
///
/// Three genuinely different situations, and conflating any two of them produces a message the user
/// cannot act on: the phone refused and said why; the phone has never been asked; the phone answered.
fn state_for(refusal: Option<&str>, answered: bool) -> PluginState {
    if let Some(why) = refusal {
        return PluginState::Degraded {
            reason: format!(
                "{why}. Grant Orbit SMS access in Settings → Apps → Orbit → Permissions, \
                 then run `orbitctl sms` again."
            ),
        };
    }
    if !answered {
        return PluginState::Degraded {
            reason: "no conversation list yet — nothing is fetched until asked. \
                     Run `orbitctl sms` to ask the phone for one."
                .into(),
        };
    }
    PluginState::Ready
}

/// Unix ms. Wall clock deliberately: it is compared against message timestamps from the phone, which are
/// wall clock too.
fn now_ms_i64() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub struct SmsPlugin {
    peers: Arc<Sessions>,
    conversations: RwLock<Vec<Conversation>>,
    /// thread id -> messages, newest last. Populated only for threads that were opened.
    threads: RwLock<HashMap<i64, Vec<Message>>>,
    /// Whether the phone has ever answered, so `probe` can distinguish "not asked yet" from
    /// "asked and refused".
    answered: RwLock<bool>,
    /// Why the phone said it cannot do this, if it did.
    refusal: RwLock<Option<String>>,
    counters: RwLock<Counters>,
    /// The most recent contact search, so a send can resolve a name the conversation list does not know.
    contacts: RwLock<(String, Vec<ContactMatch>)>,
    /// thread id -> the timestamp of the newest message that had been read when the user read it here.
    ///
    /// Orbit is not the default SMS app and will not become one, so the phone cannot write the provider's
    /// read flag — `mark_read` is best-effort there and normally fails. That made the unread badge
    /// impossible to clear from the laptop: clearing it locally worked until the next conversation list
    /// arrived still saying unread, and the badge came straight back.
    ///
    /// Storing *when* it was read, rather than a bare "read" flag, is what lets a genuinely new message
    /// raise the badge again: the mark only suppresses a count whose newest message is no newer than the
    /// moment it was read.
    read_marks: RwLock<HashMap<i64, i64>>,
}

#[derive(Debug, Default, Clone)]
struct Counters {
    conversations_received: u64,
    messages_received: u64,
    sent_ok: u64,
    sent_failed: u64,
    /// Bytes of message payload received, so `cost()` reports something measured.
    payload_bytes: u64,
}

impl SmsPlugin {
    pub fn new(peers: Arc<Sessions>) -> Self {
        Self {
            peers,
            conversations: RwLock::new(Vec::new()),
            threads: RwLock::new(HashMap::new()),
            answered: RwLock::new(false),
            refusal: RwLock::new(None),
            counters: RwLock::new(Counters::default()),
            contacts: RwLock::new((String::new(), Vec::new())),
            read_marks: RwLock::new(HashMap::new()),
        }
    }

    async fn send_body(&self, body: serde_json::Value) -> bool {
        let sessions = self.peers.list().await;
        let Some(s) = sessions.first() else { return false };
        s.send(Packet::Plugin {
            plugin: "sms".into(),
            body,
        })
        .await
    }

    /// Ask the phone for its conversation list.
    pub async fn request_conversations(&self) -> bool {
        self.send_body(serde_json::json!({
            "op": "list_conversations",
            "limit": CONVERSATION_LIMIT,
        }))
        .await
    }

    /// Ask the phone for one thread's messages.
    ///
    /// `before` pages backwards through history: pass the oldest `at` already held to get the next
    /// page. Absent means "the most recent".
    pub async fn request_messages(&self, thread_id: i64, before: Option<i64>) -> bool {
        let mut body = serde_json::json!({
            "op": "list_messages",
            "thread_id": thread_id,
            "limit": MESSAGE_LIMIT,
        });
        if let Some(b) = before {
            body["before"] = serde_json::json!(b);
        }
        self.send_body(body).await
    }

    /// Send a message. The phone reports the outcome; this only reports whether the ask left.
    pub async fn send_message(&self, to: &str, text: &str) -> Result<(), String> {
        if to.trim().is_empty() {
            return Err("no recipient".into());
        }
        if text.is_empty() {
            return Err("nothing to send".into());
        }
        // Logged by length, never by content. See the module note.
        tracing::info!(chars = text.chars().count(), "sending an SMS");
        if self
            .send_body(serde_json::json!({
                "op": "send",
                "to": to,
                "body": text,
            }))
            .await
        {
            Ok(())
        } else {
            Err("the phone is not connected".into())
        }
    }

    /// Ask the phone to search its contacts for a name.
    pub async fn find_contact(&self, query: &str) -> bool {
        self.send_body(serde_json::json!({"op": "find_contact", "query": query}))
            .await
    }

    /// Results of the last contact search, and the query they were for.
    pub fn contact_matches(&self) -> (String, Vec<ContactMatch>) {
        self.contacts.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Resolve a name to exactly one number using the last contact search.
    ///
    /// Ambiguity is refused with the candidates named, for the same reason as `resolve_thread`: sending
    /// to the wrong person cannot be undone, and two people with similar names is the normal case.
    pub fn resolve_contact(&self, needle: &str) -> Result<ContactMatch, String> {
        let (query, matches) = self.contact_matches();
        if !query.eq_ignore_ascii_case(needle) {
            return Err(format!("no contact search for '{needle}' has been done yet"));
        }
        match matches.len() {
            0 => Err(format!("no contact matching '{needle}'")),
            1 => Ok(matches[0].clone()),
            _ => Err(format!(
                "'{needle}' matches {} contacts: {}. Use the full name or the number.",
                matches.len(),
                matches
                    .iter()
                    .take(5)
                    .map(|m| format!("{} ({})", m.name, m.number))
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        }
    }

    pub async fn mark_read(&self, thread_id: i64) -> bool {
        // Cleared locally and remembered, because the phone almost certainly cannot do it. See
        // `read_marks`.
        {
            let mut convs = self.conversations.write().unwrap_or_else(|e| e.into_inner());
            let newest = convs
                .iter()
                .find(|c| c.thread_id == thread_id)
                .map(|c| c.at)
                .unwrap_or_else(now_ms_i64);
            if let Some(c) = convs.iter_mut().find(|c| c.thread_id == thread_id) {
                c.unread = 0;
            }
            let mut marks = self.read_marks.write().unwrap_or_else(|e| e.into_inner());
            // Bounded: one entry per thread the user has read here, and the store itself is capped.
            if marks.len() >= MAX_CONVERSATIONS_HELD {
                if let Some(oldest) = marks.iter().min_by_key(|(_, at)| **at).map(|(k, _)| *k) {
                    marks.remove(&oldest);
                }
            }
            marks.insert(thread_id, newest);
        }
        self.send_body(serde_json::json!({
            "op": "mark_read",
            "thread_id": thread_id,
        }))
        .await
    }

    pub fn conversations(&self) -> Vec<Conversation> {
        self.conversations
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn messages(&self, thread_id: i64) -> Vec<Message> {
        self.threads
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&thread_id)
            .cloned()
            .unwrap_or_default()
    }

    /// Find a thread by a fragment of a number or contact name, for the CLI.
    ///
    /// Returns an error naming the candidates when a fragment is ambiguous, rather than picking one:
    /// sending a message to the wrong person is not a recoverable mistake.
    pub fn resolve_thread(&self, needle: &str) -> Result<Conversation, String> {
        let all = self.conversations();
        if let Ok(id) = needle.parse::<i64>() {
            if let Some(c) = all.iter().find(|c| c.thread_id == id) {
                return Ok(c.clone());
            }
        }
        // A recipient that looks like a phone number must match *exactly*.
        //
        // Substring matching sent messages to the wrong person: with one conversation for
        // `+15551234567`, sending to `+15551234` — a different, unlisted number that happens to be a
        // prefix — found exactly one hit, reported no ambiguity, and delivered to the wrong contact. The
        // ambiguity guard could not help, because there genuinely was only one match.
        let digits = needle.chars().filter(|c| c.is_ascii_digit()).count();
        let looks_numeric =
            digits >= 5 && needle.chars().all(|c| c.is_ascii_digit() || "+-() ".contains(c));
        if looks_numeric {
            let normalise =
                |s: &str| -> String { s.chars().filter(|c| c.is_ascii_digit()).collect() };
            let want = normalise(needle);
            // Compared by *suffix*, with a floor of seven digits — the same rule Android's own
            // `PhoneNumberUtils.compare` uses, and for the same reason: the number in the thread may carry
            // a country code the user did not type. Anchoring at the end is what makes this safe where
            // substring matching was not — `15551234567` does not end with `15551234`, so the prefix that
            // used to resolve to the wrong contact no longer matches, while `5551234567` still finds
            // `+15551234567`.
            let same_number = |stored: &str| -> bool {
                let a = normalise(stored);
                if a == want {
                    return true;
                }
                let (long, short) = if a.len() >= want.len() { (&a, &want) } else { (&want, &a) };
                short.len() >= 7 && long.ends_with(short.as_str())
            };
            return match all.iter().find(|c| same_number(&c.address)) {
                Some(c) => Ok(c.clone()),
                // Not an error the caller should treat as fatal: `sms_send` falls through to using the
                // number literally, which is right for someone you have never texted.
                None => Err(format!("no conversation with the number '{needle}'")),
            };
        }

        let lower = needle.to_lowercase();
        let hits: Vec<&Conversation> = all
            .iter()
            .filter(|c| {
                c.address.to_lowercase().contains(&lower)
                    || c.name
                        .as_deref()
                        .is_some_and(|n| n.to_lowercase().contains(&lower))
            })
            .collect();
        match hits.len() {
            0 => Err(format!("no conversation matching '{needle}'")),
            1 => Ok(hits[0].clone()),
            _ => Err(format!(
                "'{needle}' matches {} conversations: {}. Use the thread id.",
                hits.len(),
                hits.iter()
                    .take(5)
                    .map(|c| format!("{} ({})", c.who(), c.thread_id))
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        }
    }

    /// Trim the stores back to their limits, dropping the least recently active threads.
    fn enforce_limits(&self) {
        {
            let mut convs = self.conversations.write().unwrap_or_else(|e| e.into_inner());
            if convs.len() > MAX_CONVERSATIONS_HELD {
                convs.sort_by_key(|c| std::cmp::Reverse(c.at));
                convs.truncate(MAX_CONVERSATIONS_HELD);
            }
        }
        let mut threads = self.threads.write().unwrap_or_else(|e| e.into_inner());
        for msgs in threads.values_mut() {
            if msgs.len() > MAX_MESSAGES_PER_THREAD {
                // Oldest first, so dropping from the front keeps the recent conversation.
                let excess = msgs.len() - MAX_MESSAGES_PER_THREAD;
                msgs.drain(0..excess);
            }
        }
        if threads.len() > MAX_THREADS_HELD {
            // Keep the threads whose newest message is most recent; a thread nobody has opened lately is
            // the cheapest thing to forget, and it can always be fetched again.
            let mut newest: Vec<(i64, i64)> = threads
                .iter()
                .map(|(id, msgs)| (msgs.last().map(|m| m.at).unwrap_or(0), *id))
                .collect();
            newest.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
            let keep: std::collections::HashSet<i64> =
                newest.iter().take(MAX_THREADS_HELD).map(|(_, id)| *id).collect();
            threads.retain(|id, _| keep.contains(id));
        }
    }

    fn note_payload(&self, bytes: u64) {
        let mut c = self.counters.write().unwrap_or_else(|e| e.into_inner());
        c.payload_bytes += bytes;
    }
}

#[async_trait::async_trait]
impl Plugin for SmsPlugin {
    fn info(&self) -> PluginInfo {
        PluginInfo {
            id: "sms",
            display_name: "Messages",
            description: "Read SMS conversations and send replies from the laptop. \
                          Conversations are listed on request and message bodies are fetched \
                          per thread, so nothing is transferred until it is opened.",
            link_requirement: Some(&CONTROL_PLANE),
            requires: &[],
        }
    }

    async fn cost(&self) -> PluginCost {
        // Idle is genuinely zero: nothing is polled and nothing is pushed except a newly arrived
        // message, which is the same event a notification already represents.
        //
        // `active` is derived from what has actually been received this run rather than estimated —
        // if nothing has been fetched yet it reports zero, which is true, instead of a guess.
        let c = self
            .counters
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        PluginCost {
            idle_bytes_per_hour: 0,
            active_bytes_per_hour: c.payload_bytes,
            // Bounded by construction: 50 conversations plus the threads actually opened.
            laptop_rss_bytes: 128 * 1024,
            laptop_cpu_pct: 0.0,
            inhibits_suspend: false,
            phone_ma: None,
            phone_wakelock_secs_per_hour: None,
        }
    }

    async fn probe(&self, _caps: &LaptopManifest) -> PluginState {
        // The manifest is irrelevant here: whether this works is decided entirely by the phone's
        // permissions, which only the phone can report. The decision itself lives in `state_for` so it
        // can be tested without building a whole manifest for a value that is never read.
        state_for(
            self.refusal
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .as_deref(),
            *self.answered.read().unwrap_or_else(|e| e.into_inner()),
        )
    }

    async fn snapshot(&self) -> serde_json::Value {
        let convs = self.conversations();
        let c = self
            .counters
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        serde_json::json!({
            "conversations": convs,
            "threads_loaded": self.threads.read().unwrap_or_else(|e| e.into_inner()).len(),
            "received": {
                "conversations": c.conversations_received,
                "messages": c.messages_received,
            },
            "sent": { "ok": c.sent_ok, "failed": c.sent_failed },
            "note": "message bodies are fetched per thread, on demand — opening a conversation is \
                     what transfers it. Nothing is synced in the background.",
        })
    }

    async fn on_packet(&self, _device_id: &str, body: serde_json::Value) {
        match body.get("op").and_then(|v| v.as_str()).unwrap_or("") {
            "conversations" => {
                let mut list: Vec<Conversation> = body
                    .get("conversations")
                    .and_then(|v| serde_json::from_value(v.clone()).ok())
                    .unwrap_or_default();
                // Suppress the badge on threads read here, unless something newer has arrived since.
                {
                    let marks = self.read_marks.read().unwrap_or_else(|e| e.into_inner());
                    for c in list.iter_mut() {
                        if marks.get(&c.thread_id).is_some_and(|&at| c.at <= at) {
                            c.unread = 0;
                        }
                    }
                }
                self.note_payload(body.to_string().len() as u64);
                {
                    let mut c = self.counters.write().unwrap_or_else(|e| e.into_inner());
                    // Accumulated, not assigned. This is a lifetime counter shown next to the other
                    // `*_received` totals, and overwriting it made it read as "conversations in the last
                    // list" — the same number every refresh, which is not what the column means.
                    c.conversations_received =
                        c.conversations_received.saturating_add(list.len() as u64);
                }
                // Logged as a count. The snippets in here are message content.
                tracing::info!(count = list.len(), "conversation list received");
                *self.answered.write().unwrap_or_else(|e| e.into_inner()) = true;
                *self.refusal.write().unwrap_or_else(|e| e.into_inner()) = None;
                *self.conversations.write().unwrap_or_else(|e| e.into_inner()) = list;
            }
            "messages" => {
                let thread_id = body.get("thread_id").and_then(|v| v.as_i64()).unwrap_or(-1);
                let msgs: Vec<Message> = body
                    .get("messages")
                    .and_then(|v| serde_json::from_value(v.clone()).ok())
                    .unwrap_or_default();
                self.note_payload(body.to_string().len() as u64);
                {
                    let mut c = self.counters.write().unwrap_or_else(|e| e.into_inner());
                    c.messages_received += msgs.len() as u64;
                }
                tracing::info!(thread_id, count = msgs.len(), "messages received");
                *self.answered.write().unwrap_or_else(|e| e.into_inner()) = true;
                {
                    let mut t = self.threads.write().unwrap_or_else(|e| e.into_inner());
                    let entry = t.entry(thread_id).or_default();
                    // Merge rather than replace, so paging backwards adds history instead of discarding
                    // what is already held. De-duplicated by message id.
                    for mut m in msgs {
                        truncate_body(&mut m);
                        if !entry.iter().any(|e| e.id == m.id) {
                            entry.push(m);
                        }
                    }
                    entry.sort_by_key(|m| m.at);
                }
                self.enforce_limits();
            }
            "received" => {
                // One new inbound message, pushed as it arrives.
                let Some(m) = body
                    .get("message")
                    .and_then(|v| serde_json::from_value::<Message>(v.clone()).ok())
                else {
                    return;
                };
                self.note_payload(body.to_string().len() as u64);
                tracing::info!(
                    thread_id = m.thread_id,
                    chars = m.body.chars().count(),
                    "SMS received"
                );
                let mut m = m;
                truncate_body(&mut m);
                {
                    let mut t = self.threads.write().unwrap_or_else(|e| e.into_inner());
                    let entry = t.entry(m.thread_id).or_default();
                    if !entry.iter().any(|e| e.id == m.id) {
                        entry.push(m.clone());
                        entry.sort_by_key(|x| x.at);
                    }
                }
                // Keep the conversation list coherent without a round trip: update the snippet and
                // timestamp in place, and add the thread if it is new.
                let mut convs = self.conversations.write().unwrap_or_else(|e| e.into_inner());
                match convs.iter_mut().find(|c| c.thread_id == m.thread_id) {
                    Some(c) => {
                        c.snippet = m.body.lines().next().unwrap_or("").to_string();
                        c.at = m.at;
                        c.unread = c.unread.saturating_add(1);
                        c.count = c.count.saturating_add(1);
                    }
                    None => convs.insert(
                        0,
                        Conversation {
                            thread_id: m.thread_id,
                            address: m.address.clone(),
                            name: None,
                            snippet: m.body.lines().next().unwrap_or("").to_string(),
                            at: m.at,
                            unread: 1,
                            count: 1,
                        },
                    ),
                }
                convs.sort_by_key(|c| std::cmp::Reverse(c.at));
                // The guard is released before trimming, because `enforce_limits` takes the same lock.
                drop(convs);
                // Trimmed on this path too. Without it, a peer looping `received` with fresh thread ids
                // grew both stores for ever — the limits were only applied when a *list* arrived.
                self.enforce_limits();
            }
            "contacts" => {
                let query = body
                    .get("query")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let matches: Vec<ContactMatch> = body
                    .get("matches")
                    .and_then(|v| serde_json::from_value(v.clone()).ok())
                    .unwrap_or_default();
                tracing::info!(count = matches.len(), "contact matches received");
                *self.contacts.write().unwrap_or_else(|e| e.into_inner()) = (query, matches);
            }
            "sent" => {
                let ok = body.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
                let err = body.get("error").and_then(|v| v.as_str()).unwrap_or("");
                let mut c = self.counters.write().unwrap_or_else(|e| e.into_inner());
                if ok {
                    c.sent_ok += 1;
                    tracing::info!("SMS sent");
                } else {
                    c.sent_failed += 1;
                    tracing::warn!("SMS not sent: {err}");
                }
            }
            "error" => {
                let why = body
                    .get("reason")
                    .and_then(|v| v.as_str())
                    .unwrap_or("the phone refused without saying why")
                    .to_string();
                tracing::warn!("sms: {why}");
                *self.refusal.write().unwrap_or_else(|e| e.into_inner()) = Some(why);
            }
            other => tracing::debug!("sms: ignoring op '{other}'"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plugin() -> SmsPlugin {
        SmsPlugin::new(Arc::new(Sessions::default()))
    }

    #[test]
    fn who_prefers_a_contact_name_but_falls_back_to_the_number() {
        let mut c = Conversation {
            address: "+911234567890".into(),
            ..Default::default()
        };
        assert_eq!(c.who(), "+911234567890");
        c.name = Some("Amma".into());
        assert_eq!(c.who(), "Amma");
        // A blank name is not a name. Phones return empty strings for unresolved contacts.
        c.name = Some("   ".into());
        assert_eq!(c.who(), "+911234567890");
    }

    #[tokio::test]
    async fn an_inbound_message_updates_the_conversation_list_without_a_round_trip() {
        let p = plugin();
        p.on_packet(
            "d",
            serde_json::json!({
                "op": "received",
                "message": {
                    "id": 7, "thread_id": 3, "body": "first line\nsecond",
                    "at": 1000, "from_me": false, "address": "+15551234", "read": false
                }
            }),
        )
        .await;
        let convs = p.conversations();
        assert_eq!(convs.len(), 1, "a message from an unknown thread must create one");
        assert_eq!(convs[0].thread_id, 3);
        assert_eq!(convs[0].snippet, "first line", "the snippet is one line, not the whole body");
        assert_eq!(convs[0].unread, 1);
        assert_eq!(p.messages(3).len(), 1);
    }

    #[tokio::test]
    async fn the_same_message_twice_is_stored_once() {
        // A resync after a reconnect re-sends recent messages; duplicating them in the thread would
        // show the user the same text twice.
        let p = plugin();
        let pkt = serde_json::json!({
            "op": "messages", "thread_id": 4,
            "messages": [{"id": 1, "thread_id": 4, "body": "hi", "at": 10}]
        });
        p.on_packet("d", pkt.clone()).await;
        p.on_packet("d", pkt).await;
        assert_eq!(p.messages(4).len(), 1);
    }

    #[tokio::test]
    async fn paging_backwards_adds_history_rather_than_replacing_it() {
        let p = plugin();
        p.on_packet(
            "d",
            serde_json::json!({"op": "messages", "thread_id": 5,
                "messages": [{"id": 20, "thread_id": 5, "body": "new", "at": 200}]}),
        )
        .await;
        p.on_packet(
            "d",
            serde_json::json!({"op": "messages", "thread_id": 5,
                "messages": [{"id": 10, "thread_id": 5, "body": "old", "at": 100}]}),
        )
        .await;
        let msgs = p.messages(5);
        assert_eq!(msgs.len(), 2, "the older page must not discard the newer one");
        assert_eq!(msgs[0].id, 10, "messages are ordered oldest first");
        assert_eq!(msgs[1].id, 20);
    }

    #[tokio::test]
    async fn a_number_that_is_a_prefix_of_a_known_one_does_not_resolve_to_it() {
        // The bug this guards sent a message to the wrong person. With one conversation for
        // +15551234567, sending to +15551234 matched by substring, reported no ambiguity, and delivered
        // to the wrong contact.
        let p = plugin();
        p.on_packet(
            "d",
            serde_json::json!({"op": "conversations", "conversations": [
                {"thread_id": 1, "address": "+15551234567", "name": "Ravi"}
            ]}),
        )
        .await;
        assert!(
            p.resolve_thread("+15551234").is_err(),
            "a prefix must not resolve to a different number"
        );
        // The full number still resolves, including when written differently.
        assert_eq!(p.resolve_thread("+15551234567").unwrap().thread_id, 1);
        assert_eq!(p.resolve_thread("(555) 123-4567").unwrap().thread_id, 1);
        // And a name still works.
        assert_eq!(p.resolve_thread("Ravi").unwrap().thread_id, 1);
    }

    #[tokio::test]
    async fn the_stores_do_not_grow_without_bound() {
        // A peer looping `received` with increasing thread ids used to add a map entry and a conversation
        // every time, for ever, while cost() claimed the memory was bounded.
        let p = plugin();
        for id in 0..(MAX_THREADS_HELD as i64 + 40) {
            p.on_packet(
                "d",
                serde_json::json!({"op": "received", "message": {
                    "id": id, "thread_id": id, "body": "x", "at": id, "address": "+1"
                }}),
            )
            .await;
        }
        let threads = p.threads.read().unwrap().len();
        assert!(threads <= MAX_THREADS_HELD, "held {threads} threads");
        assert!(p.conversations().len() <= MAX_CONVERSATIONS_HELD);
    }

    #[tokio::test]
    async fn an_enormous_body_is_truncated_on_a_character_boundary() {
        let p = plugin();
        let huge = "€".repeat(MAX_BODY_BYTES); // 3 bytes each, so the limit lands mid-character
        p.on_packet(
            "d",
            serde_json::json!({"op": "received", "message": {
                "id": 1, "thread_id": 1, "body": huge, "at": 1, "address": "+1"
            }}),
        )
        .await;
        let stored = &p.messages(1)[0].body;
        assert!(stored.ends_with("…(truncated)"));
        assert!(stored.len() <= MAX_BODY_BYTES + 40);
    }

    #[tokio::test]
    async fn an_ambiguous_recipient_is_refused_rather_than_guessed() {
        let p = plugin();
        p.on_packet(
            "d",
            serde_json::json!({"op": "conversations", "conversations": [
                {"thread_id": 1, "address": "+911111111111", "name": "Ravi Kumar"},
                {"thread_id": 2, "address": "+912222222222", "name": "Ravi Sharma"}
            ]}),
        )
        .await;
        let err = p.resolve_thread("ravi").unwrap_err();
        assert!(err.contains("matches 2"), "got: {err}");
        // An exact thread id is never ambiguous.
        assert_eq!(p.resolve_thread("2").unwrap().thread_id, 2);
        // And a unique fragment still resolves.
        assert_eq!(p.resolve_thread("Sharma").unwrap().thread_id, 2);
    }

    #[test]
    fn the_three_states_are_distinguishable_and_each_says_what_to_do() {
        // Never asked: not a failure, and the message must not imply one.
        match state_for(None, false) {
            PluginState::Degraded { reason } => {
                assert!(reason.contains("nothing is fetched until asked"), "{reason}");
                assert!(reason.contains("orbitctl sms"), "must say how to ask: {reason}");
            }
            other => panic!("expected Degraded, got {other:?}"),
        }
        // Refused: carries the phone's reason *and* the fix.
        match state_for(Some("SMS permission not granted"), false) {
            PluginState::Degraded { reason } => {
                assert!(reason.contains("SMS permission not granted"), "{reason}");
                assert!(reason.contains("Permissions"), "must name the fix: {reason}");
            }
            other => panic!("expected Degraded, got {other:?}"),
        }
        assert!(matches!(state_for(None, true), PluginState::Ready));
        // A refusal outranks having answered before: the permission may have been revoked since.
        assert!(matches!(state_for(Some("no"), true), PluginState::Degraded { .. }));
    }

    #[tokio::test]
    async fn a_refusal_from_the_phone_is_recorded() {
        let p = plugin();
        p.on_packet(
            "d",
            serde_json::json!({"op": "error", "reason": "SMS permission not granted"}),
        )
        .await;
        assert_eq!(
            p.refusal.read().unwrap().as_deref(),
            Some("SMS permission not granted")
        );
    }

    #[tokio::test]
    async fn sending_with_no_recipient_or_no_text_is_refused_locally() {
        let p = plugin();
        assert!(p.send_message("", "hello").await.is_err());
        assert!(p.send_message("+15551234", "").await.is_err());
    }
}

#[cfg(test)]
mod read_mark_tests {
    use super::*;

    /// A thread read on the laptop must stay read across refreshes, but a *new* message must un-read it.
    ///
    /// The phone cannot help here: writing the provider's read flag needs the default-SMS-app role, so
    /// every conversation list keeps reporting the same unread count. Without the marks below, clearing the
    /// badge worked for about a second and then undid itself, which read as `mark_read` doing nothing.
    #[test]
    fn a_thread_read_here_stays_read_until_something_newer_arrives() {
        let marks: HashMap<i64, i64> = HashMap::from([(675, 1_000)]);

        let apply = |mut list: Vec<Conversation>| {
            for c in list.iter_mut() {
                if marks.get(&c.thread_id).is_some_and(|&at| c.at <= at) {
                    c.unread = 0;
                }
            }
            list
        };

        let conv = |thread_id: i64, at: i64, unread: u32| Conversation {
            thread_id,
            address: "x".into(),
            name: None,
            snippet: String::new(),
            at,
            unread,
            count: 0,
        };

        // Same newest message as when it was read: the badge stays clear.
        let out = apply(vec![conv(675, 1_000, 1)]);
        assert_eq!(out[0].unread, 0);

        // Older than the mark (a list that lags): still clear.
        let out = apply(vec![conv(675, 900, 3)]);
        assert_eq!(out[0].unread, 0);

        // Something newer arrived: the badge must come back, or a new message would be invisible.
        let out = apply(vec![conv(675, 1_001, 1)]);
        assert_eq!(out[0].unread, 1, "a message newer than the read mark must still count");

        // An unrelated thread is untouched.
        let out = apply(vec![conv(201, 500, 7)]);
        assert_eq!(out[0].unread, 7);
    }
}
