use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use rusqlite::Connection;
use serde_json::json;

use crate::config::{self, Config};
use crate::matcher::{self, Request, TextKind};
use crate::search::{self, Search};
use crate::transcript::{self, Event};

type Res<T> = Result<T, Box<dyn std::error::Error>>;

/// When each file first entered git, so a past session is not pointed at code that did not exist yet.
fn added_dates(root: &Path) -> HashMap<String, i64> {
    let output = Command::new("git")
        .args(["log", "--diff-filter=A", "--name-only", "--format=@%at"])
        .current_dir(root)
        .output();
    let mut added = HashMap::new();
    let Ok(output) = output else { return added };
    let mut current = 0;
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        if let Some(stamp) = line.strip_prefix('@') {
            current = stamp.parse().unwrap_or(0);
        } else if !line.is_empty() {
            added.insert(line.to_string(), current);
        }
    }
    added
}

#[derive(Default)]
struct Totals {
    sessions: usize,
    prompts: usize,
    writes: usize,
    searches: usize,
    empty_searches: usize,
    injections: usize,
    pointers: usize,
    touched_later: usize,
    not_yet_existing: usize,
    by_event: HashMap<String, usize>,
    by_signal: HashMap<&'static str, usize>,
    micros: Vec<u128>,
}

struct Replayer<'a> {
    cfg: &'a Config,
    conn: &'a Connection,
    added: HashMap<String, i64>,
    out: std::fs::File,
    totals: Totals,
}

pub fn run(cfg: &Config, conn: &Connection, dirs: &[String], out_path: &Path) -> Res<()> {
    let mut files: Vec<PathBuf> = Vec::new();
    for dir in dirs {
        transcript::find_transcripts(Path::new(dir), &mut files);
    }
    files.sort();
    let mut replayer = Replayer {
        cfg,
        conn,
        added: added_dates(&cfg.root),
        out: std::fs::File::create(out_path)?,
        totals: Totals::default(),
    };
    for file in &files {
        replayer.session(file)?;
    }
    replayer.summary(out_path);
    Ok(())
}

