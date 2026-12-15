//! Registering a feed: a system with no AlertPage system name asks AlertPage for one. AlertPage
//! keeps the request until it's approved and named there, then adds it to the feeds it accepts.
//! The plugin keeps the request's id and the feed's key (sent once, when it asks) in its data
//! folder, checks on it, and uploads as the feed once AlertPage says it's active.
//!
//! A system with a name and key typed in by hand can hand them over instead ("adopt"): AlertPage
//! then knows this node uploads that feed, and a change made there (a new name, a new key) reaches
//! it as a registered feed's does. Every active feed is checked on twice a day, and at once when
//! AlertPage refuses its key.
//!
//! What the card and log show never names the server: only what it answered means.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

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
    /// Adopted: the name and key typed in by hand that it took over (typed in differently, it's
    /// adopted again).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adopted: Option<Pair>,
}

/// An AlertPage system name and its key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pair {
    pub name: String,
    pub key: String,
}

impl Feed {
    /// The name and key it uploads with.
    pub fn pair(&self) -> (String, String) {
        (self.name.clone(), self.key.clone())
    }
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

/// Why a name and key weren't adopted.
#[derive(Debug, PartialEq)]
pub enum NotAdopted {
    /// AlertPage doesn't have that name with that key (or can't adopt at all): not asked again
    /// this run.
    Refused(String),
    /// Couldn't ask: tried again later.
    Later(String),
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
                Ok(Feed { id: text("id"), key: text("key"), status: Status::Pending, name: String::new(), reason: String::new(), adopted: None })
            }
            // Its own words here are ours (a field it refused, or too many requests): safe to show.
            400 | 429 => Err(format!("AlertPage refused the request: {}", text("error"))),
            _ => Err(format!("AlertPage answered unexpectedly (HTTP {status})")),
        }
    }

    /// Hand over a name and key typed in by hand: an active feed from then on.
    pub fn adopt(&self, a: &Ask, typed: &Pair) -> Result<Feed, NotAdopted> {
        let (rr_system, rr_site) = (a.rr_system.map(|n| n.to_string()).unwrap_or_default(), a.rr_site.map(|n| n.to_string()).unwrap_or_default());
        let (status, j) = self
            .post(&[
                ("action", "adopt"),
                ("system", &typed.name),
                ("key", &typed.key),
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
            ])
            .map_err(NotAdopted::Later)?;
        let text = |k: &str| j.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
        match status {
            200 if !text("id").is_empty() && !text("system").is_empty() && !text("key").is_empty() => {
                Ok(Feed { id: text("id"), key: text("key"), status: Status::Active, name: text("system"), reason: String::new(), adopted: Some(typed.clone()) })
            }
            400 => Err(NotAdopted::Refused(text("error"))),
            429 => Err(NotAdopted::Later("too many requests".into())),
            // One that doesn't adopt yet (404), or answers some other way: not asked again this run.
            _ => Err(NotAdopted::Refused(format!("AlertPage can't take it over (HTTP {status})"))),
        }
    }

    /// Where a request stands now. `refused`: AlertPage just refused its key (so a change made
    /// there is told at once).
    pub fn check(&self, f: &Feed, refused: bool) -> Result<Checked, String> {
        let (status, j) = self.post(&[("action", "status"), ("id", &f.id), ("key", &f.key), ("refused", if refused { "1" } else { "0" })])?;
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
                // A new key, once AlertPage has changed it (an older one doesn't send it).
                if !text("key").is_empty() {
                    now.key = text("key");
                }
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

/// A system that registers (or adopts): its id, the short name to say in the log, and what to ask
/// with.
pub struct Registering {
    pub id: u32,
    pub short_name: String,
    pub ask: Ask,
    /// Adopts this name and key typed in by hand, rather than asking for a feed.
    pub adopt: Option<Pair>,
}

/// The thread that asks for feeds (or adopts them), checks on each waiting one every `every`, and
/// on each active one every `active_every`.
pub struct Registrar {
    stop: Arc<(Mutex<bool>, Condvar)>,
    thread: Option<JoinHandle<()>>,
}

impl Registrar {
    /// Starts at once (a first round right away), then every `every`.
    pub fn start(
        host: Host,
        client: Client,
        dir: PathBuf,
        feeds: Arc<Mutex<Feeds>>,
        systems: Vec<Registering>,
        every: Duration,
        active_every: Duration,
    ) -> Registrar {
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let flag = stop.clone();
        let thread = std::thread::spawn(move || {
            let mut r = Round { warned: AtomicBool::new(false), checked: HashMap::new(), gave_up: HashSet::new(), active_every };
            loop {
                r.run(&host, &client, &dir, &feeds, &systems);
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

/// What the thread keeps between rounds.
struct Round {
    warned: AtomicBool,
    /// When each active feed was last checked on.
    checked: HashMap<u32, Instant>,
    /// Systems whose name and key AlertPage wouldn't adopt: not asked again this run.
    gave_up: HashSet<u32>,
    active_every: Duration,
}

impl Round {
    /// Ask for (or adopt) each feed not asked for yet, check each waiting one, and each active one
    /// that's due.
    fn run(&mut self, host: &Host, client: &Client, dir: &Path, feeds: &Mutex<Feeds>, systems: &[Registering]) {
        for s in systems {
            if let Some(now) = self.one(host, client, s, feeds) {
                let mut all = feeds.lock().unwrap();
                match now {
                    Some(n) => all.insert(s.id, n),
                    None => all.remove(&s.id),
                };
                if let Err(e) = save(dir, &all) {
                    host.warn(format!("couldn't save the feeds' state: {e}"));
                }
            }
        }
    }

    /// A system with a name and key typed in: hand them over (once a run, if AlertPage won't).
    fn adopt(&mut self, host: &Host, client: &Client, s: &Registering) -> Option<Option<Feed>> {
        let typed = s.adopt.as_ref()?;
        if self.gave_up.contains(&s.id) {
            return None;
        }
        match client.adopt(&s.ask, typed) {
            Ok(f) => {
                host.info(format!("{}: AlertPage keeps {} up to date from now on", s.short_name, typed.name));
                if f.pair() != (typed.name.clone(), typed.key.clone()) {
                    host.info(changed(&s.short_name, &Feed { name: typed.name.clone(), key: typed.key.clone(), ..f.clone() }, &f));
                }
                self.checked.insert(s.id, Instant::now());
                Some(Some(f))
            }
            Err(NotAdopted::Refused(why)) => {
                host.info(format!("{}: AlertPage can't keep {} up to date ({why}); uploading it as typed", s.short_name, typed.name));
                self.gave_up.insert(s.id);
                None
            }
            Err(NotAdopted::Later(e)) => {
                if !self.warned.swap(true, Ordering::Relaxed) {
                    host.warn(format!("{}: couldn't hand {} over to AlertPage ({e}); trying again later", s.short_name, typed.name));
                }
                None
            }
        }
    }

    /// One system: `Some(new state)` when it changed (`Some(None)`: forget its feed).
    fn one(&mut self, host: &Host, client: &Client, s: &Registering, feeds: &Mutex<Feeds>) -> Option<Option<Feed>> {
        let had = feeds.lock().unwrap().get(&s.id).cloned();
        let warned = &self.warned;
        let now = match &had {
            None if s.adopt.is_some() => return self.adopt(host, client, s),
            None => match client.register(&s.ask) {
                Ok(f) => {
                    host.info(format!("{}: asked AlertPage for a feed; uploads start once it's approved", s.short_name));
                    Some(f)
                }
                Err(e) => {
                    host.warn(format!("{}: couldn't ask AlertPage for a feed ({e}); trying again later", s.short_name));
                    return None;
                }
            },
            Some(f) if matches!(f.status, Status::Denied | Status::Revoked) => return None,
            Some(f) if f.status == Status::Active => {
                // The first check comes a period after start (a refused key asks at once anyway).
                let at = *self.checked.entry(s.id).or_insert_with(Instant::now);
                if at.elapsed() < self.active_every {
                    return None;
                }
                self.checked.insert(s.id, Instant::now());
                return match client.check(f, false) {
                    Ok(Checked::Now(n)) if n != *f => {
                        tell(host, &s.short_name, f, &n);
                        Some(Some(n))
                    }
                    Ok(Checked::Now(_)) | Err(_) => None,
                    Ok(Checked::Gone) => gone(host, &s.short_name, f).map(Some).or(Some(None)),
                };
            }
            Some(f) => match client.check(f, false) {
                Ok(Checked::Now(n)) => Some(n),
                Ok(Checked::Gone) => {
                    host.warn(format!("{}: AlertPage has no record of this feed's request; asking again", s.short_name));
                    None
                }
                Err(e) => {
                    if !warned.swap(true, Ordering::Relaxed) {
                        host.warn(format!("{}: couldn't check on the feed ({e}); trying again later", s.short_name));
                    }
                    return None;
                }
            },
        };
        if now.as_ref() == had.as_ref() {
            return None;
        }
        if let Some(n) = &now {
            match n.status {
                Status::Pending => {}
                Status::Approved => host.info(format!("{}: AlertPage approved the feed as {}; uploads start once it's active", s.short_name, n.name)),
                Status::Active if n.adopted.is_some() => {}
                Status::Active => host.info(format!("{}: the feed is active: uploading as {}", s.short_name, n.name)),
                Status::Denied => host.warn(format!("{}: AlertPage declined the feed{}", s.short_name, because(&n.reason))),
                Status::Revoked => host.warn(revoked(&s.short_name, n)),
            }
        }
        Some(now)
    }
}

/// What the log says when AlertPage changed an active feed's name or key.
pub fn changed(short_name: &str, had: &Feed, now: &Feed) -> String {
    match (had.name != now.name, had.key != now.key) {
        (true, true) => format!("{short_name}: AlertPage renamed the feed {} to {}, with a new key", had.name, now.name),
        (true, false) => format!("{short_name}: AlertPage renamed the feed {} to {}", had.name, now.name),
        _ => format!("{short_name}: AlertPage gave the feed {} a new key", now.name),
    }
}

/// An active feed's change, told in the log.
fn tell(host: &Host, short_name: &str, had: &Feed, now: &Feed) {
    match now.status {
        Status::Revoked => host.warn(revoked(short_name, now)),
        Status::Active if had.pair() != now.pair() => host.info(changed(short_name, had, now)),
        Status::Active => {}
        s => host.info(format!("{short_name}: AlertPage says the feed is {}", format!("{s:?}").to_lowercase())),
    }
}

/// An active feed AlertPage has no record of: a registered one is taken as revoked (it can't be
/// uploaded as either way); an adopted one is let go (`None`), and the name and key typed in are
/// used again.
fn gone(host: &Host, short_name: &str, f: &Feed) -> Option<Feed> {
    if let Some(typed) = &f.adopted {
        host.info(format!("{short_name}: AlertPage no longer keeps {} up to date; uploading {} as typed", f.name, typed.name));
        return None;
    }
    let n = Feed { status: Status::Revoked, reason: "AlertPage has no record of it".into(), ..f.clone() };
    host.warn(revoked(short_name, &n));
    Some(n)
}

/// ": <reason>", or nothing when there's none.
pub fn because(reason: &str) -> String {
    if reason.is_empty() { String::new() } else { format!(": {reason}") }
}

/// What the log says when a feed is found revoked.
pub fn revoked(short_name: &str, f: &Feed) -> String {
    format!("{short_name}: AlertPage revoked the feed {}{}; not uploading it any more", f.name, because(&f.reason))
}

/// After AlertPage refused an active feed's key: how the feed stands now, saved (renamed or
/// re-keyed, revoked, or for an adopted one let go: `Some(None)`). `None` when AlertPage couldn't
/// be asked: nothing is changed then.
pub fn recheck(host: &Host, client: &Client, dir: &Path, feeds: &Mutex<Feeds>, id: u32, short_name: &str) -> Option<Option<Feed>> {
    let had = feeds.lock().unwrap().get(&id).cloned()?;
    let now = match client.check(&had, true) {
        Ok(Checked::Now(n)) => Some(n),
        Ok(Checked::Gone) => gone(host, short_name, &had),
        Err(_) => return None,
    };
    if now.as_ref() != Some(&had) {
        if let Some(n) = &now {
            tell(host, short_name, &had, n);
        }
        let mut all = feeds.lock().unwrap();
        match &now {
            Some(n) => all.insert(id, n.clone()),
            None => all.remove(&id),
        };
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use trunk_recorder_plugin::testing::{self, MockServer, Request};

    fn form(req: &Request) -> HashMap<String, String> {
        String::from_utf8_lossy(&req.body)
            .split('&')
            .filter_map(|kv| kv.split_once('='))
            .map(|(k, v)| (k.to_string(), v.replace("%2D", "-").replace('+', " ")))
            .collect()
    }

    /// The twice-daily check: an adopted feed renamed at AlertPage is renamed here, said once; an
    /// unchanged one is left be; one AlertPage forgot is let go (back to the name typed in).
    #[test]
    fn active_feeds_are_checked_each_period_and_follow_alertpage() {
        let answer = Arc::new(Mutex::new(json!({ "status": "approved", "system": "ex-nj-hand", "key": "k1", "active": true })));
        let a = answer.clone();
        let server = MockServer::start(move |req: &Request| match form(req).get("action").map(String::as_str) {
            Some("adopt") => (200, json!({ "id": "adp1", "status": "approved", "system": "ex-nj-hand", "key": "k1", "active": true }).to_string()),
            Some("status") if a.lock().unwrap().is_null() => (404, "{}".into()),
            Some("status") => (200, a.lock().unwrap().to_string()),
            _ => (400, "{}".into()),
        });
        let dir = testing::temp_dir("alertpage-round");
        let (host, seen) = testing::capture();
        let client = Client::new(&format!("{}/register.php", server.url()));
        let feeds = Mutex::new(Feeds::new());
        let typed = Pair { name: "ex-nj-hand".into(), key: "k1".into() };
        let systems = [Registering { id: 9, short_name: "mcnj".into(), ask: Ask::default(), adopt: Some(typed.clone()) }];
        let mut r = Round { warned: AtomicBool::new(false), checked: HashMap::new(), gave_up: HashSet::new(), active_every: Duration::ZERO };
        let statuses = || server.requests().iter().filter(|q| form(q).get("action").map(String::as_str) == Some("status")).count();

        r.run(&host, &client, &dir, &feeds, &systems);
        assert_eq!(feeds.lock().unwrap()[&9].adopted, Some(typed.clone()));
        r.run(&host, &client, &dir, &feeds, &systems);
        assert_eq!(statuses(), 1, "checked when due");
        assert_eq!(feeds.lock().unwrap()[&9].name, "ex-nj-hand");

        *answer.lock().unwrap() = json!({ "status": "approved", "system": "ex-nj-new", "key": "k2", "active": true });
        r.run(&host, &client, &dir, &feeds, &systems);
        assert_eq!(feeds.lock().unwrap()[&9].pair(), ("ex-nj-new".into(), "k2".into()));
        assert_eq!(load(&dir)[&9].pair(), ("ex-nj-new".into(), "k2".into()), "saved");
        r.run(&host, &client, &dir, &feeds, &systems);
        let logs: Vec<String> = seen.output().logs().into_iter().map(|l| l.1).collect();
        assert_eq!(logs.iter().filter(|l| l.contains("renamed")).count(), 1, "{logs:?}");
        assert!(logs.contains(&"mcnj: AlertPage renamed the feed ex-nj-hand to ex-nj-new, with a new key".to_string()), "{logs:?}");

        *answer.lock().unwrap() = serde_json::Value::Null;
        r.run(&host, &client, &dir, &feeds, &systems);
        assert!(!feeds.lock().unwrap().contains_key(&9), "let go");
        let logs: Vec<String> = seen.output().logs().into_iter().map(|l| l.1).collect();
        assert!(logs.contains(&"mcnj: AlertPage no longer keeps ex-nj-new up to date; uploading ex-nj-hand as typed".to_string()), "{logs:?}");
    }

    /// Not due yet: not asked.
    #[test]
    fn an_active_feed_isnt_checked_before_its_period() {
        let server = MockServer::start(|_: &Request| (200, json!({ "status": "approved", "system": "x", "active": true }).to_string()));
        let (host, _) = testing::capture();
        let client = Client::new(&format!("{}/register.php", server.url()));
        let f = Feed { id: "r".into(), key: "k".into(), status: Status::Active, name: "x".into(), reason: String::new(), adopted: None };
        let feeds = Mutex::new(Feeds::from([(9, f)]));
        let systems = [Registering { id: 9, short_name: "s".into(), ask: Ask::default(), adopt: None }];
        let mut r = Round { warned: AtomicBool::new(false), checked: HashMap::new(), gave_up: HashSet::new(), active_every: Duration::from_secs(3600) };
        r.run(&host, &client, &testing::temp_dir("alertpage-round"), &feeds, &systems);
        r.run(&host, &client, &testing::temp_dir("alertpage-round"), &feeds, &systems);
        assert!(server.requests().is_empty());
    }
}
