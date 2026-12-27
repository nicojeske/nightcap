//! Achievements, from Steam's stats cache in `appcache/stats/`: `UserGameStats_<accountid>_<appid>.bin` says
//! when each was unlocked, `UserGameStatsSchema_<appid>.bin` what each is called. Both are binary KeyValues,
//! read as untrusted.

use std::collections::HashMap;

use super::vdf::{self, Value};

/// An achievement is a bit of a stat: (stat id, bit).
pub type Id = (u32, u32);

#[derive(Debug, PartialEq, Eq)]
pub struct Achievement {
    /// Steam's API name.
    pub name: String,
    /// The display name.
    pub title: String,
}

type Tree = [(String, Value)];

fn child<'a>(tree: &'a Tree, key: &str) -> Option<&'a Value> {
    tree.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| v)
}

/// The entries that are subtrees under a number.
fn numbered(tree: &Tree) -> impl Iterator<Item = (u32, &Tree)> {
    tree.iter().filter_map(|(k, v)| Some((k.parse().ok()?, v.tree()?)))
}

/// When each unlocked achievement was unlocked, in Unix seconds. None: not a stats file.
pub fn unlock_times(data: &[u8]) -> Option<HashMap<Id, u64>> {
    let file = vdf::parse(data)?;
    let cache = child(&file, "cache")?.tree()?;
    let mut out = HashMap::new();
    for (stat, entries) in numbered(cache) {
        let Some(times) = child(entries, "AchievementTimes").and_then(Value::tree) else { continue };
        for (bit, time) in times {
            if let (Ok(bit), Some(time)) = (bit.parse(), time.int()) {
                // Unix seconds past 2038 wrap into the negative
                out.insert((stat, bit), u64::from(time as u32));
            }
        }
    }
    Some(out)
}

/// Every achievement of a schema, titled in `language` (else English, else by its API name). None: not a
/// schema.
pub fn schema(data: &[u8], language: &str) -> Option<HashMap<Id, Achievement>> {
    let file = vdf::parse(data)?;
    let app = file.first()?.1.tree()?;
    let stats = child(app, "stats")?.tree()?;
    let mut out = HashMap::new();
    for (stat, entry) in numbered(stats) {
        let Some(bits) = child(entry, "bits").and_then(Value::tree) else { continue };
        for (bit, achievement) in numbered(bits) {
            let Some(name) = child(achievement, "name").and_then(Value::str) else { continue };
            let title = child(achievement, "display")
                .and_then(Value::tree)
                .and_then(|display| child(display, "name"))
                .and_then(|title| match title {
                    Value::Str(title) => Some(title.as_str()),
                    title => {
                        let titles = title.tree()?;
                        child(titles, language).or_else(|| child(titles, "english"))?.str()
                    }
                });
            let title = title.unwrap_or(name).to_owned();
            out.insert((stat, bit), Achievement { name: name.to_owned(), title });
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const STATS: &[u8] = include_bytes!("../../tests/fixtures/UserGameStats_1_418650.bin");
    const SCHEMA: &[u8] = include_bytes!("../../tests/fixtures/UserGameStatsSchema_418650.bin");

    #[test]
    fn the_stats_say_when_each_achievement_was_unlocked() {
        let times = unlock_times(STATS).unwrap();
        let expected = [((1, 0), 1_700_000_000), ((1, 1), 1_700_000_100)];
        assert_eq!(times, expected.into_iter().collect());
    }

    #[test]
    fn a_stats_file_without_achievements_has_none() {
        assert_eq!(unlock_times(b"\x00cache\0\x02crc\0\x01\0\0\0\x08\x08").unwrap(), Default::default());
    }

    #[test]
    fn the_schema_names_each_in_steams_language_falling_back_to_english() {
        let german = schema(SCHEMA, "german").unwrap();
        assert_eq!(german[&(1, 1)], Achievement { name: "ACH_1".into(), title: "name 1 (english)".into() });
        assert_eq!(schema(SCHEMA, "schinese").unwrap()[&(1, 2)].title, "成就 name 2");
        assert_eq!(german.len(), 3);
    }

    #[test]
    fn a_damaged_file_is_unparseable() {
        for bytes in [&STATS[..STATS.len() / 2], b"not a stats file", b""] {
            assert_eq!(unlock_times(bytes), None);
            assert_eq!(schema(bytes, "english"), None);
        }
    }
}