impl Replayer<'_> {
    fn session(&mut self, file: &Path) -> Res<()> {
        let entries = transcript::read(file);
        if entries.is_empty() {
            return Ok(());
        }
        self.totals.sessions += 1;
        let rel = |path: &str| self.cfg.relativize(path);
        let touches: Vec<Option<String>> = entries
            .iter()
            .map(|e| match &e.event {
                Event::Read { path } | Event::Write { path, .. } => rel(path),
                _ => None,
            })
            .collect();
        let session = file
            .file_stem()
            .map_or(String::new(), |s| s.to_string_lossy().into_owned());
        let mut seen: HashSet<String> = HashSet::new();
        for (at, entry) in entries.iter().enumerate() {
            let (label, text, kind, target) = match &entry.event {
                Event::Compact => {
                    seen.clear();
                    continue;
                }
                Event::Search {
                    pattern,
                    paths,
                    cwd,
                    empty,
                    ..
                } => {
                    self.totals.empty_searches += usize::from(*empty);
                    self.totals.searches += 1;
                    let scopes = search::scopes(self.cfg, cwd, paths);
                    let request = Search {
                        pattern,
                        scopes: &scopes,
                        empty: *empty,
                    };
                    let added = &self.added;
                    let known =
                        |path: &str| seen.contains(path) || added.get(path).is_some_and(|at| *at > entry.timestamp);
                    let outcome = search::for_pattern(self.cfg, self.conn, &request, &known)?;
                    if !outcome.injected.is_empty() {
                        let later: HashSet<&String> = touches[at + 1..].iter().flatten().collect();
                        let shown = Request {
                            text: pattern,
                            kind: TextKind::Code,
                            project: None,
                            target_file: scopes.first().map(String::as_str),
                        };
                        self.record(
                            &session,
                            entry.timestamp,
                            if *empty { "Search (empty)" } else { "Search" },
                            &shown,
                            &outcome.injected,
                            &later,
                        )?;
                    }
                    seen.extend(outcome.injected.into_iter().map(|h| h.file_path));
                    continue;
                }
                Event::Read { .. } => {
                    seen.extend(touches[at].clone());
                    continue;
                }
                Event::Prompt { text } => {
                    self.totals.prompts += 1;
                    ("UserPromptSubmit".to_string(), text, TextKind::Prompt, None)
                }
                Event::Write { tool, path, content } => {
                    let target = touches[at].clone();
                    if target.is_none() || !config::is_hook_target(path) {
                        seen.extend(target);
                        continue;
                    }
                    self.totals.writes += 1;
                    (tool.clone(), content, TextKind::Code, target)
                }
            };
            let project = target
                .as_deref()
                .and_then(|t| self.cfg.project_of(t))
                .map(|(p, _)| p.name.as_str());
            let request = Request {
                text,
                kind,
                project,
                target_file: target.as_deref(),
            };
            let added = &self.added;
            let known = |path: &str| {
                seen.contains(path)
                    || added
                        .get(path)
                        .is_some_and(|at| *at > entry.timestamp && entry.timestamp > 0)
            };
            let started = Instant::now();
            let outcome = matcher::find(self.cfg, self.conn, &[], &request, &known)?;
            self.totals.micros.push(started.elapsed().as_micros());
            self.totals.not_yet_existing += outcome
                .suppressed
                .iter()
                .filter(|(h, reason)| *reason == "seen" && !seen.contains(&h.file_path))
                .count();
            if !outcome.injected.is_empty() {
                let later: HashSet<&String> = touches[at + 1..].iter().flatten().collect();
                self.record(&session, entry.timestamp, &label, &request, &outcome.injected, &later)?;
            }
            seen.extend(outcome.injected.into_iter().map(|h| h.file_path));
            seen.extend(target);
        }
        Ok(())
    }

    fn record(
        &mut self,
        session: &str,
        timestamp: i64,
        label: &str,
        request: &Request,
        injected: &[matcher::Hit],
        later: &HashSet<&String>,
    ) -> Res<()> {
        self.totals.injections += 1;
        *self.totals.by_event.entry(label.to_string()).or_default() += 1;
        *self.totals.by_signal.entry(injected[0].signal.label()).or_default() += 1;
        let pointers: Vec<_> = injected
            .iter()
            .map(|h| {
                let touched = later.contains(&h.file_path);
                self.totals.pointers += 1;
                self.totals.touched_later += usize::from(touched);
                json!({
                    "project": h.project, "file": h.file_path, "line": h.line, "signature": h.signature,
                    "signal": h.signal.label(), "detail": h.detail, "touched_later": touched,
                })
            })
            .collect();
        let trigger: String = request.text.chars().take(1200).collect();
        let line = json!({
            "session": session, "ts": timestamp, "event": label, "target_file": request.target_file,
            "trigger": trigger, "pointers": pointers,
        });
        writeln!(self.out, "{line}")?;
        Ok(())
    }

    fn summary(&mut self, out_path: &Path) {
        let t = &mut self.totals;
        t.micros.sort_unstable();
        let percentile = |p: usize| {
            t.micros
                .get((t.micros.len() * p / 100).min(t.micros.len().saturating_sub(1)))
                .copied()
                .unwrap_or(0) as f64
                / 1000.0
        };
        println!("transcripts with events: {}", t.sessions);
        println!(
            "prompts: {}, code edits/writes: {}, searches: {} ({} empty)",
            t.prompts, t.writes, t.searches, t.empty_searches
        );
        println!("would-be injections: {} ({} pointers)", t.injections, t.pointers);
        let mut events: Vec<_> = t.by_event.iter().collect();
        events.sort();
        println!("  by event: {events:?}");
        let mut signals: Vec<_> = t.by_signal.iter().collect();
        signals.sort();
        println!("  by strongest signal: {signals:?}");
        println!(
            "pointers whose file the session touched later anyway: {}",
            t.touched_later
        );
        println!(
            "pointers dropped because the file did not exist yet: {}",
            t.not_yet_existing
        );
        println!(
            "match time ms: median {:.2}, p95 {:.2}, max {:.2}",
            percentile(50),
            percentile(95),
            percentile(100)
        );
        println!("report: {}", out_path.display());
    }
}
