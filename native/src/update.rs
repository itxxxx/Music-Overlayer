//! Whether a newer Rust version of the overlay is out: GitHub's list of releases is asked a little
//! after it starts, then every few hours. Nothing is sent but the request itself.

use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use serde_json::Value;

const RELEASES: &str = "https://api.github.com/repos/itxxxx/Music-Overlayer/releases?per_page=30";
/// The Rust version's releases are tagged like this ("rust-v1.2.0"); the others are another app.
const TAG_START: &str = "rust-v";
/// A release's page must be on this site, or it isn't opened.
const PAGES: &str = "https://github.com/itxxxx/Music-Overlayer/";
const FIRST_AFTER: Duration = Duration::from_secs(8);
const EVERY: Duration = Duration::from_secs(6 * 60 * 60);

/// A newer version, and the page to get it from.
#[derive(Clone, Debug, PartialEq)]
pub struct Newer {
    pub version: String,
    pub page: String,
}

/// Asks now and then on a thread of its own; a newer version comes through the channel once.
pub fn watch(repaint: impl Fn() + Send + 'static) -> Receiver<Newer> {
    let (tx, rx) = mpsc::channel();
    let _ = std::thread::Builder::new().name("update".into()).spawn(move || {
        std::thread::sleep(FIRST_AFTER);
        loop {
            if let Some(newer) = ask().and_then(|releases| newest(&releases, env!("CARGO_PKG_VERSION"))) {
                if tx.send(newer).is_ok() {
                    repaint();
                }
                return;
            }
            std::thread::sleep(EVERY);
        }
    });
    rx
}

fn ask() -> Option<Value> {
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(20))).user_agent("music-overlayer").build().into();
    let mut response = agent.get(RELEASES).header("Accept", "application/vnd.github+json").call().ok()?;
    response.body_mut().with_config().limit(2_000_000).read_json().ok()
}

/// "1.2.0" as numbers.
fn version(text: &str) -> Option<(u32, u32, u32)> {
    let mut parts = text.trim().split('.').map(|part| part.parse().ok());
    let found = (parts.next()??, parts.next()??, parts.next().unwrap_or(Some(0))?);
    parts.next().is_none().then_some(found)
}

/// The newest finished Rust release in GitHub's list, if it's newer than `current`.
fn newest(releases: &Value, current: &str) -> Option<Newer> {
    let current = version(current)?;
    releases
        .as_array()?
        .iter()
        .filter(|release| !release["draft"].as_bool().unwrap_or(true) && !release["prerelease"].as_bool().unwrap_or(true))
        .filter_map(|release| {
            let number = version(release["tag_name"].as_str()?.strip_prefix(TAG_START)?)?;
            let page = release["html_url"].as_str().filter(|page| page.starts_with(PAGES))?;
            Some((number, page))
        })
        .filter(|(number, _)| *number > current)
        .max_by_key(|(number, _)| *number)
        .map(|((major, minor, patch), page)| Newer { version: format!("{major}.{minor}.{patch}"), page: page.to_owned() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn release(tag: &str, draft: bool, prerelease: bool) -> Value {
        json!({ "tag_name": tag, "draft": draft, "prerelease": prerelease, "html_url": format!("{PAGES}releases/tag/{tag}") })
    }

    #[test]
    fn versions_are_read() {
        assert_eq!(version("1.2.3"), Some((1, 2, 3)));
        assert_eq!(version("2.0"), Some((2, 0, 0)));
        assert!(version("1.2.3.4").is_none() && version("one").is_none() && version("").is_none());
    }

    #[test]
    fn only_a_newer_finished_rust_release_counts() {
        let list = json!([
            release("v9.0.0", false, false),
            release("rust-v1.1.0", false, false),
            release("rust-v1.3.0", false, true),
            release("rust-v1.2.1", false, false),
            release("rust-v1.2.0", false, false),
            release("rust-v2.0.0", true, false),
        ]);
        let newer = newest(&list, "1.1.0").unwrap();
        assert_eq!(newer.version, "1.2.1");
        assert!(newer.page.ends_with("rust-v1.2.1"));
        assert_eq!(newest(&list, "1.2.1"), None);
        assert_eq!(newest(&list, "1.5.0"), None);
        // A page somewhere else isn't trusted.
        let elsewhere = json!([{ "tag_name": "rust-v3.0.0", "draft": false, "prerelease": false, "html_url": "https://example.com/x" }]);
        assert_eq!(newest(&elsewhere, "1.0.0"), None);
        assert_eq!(newest(&json!({ "message": "rate limited" }), "1.0.0"), None);
    }
}
