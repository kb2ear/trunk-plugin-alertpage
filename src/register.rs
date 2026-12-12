//! Registering a feed: a system with no AlertPage system name asks AlertPage for one. AlertPage
//! keeps the request until it's approved and named there, then adds it to the feeds it accepts.
//! The plugin keeps the request's id and the feed's key (sent once, when it asks) in its data
//! folder, checks on it, and uploads as the feed once AlertPage says it's active.
//!
//! What the card and log show never names the server: only what it answered means.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use trunk_recorder_plugin::Host;

/// Where a request stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    /// Waiting for AlertPage to decide.
    Pending,
    /// Approved and named, not accepted yet (AlertPage's servers are taking it up).
    Approved,
    /// Uploads are accepted.
    Active,
    /// AlertPage declined it.
    Denied,
    /// AlertPage took it back after approving it: its key is no longer accepted.
    Revoked,
}

/// A system's request, as kept in the data folder.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Feed {
    pub id: String,
    pub key: String,
    pub status: Status,
    /// Its AlertPage system name, once approved.
    #[serde(default)]
    pub name: String,
    /// Why it was declined or revoked.
    #[serde(default)]
    pub reason: String,
}

/// Every system's request, by system id (the same across runs and renames).
pub type Feeds = BTreeMap<u32, Feed>;

const FILE: &str = "feeds.json";

pub fn load(dir: &Path) -> Feeds {
    std::fs::read(dir.join(FILE)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// Saved whole, then swapped in: never a half-written file. Only this account may read it: it holds keys.
pub fn save(dir: &Path, feeds: &Feeds) -> std::io::Result<()> {
    let tmp = dir.join(format!("{FILE}.new"));
    std::fs::write(&tmp, serde_json::to_vec_pretty(feeds)?)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(&tmp, dir.join(FILE))
}

/// What a request tells AlertPage about the feed.
#[derive(Clone, Debug, Default)]
pub struct Ask {
    pub contact_name: String,
    pub contact_email: String,
    pub state: String,
    pub area: String,
    pub rr_system: Option<u32>,
    pub rr_site: Option<u32>,
    pub hostname: String,
    pub trunkpro_version: String,
    pub short_name: String,
    pub system_kind: String,
    pub system_label: String,
}

/// What checking on a request found.
#[derive(Debug, PartialEq)]
pub enum Checked {
    Now(Feed),
    /// AlertPage has no such request (cleared there): ask again.
    Gone,
}

pub struct Client {
    agent: ureq::Agent,
    url: String,
}

impl Client {
    pub fn new(url: &str) -> Client {
        let agent = ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(20)))
            .timeout_global(Some(Duration::from_secs(60)))
            .http_status_as_error(false)
            .user_agent(concat!("trunk-pro-alertpage/", env!("CARGO_PKG_VERSION")))
            .build()
            .into();
        Client { agent, url: url.to_string() }
    }

    fn post(&self, form: &[(&str, &str)]) -> Result<(u16, serde_json::Value), String> {
        let mut resp = match self.agent.post(&self.url).send_form(form.iter().copied()) {
            Ok(r) => r,
            Err(ureq::Error::Timeout(_)) => return Err("AlertPage didn't answer in time".into()),
            Err(_) => return Err("couldn't reach AlertPage".into()),
        };
        let status = resp.status().as_u16();
        let body = resp.body_mut().read_to_string().unwrap_or_default();
        let json = serde_json::from_str(&body).map_err(|_| format!("AlertPage answered unexpectedly (HTTP {status})"))?;
        Ok((status, json))
    }

    /// Ask for a feed: the request's id, and the feed's key (AlertPage sends it this once).
    pub fn register(&self, a: &Ask) -> Result<Feed, String> {
        let (rr_system, rr_site) = (a.rr_system.map(|n| n.to_string()).unwrap_or_default(), a.rr_site.map(|n| n.to_string()).unwrap_or_default());
        let (status, j) = self.post(&[
            ("action", "register"),
            ("contact_name", &a.contact_name),
            ("contact_email", &a.contact_email),
            ("state", &a.state),
            ("area", &a.area),
            ("rr_system", &rr_system),
            ("rr_site", &rr_site),
            ("hostname", &a.hostname),
            ("trunkpro_version", &a.trunkpro_version),
            ("plugin_version", env!("CARGO_PKG_VERSION")),
            ("short_name", &a.short_name),
            ("system_kind", &a.system_kind),
            ("system_label", &a.system_label),
        ])?;
        let text = |k: &str| j.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
        match status {
            200 if !text("id").is_empty() && !text("key").is_empty() => {
                Ok(Feed { id: text("id"), key: text("key"), status: Status::Pending, name: String::new(), reason: String::new() })
            }
            // Its own words here are ours (a field it refused, or too many requests): safe to show.
            400 | 429 => Err(format!("AlertPage refused the request: {}", text("error"))),
            _ => Err(format!("AlertPage answered unexpectedly (HTTP {status})")),
        }
    }

    /// Where a request stands now.
    pub fn check(&self, f: &Feed) -> Result<Checked, String> {
        let (status, j) = self.post(&[("action", "status"), ("id", &f.id), ("key", &f.key)])?;
        let text = |k: &str| j.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
        if status == 404 {
            return Ok(Checked::Gone);
        }
        if status != 200 {
            return Err(format!("AlertPage answered unexpectedly (HTTP {status})"));
        }
        let mut now = f.clone();
        match text("status").as_str() {
            "pending" => now.status = Status::Pending,
            "denied" => (now.status, now.reason) = (Status::Denied, text("reason")),
            "revoked" => (now.status, now.reason) = (Status::Revoked, text("reason")),
            "approved" => {
                now.name = text("system");
                let active = j.get("active").and_then(|v| v.as_bool()).unwrap_or(false);
                now.status = if active { Status::Active } else { Status::Approved };
                if now.name.is_empty() {
                    return Err("AlertPage approved the feed but sent no name".into());
                }
            }
            _ => return Err("AlertPage answered unexpectedly".into()),
        }
        Ok(Checked::Now(now))
    }
}

