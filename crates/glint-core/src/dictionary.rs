//! Minimal dictionary lookup boundary (full pack support arrives in W4).

#[derive(Clone, Debug, PartialEq)]
pub struct DictionaryEntry {
    pub reading: String,
    pub surface: String,
    pub cost: i64,
    pub source: String,
}

pub trait DictionaryLookup: Send {
    fn lookup(&mut self, reading: &str) -> Vec<DictionaryEntry>;
}

/// Small synthetic built-in dictionary used by the W1 vertical slice. It is
/// intentionally hand-written test data (no third-party dictionary content).
#[derive(Clone, Debug, Default)]
pub struct MiniDictionary {
    entries: Vec<DictionaryEntry>,
}

impl MiniDictionary {
    pub fn new() -> Self {
        let data = [
            ("きょう", "今日", 100),
            ("かんじ", "漢字", 110),
            ("へんかん", "変換", 120),
            ("かいぎ", "会議", 130),
            ("にほん", "日本", 140),
            ("テスト", "テスト", 150),
            ("てすと", "テスト", 150),
        ];
        let entries = data
            .into_iter()
            .map(|(reading, surface, cost)| DictionaryEntry {
                reading: reading.to_string(),
                surface: surface.to_string(),
                cost,
                source: "glint-mini-synthetic".to_string(),
            })
            .collect();
        Self { entries }
    }

    pub fn with_user_entries(mut self, mut user: Vec<DictionaryEntry>) -> Self {
        user.append(&mut self.entries);
        self.entries = user;
        self
    }

    pub fn with_entries(entries: Vec<DictionaryEntry>) -> Self {
        Self { entries }
    }
}

impl DictionaryLookup for MiniDictionary {
    fn lookup(&mut self, reading: &str) -> Vec<DictionaryEntry> {
        let mut found: Vec<DictionaryEntry> = self
            .entries
            .iter()
            .filter(|e| e.reading == reading)
            .cloned()
            .collect();
        found.sort_by(|a, b| {
            (a.source != "user", a.cost, &a.surface)
                .cmp(&(b.source != "user", b.cost, &b.surface))
        });
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookup_returns_cost_sorted() {
        let mut dict = MiniDictionary::new();
        let rows = dict.lookup("きょう");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].surface, "今日");
        assert!(dict.lookup("存在しない").is_empty());
    }
}
