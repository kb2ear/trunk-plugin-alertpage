//! One call to AlertPage: `POST file.php`, multipart, as its Trunk Recorder `upload.sh` sends it
//! (the M4A; the WAV when the recorder has no M4A encoder):
//!
//! ```text
//! curl https://signal.alertpage.net/file.php \
//!   -F "userfile[]=@<call>.m4a;type=audio/mp4" -F "userfile[]=@<call>.json;type=application/json" \
//!   -F "apikey=<key>" -F "system=<system>" -F "filename_only=<call>"
//! ```
//!
//! `file.php` answers 200 whatever happened, so its words say how it went: "Call imported
//! successfully.", "Bad API Key" (a wrong or missing key or system), or "Could not open the
//! system file." (its own trouble).

use std::path::Path;
use std::time::Duration;

use trunk_recorder_plugin::{Attempt, ConcludedCall, Multipart};

pub struct Uploader {
    agent: ureq::Agent,
    url: String,
}

pub struct Upload<'a> {
    /// The AlertPage system name (`ap-nj-...`).
    pub system: &'a str,
    pub api_key: &'a str,
    pub call: &'a ConcludedCall,
}

impl Uploader {
    pub fn new(url: &str) -> Uploader {
        let agent = ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(20)))
            .timeout_global(Some(Duration::from_secs(120)))
            .http_status_as_error(false)
            .user_agent(concat!("trunk-pro-alertpage/", env!("CARGO_PKG_VERSION")))
            .build()
            .into();
        Uploader { agent, url: url.to_string() }
    }

    pub fn upload(&self, u: &Upload) -> Attempt {
        let files = &u.call.files;
        // The M4A; the WAV when there's none (no encoder).
        let (path, ext, mime) = match files.m4a.as_ref().filter(|p| p.is_file()) {
            Some(m4a) => (m4a, "m4a", "audio/mp4"),
            None => (&files.wav, "wav", "audio/wav"),
        };
        let audio = match std::fs::read(path) {
            Ok(b) => b,
            Err(e) => return Attempt::Fail(format!("can't read its audio {}: {e}", path.display())),
        };
        let json = match std::fs::read(&files.json) {
            Ok(b) => b,
            Err(e) => return Attempt::Fail(format!("can't read its JSON {}: {e}", files.json.display())),
        };
        let name = filename_only(u.call);
        let (body, content_type) = Multipart::new()
            .file("userfile[]", &format!("{name}.{ext}"), mime, &audio)
            .file("userfile[]", &format!("{name}.json"), "application/json", &json)
            .text("apikey", u.api_key)
            .text("system", u.system)
            .text("filename_only", &name)
            .finish();
        let mut resp = match self.agent.post(&self.url).header("Content-Type", &content_type).send(&body[..]) {
            Ok(r) => r,
            Err(e) => return Attempt::Retry(e.to_string()),
        };
        let status = resp.status().as_u16();
        let header = |n: &str| resp.headers().get(n).and_then(|v| v.to_str().ok()).map(str::to_string);
        let (retry_after, content_type) = (header("retry-after"), header("content-type").unwrap_or_default());
        let text = resp.body_mut().read_to_string().unwrap_or_default();
        outcome(u.system, status, retry_after.as_deref(), &content_type, &text)
    }
}

/// The call's name without its folder or extension (`101-1700000101_851012500`), as upload.sh's
/// `filename_only`: the name of the files it sends, and what file.php hands its import script.
pub fn filename_only(call: &ConcludedCall) -> String {
    let from = |p: &Path| p.file_stem().map(|s| s.to_string_lossy().into_owned()).filter(|s| !s.is_empty());
    from(&call.files.json).or_else(|| from(Path::new(&call.path))).unwrap_or_else(|| "call".into())
}

fn outcome(system: &str, status: u16, retry_after: Option<&str>, content_type: &str, text: &str) -> Attempt {
    // (Checked first: PHP notices can come before it.)
    if (200..300).contains(&status) && text.contains("Call imported successfully") {
        return Attempt::Done { url: String::new() };
    }
    if text.contains("Bad API Key") {
        return Attempt::Fail(format!("AlertPage refused the API key for system {system} (or doesn't know the system)"));
    }
    // Its own trouble: the call is fine, so it's tried again.
    if text.contains("Could not open the system file") {
        return Attempt::Retry("AlertPage couldn't open its system file".into());
    }
    let what: String = text.trim().lines().next().unwrap_or("").chars().take(200).collect();
    if content_type.starts_with("text/html") && text.trim_start().starts_with('<') {
        return Attempt::Fail(format!("HTTP {status}: a web page, not file.php's answer: check the upload address"));
    }
    let why = if what.is_empty() { format!("HTTP {status}") } else { format!("HTTP {status}: {what}") };
    if (200..300).contains(&status) {
        // Answered, but not as file.php does.
        return Attempt::Fail(format!("{why} (not file.php's answer: check the upload address)"));
    }
    Attempt::from_status(status, retry_after, why)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn responses() {
        let ok = |t: &str| outcome("ap-x", 200, None, "text/html; charset=UTF-8", t);
        assert!(matches!(ok("Call imported successfully."), Attempt::Done { .. }));
        assert!(matches!(ok("<br />\n<b>Notice</b>: ...<br />\nCall imported successfully."), Attempt::Done { .. }));
        assert!(matches!(ok("Bad API Key"), Attempt::Fail(m) if m.contains("API key")));
        assert!(matches!(ok("Could not open the system file."), Attempt::Retry(_)));
        assert!(matches!(ok("<!doctype html><html><body>Not here</body></html>"), Attempt::Fail(m) if m.contains("web page")));
        assert!(matches!(ok("something else"), Attempt::Fail(m) if m.contains("upload address")));
        assert!(matches!(outcome("ap-x", 500, None, "text/html", ""), Attempt::Retry(_)));
        assert!(matches!(outcome("ap-x", 503, Some("30"), "", ""), Attempt::Wait(_, w) if w.as_secs() == 30));
        assert!(matches!(outcome("ap-x", 404, None, "text/plain", "Not Found"), Attempt::Fail(_)));
    }
}