/// A system that registers: its id, the short name to say in the log, and what to ask with.
pub struct Registering {
    pub id: u32,
    pub short_name: String,
    pub ask: Ask,
}

/// The thread that asks for feeds and checks on them until each is active or declined.
pub struct Registrar {
    stop: Arc<(Mutex<bool>, Condvar)>,
    thread: Option<JoinHandle<()>>,
}

impl Registrar {
    /// Starts at once (a first round right away), then every `every`.
    pub fn start(host: Host, client: Client, dir: PathBuf, feeds: Arc<Mutex<Feeds>>, systems: Vec<Registering>, every: Duration) -> Registrar {
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let flag = stop.clone();
        let thread = std::thread::spawn(move || {
            let warned = AtomicBool::new(false);
            loop {
                let done = round(&host, &client, &dir, &feeds, &systems, &warned);
                if done {
                    return;
                }
                let (lock, cv) = &*flag;
                let stopped = lock.lock().unwrap();
                let (stopped, _) = cv.wait_timeout_while(stopped, every, |s| !*s).unwrap();
                if *stopped {
                    return;
                }
            }
        });
        Registrar { stop, thread: Some(thread) }
    }

    /// Stops it after the round under way (bounded by the client's timeouts).
    pub fn stop(&mut self) {
        let (lock, cv) = &*self.stop;
        *lock.lock().unwrap() = true;
        cv.notify_all();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// One round: ask for each feed not asked for yet, check each waiting. True when none is left
/// to wait for (each active or declined).
fn round(host: &Host, client: &Client, dir: &Path, feeds: &Mutex<Feeds>, systems: &[Registering], warned: &AtomicBool) -> bool {
    let mut waiting = false;
    for s in systems {
        let had = feeds.lock().unwrap().get(&s.id).cloned();
        let now = match &had {
            None => match client.register(&s.ask) {
                Ok(f) => {
                    host.info(format!("{}: asked AlertPage for a feed; uploads start once it's approved", s.short_name));
                    Some(f)
                }
                Err(e) => {
                    host.warn(format!("{}: couldn't ask AlertPage for a feed ({e}); trying again later", s.short_name));
                    waiting = true;
                    continue;
                }
            },
            Some(f) if matches!(f.status, Status::Active | Status::Denied | Status::Revoked) => continue,
            Some(f) => match client.check(f) {
                Ok(Checked::Now(n)) => Some(n),
                Ok(Checked::Gone) => {
                    host.warn(format!("{}: AlertPage has no record of this feed's request; asking again", s.short_name));
                    None
                }
                Err(e) => {
                    if !warned.swap(true, Ordering::Relaxed) {
                        host.warn(format!("{}: couldn't check on the feed ({e}); trying again later", s.short_name));
                    }
                    waiting = true;
                    continue;
                }
            },
        };
        if now.as_ref() != had.as_ref() {
            if let Some(n) = &now {
                match n.status {
                    Status::Pending => {}
                    Status::Approved => host.info(format!("{}: AlertPage approved the feed as {}; uploads start once it's active", s.short_name, n.name)),
                    Status::Active => host.info(format!("{}: the feed is active: uploading as {}", s.short_name, n.name)),
                    Status::Denied => host.warn(format!("{}: AlertPage declined the feed{}", s.short_name, because(&n.reason))),
                    Status::Revoked => host.warn(revoked(&s.short_name, n)),
                }
            }
            let mut all = feeds.lock().unwrap();
            match &now {
                Some(n) => all.insert(s.id, n.clone()),
                None => all.remove(&s.id),
            };
            if let Err(e) = save(dir, &all) {
                host.warn(format!("couldn't save the feeds' state: {e}"));
            }
        }
        if now.as_ref().is_none_or(|n| matches!(n.status, Status::Pending | Status::Approved)) {
            waiting = true;
        }
    }
    !waiting
}

/// ": <reason>", or nothing when there's none.
pub fn because(reason: &str) -> String {
    if reason.is_empty() { String::new() } else { format!(": {reason}") }
}

/// What the log says when a feed is found revoked.
pub fn revoked(short_name: &str, f: &Feed) -> String {
    format!("{short_name}: AlertPage revoked the feed {}{}; not uploading it any more", f.name, because(&f.reason))
}

/// After AlertPage refused a registered feed's key: how the feed stands now, saved. It's checked
/// as a waiting one is; one it has no record of is taken as revoked (it can't be uploaded as
/// either way). `None` when AlertPage couldn't be asked: nothing is changed then.
pub fn recheck(host: &Host, client: &Client, dir: &Path, feeds: &Mutex<Feeds>, id: u32, short_name: &str) -> Option<Feed> {
    let had = feeds.lock().unwrap().get(&id).cloned()?;
    let now = match client.check(&had) {
        Ok(Checked::Now(n)) => n,
        Ok(Checked::Gone) => Feed { status: Status::Revoked, reason: "AlertPage has no record of it".into(), ..had.clone() },
        Err(_) => return None,
    };
    if now != had {
        match now.status {
            Status::Revoked => host.warn(revoked(short_name, &now)),
            s => host.info(format!("{short_name}: AlertPage refused the feed's key; it says the feed is {}", format!("{s:?}").to_lowercase())),
        }
        let mut all = feeds.lock().unwrap();
        all.insert(id, now.clone());
        if let Err(e) = save(dir, &all) {
            host.warn(format!("couldn't save the feeds' state: {e}"));
        }
    }
    Some(now)
}

/// This computer's name, to tell AlertPage which node asks.
pub fn hostname() -> String {
    ["/proc/sys/kernel/hostname", "/etc/hostname"]
        .iter()
        .find_map(|p| std::fs::read_to_string(p).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()))
        .or_else(|| std::env::var("COMPUTERNAME").ok())
        .or_else(|| std::env::var("HOSTNAME").ok())
        .unwrap_or_default()
}
