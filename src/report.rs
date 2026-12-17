use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::config::Config;
use crate::matcher;
use crate::transcript::{self, Entry, Event};

type Res<T> = Result<T, Box<dyn std::error::Error>>;

fn session_events(transcript_path: &str) -> Vec<Entry> {
    let main = Path::new(transcript_path);
    let mut files: Vec<PathBuf> = vec![main.to_path_buf()];
    transcript::find_transcripts(&main.with_extension(""), &mut files);
    files.iter().flat_map(|f| transcript::read(f)).collect()
}

/// Whether the session opened the pointed-to file, or wrote the symbol into code without declaring it again,
/// after the pointer was shown.
fn followed(cfg: &Config, events: &[Entry], after: i64, file: &str, symbol: &str) -> Option<&'static str> {
    let mut outcome = None;
    for entry in events.iter().filter(|e| e.timestamp >= after) {
        match &entry.event {
            Event::Read { path } if cfg.relativize(path).as_deref() == Some(file) => {
                outcome = outcome.or(Some("opened"))
            }
            Event::Write { path, content, .. } => {
                if cfg.relativize(path).as_deref() == Some(file) {
                    outcome = outcome.or(Some("opened"));
                } else if content
                    .split(|c: char| !(c.is_alphanumeric() || c == '_'))
                    .any(|word| word == symbol)
                    && !matcher::declared_names(content).iter().any(|name| name == symbol)
                {
                    return Some("used");
                }
            }
            _ => {}
        }
    }
    outcome
}

pub fn run(cfg: &Config) -> Res<()> {
    let log = std::fs::read_to_string(cfg.state_dir().join("log.jsonl"))?;
    let mut transcripts: HashMap<String, Vec<Entry>> = HashMap::new();
    let (mut calls, mut injections, mut pointers, mut used, mut opened) = (0, 0, 0, 0, 0);
    let mut elapsed: Vec<f64> = Vec::new();
    for line in log.lines() {
        let Ok(entry) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        calls += 1;
        if entry["event"] != "SessionStart" {
            elapsed.extend(entry["elapsed_ms"].as_f64());
        }
        let Some(injected) = entry["injected"].as_array().filter(|i| !i.is_empty()) else {
            continue;
        };
        injections += 1;
        let path = entry["transcript_path"].as_str().unwrap_or("");
        let events = transcripts
            .entry(path.to_string())
            .or_insert_with(|| session_events(path));
        let after = entry["ts"].as_i64().unwrap_or(0) / 1000;
        println!(
            "{} {} {}",
            entry["session_id"]
                .as_str()
                .unwrap_or("")
                .chars()
                .take(8)
                .collect::<String>(),
            entry["event"].as_str().unwrap_or(""),
            entry["target_file"].as_str().unwrap_or("-")
        );
        for pointer in injected {
            let (file, symbol) = (
                pointer["file"].as_str().unwrap_or(""),
                pointer["symbol"].as_str().unwrap_or(""),
            );
            let outcome = followed(cfg, events, after, file, symbol);
            pointers += 1;
            used += usize::from(outcome == Some("used"));
            opened += usize::from(outcome == Some("opened"));
            println!(
                "  {:<8} {symbol} — {file} [{}]",
                outcome.unwrap_or("-"),
                pointer["detail"].as_str().unwrap_or("")
            );
        }
    }
    elapsed.sort_by(f64::total_cmp);
    let percentile = |p: usize| {
        elapsed
            .get((elapsed.len() * p / 100).min(elapsed.len().saturating_sub(1)))
            .copied()
            .unwrap_or(0.0)
    };
    println!("\nhook calls: {calls}, injections: {injections}, pointers: {pointers}");
    let rate = if pointers > 0 {
        100.0 * (used + opened) as f64 / pointers as f64
    } else {
        0.0
    };
    println!("followed through: {used} used in later code, {opened} opened ({rate:.0}% of pointers)");
    println!(
        "hook time ms (without SessionStart): median {:.2}, p95 {:.2}",
        percentile(50),
        percentile(95)
    );
    Ok(())
}
