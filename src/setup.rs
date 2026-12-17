//! The two commands that put code-index into a repo: `init` writes a first config, `setup` indexes the repo and
//! wires the hooks into its Claude Code settings.

use std::path::Path;

use serde_json::{Value, json};

use crate::config::{CONFIG_PATH, Config, STATE_DIR};

type Res<T> = Result<T, Box<dyn std::error::Error>>;

const STARTER: &str = include_str!("../starter.toml");
const SETTINGS: &str = ".claude/settings.local.json";

/// The hooks and how long each may take, in seconds.
const HOOKS: &[(&str, Option<&str>, u64)] = &[
    ("SessionStart", None, 10),
    ("SubagentStart", None, 2),
    ("PreToolUse", Some("Edit|Write|MultiEdit"), 2),
    ("PostToolUse", Some("Read|Edit|Write|MultiEdit|Grep|Bash"), 2),
];

/// Writes the starter config with the folder as its one project. Monorepos list their packages by hand after it.
pub fn init(dir: &Path) -> Res<()> {
    let file = dir.join(CONFIG_PATH);
    if file.exists() {
        return Err(format!("{} is already there", file.display()).into());
    }
    let name = dir
        .file_name()
        .map_or("repo".into(), |n| n.to_string_lossy().replace('"', ""));
    let include = if dir.join("src").is_dir() { "src/**" } else { "**" };
    let project = format!("\n[[project]]\nname = \"{name}\"\nroot = \".\"\ninclude = [\"{include}\"]\n");
    std::fs::create_dir_all(dir.join(".claude"))?;
    std::fs::write(&file, format!("{STARTER}{project}"))?;
    println!(
        "wrote {CONFIG_PATH} with one project, \"{name}\", of {include}\n\
         For a monorepo, replace it with one [[project]] per package. Then run: code-index setup"
    );
    Ok(())
}

/// The settings with this binary's hooks in them, in place of any earlier code-index hooks and beside all others.
pub(crate) fn with_hooks(mut settings: Value, binary: &str) -> Value {
    if !settings.is_object() {
        settings = json!({});
    }
    // A missing binary must never fail a tool call, so the command checks for it first.
    let command = format!("b='{binary}'; [ -x \"$b\" ] || exit 0; exec \"$b\" hook");
    if !settings["hooks"].is_object() {
        settings["hooks"] = json!({});
    }
    for (event, matcher, timeout) in HOOKS {
        let ours = |entry: &Value| {
            let hooks = entry["hooks"].as_array();
            hooks.is_some_and(|hooks| {
                hooks
                    .iter()
                    .any(|h| h["command"].as_str().is_some_and(|c| c.contains("code-index")))
            })
        };
        let mut entries: Vec<Value> = settings["hooks"][event].as_array().cloned().unwrap_or_default();
        entries.retain(|entry| !ours(entry));
        let mut entry = json!({"hooks": [{"type": "command", "command": command, "timeout": timeout}]});
        if let Some(matcher) = matcher {
            entry["matcher"] = json!(matcher);
        }
        entries.push(entry);
        settings["hooks"][event] = Value::Array(entries);
    }
    settings
}

/// Keeps the index and its logs out of git for this checkout, without touching a file that is committed.
fn ignore_state(root: &Path) {
    let exclude = root.join(".git/info/exclude");
    let Ok(current) = std::fs::read_to_string(&exclude) else {
        return;
    };
    let line = format!("{STATE_DIR}/");
    if !current.lines().any(|l| l.trim() == line) {
        let _ = std::fs::write(&exclude, format!("{}\n{line}\n", current.trim_end()));
    }
}

pub fn hooks(cfg: &Config) -> Res<()> {
    let binary = std::env::current_exe()?;
    let file = cfg.root.join(SETTINGS);
    let settings = match std::fs::read_to_string(&file) {
        Ok(text) => serde_json::from_str(&text).map_err(|e| format!("{}: {e}", file.display()))?,
        Err(_) => json!({}),
    };
    let settings = with_hooks(settings, &binary.to_string_lossy());
    std::fs::write(&file, format!("{}\n", serde_json::to_string_pretty(&settings)?))?;
    ignore_state(&cfg.root);
    println!("hooks written to {}", file.display());
    Ok(())
}
