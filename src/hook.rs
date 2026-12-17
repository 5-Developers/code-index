use std::io::{Read, Write};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, params};
use serde_json::{Value, json};

use crate::config::{self, Config};
use crate::matcher::{self, Outcome, Request, TextKind};
use crate::search::{self, Search};
use crate::{db, indexer, linked, shell};

type Res<T> = Result<T, Box<dyn std::error::Error>>;

struct Call<'a> {
    cfg: &'a Config,
    payload: &'a Value,
    session: &'a str,
    agent: &'a str,
}

/// Never fails the tool call: any problem ends in exit 0 with no output.
pub fn run() {
    let started = Instant::now();
    if std::env::var_os("CODE_INDEX_OFF").is_some() {
        return;
    }
    let mut input = String::new();
    if std::io::stdin().read_to_string(&mut input).is_err() {
        return;
    }
    let Ok(payload) = serde_json::from_str::<Value>(&input) else {
        return;
    };
    let Some(root) = config::find_root() else {
        return;
    };
    let Ok(cfg) = Config::load(&root) else { return };
    let call = Call {
        cfg: &cfg,
        payload: &payload,
        session: payload["session_id"].as_str().unwrap_or(""),
        agent: payload["agent_id"].as_str().unwrap_or(""),
    };
    let event = payload["hook_event_name"].as_str().unwrap_or("");
    let mut entry = json!({});
    let result = match event {
        "SessionStart" => call.session_start(),
        "SubagentStart" => {
            call.output("SubagentStart", &search::announcement(&cfg));
            Ok(())
        }
        "UserPromptSubmit" => call.prompt(&mut entry),
        "PreToolUse" => call.pre_tool(&mut entry),
        "PostToolUse" => call.post_tool(&mut entry),
        _ => return,
    };
    if let Err(error) = &result {
        entry["error"] = json!(error.to_string());
    }
    call.log(event, entry, started);
}

