//! AlertPage — a Trunk Recorder Pro plugin that uploads recorded calls to AlertPage, as its
//! Trunk Recorder upload script did: the call's audio and JSON, with the system's AlertPage name
//! and API key. The address is fixed: no setting shows or changes it.

mod register;
mod upload;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use trunk_recorder_plugin::{
    Attempt, CallQueue, ConcludedCall, Host, Manifest, Plugin, QueueOptions, Report, Setup, System, TalkgroupFilter, Talkgroups, Topic, format,
};

use register::{Ask, Client, Pair, Registering, Registrar, Status};
use upload::{Upload, Uploader};

/// Where calls go: AlertPage's upload, fixed (it isn't a setting).
const URL: &str = "https://signal.alertpage.net/file.php";
/// Where a feed asks to be registered, beside it.
const REGISTER: &str = "register.php";
/// Calls uploaded at once.
const UPLOADS_AT_ONCE: usize = 8;
/// How often a waiting feed is checked on.
const CHECK_EVERY: Duration = Duration::from_secs(600);
/// How often an active feed is (for a new name or key, or revoked): twice a day.
const ACTIVE_CHECK_EVERY: Duration = Duration::from_secs(12 * 3600);

#[derive(Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "camelCase", default)]
struct Config {
    /// API key
    ///
    /// The AlertPage API key for every system and site that doesn't set its own.
    #[schemars(extend("x-secret" = true))]
    api_key: String,
    /// Contact name
    ///
    /// For systems that register with AlertPage: who AlertPage gets in touch with about them.
    contact_name: String,
    /// Contact email
    ///
    /// For systems that register with AlertPage.
    #[schemars(email)]
    contact_email: String,
    /// (Tests only: a stand-in server, and how often to check. Not in a release build, nor in any form.)
    #[cfg(test)]
    #[schemars(skip)]
    url: String,
    #[cfg(test)]
    #[schemars(skip)]
    check_ms: u64,
    #[cfg(test)]
    #[schemars(skip)]
    active_check_ms: u64,
}

fn url_of(c: &Config) -> &str {
    #[cfg(test)]
    if !c.url.is_empty() {
        return &c.url;
    }
    let _ = c;
    URL
}

fn register_url(c: &Config) -> String {
    let url = url_of(c);
    format!("{}/{REGISTER}", url.rsplit_once('/').map_or(url, |(base, _)| base))
}

fn check_every(c: &Config) -> Duration {
    #[cfg(test)]
    if c.check_ms > 0 {
        return Duration::from_millis(c.check_ms);
    }
    let _ = c;
    CHECK_EVERY
}

fn active_every(c: &Config) -> Duration {
    #[cfg(test)]
    if c.active_check_ms > 0 {
        return Duration::from_millis(c.active_check_ms);
    }
    let _ = c;
    ACTIVE_CHECK_EVERY
}

#[derive(Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "camelCase", default)]
struct SystemConfig {
    /// AlertPage system
    ///
    /// The system's name at AlertPage, like `ex-nj-county` or `ex-oh-county` (`ex-<state>-…`).
    /// Leave it empty to not upload this system, or to register it with AlertPage (below).
    system: String,
    /// API key
    ///
    /// This system's own AlertPage API key. Empty: the plugin's.
    #[schemars(extend("x-secret" = true))]
    api_key: String,
    /// Keep this name and key as typed
    ///
    /// Without it, AlertPage keeps the name and key above up to date by itself: a rename or a new
    /// key from AlertPage reaches this computer with no one changing them here.
    #[schemars(extend("x-advanced" = true))]
    keep_mine: bool,
    // The talkgroups to upload: a menu, and the lists it asks for.
    #[serde(flatten)]
    talkgroups: Talkgroups,
    /// Register with AlertPage
    ///
    /// No AlertPage system yet: ask AlertPage for one. AlertPage names it when it approves it,
    /// and uploads start then. Needs the contact on the plugin's settings.
    register: bool,
    /// State
    ///
    /// For registering: the state the system is in, by its two-letter code (`NJ`).
    state: String,
    /// County or area
    ///
    /// For registering: the county or area it covers.
    area: String,
    /// RadioReference system
    ///
    /// For registering: its RadioReference system id, if it has one.
    #[schemars(extend("x-advanced" = true))]
    rr_system: Option<u32>,
    /// RadioReference site
    ///
    /// For registering: its RadioReference site id, if it has one.
    #[schemars(extend("x-advanced" = true))]
    rr_site: Option<u32>,
}

/// Whether a system registers: asked to, with no AlertPage system name of its own.
fn registers(c: &SystemConfig) -> bool {
    c.register && c.system.trim().is_empty()
}

/// The name and key typed into a system that AlertPage is to keep up to date (adopt).
fn adopts(c: &SystemConfig, global: &str) -> Option<Pair> {
    if c.keep_mine || registers(c) {
        return None;
    }
    node(c, global).map(|(name, key)| Pair { name: name.into(), key: key.into() })
}

/// What a registering system needs, said at start.
fn check_register(what: &str, c: &SystemConfig, plugin: &Config) -> Result<(), String> {
    if plugin.contact_name.trim().is_empty() || !plugin.contact_email.contains('@') {
        return Err(format!("To register {what} with AlertPage, add a contact name and email to the plugin's settings."));
    }
    let state = c.state.trim();
    if state.len() != 2 || !state.chars().all(|ch| ch.is_ascii_alphabetic()) {
        return Err(format!("To register {what}, give its state's two-letter code (NJ)."));
    }
    if c.area.trim().is_empty() {
        return Err(format!("To register {what}, give the county or area it covers."));
    }
    Ok(())
}

/// A system's (or a site's) AlertPage system name and API key (its own, else the plugin's
/// `global`), when it has both.
fn node<'a>(c: &'a SystemConfig, global: &'a str) -> Option<(&'a str, &'a str)> {
    let system = c.system.trim();
    let key = Some(c.api_key.trim()).filter(|k| !k.is_empty()).unwrap_or(global);
    (!system.is_empty() && !key.is_empty()).then_some((system, key))
}

/// AlertPage turns any other character of a system name into `_` before it looks the name up, so
/// a name with one would never match: said at start, not on every call.
fn check_name(what: &str, c: &SystemConfig, global: &str) -> Result<(), String> {
    let (system, key) = (c.system.trim(), c.api_key.trim());
    if system.is_empty() && !key.is_empty() {
        return Err(format!("Add {what}'s AlertPage system name (or clear its API key)."));
    }
    if !system.is_empty() && key.is_empty() && global.is_empty() {
        return Err(format!("Add an AlertPage API key: the plugin's, or {what}'s own."));
    }
    if !system.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_') {
        return Err(format!("{what}'s AlertPage system \"{system}\" can only have letters, digits, - and _."));
    }
    Ok(())
}

/// What a system's calls go with.
struct Target {
    filter: TalkgroupFilter,
    /// It uploads as the feed it registered or adopted (by system id), once that's active; an
    /// adopted one uses the name and key typed in until then.
    feed: Option<u32>,
    /// The system, with its settings and its sites' ([`System::targets`]).
    system: System<Config, SystemConfig>,
}

struct AlertPage {
    queue: CallQueue,
    registrar: Option<Registrar>,
}

impl Plugin for AlertPage {
    type Config = Config;
    type SystemConfig = SystemConfig;

    fn manifest() -> Manifest {
        Manifest {
            name: "AlertPage".into(),
            subscribe: vec![Topic::CallConcluded],
            // The M4A; the WAV when there's no encoder.
            audio_formats: vec![format::M4A.into()],
            // A site that's an AlertPage system of its own (each site was a system of its own in
            // Trunk Recorder).
            site_overrides: vec!["system".into(), "apiKey".into()],
            ..trunk_recorder_plugin::manifest!()
        }
    }

