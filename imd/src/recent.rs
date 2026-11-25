//! Recently-used list, ranked by frecency.
//!
//! Each entry keeps an exponentially decaying use count: every use adds 1, and the
//! count halves every [`HALF_LIFE_SECS`]. Heavily used items stay on top, while
//! something used once just now still outranks one-offs from earlier in the week.
//!
//! Every score decays at the same rate, so relative order only changes when an
//! item is used. The file is therefore kept sorted best-first, and readers (the
//! picker reads `recent.json` directly) simply take it in order.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

#[cfg(not(feature = "test-variant"))]
const SUBDIR: &str = "emojizasu";
#[cfg(feature = "test-variant")]
const SUBDIR: &str = "emojizasu-test";

const MAX: usize = 40;
const HALF_LIFE_SECS: f64 = 7.0 * 24.0 * 60.0 * 60.0;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Entry {
    text: String,
    /// Decayed use count as of `last`.
    score: f64,
    /// Unix time (seconds) of the most recent use.
    last: u64,
}

impl Entry {
    fn score_at(&self, now: u64) -> f64 {
        let age = now.saturating_sub(self.last) as f64;
        self.score * (-age / HALF_LIFE_SECS).exp2()
    }
}

/// On-disk element: the current [`Entry`] or a bare string from the old
/// most-recent-first format.
#[derive(Deserialize)]
#[serde(untagged)]
enum Stored {
    Entry(Entry),
    Legacy(String),
}

pub(crate) fn path() -> PathBuf {
    if let Ok(p) = std::env::var("EMOJIZASU_RECENT_FILE") {
        return PathBuf::from(p);
    }
    let base = std::env::var("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".into()))
                .join(".local/state")
        });
    base.join(SUBDIR).join("recent.json")
}

/// The ranked list of texts, best first, as a JSON array string.
pub(crate) fn load_json(path: &Path) -> String {
    let texts: Vec<String> = load(path, now()).into_iter().map(|e| e.text).collect();
    serde_json::to_string(&texts).unwrap_or_else(|_| "[]".into())
}

pub(crate) fn update(path: &Path, text: &str) -> std::io::Result<()> {
    let now = now();
    let list = record(load(path, now), text, now);
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p)?;
    }
    std::fs::write(path, serde_json::to_string_pretty(&list).unwrap())?;
    Ok(())
}

/// Count one use of `text` at `now` and return the list re-ranked best-first.
/// The just-used item is always kept, even if it ranks below everything else.
fn record(mut list: Vec<Entry>, text: &str, now: u64) -> Vec<Entry> {
    let mut prior = 0.0;
    list.retain(|e| {
        if e.text == text {
            prior += e.score_at(now);
        }
        e.text != text
    });
    let used = Entry {
        text: text.to_string(),
        score: prior + 1.0,
        last: now,
    };

    list.sort_by(|a, b| b.score_at(now).total_cmp(&a.score_at(now)));
    list.truncate(MAX - 1);
    let pos = list.partition_point(|e| e.score_at(now) > used.score);
    list.insert(pos, used);
    list
}

fn load(path: &Path, now: u64) -> Vec<Entry> {
    let stored: Vec<Stored> = std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    stored
        .into_iter()
        .enumerate()
        .map(|(i, s)| match s {
            Stored::Entry(e) => e,
            // Old files are most-recent-first; space them a second apart so that
            // order carries over as the tiebreak between equal single uses.
            Stored::Legacy(text) => Entry {
                text,
                score: 1.0,
                last: now.saturating_sub(i as u64),
            },
        })
        .collect()
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: u64 = 24 * 60 * 60;
    const T0: u64 = 1_700_000_000;

    fn texts(list: &[Entry]) -> Vec<&str> {
        list.iter().map(|e| e.text.as_str()).collect()
    }

    fn uses(events: &[(&str, u64)]) -> Vec<Entry> {
        events
            .iter()
            .fold(Vec::new(), |list, &(text, at)| record(list, text, at))
    }

    #[test]
    fn single_uses_rank_by_recency() {
        let list = uses(&[("a", T0), ("b", T0 + 1), ("c", T0 + 2)]);
        assert_eq!(texts(&list), ["c", "b", "a"]);
    }

    #[test]
    fn frequent_item_outranks_newer_one_off() {
        let list = uses(&[("a", T0), ("a", T0 + 100), ("a", T0 + 200), ("b", T0 + DAY)]);
        assert_eq!(texts(&list), ["a", "b"]);
    }

    #[test]
    fn stale_frequency_decays_below_fresh_use() {
        // Three uses five weeks ago are worth 3 / 2^5 < 1 today.
        let list = uses(&[
            ("a", T0),
            ("a", T0 + 100),
            ("a", T0 + 200),
            ("b", T0 + 35 * DAY),
        ]);
        assert_eq!(texts(&list), ["b", "a"]);
    }

    #[test]
    fn repeat_use_accumulates_decayed_score() {
        let list = uses(&[("a", T0), ("a", T0 + 7 * DAY)]);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].last, T0 + 7 * DAY);
        assert!((list[0].score - 1.5).abs() < 1e-9);
    }

    #[test]
    fn just_used_item_survives_full_list() {
        let mut list = Vec::new();
        for i in 0..MAX as u64 {
            let t = format!("hot{i}");
            list = record(list, &t, T0);
            list = record(list, &t, T0 + 1);
        }
        list = record(list, "new", T0 + 2);
        assert_eq!(list.len(), MAX);
        assert_eq!(list.last().unwrap().text, "new");
    }

    #[test]
    fn migrates_legacy_string_list_in_order() {
        let dir = std::env::temp_dir().join(format!("emojizasu-recent-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("recent.json");
        std::fs::write(&file, r#"["c","b","a"]"#).unwrap();

        assert_eq!(load_json(&file), r#"["c","b","a"]"#);
        update(&file, "a").unwrap();
        assert_eq!(load_json(&file), r#"["a","c","b"]"#);

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
