//! AlertPage — a Trunk Recorder Pro plugin that uploads recorded calls to AlertPage, as its
//! Trunk Recorder upload script did: the call's audio and JSON, with the system's AlertPage name
//! and API key. The address is fixed: no setting shows or changes it.

mod upload;

use std::collections::HashMap;
use std::time::Duration;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use trunk_recorder_plugin::{
    Attempt, CallQueue, ConcludedCall, Host, Manifest, Plugin, QueueOptions, Setup, System, TalkgroupFilter, Talkgroups, Topic, format,
};

use upload::{Upload, Uploader};

/// Where calls go: AlertPage's upload, fixed (it isn't a setting).
const URL: &str = "https://signal.alertpage.net/file.php";

#[derive(Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "camelCase", default)]
struct Config {
    /// API key
    ///
    /// The AlertPage API key for every system and site that doesn't set its own.
    #[schemars(extend("x-secret" = true))]
    api_key: String,
    /// (Tests only: a stand-in server. Not in a release build, nor in any form.)
    #[cfg(test)]
    #[schemars(skip)]
    url: String,
}

fn url_of(c: &Config) -> &str {
    #[cfg(test)]
    if !c.url.is_empty() {
        return &c.url;
    }
    let _ = c;
    URL
}

#[derive(Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "camelCase", default)]
struct SystemConfig {
    /// AlertPage system
    ///
    /// The system's name at AlertPage, like `ex-nj-county` or `ex-oh-county` (`ex-<state>-…`).
    /// Leave it empty to not upload this system.
    #[schemars(extend("x-required" = true))]
    system: String,
    /// API key
    ///
    /// This system's own AlertPage API key. Empty: the plugin's.
    #[schemars(extend("x-secret" = true))]
    api_key: String,
    // The talkgroups to upload: a menu, and the lists it asks for.
    #[serde(flatten)]
    talkgroups: Talkgroups,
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
    /// The system, with its settings and its sites' ([`System::targets`]).
    system: System<Config, SystemConfig>,
}

struct AlertPage {
    queue: CallQueue,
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
        for s in setup.systems {
            let Some(c) = &s.config else { continue };
            check_name(&s.short_name, c, &global)?;
            for site in &s.sites {
                if let Some(sc) = &site.config {
                    check_name(&format!("{}'s site {}", s.short_name, site.name), sc, &global)?;
                }
            }
            let sites: Vec<(&str, &str)> = s.sites.iter().filter_map(|t| Some((t.name.as_str(), node(t.config.as_ref()?, &global)?.0))).collect();
            if node(c, &global).is_none() && sites.is_empty() {
                continue;
            }
            let filter = c.talkgroups.filter_for(&s.short_name)?;
            let filtered = if filter.is_empty() { String::new() } else { format!(", talkgroups: {}", filter.describe()) };
            match node(c, &global) {
                Some((system, _)) => host.info(format!("uploading {} as {system}{filtered}", s.short_name)),
                None => host.info(format!("uploading {} only from its sites with an AlertPage system of their own{filtered}", s.short_name)),
            }
            for (site, system) in &sites {
                host.info(format!("uploading {}'s site {site} as {system}", s.short_name));
            }
            targets.insert(s.short_name.clone(), Target { filter, system: s });
        }
        if targets.is_empty() {
            return Err("Add an AlertPage system name to the systems you want to upload.".into());
        }
        if !has_m4a {
            host.info("no M4A encoder: uploading WAV");
        }
        let opts = QueueOptions { noun: "upload", endpoint: Some("AlertPage".into()), ..QueueOptions::saved_in(&setup.data_dir) };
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
            // Each AlertPage system the sites that heard it send to, once.
            let mut nodes: Vec<(&str, &str)> = Vec::new();
            for d in t.system.targets(&call.call) {
                if let Some(n) = node(d.config, &global).filter(|n| !nodes.contains(n)) {
                    nodes.push(n);
                }
            }
            if nodes.is_empty() {
                return Attempt::Skip("none of the sites that heard it has an AlertPage system".into());
            }
            Attempt::together(nodes.into_iter().map(|(system, api_key)| uploader.upload(&Upload { system, api_key, call })))
        });
        Ok(AlertPage { queue })
    }

    fn call_concluded(&mut self, call: ConcludedCall) {
        self.queue.push(call);
    }

    fn shutdown(&mut self, grace: Duration) {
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
        // Nothing in the settings forms names the upload address or upload.sh.
        let forms = serde_json::to_string(&(&m.config, &m.system_config, &m.description)).unwrap();
        for word in ["file.php", "upload.sh", "signal.alertpage.net"] {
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
        let reqs = server.requests();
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
        let audio = &parts(&server.requests()[0])[0];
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
        assert_eq!(server.requests().len(), 1);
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
        assert!(server.requests().is_empty());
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
        assert_eq!(server.requests().len(), 1);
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
            let mut sent: Vec<String> = server.requests().iter().map(|r| format!("{}={}", text(r, "system"), text(r, "apikey"))).collect();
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
            let mut systems: Vec<String> = server.requests().iter().map(|r| text(r, "system")).collect();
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