    fn start(host: Host, setup: Setup<Config, SystemConfig>) -> Result<Self, String> {
        let has_m4a = setup.has_format(format::M4A);
        let uploader = Uploader::new(url_of(&setup.config));
        let global = setup.config.api_key.trim().to_string();
        let mut targets = HashMap::new();
        let mut registering = Vec::new();
        let hostname = register::hostname();
        for s in setup.systems {
            let Some(c) = &s.config else { continue };
            let typed = adopts(c, &global);
            let feed = (registers(c) || typed.is_some()).then_some(s.id);
            if registers(c) {
                check_register(&s.short_name, c, &setup.config)?;
            } else {
                check_name(&s.short_name, c, &global)?;
            }
            for site in &s.sites {
                if let Some(sc) = &site.config {
                    check_name(&format!("{}'s site {}", s.short_name, site.name), sc, &global)?;
                }
            }
            let sites: Vec<(&str, &str)> = s.sites.iter().filter_map(|t| Some((t.name.as_str(), node(t.config.as_ref()?, &global)?.0))).collect();
            if node(c, &global).is_none() && sites.is_empty() && feed.is_none() {
                continue;
            }
            let filter = c.talkgroups.filter_for(&s.short_name)?;
            let filtered = if filter.is_empty() { String::new() } else { format!(", talkgroups: {}", filter.describe()) };
            match (node(c, &global), feed.filter(|_| typed.is_none())) {
                (Some((system, _)), _) => host.info(format!("uploading {} as {system}{filtered}", s.short_name)),
                (None, Some(_)) => host.info(format!("uploading {} as the feed it registers with AlertPage{filtered}", s.short_name)),
                (None, None) => host.info(format!("uploading {} only from its sites with an AlertPage system of their own{filtered}", s.short_name)),
            }
            for (site, system) in &sites {
                host.info(format!("uploading {}'s site {site} as {system}", s.short_name));
            }
            if feed.is_some() {
                registering.push(Registering {
                    id: s.id,
                    short_name: s.short_name.clone(),
                    ask: Ask {
                        contact_name: setup.config.contact_name.trim().into(),
                        contact_email: setup.config.contact_email.trim().into(),
                        state: c.state.trim().to_uppercase(),
                        area: c.area.trim().into(),
                        rr_system: c.rr_system,
                        rr_site: c.rr_site,
                        hostname: hostname.clone(),
                        trunkpro_version: setup.host.version.clone(),
                        short_name: s.short_name.clone(),
                        system_kind: serde_json::to_value(s.kind).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default(),
                        system_label: s.name.clone(),
                    },
                    adopt: typed,
                });
            }
            targets.insert(s.short_name.clone(), Target { filter, feed, system: s });
        }
        // The feeds registered or adopted: those of systems that no longer register are forgotten
        // (ticking Register again asks anew), even when nothing is left to upload; so is an adopted
        // one whose name or key was typed in differently since (adopted again).
        let mut feeds = register::load(&setup.data_dir);
        let before = feeds.len();
        feeds.retain(|id, f| registering.iter().any(|r| r.id == *id && r.adopt == f.adopted));
        if feeds.len() != before {
            let _ = register::save(&setup.data_dir, &feeds);
        }
        if targets.is_empty() {
            return Err("Add an AlertPage system name to the systems you want to upload, or register them with AlertPage.".into());
        }
        if !has_m4a {
            host.info("no M4A encoder: uploading WAV");
        }

        for r in &registering {
            match feeds.get(&r.id) {
                Some(f)
                    if f.status == Status::Active
                        && let Some(typed) = &r.adopt =>
                {
                    if f.name != typed.name {
                        host.info(format!("{}: uploading as {}: AlertPage renamed it from {}", r.short_name, f.name, typed.name));
                    } else if f.key != typed.key {
                        host.info(format!("{}: uploading {} with the new key AlertPage gave it", r.short_name, f.name));
                    }
                }
                Some(f) if f.status == Status::Active => host.info(format!("{}: registered as {}", r.short_name, f.name)),
                Some(f) if f.status == Status::Denied => {
                    host.warn(format!("{}: AlertPage declined its feed; untick Register and tick it again to ask again", r.short_name))
                }
                Some(f) if f.status == Status::Revoked => host.warn(format!(
                    "{}: AlertPage revoked its feed {}{}; untick Register and tick it again to ask again",
                    r.short_name,
                    f.name,
                    register::because(&f.reason)
                )),
                Some(f) if f.status == Status::Approved => host.info(format!("{}: approved as {}; waiting for it to become active", r.short_name, f.name)),
                Some(_) => host.info(format!("{}: waiting for AlertPage to approve its feed", r.short_name)),
                None => {}
            }
        }
        let feeds = Arc::new(Mutex::new(feeds));
        // Asks how an active feed stands when its key is refused: at most once a check period each.
        let checker = (!registering.is_empty()).then(|| Client::new(&register_url(&setup.config)));
        let (every, dir) = (check_every(&setup.config), setup.data_dir.clone());
        let rechecked: Mutex<HashMap<u32, Instant>> = Mutex::new(HashMap::new());
        let registrar = (!registering.is_empty()).then(|| {
            let client = Client::new(&register_url(&setup.config));
            Registrar::start(host.clone(), client, setup.data_dir.clone(), feeds.clone(), registering, check_every(&setup.config), active_every(&setup.config))
        });

        // Uploads at once: AlertPage takes a few seconds to answer each, and a busy system brings
        // more than two at a time could keep up with (upload.sh sent each call as it came).
        let opts = QueueOptions { noun: "upload", endpoint: Some("AlertPage".into()), threads: UPLOADS_AT_ONCE, ..QueueOptions::saved_in(&setup.data_dir) };
        let log = host.clone();
        let queue = CallQueue::start(host, opts, move |call: &ConcludedCall| {
            // By short name: a call saved for a later run still finds its system.
            let Some(t) = targets.get(&call.call.short_name) else {
                return Attempt::Skip("no AlertPage system for this system".into());
            };
            // Kept with none (encrypted, or "Keep calls with no audio"): nothing to play.
            if !call.call.has_audio() {
                return Attempt::Skip("no audio".into());
            }
            if !t.filter.passes(call.call.talkgroup) {
                log.info(format!("{}: talkgroup {} isn't uploaded (talkgroup filter)", call.path, call.call.talkgroup));
                return Attempt::Skip("talkgroup filter".into());
            }
            // A registering system's feed: where its calls go, where a site has none of its own. An
            // adopted one: what the system's own name and key are now, once adopted.
            let mut feed: Option<(String, String)> = None;
            let mut waiting: Option<&str> = None;
            let mut adopted = false;
            if let Some(id) = t.feed {
                match feeds.lock().unwrap().get(&id) {
                    Some(f) if f.status == Status::Active => (feed, adopted) = (Some(f.pair()), f.adopted.is_some()),
                    None if t.system.config.as_ref().is_some_and(|c| adopts(c, &global).is_some()) => {}
                    Some(f) if f.adopted.is_some() && f.status == Status::Revoked => (waiting, adopted) = (Some("AlertPage revoked this feed"), true),
                    Some(f) if f.status == Status::Denied => waiting = Some("AlertPage declined this feed"),
                    Some(f) if f.status == Status::Revoked => waiting = Some("AlertPage revoked this feed"),
                    Some(f) if f.status == Status::Approved => waiting = Some("approved; waiting for the feed to become active"),
                    Some(_) => waiting = Some("waiting for AlertPage to approve this feed"),
                    None => waiting = Some("waiting to register with AlertPage"),
                }
            }
            // Each AlertPage system the sites that heard it send to, once.
            let mut targets = t.system.targets(&call.call);
            // A system that lists no sites (conventional) can still name one on its calls: the SDK
            // then finds no settings for it. With no sites listed, none can be one the plugin is
            // off for, so the call goes with the system's.
            if targets.is_empty()
                && t.system.sites.is_empty()
                && let Some(config) = t.system.config.as_ref()
            {
                targets.push(trunk_recorder_plugin::Target { site: None, config });
            }
            let own = t.system.config.as_ref();
            let mut nodes: Vec<(String, String)> = Vec::new();
            for d in targets {
                let n = if adopted && own.is_some_and(|c| std::ptr::eq(c, d.config)) {
                    feed.clone()
                } else {
                    node(d.config, &global).map(|(s, k)| (s.to_string(), k.to_string())).or_else(|| feed.clone().filter(|_| !adopted))
                };
                if let Some(n) = n.filter(|n| !nodes.contains(n)) {
                    nodes.push(n);
                }
            }
            if nodes.is_empty() {
                return Attempt::Skip(waiting.unwrap_or("none of the sites that heard it has an AlertPage system").into());
            }
            let mut tries: Vec<Attempt> = nodes.iter().map(|(system, api_key)| uploader.upload(&Upload { system, api_key, call })).collect();
            // The feed it registered refused: revoked? Then it's not uploaded as that feed again.
            if let (Some(id), Some(mine), Some(client)) = (t.feed, feed.as_ref(), checker.as_ref()) {
                let refused = nodes.iter().zip(&tries).any(|(n, a)| n == mine && upload::refused_key(a));
                let due = refused && {
                    let mut last = rechecked.lock().unwrap();
                    let due = last.get(&id).is_none_or(|at| at.elapsed() >= every);
                    if due {
                        last.insert(id, Instant::now());
                    }
                    due
                };
                let now = due.then(|| register::recheck(&log, client, &dir, &feeds, id, &call.call.short_name)).flatten();
                for (n, a) in nodes.iter().zip(tries.iter_mut()) {
                    if n != mine {
                        continue;
                    }
                    match &now {
                        Some(Some(f)) if f.status == Status::Revoked => *a = Attempt::Skip("AlertPage revoked this feed".into()),
                        // Renamed or given a new key: sent again at once, as it is now.
                        Some(Some(f)) if f.status == Status::Active && f.pair() != *mine => {
                            let (system, api_key) = f.pair();
                            *a = uploader.upload(&Upload { system: &system, api_key: &api_key, call });
                        }
                        _ => {}
                    }
                }
            }
            Attempt::together(tries)
        });
        Ok(AlertPage { queue, registrar })
    }

