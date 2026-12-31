//! Dictionary with trie index + character bigram/trigram statistics.
//!
//! The frozen MEM-78 B dictionary is `dictionary-40k-ja.json` (27,477 entries:
//! romaji key -> {hira, rank, surface, ...}). It is derived from wordfreq data
//! via pykakasi. This external dictionary is not distributed with Glint.

use std::collections::HashMap;

use crate::error::TypoError;
use crate::json::{self, Json};
use crate::romaji::rank_penalty;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DictEntry {
    pub hira: String,
    pub surface: String,
    pub rank: i64,
}

#[derive(Clone, Debug, Default)]
struct TrieNode {
    children: Vec<(char, usize)>,
    terminal: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Trie {
    nodes: Vec<TrieNode>,
}

impl Trie {
    pub fn new() -> Self {
        Trie {
            nodes: vec![TrieNode::default()],
        }
    }
    pub fn insert(&mut self, word: &str) {
        let mut node = 0usize;
        for ch in word.chars() {
            let next = self.nodes[node]
                .children
                .iter()
                .find(|(c, _)| *c == ch)
                .map(|(_, idx)| *idx);
            if let Some(next) = next {
                node = next;
            } else {
                let idx = self.nodes.len();
                self.nodes.push(TrieNode::default());
                self.nodes[node].children.push((ch, idx));
                node = idx;
            }
        }
        self.nodes[node].terminal = true;
    }
    pub fn contains(&self, word: &str) -> bool {
        let mut node = 0usize;
        for ch in word.chars() {
            let Some((_, next)) = self.nodes[node]
                .children
                .iter()
                .find(|(c, _)| *c == ch)
            else {
                return false;
            };
            node = *next;
        }
        self.nodes[node].terminal
    }
    /// Deterministic prefix enumeration (lexicographic).
    pub fn words_with_prefix(&self, prefix: &str, limit: usize) -> Vec<String> {
        let mut node = 0usize;
        for ch in prefix.chars() {
            let Some((_, next)) = self.nodes[node]
                .children
                .iter()
                .find(|(c, _)| *c == ch)
            else {
                return Vec::new();
            };
            node = *next;
        }
        let mut out = Vec::new();
        let mut buf: Vec<char> = prefix.chars().collect();
        self.collect(node, &mut buf, limit, &mut out);
        out
    }
    fn collect(&self, node: usize, buf: &mut Vec<char>, limit: usize, out: &mut Vec<String>) {
        if out.len() >= limit {
            return;
        }
        if self.nodes[node].terminal {
            out.push(buf.iter().collect());
        }
        let mut children = self.nodes[node].children.clone();
        children.sort_by_key(|(c, _)| *c);
        for (ch, child) in children {
            if out.len() >= limit {
                break;
            }
            buf.push(ch);
            self.collect(child, buf, limit, out);
            buf.pop();
        }
    }
}

#[derive(Clone, Debug)]
pub struct Dictionary {
    entries: HashMap<String, DictEntry>,
    trie: Trie,
    pub bigram_freq: HashMap<String, u64>,
    pub trigram_freq: HashMap<String, u64>,
    pub vocabulary_keys: usize,
}

impl Dictionary {
    pub fn from_json_text(text: &str) -> Result<Self, TypoError> {
        let value = json::parse(text)?;
        let entries_json = value
            .get("entries")
            .and_then(|v| v.as_object())
            .ok_or_else(|| TypoError::Parse("dictionary JSON has no 'entries' object".into()))?;
        let mut entries = HashMap::with_capacity(entries_json.len());
        for (key, item) in entries_json {
            let obj = item
                .as_object()
                .ok_or_else(|| TypoError::Parse(format!("dictionary entry '{key}' is not an object")))?;
            let get = |name: &str| -> Option<&Json> {
                obj.iter().find(|(k, _)| k == name).map(|(_, v)| v)
            };
            let hira = get("hira")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let surface = get("surface")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let rank = get("rank")
                .and_then(|v| v.as_i64())
                .ok_or_else(|| TypoError::Parse(format!("dictionary entry '{key}' missing rank")))?;
            entries.insert(
                key.clone(),
                DictEntry {
                    hira,
                    surface,
                    rank,
                },
            );
        }
        Ok(Self::from_entries(entries))
    }

