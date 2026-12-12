//! What the server browser keeps between games, in the mod's data folder:
//! `favourites.json` (the keys of starred servers) and `history.json` (the
//! servers last joined, newest first).

use std::path::Path;

use serde_json::{Value, json};

/// Servers kept in the history.
pub const HISTORY: usize = 20;

/// A server joined before: enough to join it again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Visit {
    /// The server's key, empty for an address typed in.
    pub key: String,
    pub name: String,
    /// `host:port`.
    pub join: String,
    /// The certificate's fingerprint, empty if it was joined without one.
    pub fingerprint: String,
    /// Unix seconds.
    pub at: u64,
}

fn read(path: &Path) -> Option<Value> {
    let bytes = std::fs::read(path).ok().filter(|b| b.len() <= 256 * 1024)?;
    serde_json::from_slice(&bytes).ok()
}

fn write(path: &Path, value: &Value) -> Result<(), String> {
    let dir = path.parent().ok_or("no folder")?;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let temp = path.with_extension(format!("{}.tmp", std::process::id()));
    std::fs::write(
        &temp,
        serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    std::fs::rename(&temp, path).map_err(|e| e.to_string())
}

pub fn favourites(dir: &Path) -> Vec<String> {
    read(&dir.join("favourites.json"))
        .and_then(|v| v["servers"].as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|k| {
            k.as_str()
                .filter(|k| !k.is_empty() && k.len() <= 128)
                .map(str::to_owned)
        })
        .take(512)
        .collect()
}

pub fn save_favourites(dir: &Path, keys: &[String]) -> Result<(), String> {
    write(&dir.join("favourites.json"), &json!({ "servers": keys }))
}

pub fn history(dir: &Path) -> Vec<Visit> {
    let text = |v: &Value, field: &str, most: usize| {
        v[field]
            .as_str()
            .filter(|s| s.len() <= most)
            .map(str::to_owned)
    };
    read(&dir.join("history.json"))
        .and_then(|v| v["servers"].as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|v| {
            Some(Visit {
                key: text(v, "key", 128).unwrap_or_default(),
                name: text(v, "name", 128)?,
                join: text(v, "join", 300).filter(|j| !j.is_empty())?,
                fingerprint: text(v, "fingerprint", 64).unwrap_or_default(),
                at: v["at"].as_u64().unwrap_or(0),
            })
        })
        .take(HISTORY)
        .collect()
}

/// `visit` put first in `history`, which keeps one entry per address.
pub fn visited(mut history: Vec<Visit>, visit: Visit) -> Vec<Visit> {
    history.retain(|v| !v.join.eq_ignore_ascii_case(&visit.join));
    history.insert(0, visit);
    history.truncate(HISTORY);
    history
}

pub fn save_history(dir: &Path, history: &[Visit]) -> Result<(), String> {
    let rows: Vec<Value> = history.iter().map(|v| json!({ "key": v.key, "name": v.name, "join": v.join, "fingerprint": v.fingerprint, "at": v.at })).collect();
    write(&dir.join("history.json"), &json!({ "servers": rows }))
}

/// An address typed in, as `host:port`, and the fingerprint beside it if one
/// was given.
pub fn direct(address: &str, fingerprint: &str) -> Result<(String, Option<String>), &'static str> {
    let address = address.trim();
    let (host, port) = address
        .rsplit_once(':')
        .ok_or("Enter the address as host:port.")?;
    let host_ok = !host.is_empty()
        && host.len() <= 253
        && if host.starts_with('[') {
            host.ends_with(']') && host.len() > 2
        } else {
            host.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
        };
    if !host_ok {
        return Err("That host name is not valid.");
    }
    if port.parse::<u16>().ok().filter(|p| *p != 0).is_none() {
        return Err("The port is a number from 1 to 65535.");
    }
    let fingerprint: String = fingerprint
        .chars()
        .filter(|c| !c.is_whitespace() && *c != ':')
        .collect();
    if fingerprint.is_empty() {
        return Ok((address.to_owned(), None));
    }
    if fingerprint.len() != 64 || !fingerprint.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("A fingerprint is 64 letters a-f and digits.");
    }
    Ok((address.to_owned(), Some(fingerprint.to_ascii_lowercase())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn visit(join: &str, at: u64) -> Visit {
        Visit {
            key: format!("k{at}"),
            name: format!("server {at}"),
            join: join.into(),
            fingerprint: "ab".repeat(32),
            at,
        }
    }

    #[test]
    fn favourites_and_history_survive_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        assert!(favourites(dir.path()).is_empty());
        assert!(history(dir.path()).is_empty());
        save_favourites(dir.path(), &["aa".into(), "bb".into()]).unwrap();
        assert_eq!(favourites(dir.path()), ["aa", "bb"]);
        let seen = visited(
            visited(Vec::new(), visit("one.example:7777", 1)),
            visit("two.example:7777", 2),
        );
        save_history(dir.path(), &seen).unwrap();
        assert_eq!(history(dir.path()), seen);
        // A file that is not ours reads as nothing.
        std::fs::write(dir.path().join("history.json"), b"[1, 2").unwrap();
        assert!(history(dir.path()).is_empty());
    }

    #[test]
    fn the_history_keeps_the_newest_visit_of_each_address() {
        let mut seen = Vec::new();
        for at in 0..30 {
            seen = visited(seen, visit(&format!("host{at}.example:1"), at));
        }
        assert_eq!(seen.len(), HISTORY);
        assert_eq!(seen[0].at, 29);
        let again = visited(seen, visit("HOST20.example:1", 99));
        assert_eq!(again.len(), HISTORY);
        assert_eq!(again[0].at, 99);
        assert_eq!(
            again
                .iter()
                .filter(|v| v.join.eq_ignore_ascii_case("host20.example:1"))
                .count(),
            1
        );
    }

    #[test]
    fn a_typed_address_needs_a_host_and_a_port() {
        assert_eq!(
            direct(" play.example.org:7777 ", ""),
            Ok(("play.example.org:7777".into(), None))
        );
        assert_eq!(direct("[::1]:7777", ""), Ok(("[::1]:7777".into(), None)));
        let fingerprint = "AB".repeat(32);
        assert_eq!(
            direct("10.0.0.2:7777", &format!(" {fingerprint} ")),
            Ok(("10.0.0.2:7777".into(), Some("ab".repeat(32))))
        );
        assert!(direct("play.example.org", "").is_err());
        assert!(direct(":7777", "").is_err());
        assert!(direct("play.example.org:0", "").is_err());
        assert!(direct("play.example.org:99999", "").is_err());
        assert!(direct("bad host:7777", "").is_err());
        assert!(direct("play.example.org:7777", "abc").is_err());
    }
}