    fn call_concluded(&mut self, call: ConcludedCall) -> Report {
        // The queue reports on it once it's uploaded (or not).
        self.queue.push(call)
    }

    fn shutdown(&mut self, grace: Duration) {
        if let Some(r) = self.registrar.as_mut() {
            r.stop();
        }
        self.queue.shutdown(grace);
    }
}

fn main() {
    trunk_recorder_plugin::run::<AlertPage>();
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use trunk_recorder_plugin::testing::{self, MockServer, Request};
    use trunk_recorder_plugin::{CallCopy, EXIT_CONFIG, HostMessage, Outcome, SiteInfo, State};

    /// file.php, as it answers: always 200; key "good" for any system.
    fn alertpage() -> MockServer {
        MockServer::start(|req: &Request| {
            if req.path != "/file.php" {
                return (404, "Not Found".into());
            }
            match req.form_field("apikey").as_deref() {
                Some(b"good") => (200, "Call imported successfully.".into()),
                Some(b"broken") => (200, "Could not open the system file.".into()),
                _ => (200, "Bad API Key".into()),
            }
        })
    }

    /// Every part of a multipart body: (name, file name, content type, bytes).
    fn parts(req: &Request) -> Vec<(String, String, String, Vec<u8>)> {
        let ct = req.header("content-type").unwrap();
        let boundary = format!("--{}", ct.split("boundary=").nth(1).unwrap());
        let body = &req.body;
        let find = |from: usize, pat: &[u8]| body[from..].windows(pat.len()).position(|w| w == pat).map(|i| i + from);
        let mut out = Vec::new();
        let mut at = find(0, boundary.as_bytes()).unwrap();
        while body[at + boundary.len()..].starts_with(b"\r\n") {
            let head_start = at + boundary.len() + 2;
            let head_end = find(head_start, b"\r\n\r\n").unwrap();
            let head = String::from_utf8_lossy(&body[head_start..head_end]).into_owned();
            let next = find(head_end, boundary.as_bytes()).unwrap();
            let value = body[head_end + 4..next - 2].to_vec();
            let attr = |k: &str| head.split(&format!("{k}=\"")).nth(1).and_then(|r| r.split('"').next()).unwrap_or("").to_string();
            let ctype = head.lines().find_map(|l| l.strip_prefix("Content-Type: ")).unwrap_or("").to_string();
            out.push((attr("name"), attr("filename"), ctype, value));
            at = next;
        }
        out
    }

    fn text(req: &Request, name: &str) -> String {
        String::from_utf8(req.form_field(name).unwrap()).unwrap()
    }

    fn hello(dir: &std::path::Path, url: &str, system: Value) -> HostMessage {
        hello_with(dir, json!({ "url": url }), system)
    }

    fn hello_with(dir: &std::path::Path, config: Value, system: Value) -> HostMessage {
        let mut h = testing::hello(dir, config);
        h.systems[0].config = system;
        HostMessage::Hello(h)
    }

    /// What was sent to file.php (a hand-named system also offers its name to be adopted).
    fn sent(s: &MockServer) -> Vec<Request> {
        s.requests().into_iter().filter(|r| r.path == "/file.php").collect()
    }

    fn url(s: &MockServer) -> String {
        format!("{}/file.php", s.url())
    }

    #[test]
    fn manifest() {
        let m = trunk_recorder_plugin::describe::<AlertPage>();
        assert_eq!(m.audio_formats, ["m4a"]);
        assert!(m.system_overrides.is_empty());
        assert_eq!(m.site_overrides, ["system", "apiKey"]);
        assert!(m.site_overrides.iter().all(|k| m.system_config.as_ref().unwrap()["properties"].get(k).is_some()));
        // Settings few change fold under More.
        let props = &m.system_config.as_ref().unwrap()["properties"];
        for k in ["keepMine", "rrSystem", "rrSite"] {
            assert_eq!(props[k]["x-advanced"], true, "{k}: {}", props[k]);
        }
        assert!(props["system"].get("x-advanced").is_none());
        // Nothing in the settings forms names the upload address or upload.sh.
        let forms = serde_json::to_string(&(&m.config, &m.system_config, &m.description)).unwrap();
        for word in ["file.php", "upload.sh", "signal.alertpage.net", "register.php"] {
            assert!(!forms.contains(word), "{word} in {forms}");
        }
    }

    #[test]
    fn uploads_a_call_as_upload_sh_does() {
        let (dir, server) = (testing::temp_dir("alertpage"), alertpage());
        let call = testing::call(&dir, "sys1", 101);
        let out = testing::run::<AlertPage>([
            hello(&dir, &url(&server), json!({ "system": "ex-nj-test", "apiKey": "good" })),
            HostMessage::CallConcluded(call.clone()),
        ]);
        assert!(out.ready(), "{:?}", out.messages);
        assert_eq!(out.results(), vec![(call.path.clone(), Outcome::Ok, String::new(), String::new())]);
        let reqs = sent(&server);
        let r = &reqs[0];
        assert_eq!((r.method.as_str(), r.path.as_str()), ("POST", "/file.php"));
        let name = "101-1700000101_851012500";
        assert_eq!(text(r, "apikey"), "good");
        assert_eq!(text(r, "system"), "ex-nj-test");
        assert_eq!(text(r, "filename_only"), name);
        let files: Vec<_> = parts(r).into_iter().filter(|p| p.0 == "userfile[]").collect();
        assert_eq!(files.len(), 2);
        assert_eq!((files[0].1.as_str(), files[0].2.as_str()), (format!("{name}.m4a").as_str(), "audio/mp4"));
        assert_eq!(files[0].3, std::fs::read(call.files.m4a.as_ref().unwrap()).unwrap());
        assert_eq!((files[1].1.as_str(), files[1].2.as_str()), (format!("{name}.json").as_str(), "application/json"));
        assert_eq!(files[1].3, std::fs::read(&call.files.json).unwrap());
    }

    #[test]
    fn wav_without_an_encoder() {
        let (dir, server) = (testing::temp_dir("alertpage"), alertpage());
        let mut h = testing::hello(&dir, json!({ "url": url(&server) }));
        h.systems[0].config = json!({ "system": "ex-nj-test", "apiKey": "good" });
        h.audio_formats = vec!["wav".into()];
        let mut call = testing::call(&dir, "sys1", 101);
        call.files.m4a = None;
        let out = testing::run::<AlertPage>([HostMessage::Hello(h), HostMessage::CallConcluded(call.clone())]);
        assert_eq!(out.results()[0].1, Outcome::Ok);
        let audio = &parts(&sent(&server)[0])[0];
        assert!(audio.1.ends_with(".wav") && audio.2 == "audio/wav", "{audio:?}");
        assert_eq!(audio.3, std::fs::read(&call.files.wav).unwrap());
    }

    #[test]
    fn the_address_is_alertpages() {
        assert_eq!(url_of(&Config::default()), "https://signal.alertpage.net/file.php");
    }

    #[test]
    fn a_bad_key_fails_without_retrying() {
        let (dir, server) = (testing::temp_dir("alertpage"), alertpage());
        let out = testing::run::<AlertPage>([
            hello(&dir, &url(&server), json!({ "system": "ex-nj-test", "apiKey": "wrong" })),
            HostMessage::CallConcluded(testing::call(&dir, "sys1", 5)),
        ]);
        let r = out.results();
        assert_eq!(r[0].1, Outcome::Failed);
        assert!(r[0].2.contains("API key") && r[0].2.contains("ex-nj-test"), "{}", r[0].2);
        assert_eq!(sent(&server).len(), 1);
    }

    /// Its own trouble, or it's down: the call waits for the next try.
    #[test]
    fn trouble_at_alertpage_keeps_the_call() {
        let (dir, server) = (testing::temp_dir("alertpage"), alertpage());
        let out = testing::run::<AlertPage>([
            hello(&dir, &url(&server), json!({ "system": "ex-nj-test", "apiKey": "broken" })),
            HostMessage::CallConcluded(testing::call(&dir, "sys1", 5)),
        ]);
        assert!(out.results().is_empty(), "{:?}", out.results());
        assert!(matches!(out.status(), Some((State::Warning, _))));
        let out = testing::run::<AlertPage>([
            hello(&dir, "http://127.0.0.1:9/file.php", json!({ "system": "ex-nj-test", "apiKey": "good" })),
            HostMessage::CallConcluded(testing::call(&dir, "sys1", 5)),
        ]);
        assert!(out.results().is_empty(), "{:?}", out.results());
        // What the card and log show doesn't name the server.
        let shown = format!("{:?} {:?} {:?}", out.logs(), out.status(), out.metrics());
        assert!(shown.contains("couldn't reach AlertPage"), "{shown}");
        for word in ["127.0.0.1", "file.php"] {
            assert!(!shown.contains(word), "{word} in {shown}");
        }
    }

    #[test]
    fn a_wrong_address_fails() {
        let (dir, server) = (testing::temp_dir("alertpage"), alertpage());
        let out = testing::run::<AlertPage>([
            hello(&dir, &format!("{}/upload.php", server.url()), json!({ "system": "ex-nj-test", "apiKey": "good" })),
            HostMessage::CallConcluded(testing::call(&dir, "sys1", 5)),
        ]);
        assert_eq!(out.results()[0].1, Outcome::Failed, "{:?}", out.results());
    }

    #[test]
    fn calls_with_no_audio_are_skipped() {
        let (dir, server) = (testing::temp_dir("alertpage"), alertpage());
        let mut silent = testing::call(&dir, "sys1", 101);
        (silent.call.call_length, silent.call.call_length_ms) = (0.0, 0);
        let out =
            testing::run::<AlertPage>([hello(&dir, &url(&server), json!({ "system": "ex-nj-test", "apiKey": "good" })), HostMessage::CallConcluded(silent)]);
        assert_eq!(out.results()[0].1, Outcome::Skipped);
        assert!(sent(&server).is_empty());
    }

    #[test]
    fn talkgroup_filters() {
        let (dir, server) = (testing::temp_dir("alertpage"), alertpage());
        let out = testing::run::<AlertPage>([
            hello(&dir, &url(&server), json!({ "system": "ex-nj-test", "apiKey": "good", "talkgroupMode": "allBut", "talkgroupDeny": ["100-199"] })),
            HostMessage::CallConcluded(testing::call(&dir, "sys1", 150)),
            HostMessage::CallConcluded(testing::call(&dir, "sys1", 250)),
        ]);
        let outcomes: Vec<Outcome> = out.results().into_iter().map(|r| r.1).collect();
        assert_eq!(outcomes.iter().filter(|o| **o == Outcome::Skipped).count(), 1);
        assert_eq!(sent(&server).len(), 1);
    }

    #[test]
    fn settings_checked_at_start() {
        let dir = testing::temp_dir("alertpage");
        let check = |system: Value, want: &str| {
            let out = testing::run::<AlertPage>([hello(&dir, URL, system.clone())]);
            assert_eq!(out.exit_code, EXIT_CONFIG, "{system}");
            let msg = out.status().unwrap().1;
            assert!(msg.contains(want), "{system}: {msg}");
        };
        check(json!({ "system": "ex-nj-test" }), "API key");
        check(json!({ "apiKey": "good" }), "system name");
        // A plugin key without a system name: nothing to upload.
        let out = testing::run::<AlertPage>([hello_with(&dir, json!({ "apiKey": "good" }), json!({}))]);
        assert!(out.status().unwrap().1.contains("system name"), "{:?}", out.status());
        // file.php would turn the dot into _ and never find it.
        check(json!({ "system": "ap.nj test", "apiKey": "good" }), "only have letters");
        check(json!({}), "system name");
    }

    /// The plugin's API key goes for every system and site without its own; a system's replaces it,
    /// and a site's replaces its system's.
    #[test]
    fn the_plugins_key_unless_a_system_or_site_has_its_own() {
        let dir = testing::temp_dir("alertpage");
        let keys = |plugin: &str, system: Value, south: Value| {
            let server = alertpage_keys();
            let mut h = testing::hello(&dir, json!({ "url": url(&server), "apiKey": plugin }));
            h.systems[0].config = system;
            h.systems[0].sites = vec![SiteInfo { id: 7, name: "north".into(), config: Value::Null }, SiteInfo { id: 8, name: "south".into(), config: south }];
            let mut call = testing::call(&dir, "sys1", 103);
            call.call.copies =
                vec![CallCopy { site_id: 7, site: "north".into(), ..Default::default() }, CallCopy { site_id: 8, site: "south".into(), ..Default::default() }];
            let out = testing::run::<AlertPage>([HostMessage::Hello(h), HostMessage::CallConcluded(call)]);
            assert!(out.results().iter().all(|r| r.1 == Outcome::Ok), "{:?}", out.results());
            let mut sent: Vec<String> = sent(&server).iter().map(|r| format!("{}={}", text(r, "system"), text(r, "apikey"))).collect();
            sent.sort();
            sent
        };
        // The plugin's key for all.
        assert_eq!(keys("global", json!({ "system": "ex-nj-sys" }), Value::Null), ["ex-nj-sys=global"]);
        // The system's own.
        assert_eq!(keys("global", json!({ "system": "ex-nj-sys", "apiKey": "own" }), Value::Null), ["ex-nj-sys=own"]);
        // A site's own key (and its own system), beside the system's from the plugin.
        assert_eq!(
            keys("global", json!({ "system": "ex-nj-sys" }), json!({ "system": "ex-nj-south", "apiKey": "south" })),
            ["ex-nj-south=south", "ex-nj-sys=global"]
        );
        // A site with its own system but no key: the plugin's.
        assert_eq!(keys("global", json!({ "system": "ex-nj-sys" }), json!({ "system": "ex-nj-south" })), ["ex-nj-south=global", "ex-nj-sys=global"]);
    }

    /// Takes any key, answering as file.php does.
    fn alertpage_keys() -> MockServer {
        MockServer::start(|_: &Request| (200, "Call imported successfully.".into()))
    }

    /// A site with an AlertPage system of its own (each site had its own upload.sh line): the calls
    /// it heard go there; those only the others heard, to the system's.
    #[test]
    fn a_site_of_its_own() {
        let dir = testing::temp_dir("alertpage");
        let run = |system: Value, south: Value, heard: &[(u32, &str)]| {
            let server = alertpage();
            let mut h = testing::hello(&dir, json!({ "url": url(&server) }));
            h.systems[0].config = system;
            h.systems[0].sites = vec![SiteInfo { id: 7, name: "north".into(), config: Value::Null }, SiteInfo { id: 8, name: "south".into(), config: south }];
            let mut call = testing::call(&dir, "sys1", 103);
            call.call.site = heard[0].1.into();
            call.call.copies = heard.iter().map(|&(site_id, site)| CallCopy { site_id, site: site.into(), ..Default::default() }).collect();
            let out = testing::run::<AlertPage>([HostMessage::Hello(h), HostMessage::CallConcluded(call)]);
            let mut systems: Vec<String> = sent(&server).iter().map(|r| text(r, "system")).collect();
            systems.sort();
            (systems, out.results().into_iter().map(|r| r.1).collect::<Vec<_>>())
        };
        // (The recorder sends a site's settings as its system's with what it sets again.)
        let system = json!({ "system": "ex-nj-north", "apiKey": "good" });
        let south = json!({ "system": "ex-nj-south", "apiKey": "good" });
        assert_eq!(run(system.clone(), south.clone(), &[(7, "north"), (8, "south")]).0, ["ex-nj-north", "ex-nj-south"]);
        assert_eq!(run(system.clone(), south.clone(), &[(8, "south")]).0, ["ex-nj-south"]);
        assert_eq!(run(system, south.clone(), &[(7, "north")]).0, ["ex-nj-north"]);
        // None for the system as a whole: only what south heard goes.
        assert_eq!(run(Value::Null, south.clone(), &[(7, "north")]), (vec![], vec![]), "no system settings: the system isn't uploaded at all");
        assert_eq!(run(json!({}), south, &[(7, "north")]), (vec![], vec![Outcome::Skipped]));
    }

    /// AlertPage, registrations included: `register.php` answers as the server does, its
    /// requests' status set by the test; `file.php` takes the key it handed out.
    struct Registry {
        server: MockServer,
        /// What status answers: "pending", "denied", "approved", "active", "gone", "revoked", or
        /// "unpulled" (active, but file.php doesn't take the key yet).
        state: Arc<Mutex<&'static str>>,
    }

    fn registry() -> Registry {
        let state = Arc::new(Mutex::new("pending"));
        let st = state.clone();
        let server = MockServer::start(move |req: &Request| {
            let f = |k: &str| req.form_field(k).map(|v| String::from_utf8(v).unwrap()).unwrap_or_default();
            // send_form bodies are urlencoded: read them too.
            let form: HashMap<String, String> = url_form(&req.body);
            let get = |k: &str| form.get(k).cloned().unwrap_or_else(|| f(k));
            match req.path.as_str() {
                "/register.php" => match get("action").as_str() {
                    "register" => (200, json!({ "id": "req1", "key": "feed-key-1", "status": "pending" }).to_string()),
                    "status" if get("id") == "req1" && get("key") == "feed-key-1" => match *st.lock().unwrap() {
                        "pending" => (200, json!({ "status": "pending" }).to_string()),
                        "denied" => (200, json!({ "status": "denied", "reason": "Already covered" }).to_string()),
                        "approved" => (200, json!({ "status": "approved", "system": "ex-nj-middlesex", "active": false }).to_string()),
                        "active" | "unpulled" => (200, json!({ "status": "approved", "system": "ex-nj-middlesex", "active": true }).to_string()),
                        "revoked" => (200, json!({ "status": "revoked", "reason": "Feed retired" }).to_string()),
                        _ => (404, json!({ "error": "no such request" }).to_string()),
                    },
                    "status" => (404, json!({ "error": "no such request" }).to_string()),
                    _ => (400, json!({ "error": "unknown action" }).to_string()),
                },
                "/file.php"
                    if text_of(req, "apikey") == "feed-key-1"
                        && text_of(req, "system") == "ex-nj-middlesex"
                        && !matches!(*st.lock().unwrap(), "revoked" | "gone" | "unpulled") =>
                {
                    (200, "Call imported successfully.".into())
                }
                "/file.php" => (200, "Bad API Key".into()),
                _ => (404, "Not Found".into()),
            }
        });
        Registry { server, state }
    }

    fn url_form(body: &[u8]) -> HashMap<String, String> {
        let dec = |s: &str| {
            let s = s.replace('+', " ");
            let mut out = Vec::new();
            let b = s.as_bytes();
            let mut i = 0;
            while i < b.len() {
                if b[i] == b'%' && i + 2 < b.len() {
                    out.push(u8::from_str_radix(&s[i + 1..i + 3], 16).unwrap_or(b'?'));
                    i += 3;
                } else {
                    out.push(b[i]);
                    i += 1;
                }
            }
            String::from_utf8_lossy(&out).into_owned()
        };
        String::from_utf8_lossy(body).split('&').filter_map(|kv| kv.split_once('=')).map(|(k, v)| (dec(k), dec(v))).collect()
    }

    fn text_of(req: &Request, name: &str) -> String {
        req.form_field(name).map(|v| String::from_utf8(v).unwrap()).unwrap_or_default()
    }

    /// The plugin's settings for registering, against `r`.
    fn reg_config(r: &Registry) -> Value {
        json!({ "url": url(&r.server), "contactName": "Test Person", "contactEmail": "t@example.com", "checkMs": 20 })
    }

    fn reg_system() -> Value {
        json!({ "register": true, "state": "nj", "area": "Middlesex County", "rrSystem": 712, "rrSite": 810 })
    }

    fn reg_hello(dir: &std::path::Path, config: Value, system: Value) -> HostMessage {
        let mut h = testing::hello(dir, config);
        h.systems[0].id = 7;
        h.systems[0].short_name = "sys1".into();
        h.systems[0].config = system;
        HostMessage::Hello(h)
    }

    fn feeds_in(dir: &std::path::Path) -> register::Feeds {
        register::load(&dir.join("data"))
    }

    /// A conventional system lists no sites, but its calls can still name one: they upload, as a
    /// hand-named system and as a registered feed alike.
    #[test]
    fn calls_naming_a_site_the_system_doesnt_list_still_upload() {
        let (dir, server) = (testing::temp_dir("alertpage"), alertpage());
        let mut h = testing::hello(&dir, json!({ "url": url(&server) }));
        h.systems[0].kind = trunk_recorder_plugin::SystemKind::Conventional;
        h.systems[0].config = json!({ "system": "ex-nj-conv", "apiKey": "good" });
        assert!(h.systems[0].sites.is_empty());
        let mut call = testing::call(&dir, "sys1", 101);
        (call.call.site, call.call.site_id) = ("mcnj".into(), 12);
        let out = testing::run::<AlertPage>([HostMessage::Hello(h), HostMessage::CallConcluded(call)]);
        assert_eq!(out.results()[0].1, Outcome::Ok, "{:?}", out.results());
        assert_eq!(text(&sent(&server)[0], "system"), "ex-nj-conv");

        // The same with a registered feed, active.
        let (dir, r) = (testing::temp_dir("alertpage-reg"), registry());
        *r.state.lock().unwrap() = "active";
        // Asked, then (next start) found active.
        let _ = testing::run::<AlertPage>([reg_hello(&dir, reg_config(&r), reg_system())]);
        let _ = testing::run::<AlertPage>([reg_hello(&dir, reg_config(&r), reg_system())]);
        assert_eq!(feeds_in(&dir)[&7].status, Status::Active);
        let mut call = testing::call(&dir, "sys1", 101);
        (call.call.site, call.call.site_id) = ("mcnj".into(), 12);
        let out = testing::run::<AlertPage>([reg_hello(&dir, reg_config(&r), reg_system()), HostMessage::CallConcluded(call)]);
        assert_eq!(out.results()[0].1, Outcome::Ok, "{:?}", out.results());
    }

    /// A site the plugin is off for still sends nothing: only a system with no sites listed falls back.
    #[test]
    fn a_site_the_plugin_is_off_for_still_sends_nothing() {
        let (dir, server) = (testing::temp_dir("alertpage"), alertpage());
        let mut h = testing::hello(&dir, json!({ "url": url(&server) }));
        h.systems[0].config = json!({ "system": "ex-nj-sys", "apiKey": "good" });
        h.systems[0].sites = vec![SiteInfo { id: 7, name: "north".into(), config: Value::Null }];
        let mut call = testing::call(&dir, "sys1", 101);
        (call.call.site, call.call.site_id) = ("south".into(), 8);
        let out = testing::run::<AlertPage>([HostMessage::Hello(h), HostMessage::CallConcluded(call)]);
        assert_eq!(out.results()[0].1, Outcome::Skipped, "{:?}", out.results());
        assert!(sent(&server).is_empty());
    }

    #[test]
    fn a_system_registers_then_uploads_as_its_feed_once_active() {
        let (dir, r) = (testing::temp_dir("alertpage-reg"), registry());
        // 1. It asks, with what AlertPage needs to decide; its calls wait meanwhile.
        let out = testing::run::<AlertPage>([reg_hello(&dir, reg_config(&r), reg_system()), HostMessage::CallConcluded(testing::call(&dir, "sys1", 101))]);
        assert!(out.ready(), "{:?}", out.messages);
        let asked: Vec<HashMap<String, String>> = r.server.requests().iter().filter(|q| q.path == "/register.php").map(|q| url_form(&q.body)).collect();
        let first = &asked[0];
        assert_eq!(first["action"], "register");
        assert_eq!((first["contact_name"].as_str(), first["contact_email"].as_str()), ("Test Person", "t@example.com"));
        assert_eq!((first["state"].as_str(), first["area"].as_str()), ("NJ", "Middlesex County"));
        assert_eq!((first["rr_system"].as_str(), first["rr_site"].as_str()), ("712", "810"));
        assert_eq!((first["short_name"].as_str(), first["system_kind"].as_str()), ("sys1", "p25"));
        assert_eq!(first["plugin_version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(out.results()[0].1, Outcome::Skipped, "{:?}", out.results());
        assert!(out.results()[0].2.contains("AlertPage"), "{:?}", out.results());
        let f = &feeds_in(&dir)[&7];
        assert_eq!((f.id.as_str(), f.key.as_str(), f.status), ("req1", "feed-key-1", Status::Pending));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join("data/feeds.json")).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "it holds keys");
        }
        // 2. Approved but not active yet: still waiting, with its name kept.
        *r.state.lock().unwrap() = "approved";
        let _ = testing::run::<AlertPage>([reg_hello(&dir, reg_config(&r), reg_system())]);
        let f = &feeds_in(&dir)[&7];
        assert_eq!((f.status, f.name.as_str()), (Status::Approved, "ex-nj-middlesex"));
        // Started again while approved: it says so, and its calls wait for that.
        let out = testing::run::<AlertPage>([reg_hello(&dir, reg_config(&r), reg_system()), HostMessage::CallConcluded(testing::call(&dir, "sys1", 101))]);
        assert!(out.logs().iter().any(|l| l.1.contains("approved as ex-nj-middlesex; waiting for it to become active")), "{:?}", out.logs());
        assert_eq!(out.results()[0].2, "approved; waiting for the feed to become active");
        // 3. Active: the next start uploads as the feed, with its key.
        *r.state.lock().unwrap() = "active";
        let out = testing::run::<AlertPage>([reg_hello(&dir, reg_config(&r), reg_system())]);
        assert!(out.logs().iter().any(|l| l.1.contains("the feed is active: uploading as ex-nj-middlesex")), "{:?}", out.logs());
        let checks = r.server.requests().iter().filter(|q| q.path == "/register.php").count();
        let out = testing::run::<AlertPage>([reg_hello(&dir, reg_config(&r), reg_system()), HostMessage::CallConcluded(testing::call(&dir, "sys1", 101))]);
        assert_eq!(out.results()[0].1, Outcome::Ok, "{:?}", out.results());
        let sent = r.server.requests().into_iter().rfind(|q| q.path == "/file.php").unwrap();
        assert_eq!((text_of(&sent, "system").as_str(), text_of(&sent, "apikey").as_str()), ("ex-nj-middlesex", "feed-key-1"));
        // Active: it no longer checks.
        assert_eq!(r.server.requests().iter().filter(|q| q.path == "/register.php").count(), checks);
        // What the card and log show doesn't name the server.
        let shown = format!("{:?} {:?}", out.logs(), out.results());
        assert!(!shown.contains("register.php") && !shown.contains("127.0.0.1"), "{shown}");
    }

    /// AlertPage for adopting: the feed "ex-nj-hand" with key "hand-key" is in system.csv. `now`
    /// is what it is at AlertPage now (changed there: renamed, or a new key); file.php takes only
    /// that. `settling`: a change the servers may not have pulled yet (told only when refused).
    struct Adoptive {
        server: MockServer,
        now: Arc<Mutex<(String, String)>>,
        settling: Arc<Mutex<bool>>,
        known: Arc<Mutex<bool>>,
    }

    fn adoptive() -> Adoptive {
        let now = Arc::new(Mutex::new(("ex-nj-hand".to_string(), "hand-key".to_string())));
        let settling = Arc::new(Mutex::new(false));
        let known = Arc::new(Mutex::new(true));
        let (n, st, kn) = (now.clone(), settling.clone(), known.clone());
        let server = MockServer::start(move |req: &Request| {
            let form = url_form(&req.body);
            let get = |k: &str| form.get(k).cloned().unwrap_or_else(|| text_of(req, k));
            let cur = n.lock().unwrap().clone();
            match (req.path.as_str(), get("action").as_str()) {
                ("/register.php", "adopt") if get("system") == "ex-nj-hand" && get("key") == "hand-key" && *kn.lock().unwrap() => {
                    (200, json!({ "id": "adp1", "status": "approved", "system": cur.0, "key": cur.1, "active": true }).to_string())
                }
                ("/register.php", "adopt") => (400, json!({ "error": "that name and key aren't a feed AlertPage has" }).to_string()),
                ("/register.php", "status") if get("id") == "adp1" && (get("key") == "hand-key" || get("key") == cur.1) && *kn.lock().unwrap() => {
                    let told = if *st.lock().unwrap() && get("refused") != "1" { ("ex-nj-hand".to_string(), "hand-key".to_string()) } else { cur };
                    (200, json!({ "status": "approved", "system": told.0, "key": told.1, "active": true }).to_string())
                }
                ("/register.php", _) => (404, json!({ "error": "no such request" }).to_string()),
                ("/file.php", _) if text_of(req, "system") == cur.0 && text_of(req, "apikey") == cur.1 => (200, "Call imported successfully.".into()),
                ("/file.php", _) => (200, "Bad API Key".into()),
                _ => (404, "Not Found".into()),
            }
        });
        Adoptive { server, now, settling, known }
    }

    fn hand_hello(dir: &std::path::Path, a: &Adoptive, system: Value) -> HostMessage {
        let mut h = testing::hello(dir, json!({ "url": url(&a.server), "checkMs": 20 }));
        h.systems[0].id = 9;
        h.systems[0].short_name = "mcnj".into();
        h.systems[0].config = system;
        HostMessage::Hello(h)
    }

    fn hand() -> Value {
        json!({ "system": "ex-nj-hand", "apiKey": "hand-key" })
    }

    fn adopt_asks(a: &Adoptive) -> usize {
        a.server.requests().iter().filter(|q| url_form(&q.body).get("action").map(String::as_str) == Some("adopt")).count()
    }

    #[test]
    fn a_hand_typed_name_and_key_is_adopted_and_still_uploads() {
        let (dir, a) = (testing::temp_dir("alertpage-adopt"), adoptive());
        let out = testing::run::<AlertPage>([hand_hello(&dir, &a, hand()), HostMessage::CallConcluded(testing::call(&dir, "mcnj", 101))]);
        assert_eq!(out.results()[0].1, Outcome::Ok, "{:?}", out.results());
        assert!(out.logs().iter().any(|l| l.1 == "mcnj: AlertPage keeps ex-nj-hand up to date from now on"), "{:?}", out.logs());
        let f = &feeds_in(&dir)[&9];
        assert_eq!(
            (f.status, f.pair(), f.adopted.clone()),
            (Status::Active, ("ex-nj-hand".into(), "hand-key".into()), Some(Pair { name: "ex-nj-hand".into(), key: "hand-key".into() }))
        );
        // Adopted once: a restart doesn't ask again.
        let _ = testing::run::<AlertPage>([hand_hello(&dir, &a, hand())]);
        assert_eq!(adopt_asks(&a), 1);
        let shown = format!("{:?}", out.logs());
        assert!(!shown.contains("register.php") && !shown.contains("127.0.0.1"), "{shown}");
    }

    /// Changed at AlertPage, and the servers have pulled it: the next upload is refused, the plugin
    /// asks (saying so), gets the new name and key, and sends the same call again with them.
    #[test]
    fn a_change_at_alertpage_is_picked_up_when_the_old_key_is_refused_and_the_call_resent() {
        let (dir, a) = (testing::temp_dir("alertpage-adopt"), adoptive());
        let _ = testing::run::<AlertPage>([hand_hello(&dir, &a, hand())]);
        *a.now.lock().unwrap() = ("ex-nj-renamed".into(), "new-key".into());
        *a.settling.lock().unwrap() = true;
        let out = testing::run::<AlertPage>([hand_hello(&dir, &a, hand()), HostMessage::CallConcluded(testing::call(&dir, "mcnj", 101))]);
        assert_eq!(out.results()[0].1, Outcome::Ok, "{:?} {:?}", out.results(), out.logs());
        assert!(out.logs().iter().any(|l| l.1 == "mcnj: AlertPage renamed the feed ex-nj-hand to ex-nj-renamed, with a new key"), "{:?}", out.logs());
        let last = sent(&a.server).pop().unwrap();
        assert_eq!((text(&last, "system"), text(&last, "apikey")), ("ex-nj-renamed".into(), "new-key".into()));
        assert_eq!(feeds_in(&dir)[&9].pair(), ("ex-nj-renamed".into(), "new-key".into()));
        // From then on it uploads as the new feed straight away, and says so at start.
        let before = sent(&a.server).len();
        let out = testing::run::<AlertPage>([hand_hello(&dir, &a, hand()), HostMessage::CallConcluded(testing::call(&dir, "mcnj", 101))]);
        assert_eq!(out.results()[0].1, Outcome::Ok);
        assert_eq!(sent(&a.server).len(), before + 1, "sent once, with the new name and key");
        assert!(out.logs().iter().any(|l| l.1 == "mcnj: uploading as ex-nj-renamed: AlertPage renamed it from ex-nj-hand"), "{:?}", out.logs());
    }

    #[test]
    fn keep_this_name_and_key_doesnt_hand_them_over() {
        let (dir, a) = (testing::temp_dir("alertpage-adopt"), adoptive());
        let out = testing::run::<AlertPage>([
            hand_hello(&dir, &a, json!({ "system": "ex-nj-hand", "apiKey": "hand-key", "keepMine": true })),
            HostMessage::CallConcluded(testing::call(&dir, "mcnj", 101)),
        ]);
        assert_eq!(out.results()[0].1, Outcome::Ok);
        assert_eq!(adopt_asks(&a), 0);
        assert!(feeds_in(&dir).is_empty());
    }

    /// A name and key AlertPage doesn't have (or a server that can't adopt): said once, and
    /// uploaded as typed.
    #[test]
    fn a_name_and_key_alertpage_wont_adopt_upload_as_typed() {
        let (dir, a) = (testing::temp_dir("alertpage-adopt"), adoptive());
        *a.known.lock().unwrap() = false;
        let out = testing::run::<AlertPage>([hand_hello(&dir, &a, hand()), HostMessage::CallConcluded(testing::call(&dir, "mcnj", 101))]);
        assert!(
            out.logs()
                .iter()
                .any(|l| l.1 == "mcnj: AlertPage can't keep ex-nj-hand up to date (that name and key aren't a feed AlertPage has); uploading it as typed"),
            "{:?}",
            out.logs()
        );
        assert!(feeds_in(&dir).is_empty());
        let last = sent(&a.server).pop().unwrap();
        assert_eq!(text(&last, "system"), "ex-nj-hand");
    }

    /// Typed in differently since: the old adoption is let go and the new pair adopted.
    #[test]
    fn a_name_typed_in_anew_is_adopted_anew() {
        let (dir, a) = (testing::temp_dir("alertpage-adopt"), adoptive());
        let _ = testing::run::<AlertPage>([hand_hello(&dir, &a, hand())]);
        assert_eq!(adopt_asks(&a), 1);
        let _ = testing::run::<AlertPage>([hand_hello(&dir, &a, json!({ "system": "ex-nj-other", "apiKey": "hand-key" }))]);
        assert!(feeds_in(&dir).is_empty(), "the old adoption is let go; the new pair isn't AlertPage's");
        assert_eq!(adopt_asks(&a), 2);
    }

    /// Registered and active (two starts: asked, then found active).
    fn active_feed(r: &Registry) -> std::path::PathBuf {
        let dir = testing::temp_dir("alertpage-reg");
        *r.state.lock().unwrap() = "active";
        let _ = testing::run::<AlertPage>([reg_hello(&dir, reg_config(r), reg_system())]);
        let _ = testing::run::<AlertPage>([reg_hello(&dir, reg_config(r), reg_system())]);
        assert_eq!(feeds_in(&dir)[&7].status, Status::Active);
        dir
    }

    fn checks(r: &Registry) -> usize {
        r.server.requests().iter().filter(|q| q.path == "/register.php").count()
    }

    fn uploads(r: &Registry) -> usize {
        r.server.requests().iter().filter(|q| q.path == "/file.php").count()
    }

    #[test]
    fn a_revoked_feed_finds_out_when_refused_and_stops_uploading() {
        let r = registry();
        let dir = active_feed(&r);
        let call = || HostMessage::CallConcluded(testing::call(&dir, "sys1", 101));
        let out = testing::run::<AlertPage>([reg_hello(&dir, reg_config(&r), reg_system()), call()]);
        assert_eq!(out.results()[0].1, Outcome::Ok, "{:?}", out.results());

        // Revoked: the next upload is refused, so it asks, and learns why.
        *r.state.lock().unwrap() = "revoked";
        let out = testing::run::<AlertPage>([reg_hello(&dir, reg_config(&r), reg_system()), call()]);
        assert_eq!(out.results()[0].1, Outcome::Skipped, "{:?}", out.results());
        assert_eq!(out.results()[0].2, "AlertPage revoked this feed");
        assert!(
            out.logs().iter().any(|l| l.1 == "sys1: AlertPage revoked the feed ex-nj-middlesex: Feed retired; not uploading it any more"),
            "{:?}",
            out.logs()
        );
        let f = &feeds_in(&dir)[&7];
        assert_eq!((f.status, f.reason.as_str(), f.name.as_str()), (Status::Revoked, "Feed retired", "ex-nj-middlesex"));

        // From then on: said at start, and nothing sent or asked.
        let (asked, sent) = (checks(&r), uploads(&r));
        let out = testing::run::<AlertPage>([reg_hello(&dir, reg_config(&r), reg_system()), call(), call()]);
        assert!(out.logs().iter().any(|l| l.1.contains("revoked its feed ex-nj-middlesex: Feed retired; untick Register")), "{:?}", out.logs());
        assert!(out.results().iter().all(|x| x.1 == Outcome::Skipped && x.2 == "AlertPage revoked this feed"), "{:?}", out.results());
        assert_eq!((checks(&r), uploads(&r)), (asked, sent));
        let shown = format!("{:?} {:?}", out.logs(), out.results());
        assert!(!shown.contains("register.php") && !shown.contains("127.0.0.1"), "{shown}");

        // Ticking Register again asks anew.
        let _ = testing::run::<AlertPage>([reg_hello(&dir, reg_config(&r), json!({}))]);
        *r.state.lock().unwrap() = "pending";
        let _ = testing::run::<AlertPage>([reg_hello(&dir, reg_config(&r), reg_system())]);
        assert_eq!(feeds_in(&dir)[&7].status, Status::Pending);
    }

    #[test]
    fn a_feed_alertpage_forgot_is_taken_as_revoked() {
        let r = registry();
        let dir = active_feed(&r);
        *r.state.lock().unwrap() = "gone";
        let out = testing::run::<AlertPage>([reg_hello(&dir, reg_config(&r), reg_system()), HostMessage::CallConcluded(testing::call(&dir, "sys1", 101))]);
        assert_eq!(out.results()[0].2, "AlertPage revoked this feed", "{:?}", out.results());
        assert_eq!(feeds_in(&dir)[&7].status, Status::Revoked);
    }

    /// Refused while AlertPage still has it active (its servers haven't taken it up, say): the
    /// upload fails as any refused one does, the feed stays, and it asks at most once a period.
    #[test]
    fn a_refused_feed_that_isnt_revoked_keeps_trying_and_asks_once_a_period() {
        let r = registry();
        let dir = active_feed(&r);
        *r.state.lock().unwrap() = "unpulled";
        let mut config = reg_config(&r);
        config["checkMs"] = json!(3_600_000);
        let asked = checks(&r);
        let call = || HostMessage::CallConcluded(testing::call(&dir, "sys1", 101));
        let out = testing::run::<AlertPage>([reg_hello(&dir, config, reg_system()), call(), call(), call()]);
        assert!(out.results().iter().all(|x| x.1 == Outcome::Failed), "{:?}", out.results());
        assert_eq!(checks(&r), asked + 1, "asked once, not for every call");
        assert_eq!(feeds_in(&dir)[&7].status, Status::Active);
    }

    #[test]
    fn a_declined_feed_says_so_and_stops_asking() {
        let (dir, r) = (testing::temp_dir("alertpage-reg"), registry());
        let _ = testing::run::<AlertPage>([reg_hello(&dir, reg_config(&r), reg_system())]);
        *r.state.lock().unwrap() = "denied";
        let out = testing::run::<AlertPage>([reg_hello(&dir, reg_config(&r), reg_system())]);
        assert!(out.logs().iter().any(|l| l.1.contains("declined the feed: Already covered")), "{:?}", out.logs());
        let f = &feeds_in(&dir)[&7];
        assert_eq!(f.status, Status::Denied);
        let asked = r.server.requests().len();
        let out = testing::run::<AlertPage>([reg_hello(&dir, reg_config(&r), reg_system()), HostMessage::CallConcluded(testing::call(&dir, "sys1", 101))]);
        assert_eq!(out.results()[0], (out.results()[0].0.clone(), Outcome::Skipped, "AlertPage declined this feed".into(), String::new()));
        assert_eq!(r.server.requests().len(), asked, "declined: it doesn't ask again by itself");
    }

    #[test]
    fn a_request_alertpage_forgot_is_asked_again() {
        let (dir, r) = (testing::temp_dir("alertpage-reg"), registry());
        let _ = testing::run::<AlertPage>([reg_hello(&dir, reg_config(&r), reg_system())]);
        let client = Client::new(&register_url(&serde_json::from_value(reg_config(&r)).unwrap()));
        let mut f = feeds_in(&dir)[&7].clone();
        f.key = "not-its-key".into();
        assert_eq!(client.check(&f, false), Ok(register::Checked::Gone));
    }

    #[test]
    fn unticking_register_forgets_the_feed() {
        let (dir, r) = (testing::temp_dir("alertpage-reg"), registry());
        let _ = testing::run::<AlertPage>([reg_hello(&dir, reg_config(&r), reg_system())]);
        assert!(feeds_in(&dir).contains_key(&7));
        let mut config = reg_config(&r);
        config["apiKey"] = json!("good");
        let _ = testing::run::<AlertPage>([reg_hello(&dir, config, json!({ "system": "ex-nj-by-hand" }))]);
        assert!(feeds_in(&dir).is_empty());
    }

    #[test]
    fn registering_needs_a_contact_state_and_area() {
        let (dir, r) = (testing::temp_dir("alertpage-reg"), registry());
        let check = |config: Value, system: Value, want: &str| {
            let out = testing::run::<AlertPage>([reg_hello(&dir, config, system.clone())]);
            assert_eq!(out.exit_code, EXIT_CONFIG, "{system}");
            let msg = out.status().unwrap().1;
            assert!(msg.contains(want), "{system}: {msg}");
        };
        check(json!({ "url": url(&r.server) }), reg_system(), "contact name and email");
        let mut sys = reg_system();
        sys["state"] = json!("New Jersey");
        check(reg_config(&r), sys, "two-letter code");
        let mut sys = reg_system();
        sys["area"] = json!(" ");
        check(reg_config(&r), sys, "county or area");
        assert!(r.server.requests().is_empty(), "nothing asked with incomplete settings");
    }

    #[test]
    fn a_system_name_given_by_hand_wins_over_register() {
        let (dir, r) = (testing::temp_dir("alertpage-reg"), registry());
        let mut config = reg_config(&r);
        config["apiKey"] = json!("feed-key-1");
        let mut sys = reg_system();
        sys["system"] = json!("ex-nj-middlesex");
        let out = testing::run::<AlertPage>([reg_hello(&dir, config, sys), HostMessage::CallConcluded(testing::call(&dir, "sys1", 101))]);
        assert_eq!(out.results()[0].1, Outcome::Ok, "{:?}", out.results());
        assert!(r.server.requests().iter().all(|q| url_form(&q.body).get("action").map(String::as_str) != Some("register")));
    }

    /// Registering against a real server, a step at a time, when asked (it registers a test feed):
    /// `ALERTPAGE_URL=…/file.php ALERTPAGE_DIR=<a folder kept between steps> [ALERTPAGE_CALL=1]
    /// cargo test live_register -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_register() {
        let var = |k: &str| std::env::var(k).unwrap_or_else(|_| panic!("set {k}"));
        let dir = std::path::PathBuf::from(var("ALERTPAGE_DIR"));
        std::fs::create_dir_all(dir.join("data")).unwrap();
        let config = json!({ "url": var("ALERTPAGE_URL"), "contactName": "Live Test", "contactEmail": "live@example.com", "checkMs": 50 });
        // ALERTPAGE_HAND=<name>:<key>: a hand-named system (adopted) in place of one that registers.
        let system = match std::env::var("ALERTPAGE_HAND").ok().and_then(|v| v.split_once(':').map(|(n, k)| (n.to_string(), k.to_string()))) {
            Some((name, key)) => json!({ "system": name, "apiKey": key }),
            None => reg_system(),
        };
        let mut msgs = vec![reg_hello(&dir, config, system)];
        if std::env::var("ALERTPAGE_CALL").is_ok() {
            msgs.push(HostMessage::CallConcluded(testing::call(&dir, "sys1", 101)));
        }
        let out = testing::run::<AlertPage>(msgs);
        for (_, l) in out.logs() {
            println!("log: {l}");
        }
        println!("results: {:?}", out.results());
        println!("feed: {:?}", feeds_in(&dir).get(&7));
    }

    /// Against a real file.php, when asked (it uploads a test call):
    /// `ALERTPAGE_URL=… ALERTPAGE_SYSTEM=… ALERTPAGE_KEY=… cargo test live -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live() {
        let var = |k: &str| std::env::var(k).unwrap_or_else(|_| panic!("set {k}"));
        let (url, system, key) = (var("ALERTPAGE_URL"), var("ALERTPAGE_SYSTEM"), var("ALERTPAGE_KEY"));
        let dir = testing::temp_dir("alertpage-live");
        let call = testing::call(&dir, "sys1", 101);
        let out = testing::run::<AlertPage>([hello(&dir, &url, json!({ "system": system, "apiKey": key })), HostMessage::CallConcluded(call.clone())]);
        println!("{:?}", out.results());
        assert_eq!(out.results()[0].1, Outcome::Ok, "{:?}", out.results());
        let bad = testing::run::<AlertPage>([hello(&dir, &url, json!({ "system": system, "apiKey": "not-the-key" })), HostMessage::CallConcluded(call)]);
        println!("{:?}", bad.results());
        assert_eq!(bad.results()[0].1, Outcome::Failed, "{:?}", bad.results());
    }
}
