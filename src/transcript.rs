use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::shell;

pub enum Event {
    Prompt {
        text: String,
    },
    Read {
        path: String,
    },
    Write {
        tool: String,
        path: String,
        content: String,
    },
    Search {
        pattern: String,
        /// Absolute paths searched; empty when the search has no path of its own.
        paths: Vec<String>,
        cwd: String,
        /// Tool call whose result says whether the search found anything.
        call: String,
        empty: bool,
    },
    Compact,
}

pub struct Entry {
    pub timestamp: i64,
    pub event: Event,
}

pub fn find_transcripts(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            find_transcripts(&path, out);
        } else if path.extension().is_some_and(|e| e == "jsonl") {
            out.push(path);
        }
    }
}

pub fn is_subagent(path: &Path) -> bool {
    path.components().any(|c| c.as_os_str() == "subagents")
}

/// Seconds since the epoch for a timestamp like 2026-10-31T09:35:27.308Z.
pub fn epoch(timestamp: &str) -> Option<i64> {
    let number = |range: std::ops::Range<usize>| timestamp.get(range)?.parse::<i64>().ok();
    let (year, month, day) = (number(0..4)?, number(5..7)?, number(8..10)?);
    let (hour, minute, second) = (number(11..13)?, number(14..16)?, number(17..19)?);
    let shifted_year = if month <= 2 { year - 1 } else { year };
    let era = shifted_year.div_euclid(400);
    let year_of_era = shifted_year - era * 400;
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    Some(days * 86_400 + hour * 3600 + minute * 60 + second)
}

fn prompt_text(line: &Value) -> Option<String> {
    if line["isMeta"].as_bool() == Some(true) || line["isCompactSummary"].as_bool() == Some(true) {
        return None;
    }
    let content = &line["message"]["content"];
    let text = match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => {
            if blocks.iter().any(|b| b["type"] == "tool_result") {
                return None;
            }
            blocks
                .iter()
                .filter_map(|b| b["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n")
        }
        _ => return None,
    };
    let trimmed = text.trim();
    // Slash commands, hook feedback and task notifications arrive as user turns wrapped in a tag.
    (!trimmed.is_empty() && !trimmed.starts_with('<') && !trimmed.starts_with("[Request interrupted")).then_some(text)
}

fn tool_events(line: &Value, out: &mut Vec<Event>) {
    let Some(blocks) = line["message"]["content"].as_array() else {
        return;
    };
    for block in blocks.iter().filter(|b| b["type"] == "tool_use") {
        let input = &block["input"];
        let tool = block["name"].as_str().unwrap_or("");
        let cwd = line["cwd"].as_str().unwrap_or("");
        let search = |grep: shell::Grep| Event::Search {
            pattern: grep.pattern,
            paths: grep.paths,
            cwd: cwd.to_string(),
            call: block["id"].as_str().unwrap_or("").to_string(),
            empty: false,
        };
        if tool == "Grep" {
            out.push(search(shell::Grep {
                pattern: input["pattern"].as_str().unwrap_or("").to_string(),
                paths: input["path"].as_str().map(str::to_string).into_iter().collect(),
            }));
            continue;
        }
        if tool == "Bash" {
            let command = input["command"].as_str().unwrap_or("");
            let printed = shell::printed_paths(command).into_iter();
            out.extend(printed.map(|p| Event::Read {
                path: shell::resolve(cwd, &p),
            }));
            out.extend(shell::greps(command).into_iter().map(search));
            continue;
        }
        let Some(path) = input["file_path"].as_str().or(input["notebook_path"].as_str()) else {
            continue;
        };
        let content = match tool {
            "Read" => {
                out.push(Event::Read { path: path.to_string() });
                continue;
            }
            "Write" => input["content"].as_str().unwrap_or("").to_string(),
            "Edit" => input["new_string"].as_str().unwrap_or("").to_string(),
            "MultiEdit" => input["edits"]
                .as_array()
                .map(|edits| {
                    edits
                        .iter()
                        .filter_map(|e| e["new_string"].as_str())
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default(),
            _ => continue,
        };
        out.push(Event::Write {
            tool: tool.to_string(),
            path: path.to_string(),
            content,
        });
    }
}

/// Tool calls in this line whose result is empty: no output, or the search tool's "nothing found".
fn empty_results(line: &Value, out: &mut HashSet<String>) {
    let Some(blocks) = line["message"]["content"].as_array() else {
        return;
    };
    for block in blocks.iter().filter(|b| b["type"] == "tool_result") {
        let text = match &block["content"] {
            Value::String(text) => text.clone(),
            Value::Array(parts) => parts.iter().filter_map(|p| p["text"].as_str()).collect(),
            _ => String::new(),
        };
        let text = text.trim();
        let nothing = ["No matches found", "No files found"]
            .iter()
            .any(|n| text.starts_with(n));
        if nothing || matches!(text, "" | "(Bash completed with no output)" | "Exit code 1") {
            out.extend(block["tool_use_id"].as_str().map(str::to_string));
        }
    }
}

pub fn read(path: &Path) -> Vec<Entry> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let subagent = is_subagent(path);
    let mut entries = Vec::new();
    let mut empty_calls = HashSet::new();
    for raw in text.lines() {
        // Request dumps are most of a transcript's bytes and never carry an event.
        if raw.starts_with("{\"type\":\"api-request") || raw.starts_with("{\"type\":\"attachment") {
            continue;
        }
        let Ok(line) = serde_json::from_str::<Value>(raw) else {
            continue;
        };
        let timestamp = line["timestamp"].as_str().and_then(epoch).unwrap_or(0);
        let mut events = Vec::new();
        if line["type"] == "user" {
            empty_results(&line, &mut empty_calls);
        }
        match line["type"].as_str() {
            Some("user") if !subagent => events.extend(prompt_text(&line).map(|text| Event::Prompt { text })),
            Some("assistant") => tool_events(&line, &mut events),
            Some("system") if line["subtype"] == "compact_boundary" => events.push(Event::Compact),
            _ => {}
        }
        entries.extend(events.into_iter().map(|event| Entry { timestamp, event }));
    }
    for entry in &mut entries {
        if let Event::Search { call, empty, .. } = &mut entry.event {
            *empty = empty_calls.contains(call.as_str());
        }
    }
    entries
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_timestamps() {
        assert_eq!(epoch("1970-01-02T00:00:01.000Z"), Some(86_401));
        assert_eq!(epoch("2026-10-31T09:35:27.308Z"), Some(1_793_439_327));
    }
}
