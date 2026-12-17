//! Generated descriptions and search phrases per symbol, so `search` matches words the code itself never uses.
//! The tool writes the chunks and checks what comes back; the text is written by whoever fills the chunks in.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use rusqlite::{Connection, params};
use serde::Deserialize;

use crate::config::Config;
use crate::tokens;

const TEXT_CAP: usize = 2000;
const CODE_CAP: usize = 1500;

type Res<T> = Result<T, Box<dyn std::error::Error>>;

/// The source of a symbol: its lines, capped. Its hash is what a description is stored under.
pub fn text(source: &str, line: usize, lines: usize) -> String {
    let all: Vec<&str> = source.lines().skip(line.saturating_sub(1)).take(lines.max(1)).collect();
    let mut text = all.join("\n");
    if let Some((cut, _)) = text.char_indices().nth(TEXT_CAP) {
        text.truncate(cut);
    }
    text
}

pub struct Written {
    pub symbols: usize,
    pub chunks: usize,
}

/// One `chunk-NN.md` per `size` symbols without a description, and `chunk-NN.map.json` from its ids to content hashes.
pub fn export(cfg: &Config, conn: &Connection, dir: &Path, project: Option<&str>, size: usize) -> Res<Written> {
    let mut statement = conn.prepare(
        "SELECT s.hash, s.file_path, s.line, s.lines FROM symbols s
         WHERE s.id IN (SELECT min(id) FROM symbols WHERE kind != 'constant' AND (?1 IS NULL OR project = ?1)
                        GROUP BY hash)
           AND NOT EXISTS (SELECT 1 FROM descriptions d WHERE d.hash = s.hash)
         ORDER BY 2, 3",
    )?;
    let rows: Vec<(String, String, i64, i64)> = statement
        .query_map([project], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<Result<_, _>>()?;
    std::fs::create_dir_all(dir)?;
    let mut sources: HashMap<String, String> = HashMap::new();
    let chunks = rows.chunks(size.max(1));
    let count = chunks.len();
    for (number, chunk) in chunks.enumerate() {
        let mut page = String::new();
        let mut map = BTreeMap::new();
        for (at, (hash, file, line, lines)) in chunk.iter().enumerate() {
            let id = format!("f{:03}", at + 1);
            let source = sources
                .entry(file.clone())
                .or_insert_with(|| std::fs::read_to_string(cfg.root.join(file)).unwrap_or_default());
            let mut code = text(source, *line as usize, *lines as usize);
            if let Some((cut, _)) = code.char_indices().nth(CODE_CAP) {
                code.truncate(cut);
            }
            page.push_str(&format!("### {id} — {file}\n```\n{code}\n```\n\n"));
            map.insert(id, hash.clone());
        }
        let name = format!("chunk-{:02}", number + 1);
        std::fs::write(dir.join(format!("{name}.md")), page)?;
        std::fs::write(dir.join(format!("{name}.map.json")), serde_json::to_string(&map)?)?;
    }
    Ok(Written {
        symbols: rows.len(),
        chunks: count,
    })
}

#[derive(Deserialize)]
struct Line {
    id: String,
    description: String,
    phrases: Vec<String>,
}

#[derive(Default)]
pub struct Read {
    pub stored: usize,
    pub invalid: usize,
    pub missing: Vec<(String, Vec<String>)>,
}

/// Stores what `chunk-NN.out.jsonl` says for the ids of `chunk-NN.map.json`, and lists the ids left without text.
pub fn ingest(conn: &Connection, dir: &Path) -> Res<Read> {
    let mut read = Read::default();
    let mut maps: Vec<_> = std::fs::read_dir(dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.to_string_lossy().ends_with(".map.json"))
        .collect();
    maps.sort();
    for map_path in maps {
        let name = map_path
            .file_name()
            .map_or(String::new(), |n| n.to_string_lossy().replace(".map.json", ""));
        let map: BTreeMap<String, String> = serde_json::from_str(&std::fs::read_to_string(&map_path)?)?;
        let answers = std::fs::read_to_string(dir.join(format!("{name}.out.jsonl"))).unwrap_or_default();
        let mut done: HashSet<&String> = HashSet::new();
        for line in answers.lines().filter(|l| !l.trim().is_empty()) {
            let parsed = serde_json::from_str::<Line>(line).ok().filter(|l| {
                !l.description.trim().is_empty()
                    && !l.phrases.is_empty()
                    && l.phrases.iter().all(|p| !p.trim().is_empty())
            });
            let Some((id, hash)) = parsed.as_ref().and_then(|l| map.get_key_value(&l.id)) else {
                read.invalid += 1;
                continue;
            };
            let answer = parsed.as_ref().expect("checked above");
            let phrases = answer.phrases.join("; ");
            conn.execute(
                "INSERT OR REPLACE INTO descriptions(hash, description, phrases) VALUES (?1, ?2, ?3)",
                params![hash, answer.description.trim(), phrases],
            )?;
            conn.execute(
                "UPDATE symbols_fts SET about = ?2 WHERE rowid IN (SELECT id FROM symbols WHERE hash = ?1)",
                params![hash, format!("{} {phrases}", answer.description.trim())],
            )?;
            if done.insert(id) {
                read.stored += 1;
            }
        }
        let missing: Vec<String> = map.keys().filter(|id| !done.contains(id)).cloned().collect();
        if !missing.is_empty() {
            read.missing.push((name, missing));
        }
    }
    Ok(read)
}

fn stem(word: &str) -> &str {
    let word = word.strip_suffix("ing").filter(|w| w.len() >= 4).unwrap_or(word);
    let word = word.strip_suffix("es").filter(|w| w.len() >= 4).unwrap_or(word);
    let word = word.strip_suffix('s').filter(|w| w.len() >= 3).unwrap_or(word);
    word.strip_suffix('e').filter(|w| w.len() >= 3).unwrap_or(word)
}

/// How rare each search word is in the generated text of the index, from 0 (in most of it) to 1 (in none).
pub fn rarity(conn: &Connection, words: &[String]) -> rusqlite::Result<Vec<f64>> {
    let total: f64 = conn.query_row("SELECT count(*) FROM descriptions", [], |r| r.get(0))?;
    if total < 1.0 {
        return Ok(vec![0.0; words.len()]);
    }
    let mut count = conn.prepare_cached("SELECT count(*) FROM symbols_fts WHERE symbols_fts MATCH ?1")?;
    words
        .iter()
        .map(|word| {
            let with: f64 = count.query_row([format!("about:\"{word}\"")], |r| r.get(0))?;
            Ok((1.0 - (with + 1.0).ln() / (total + 1.0).ln()).clamp(0.0, 1.0))
        })
        .collect()
}

/// The rarity of each search word the generated text has, plural and -ing forms counted as the same word.
pub fn matched(words: &[String], rarity: &[f64], about: &str) -> Vec<f64> {
    if about.trim().is_empty() {
        return Vec::new();
    }
    let has: HashSet<String> = tokens::words(about).iter().map(|w| stem(w).to_string()).collect();
    words
        .iter()
        .zip(rarity)
        .filter(|(word, _)| has.contains(stem(word)))
        .map(|(_, rarity)| *rarity)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terms_match_generated_text_across_word_forms() {
        let words = vec!["accents".to_string(), "normalize".to_string(), "invoice".to_string()];
        let rarity = [0.9, 0.2, 0.5];
        assert_eq!(
            matched(&words, &rarity, "Removes accent marks; normalizing text for search"),
            vec![0.9, 0.2]
        );
        assert!(matched(&words, &rarity, "").is_empty());
    }

    #[test]
    fn text_is_the_lines_of_the_symbol() {
        assert_eq!(text("a\nb\nc\nd", 2, 2), "b\nc");
        assert_eq!(text("a", 1, 0), "a");
    }
}
