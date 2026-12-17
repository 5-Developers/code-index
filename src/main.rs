mod config;
mod db;
mod describe;
mod extract;
mod hook;
mod indexer;
mod linked;
mod matcher;
mod replay;
mod report;
mod search;
mod setup;
mod shell;
#[cfg(test)]
mod tests;
mod tokens;
mod transcript;

use std::process::ExitCode;
use std::time::Instant;

use config::Config;
use matcher::{Request, TextKind};

type Res<T> = Result<T, Box<dyn std::error::Error>>;

const USAGE: &str = "usage: code-index <command>
  init                                   write a first .claude/code-index.toml for the current folder
  setup                                  index the repo and wire the hooks into its Claude Code settings
  index [--file <path>] [--fetch]        build or refresh the index, also of linked repos; --fetch fetches the
                                         git ones again
  query [--project <name>] [--code] <text>   show what the hook would point to
  search [--for <file>] <words>          find indexed code by what it does; --for names the file being written
  describe export <dir> [--project <name>] [--size <n>] [--linked <repo>]
                                         write the code that has no description yet, in chunks
  describe ingest <dir> [--linked <repo>]   read the descriptions written for those chunks and say what is missing
  replay <transcript-dir>... [--out <file>]  run past sessions through the matcher
  hook                                   handle a Claude Code hook payload on stdin
  report                                 follow-through of logged injections";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(command) = args.first().map(String::as_str) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    if command == "hook" {
        hook::run();
        return ExitCode::SUCCESS;
    }
    match run(command, &args[1..]) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("code-index {command}: {error}");
            ExitCode::FAILURE
        }
    }
}

fn load() -> Res<Config> {
    let root = config::find_root().ok_or("no .claude/code-index.toml found above the current directory")?;
    Config::load(&root)
}

fn flag(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1).cloned())
}

fn run(command: &str, args: &[String]) -> Res<()> {
    match command {
        "init" => setup::init(&std::env::current_dir()?),
        "setup" => {
            index(&[])?;
            setup::hooks(&load()?)
        }
        "--version" | "version" => {
            println!("code-index {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        "index" => index(args),
        "query" => query(args),
        "search" => search(args),
        "describe" => describe(args),
        "replay" => replay(args),
        "report" => report::run(&load()?),
        _ => Err(USAGE.into()),
    }
}

fn index(args: &[String]) -> Res<()> {
    let cfg = load()?;
    cfg.check()?;
    let mut conn = db::open(&cfg, true)?;
    let started = Instant::now();
    if let Some(file) = flag(args, "--file") {
        let rel = cfg.relativize(&file).ok_or("path is outside the repo")?;
        let changed = indexer::index_file(&cfg, &mut conn, &rel)?;
        println!("{rel}: {}", if changed { "reindexed" } else { "unchanged" });
        return Ok(());
    }
    let stats = indexer::index_all(&cfg, &mut conn)?;
    let symbols: i64 = conn.query_row("SELECT count(*) FROM symbols", [], |r| r.get(0))?;
    println!(
        "{} files scanned, {} reindexed, {} removed, {symbols} symbols, {} ms",
        stats.scanned,
        stats.reindexed,
        stats.removed,
        started.elapsed().as_millis()
    );
    let fetching = if args.iter().any(|a| a == "--fetch") {
        linked::Fetch::All
    } else {
        linked::Fetch::Missing
    };
    for (name, outcome) in linked::index(&cfg, &fetching) {
        match outcome {
            Ok(stats) => println!(
                "linked {name}: {} files scanned, {} reindexed, {} removed",
                stats.scanned, stats.reindexed, stats.removed
            ),
            Err(error) => println!("linked {name}: not indexed ({error})"),
        }
    }
    Ok(())
}

fn query(args: &[String]) -> Res<()> {
    let cfg = load()?;
    let conn = db::open(&cfg, false)?;
    let project = flag(args, "--project");
    let kind = if args.iter().any(|a| a == "--code") {
        TextKind::Code
    } else {
        TextKind::Prompt
    };
    let text = args
        .iter()
        .enumerate()
        .filter(|(i, a)| !a.starts_with("--") && (*i == 0 || args[i - 1] != "--project"))
        .map(|(_, a)| a.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    let started = Instant::now();
    let request = Request {
        text: &text,
        kind,
        project: project.as_deref(),
        target_file: None,
    };
    let outcome = matcher::find(&cfg, &conn, &linked::open(&cfg), &request, &|_| false)?;
    let elapsed = started.elapsed();
    if outcome.injected.is_empty() {
        println!("(nothing to point to)");
    } else {
        println!("{}", matcher::render(&cfg, &outcome.injected, project.as_deref()));
    }
    println!("\ncandidates:");
    for h in &outcome.candidates {
        println!(
            "  {:<20} {:6.1}  {}  {}:{}  [{}]",
            h.signal.label(),
            h.score,
            h.symbol,
            h.file_path,
            h.line,
            h.detail
        );
    }
    println!("{:.2} ms", elapsed.as_secs_f64() * 1000.0);
    Ok(())
}

fn search(args: &[String]) -> Res<()> {
    let cfg = load()?;
    let target = flag(args, "--for").and_then(|path| cfg.relativize(&path));
    let project = target
        .as_deref()
        .and_then(|t| cfg.project_of(t))
        .map(|(p, _)| p.name.as_str());
    let words: Vec<&str> = args
        .iter()
        .enumerate()
        .filter(|(i, a)| !a.starts_with("--") && (*i == 0 || args[i - 1] != "--for"))
        .map(|(_, a)| a.as_str())
        .collect();
    let conn = db::open(&cfg, false)?;
    let links = linked::open(&cfg);
    println!("{}", search::by_words(&cfg, &conn, &links, &words.join(" "), project)?);
    Ok(())
}

fn describe(args: &[String]) -> Res<()> {
    let mut cfg = load()?;
    if let Some(name) = flag(args, "--linked") {
        cfg = linked::named(&cfg, &name)?;
    }
    let conn = db::open(&cfg, true)?;
    let dir = args.get(1).map(std::path::PathBuf::from).ok_or(USAGE)?;
    match args.first().map(String::as_str) {
        Some("export") => {
            let size = flag(args, "--size").and_then(|s| s.parse().ok()).unwrap_or(250);
            let written = describe::export(&cfg, &conn, &dir, flag(args, "--project").as_deref(), size)?;
            println!(
                "{} symbols in {} chunks in {}",
                written.symbols,
                written.chunks,
                dir.display()
            );
        }
        Some("ingest") => {
            let read = describe::ingest(&conn, &dir)?;
            println!("{} descriptions stored, {} invalid lines", read.stored, read.invalid);
            for (chunk, ids) in &read.missing {
                println!("missing in {chunk}: {}", ids.join(" "));
            }
        }
        _ => return Err(USAGE.into()),
    }
    Ok(())
}

fn replay(args: &[String]) -> Res<()> {
    let cfg = load()?;
    let conn = db::open(&cfg, false)?;
    let out = flag(args, "--out").map_or(cfg.state_dir().join("replay.jsonl"), std::path::PathBuf::from);
    let dirs: Vec<String> = args
        .iter()
        .enumerate()
        .filter(|(i, a)| !a.starts_with("--") && (*i == 0 || args[i - 1] != "--out"))
        .map(|(_, a)| a.clone())
        .collect();
    if dirs.is_empty() {
        return Err("replay needs at least one transcript directory".into());
    }
    replay::run(&cfg, &conn, &dirs, &out)
}