impl Call<'_> {
    fn target(&self) -> Option<String> {
        let input = &self.payload["tool_input"];
        let path = input["file_path"].as_str().or(input["notebook_path"].as_str())?;
        let rel = self.cfg.relativize(path)?;
        self.cfg
            .root
            .join(&rel)
            .parent()
            .is_some_and(|dir| dir.starts_with(&self.cfg.root))
            .then_some(rel)
    }

    fn session_start(&self) -> Res<()> {
        let mut conn = db::open(self.cfg, true)?;
        if self.payload["source"] == "compact" {
            conn.execute("DELETE FROM session_seen WHERE session_id = ?1", [self.session])?;
        }
        indexer::index_all(self.cfg, &mut conn)?;
        linked::index(self.cfg, &linked::Fetch::Never);
        if self.agent.is_empty() {
            self.output("SessionStart", &search::announcement(self.cfg));
        }
        Ok(())
    }

    fn mark_seen(&self, conn: &Connection, file: &str, reason: &str) -> Res<()> {
        conn.execute(
            "INSERT OR IGNORE INTO session_seen(session_id, agent_id, file_path, reason) VALUES (?1, ?2, ?3, ?4)",
            params![self.session, self.agent, file, reason],
        )?;
        Ok(())
    }

    fn seen(&self, conn: &Connection, file: &str) -> bool {
        conn.query_row(
            "SELECT 1 FROM session_seen WHERE session_id = ?1 AND agent_id = ?2 AND file_path = ?3",
            params![self.session, self.agent, file],
            |_| Ok(()),
        )
        .is_ok()
    }

    fn find(&self, conn: &Connection, request: &Request, entry: &mut Value) -> Res<Outcome> {
        let outcome = matcher::find(self.cfg, conn, &linked::open(self.cfg), request, &|file| {
            self.seen(conn, file)
        })?;
        self.record(conn, &outcome, entry)?;
        Ok(outcome)
    }

    fn record(&self, conn: &Connection, outcome: &Outcome, entry: &mut Value) -> Res<()> {
        for h in &outcome.injected {
            self.mark_seen(conn, &h.file_path, "pointed")?;
        }
        let describe = |h: &matcher::Hit| json!({"symbol": h.symbol, "file": h.file_path, "signal": h.signal.label(), "detail": h.detail});
        entry["signal"] = json!(outcome.candidates.first().map(|h| h.signal.label()));
        entry["candidates"] = outcome
            .candidates
            .iter()
            .enumerate()
            .map(|(rank, h)| json!({"rank": rank + 1, "score": (h.score * 10.0).round() / 10.0, "symbol": h.symbol, "file": h.file_path}))
            .collect();
        entry["suppressed"] = outcome
            .suppressed
            .iter()
            .map(|(h, reason)| json!({"file": h.file_path, "reason": reason}))
            .collect();
        entry["injected"] = outcome.injected.iter().map(describe).collect();
        Ok(())
    }

    fn output(&self, event: &str, context: &str) {
        println!(
            "{}",
            json!({"hookSpecificOutput": {"hookEventName": event, "additionalContext": context}})
        );
    }

    fn cwd(&self) -> &str {
        self.payload["cwd"].as_str().unwrap_or("")
    }

    fn is_empty(&self) -> bool {
        let response = &self.payload["tool_response"];
        match self.payload["tool_name"].as_str() {
            Some("Bash") => response["stdout"].as_str().is_some_and(|out| out.trim().is_empty()),
            _ => {
                let text = response.as_str().or(response["content"].as_str()).unwrap_or("");
                response["numFiles"] == 0 || text.starts_with("No matches found") || text.starts_with("No files found")
            }
        }
    }

    /// A search gets its pointers with its results, which is before anything is written.
    fn post_search(&self, entry: &mut Value) -> Res<()> {
        let input = &self.payload["tool_input"];
        let greps = match self.payload["tool_name"].as_str() {
            Some("Grep") => vec![shell::Grep {
                pattern: input["pattern"].as_str().unwrap_or("").to_string(),
                paths: input["path"].as_str().map(str::to_string).into_iter().collect(),
            }],
            _ => shell::greps(input["command"].as_str().unwrap_or("")),
        };
        if greps.is_empty() {
            return Ok(());
        }
        let conn = db::open(self.cfg, false)?;
        for grep in greps.iter().take(3) {
            let scopes = search::scopes(self.cfg, self.cwd(), &grep.paths);
            let request = Search {
                pattern: &grep.pattern,
                scopes: &scopes,
                empty: self.is_empty(),
            };
            let outcome = search::for_pattern(self.cfg, &conn, &request, &|file| self.seen(&conn, file))?;
            if outcome.candidates.is_empty() {
                continue;
            }
            entry["pattern"] = json!(grep.pattern);
            self.record(&conn, &outcome, entry)?;
            if !outcome.injected.is_empty() {
                self.output("PostToolUse", &search::render(self.cfg, &outcome.injected));
                break;
            }
        }
        Ok(())
    }

    fn post_shell(&self) -> Res<()> {
        let command = self.payload["tool_input"]["command"].as_str().unwrap_or("");
        let paths = shell::printed_paths(command);
        if paths.is_empty() {
            return Ok(());
        }
        let conn = db::open(self.cfg, false)?;
        for path in paths {
            let file = self.cfg.scope_of(&shell::resolve(self.cwd(), &path));
            let indexed: bool =
                conn.query_row("SELECT count(*) FROM files WHERE file_path = ?1", [&file], |r| r.get(0))?;
            if indexed {
                self.mark_seen(&conn, &file, "printed")?;
            }
        }
        Ok(())
    }

    fn emit(&self, event: &str, outcome: &Outcome, project: Option<&str>) {
        if outcome.injected.is_empty() {
            return;
        }
        let pointers = matcher::render(self.cfg, &outcome.injected, project);
        // Experimental: hold the write back once so the pointers are read before the file exists.
        let output = if event == "PreToolUse" && std::env::var_os("CODE_INDEX_BEFORE").is_some() {
            let reason = format!(
                "Not written yet, so you can look at this first.\n{pointers}\nSend the call again unchanged to write it as it is, or revise it first."
            );
            json!({"hookSpecificOutput": {
                "hookEventName": event, "permissionDecision": "deny", "permissionDecisionReason": reason,
            }})
        } else {
            return self.output(event, &pointers);
        };
        println!("{output}");
    }

    fn prompt(&self, entry: &mut Value) -> Res<()> {
        let Some(text) = self.payload["prompt"].as_str() else {
            return Ok(());
        };
        let conn = db::open(self.cfg, false)?;
        let request = Request {
            text,
            kind: TextKind::Prompt,
            project: None,
            target_file: None,
        };
        let outcome = self.find(&conn, &request, entry)?;
        self.emit("UserPromptSubmit", &outcome, None);
        Ok(())
    }

    fn pre_tool(&self, entry: &mut Value) -> Res<()> {
        let Some(target) = self.target() else {
            return Ok(());
        };
        entry["target_file"] = json!(target);
        if !config::is_hook_target(&target) {
            return Ok(());
        }
        let input = &self.payload["tool_input"];
        let text = match self.payload["tool_name"].as_str() {
            Some("Write") => input["content"].as_str().unwrap_or("").to_string(),
            Some("Edit") => input["new_string"].as_str().unwrap_or("").to_string(),
            Some("MultiEdit") => input["edits"]
                .as_array()
                .map(|edits| {
                    edits
                        .iter()
                        .filter_map(|e| e["new_string"].as_str())
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default(),
            _ => return Ok(()),
        };
        let conn = db::open(self.cfg, false)?;
        let project = self.cfg.project_of(&target).map(|(p, _)| p.name.as_str());
        let request = Request {
            text: &text,
            kind: TextKind::Code,
            project,
            target_file: Some(&target),
        };
        let outcome = self.find(&conn, &request, entry)?;
        self.emit("PreToolUse", &outcome, project);
        Ok(())
    }

    fn post_tool(&self, entry: &mut Value) -> Res<()> {
        match self.payload["tool_name"].as_str() {
            Some("Grep") => return self.post_search(entry),
            Some("Bash") => {
                self.post_shell()?;
                return self.post_search(entry);
            }
            _ => {}
        }
        let Some(target) = self.target() else {
            // A file of a linked repo that was read needs no pointer to it later.
            let path = self.payload["tool_input"]["file_path"].as_str().unwrap_or("");
            if linked::holds(self.cfg, path) {
                self.mark_seen(&db::open(self.cfg, true)?, path, "read")?;
            }
            return Ok(());
        };
        entry["target_file"] = json!(target);
        let mut conn = db::open(self.cfg, true)?;
        let edited = self.payload["tool_name"] != "Read";
        self.mark_seen(&conn, &target, if edited { "edited" } else { "read" })?;
        if edited {
            indexer::index_file(self.cfg, &mut conn, &target)?;
        }
        Ok(())
    }

    fn log(&self, event: &str, mut entry: Value, started: Instant) {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64);
        entry["ts"] = json!(now);
        entry["session_id"] = json!(self.session);
        entry["agent_id"] = json!(self.agent);
        entry["event"] = json!(event);
        entry["tool_name"] = self.payload["tool_name"].clone();
        entry["agent_type"] = self.payload["agent_type"].clone();
        entry["transcript_path"] = self.payload["transcript_path"].clone();
        entry["elapsed_ms"] = json!((started.elapsed().as_secs_f64() * 100_000.0).round() / 100.0);
        let _ = std::fs::create_dir_all(self.cfg.state_dir());
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.cfg.state_dir().join("log.jsonl"));
        if let Ok(mut file) = file {
            let _ = writeln!(file, "{entry}");
        }
    }
}
