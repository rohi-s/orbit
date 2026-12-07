//! Send a link to the other device and have it open there.
//!
//! ## Opening a URL is the one operation here that needs care
//!
//! `xdg-open` will launch a handler for whatever it is given, and a URL arriving over the network is
//! untrusted input. `file://` would open local files, `javascript:` and `data:` are script-injection
//! shapes, and a bare path with no scheme is ambiguous. So only `http` and `https` are opened, and
//! anything else is refused with a reason rather than passed on and hoped for.
//!
//! ## The browser extension is not required
//!
//! Receiving works with nothing installed, because `xdg-open` is what the desktop already uses. The
//! extension exists only to *capture* the current tab, which is the one thing a daemon cannot see.

use std::collections::VecDeque;
use std::sync::{Arc, RwLock};

use serde::{Deserialize, Serialize};

use super::{Plugin, PluginCost, PluginInfo, PluginState};
use crate::capability::LaptopManifest;
use crate::protocol::session::Sessions;
use crate::protocol::Packet;
use crate::transport::CONTROL_PLANE;

/// How many recent links to remember, both directions.
const KEEP: usize = 100;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Link {
    pub url: String,
    #[serde(default)]
    pub title: String,
    /// Unix ms.
    #[serde(default)]
    pub at: i64,
    /// "phone" or "laptop" — where it came from.
    #[serde(default)]
    pub from: String,
    /// Whether it was actually opened here.
    #[serde(default)]
    pub opened: bool,
}

/// Is this a URL we are willing to hand to `xdg-open`?
///
/// Allow-list, not a block-list. A block-list of dangerous schemes is a list you will always be one
/// entry behind on, and the set of schemes worth sending between two devices is genuinely just these two.
pub fn safe_to_open(url: &str) -> Result<(), String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err("no URL".into());
    }
    if trimmed.len() > 4096 {
        return Err("that URL is implausibly long".into());
    }
    // Control characters would let a URL smuggle a newline past a naive consumer, and no legitimate URL
    // contains them.
    if trimmed.chars().any(|c| c.is_control()) {
        return Err("the URL contains control characters".into());
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        // A scheme alone is not a URL.
        let rest = &trimmed[trimmed.find("//").map(|i| i + 2).unwrap_or(0)..];
        if rest.trim().is_empty() {
            return Err("that URL has no host".into());
        }
        return Ok(());
    }
    let scheme = lower.split(':').next().unwrap_or("");
    Err(format!(
        "only http and https links are opened, not '{}' — a link that can open local files or run \
         script is not something to accept over the network",
        if scheme.is_empty() || scheme == lower {
            "no scheme"
        } else {
            scheme
        }
    ))
}

pub struct LinksPlugin {
    peers: Arc<Sessions>,
    desktop: Arc<crate::integration::desktop_notify::DesktopNotifier>,
    recent: RwLock<VecDeque<Link>>,
    /// Open a received link immediately, rather than only listing it.
    auto_open: std::sync::atomic::AtomicBool,
    received: std::sync::atomic::AtomicU64,
    sent: std::sync::atomic::AtomicU64,
}

impl LinksPlugin {
    pub fn new(
        peers: Arc<Sessions>,
        desktop: Arc<crate::integration::desktop_notify::DesktopNotifier>,
    ) -> Self {
        Self {
            peers,
            desktop,
            recent: RwLock::new(VecDeque::new()),
            // On by default: "send this tab to my laptop" that does not open the tab is a worse feature
            // than one that does, and the allow-list is what makes it safe rather than the friction.
            auto_open: std::sync::atomic::AtomicBool::new(true),
            received: std::sync::atomic::AtomicU64::new(0),
            sent: std::sync::atomic::AtomicU64::new(0),
        }
    }