    pub fn from_entries(entries: HashMap<String, DictEntry>) -> Self {
        let mut trie = Trie::new();
        let mut bigram_freq: HashMap<String, u64> = HashMap::new();
        let mut trigram_freq: HashMap<String, u64> = HashMap::new();
        let mut vocabulary_keys = 0usize;
        for key in entries.keys() {
            trie.insert(key);
            let valid_key = key
                .chars()
                .all(|c| c.is_ascii_alphabetic() && c.is_ascii_lowercase())
                && key.len() >= 2;
            if valid_key {
                vocabulary_keys += 1;
                let bytes = key.as_bytes();
                for i in 0..bytes.len() - 1 {
                    let gram = String::from_utf8_lossy(&bytes[i..i + 2]).to_string();
                    *bigram_freq.entry(gram).or_insert(0) += 1;
                }
                for i in 0..bytes.len() - 2 {
                    let gram = String::from_utf8_lossy(&bytes[i..i + 3]).to_string();
                    *trigram_freq.entry(gram).or_insert(0) += 1;
                }
            }
        }
        Dictionary {
            entries,
            trie,
            bigram_freq,
            trigram_freq,
            vocabulary_keys,
        }
    }

    pub fn get(&self, key: &str) -> Option<&DictEntry> {
        self.entries.get(key)
    }

    pub fn contains_word(&self, key: &str) -> bool {
        // Trie is the canonical membership index for candidate generation.
        self.trie.contains(key)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn words_with_prefix(&self, prefix: &str, limit: usize) -> Vec<String> {
        self.trie.words_with_prefix(prefix, limit)
    }

    pub fn entry_count_matching_trie(&self, probe: &str) -> bool {
        self.trie.contains(probe)
    }

    pub fn gram_features(&self, text: &str, size: usize) -> (f64, f64) {
        let chars: Vec<char> = text.chars().collect();
        if chars.len() < size {
            return (0.0, 1.0);
        }
        let freq = if size == 2 {
            &self.bigram_freq
        } else {
            &self.trigram_freq
        };
        let count = chars.len() - size + 1;
        let mut total = 0.0f64;
        let mut unknown = 0usize;
        for i in 0..count {
            let gram: String = chars[i..i + size].iter().collect();
            let c = *freq.get(&gram).unwrap_or(&0);
            if c == 0 {
                unknown += 1;
            }
            total += (c as f64).ln_1p();
        }
        (total / count as f64, unknown as f64 / count as f64)
    }

    pub fn rank_penalty_of(&self, rank: i64) -> f64 {
        rank_penalty(rank)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trie_prefix_and_membership() {
        let mut entries = HashMap::new();
        for (key, rank) in [("kaki", 1), ("kakki", 2), ("kakera", 3), ("sushi", 4)] {
            entries.insert(
                key.to_string(),
                DictEntry {
                    hira: "か".into(),
                    surface: "x".into(),
                    rank,
                },
            );
        }
        let d = Dictionary::from_entries(entries);
        assert!(d.contains_word("kaki"));
        assert!(!d.contains_word("kak"));
        assert_eq!(
            d.words_with_prefix("kak", 10),
            vec!["kakera".to_string(), "kaki".to_string(), "kakki".to_string()]
        );
    }

    #[test]
    fn gram_features_match_python_semantics() {
        let mut entries = HashMap::new();
        entries.insert(
            "kaki".into(),
            DictEntry {
                hira: "かき".into(),
                surface: "柿".into(),
                rank: 1,
            },
        );
        let d = Dictionary::from_entries(entries);
        let (score, unknown) = d.gram_features("kaki", 2);
        assert!((score - 2.0f64.ln()).abs() < 1e-12);
        assert_eq!(unknown, 0.0);
        let (short, short_unknown) = d.gram_features("a", 2);
        assert_eq!(short, 0.0);
        assert_eq!(short_unknown, 1.0);
    }
}