    pub fn set_auto_open(&self, on: bool) {
        self.auto_open
            .store(on, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn auto_open(&self) -> bool {
        self.auto_open.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn recent(&self) -> Vec<Link> {
        self.recent
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect()
    }

    fn remember(&self, link: Link) {
        let mut r = self.recent.write().unwrap_or_else(|e| e.into_inner());
        r.push_front(link);
        while r.len() > KEEP {
            r.pop_back();
        }
    }

    /// Send a link to the phone.
    pub async fn send(&self, url: &str, title: &str) -> Result<(), String> {
        // Checked before sending as well as on receipt. Refusing here means the user finds out
        // immediately, from the device they are looking at.
        safe_to_open(url)?;
        let sessions = self.peers.list().await;
        let Some(s) = sessions.first() else {
            return Err("the phone is not connected".into());
        };
        let ok = s
            .send(Packet::Plugin {
                plugin: "links".into(),
                body: serde_json::json!({"op": "open", "url": url, "title": title}),
            })
            .await;
        if !ok {
            return Err("could not send to the phone".into());
        }
        self.sent.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.remember(Link {
            url: url.to_string(),
            title: title.to_string(),
            at: now_ms(),
            from: "laptop".into(),
            opened: false,
        });
        tracing::info!("sent a link to the phone");
        Ok(())
    }

    /// Open a URL here.
    async fn open_locally(&self, url: &str) -> Result<(), String> {
        safe_to_open(url)?;
        // The *trimmed* string, which is what was validated. Checking `trimmed` and then launching `url`
        // meant a trailing newline passed the control-character test — `trim` had already removed it —
        // and was then handed to the handler anyway. Validate and act on the same bytes.
        let url = url.trim();
        let status = tokio::process::Command::new("xdg-open")
            .arg(url)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .await
            .map_err(|e| format!("cannot run xdg-open: {e}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("xdg-open exited {}", status.code().unwrap_or(-1)))
        }
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[async_trait::async_trait]
impl Plugin for LinksPlugin {
    fn info(&self) -> PluginInfo {
        PluginInfo {
            id: "links",
            display_name: "Links",
            description: "Open a link from the phone here, or send one there. Only http and https \
                          are accepted, so a link cannot open local files or run script.",
            link_requirement: Some(&CONTROL_PLANE),
            requires: &[],
        }
    }

    async fn cost(&self) -> PluginCost {
        PluginCost {
            idle_bytes_per_hour: 0,
            active_bytes_per_hour: 400,
            laptop_rss_bytes: 32 * 1024,
            laptop_cpu_pct: 0.0,
            inhibits_suspend: false,
            phone_ma: None,
            phone_wakelock_secs_per_hour: None,
        }
    }

    async fn probe(&self, _caps: &LaptopManifest) -> PluginState {
        // Receiving needs xdg-open, which is what makes this work with no browser extension at all.
        if tokio::process::Command::new("sh")
            .arg("-c")
            .arg("command -v xdg-open")
            .output()
            .await
            .map(|o| o.stdout.is_empty())
            .unwrap_or(true)
        {
            return PluginState::Degraded {
                reason: "xdg-open is not installed, so links from the phone can be listed but not \
                         opened. Install xdg-utils."
                    .into(),
            };
        }
        PluginState::Ready
    }

    async fn snapshot(&self) -> serde_json::Value {
        serde_json::json!({
            "recent": self.recent(),
            "auto_open": self.auto_open(),
            "received": self.received.load(std::sync::atomic::Ordering::Relaxed),
            "sent": self.sent.load(std::sync::atomic::Ordering::Relaxed),
        })
    }

    async fn on_packet(&self, _device_id: &str, body: serde_json::Value) {
        match body.get("op").and_then(|v| v.as_str()).unwrap_or("") {
            "open" => {
                let url = body.get("url").and_then(|v| v.as_str()).unwrap_or("");
                let title = body
                    .get("title")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                self.received
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);

                if let Err(why) = safe_to_open(url) {
                    // Refused, recorded, and said out loud: silently dropping a link the user just sent
                    // from their phone would look like the feature not working.
                    tracing::warn!("refused a link from the phone: {why}");
                    self.desktop
                        .post_local("Link refused", &format!("{why}\n{url}"), "link", None)
                        .await;
                    self.remember(Link {
                        url: url.to_string(),
                        title,
                        at: now_ms(),
                        from: "phone".into(),
                        opened: false,
                    });
                    return;
                }

                let opened = if self.auto_open() {
                    match self.open_locally(url).await {
                        Ok(()) => {
                            tracing::info!("opened a link from the phone");
                            true
                        }
                        Err(e) => {
                            tracing::warn!("could not open the link: {e}");
                            self.desktop
                                .post_local("Could not open the link", &e, "link", None)
                                .await;
                            false
                        }
                    }
                } else {
                    self.desktop
                        .post_local(
                            "Link from your phone",
                            &format!(
                                "{}\n{url}",
                                if title.is_empty() { "Not opened automatically" } else { &title }
                            ),
                            "link",
                            None,
                        )
                        .await;
                    false
                };
                self.remember(Link {
                    url: url.to_string(),
                    title,
                    at: now_ms(),
                    from: "phone".into(),
                    opened,
                });
            }
            other => tracing::debug!("links: ignoring op '{other}'"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_and_https_are_accepted() {
        assert!(safe_to_open("https://example.com/a?b=c#d").is_ok());
        assert!(safe_to_open("http://192.168.1.5:8080/page").is_ok());
        assert!(safe_to_open("  https://example.com  ").is_ok());
        assert!(safe_to_open("HTTPS://EXAMPLE.COM").is_ok());
    }

    #[test]
    fn schemes_that_could_do_damage_are_refused() {
        // The reason the check is an allow-list. Each of these would be handed to a desktop handler by
        // xdg-open, and each is a different way to do something the user did not ask for.
        for bad in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:text/html,<script>x</script>",
            "smb://server/share",
            "ssh://host",
            "tel:+123",
            "mailto:a@b.c",
            "vnc://host",
        ] {
            let err = safe_to_open(bad).unwrap_err();
            assert!(err.contains("only http and https"), "{bad} was not refused: {err}");
        }
    }

    #[test]
    fn a_scheme_with_no_host_is_not_a_url() {
        assert!(safe_to_open("https://").is_err());
        assert!(safe_to_open("http:// ").is_err());
    }

    #[test]
    fn a_bare_path_or_word_is_refused_rather_than_guessed_at() {
        // Guessing a scheme is how "example.com" becomes a search, or worse a local path.
        assert!(safe_to_open("example.com").is_err());
        assert!(safe_to_open("/etc/passwd").is_err());
        assert!(safe_to_open("").is_err());
    }

    #[test]
    fn what_is_validated_is_what_is_opened() {
        // `trim` runs inside `safe_to_open`, so a URL with surrounding whitespace passes validation. The
        // caller must therefore use the trimmed form too, or the two disagree about what was checked.
        assert!(safe_to_open("  https://example.com/x  ").is_ok());
        assert_eq!("  https://example.com/x  ".trim(), "https://example.com/x");
    }

    #[test]
    fn control_characters_cannot_be_smuggled_through() {
        // A newline in a URL is how one message becomes two for anything line-oriented downstream.
        assert!(safe_to_open("https://example.com/\nX-Evil: 1").is_err());
        assert!(safe_to_open("https://example.com/\0").is_err());
    }

    #[test]
    fn an_absurdly_long_url_is_refused() {
        let long = format!("https://example.com/{}", "a".repeat(5000));
        assert!(safe_to_open(&long).is_err());
    }
}
