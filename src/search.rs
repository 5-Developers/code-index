//! Answers a text search from the index: code the pattern is after but would not match.

use std::collections::{HashMap, HashSet};

use rusqlite::{Connection, params};

use crate::config::{Config, GroupId};
use crate::linked::Linked;
use crate::matcher::{COLUMNS, Hit, MAX_POINTERS, Outcome, Signal, fts_rows, hit, pointer};
use crate::tokens;

const PER_FILE: usize = 6;
const NAMES_SHOWN: usize = 3;
const SEARCH_RESULTS: usize = 10;
const BY_DESCRIPTION: usize = 3;
const RARE: f64 = 0.45;

pub struct Search<'a> {
    pub pattern: &'a str,
    /// Repo-relative prefixes the search covers; an empty prefix is the whole repo.
    pub scopes: &'a [String],
    /// The search found nothing, which is when it was looking for something rather than going to it.
    pub empty: bool,
}

impl Search<'_> {
    fn covers(&self, file: &str) -> bool {
        self.scopes.is_empty() || self.scopes.iter().any(|s| file.starts_with(s.as_str()))
    }
}

pub fn scopes(cfg: &Config, cwd: &str, paths: &[String]) -> Vec<String> {
    let dirs = if paths.is_empty() {
        vec![String::new()]
    } else {
        paths.to_vec()
    };
    let mut scopes: Vec<String> = dirs
        .iter()
        .map(|p| cfg.scope_of(&crate::shell::resolve(cwd, p)))
        .collect();
    if scopes.iter().any(String::is_empty) {
        scopes.clear();
    }
    scopes
}

/// Told to a session once, at its start, so it can ask the index before it writes.
pub fn announcement(cfg: &Config) -> String {
    let binary = std::env::current_exe()
        .ok()
        .map(|exe| {
            exe.strip_prefix(&cfg.root)
                .unwrap_or(&exe)
                .to_string_lossy()
                .into_owned()
        })
        .unwrap_or_else(|| "code-index".to_string());
    // The example names a real folder of this repo: the project with the shortest root.
    let example = match cfg.projects.last().map(|p| p.root.as_str()) {
        Some(root) if !root.is_empty() => format!("{root}/src/util/price.ts"),
        _ => "src/util/price.ts".to_string(),
    };
    let (index, look) = if cfg.projects.len() > 1 {
        (
            "the functions, hooks and classes in every package",
            "look for one that exists, also in the other packages",
        )
    } else {
        ("its functions, hooks and classes", "look for one that exists")
    };
    let linked = match cfg.links.iter().map(|l| l.name.as_str()).collect::<Vec<_>>() {
        names if names.is_empty() => String::new(),
        names => format!(" It also searches the linked repos ({}).", names.join(", ")),
    };
    format!(
        "This repo has an index of {index}. Before writing a helper, {look}: `{binary} search --for <file you will \
         write> <words>` finds them by what they do, not by exact name (for example `search --for {example} format \
         currency`), and says which ones that file can import.{linked}"
    )
}

/// The pattern with regex escapes read as the text they match, and the words in it.
fn literals(pattern: &str) -> (String, Vec<String>) {
    let mut plain = String::new();
    let mut chars = pattern.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            plain.push(c);
            continue;
        }
        match chars.next() {
            Some('b' | 'B' | 's' | 'S' | 'w' | 'W' | 'd' | 'D' | 'n' | 't') => plain.push(' '),
            Some(escaped) => plain.push(escaped),
            None => {}
        }
    }
    let words = plain
        .split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$'))
        .filter(|w| w.len() >= 3)
        .map(str::to_string)
        .collect();
    (plain, words)
}

/// Symbols with the exact name searched for, outside the paths that were searched.
fn same_name(cfg: &Config, conn: &Connection, search: &Search, words: &[String]) -> rusqlite::Result<Vec<Hit>> {
    let sql = format!("SELECT {COLUMNS} FROM symbols s WHERE s.symbol = ?1 AND s.kind != 'constant' LIMIT 20");
    let mut stmt = conn.prepare_cached(&sql)?;
    let mut hits = Vec::new();
    for word in words
        .iter()
        .filter(|w| tokens::split_ident(w).len() >= 2 && !cfg.ignore_names.contains(*w))
    {
        for row in stmt.query_map([word], |r| hit(r, Signal::Name))? {
            let mut h = row?;
            if !search.scopes.is_empty() && !search.covers(&h.file_path) {
                h.detail = "same name".to_string();
                h.score += 300.0;
                hits.push(h);
            }
        }
    }
    Ok(hits)
}

fn platform(cfg: &Config, conn: &Connection, search: &Search, plain: &str) -> rusqlite::Result<Vec<Hit>> {
    let sql = format!(
        "SELECT {COLUMNS} FROM fingerprints f JOIN symbols s ON s.id = f.symbol_id
         WHERE f.fingerprint = ?1 ORDER BY s.lines LIMIT 12"
    );
    let mut stmt = conn.prepare_cached(&sql)?;
    let mut hits = Vec::new();
    let asked = cfg
        .fingerprints
        .iter()
        .filter(|fp| fp.search.iter().any(|s| plain.contains(s.as_str())));
    for (rank, fp) in asked.enumerate() {
        let rows = stmt.query_map(params![format!("p:{}", fp.name)], |r| hit(r, Signal::Platform))?;
        for (position, row) in rows.enumerate() {
            let mut h = row?;
            // The search reads bodies, so inside its paths it finds these itself.
            if search.covers(&h.file_path) {
                continue;
            }
            h.detail = fp.name.clone();
            let near = search
                .scopes
                .iter()
                .any(|s| cfg.project_of(s).is_some_and(|(p, _)| p.name == h.project));
            h.score += 100.0 - rank as f64 - position as f64 + if near { 20.0 } else { 0.0 };
            hits.push(h);
        }
    }
    Ok(hits)
}

struct Terms {
    groups: Vec<GroupId>,
    raw: Vec<String>,
}

impl Terms {
    fn of(cfg: &Config, text: &str) -> Terms {
        let mut tokens = tokens::words(text);
        tokens.sort();
        tokens.dedup();
        let raw = tokens
            .iter()
            .filter(|t| t.len() >= 3 && cfg.group_of(t).is_none() && tokens::is_telling(t))
            .cloned()
            .collect();
        Terms {
            groups: tokens::groups_of(cfg, &tokens),
            raw,
        }
    }

    fn fts(&self, cfg: &Config) -> Vec<String> {
        let groups = self.groups.iter().map(|g| cfg.group_token(*g));
        groups.chain(self.raw.iter().take(20).cloned()).collect()
    }

    /// Groups and raw tokens the symbol's name shares with the terms.
    fn shared<'a>(&'a self, cfg: &Config, h: &Hit) -> (Vec<GroupId>, Vec<&'a String>) {
        let in_symbol = |g: &GroupId| h.groups.split(',').any(|name| name == cfg.groups[g.0].name);
        let name_tokens = tokens::split_ident(&h.symbol);
        let raw = self.raw.iter().filter(|t| name_tokens.contains(t)).collect();
        (self.groups.iter().copied().filter(in_symbol).collect(), raw)
    }
}

fn detail(cfg: &Config, groups: &[GroupId], raw: &[&String]) -> String {
    let mut parts: Vec<String> = groups.iter().map(|g| cfg.groups[g.0].name.clone()).collect();
    parts.extend(raw.iter().map(|t| format!("'{t}'")));
    parts.join("+")
}

/// Domain groups the pattern lists two bare words of, as in `vat|moms`: a search by meaning, not for a known name.
fn synonym_groups(cfg: &Config, plain: &str) -> Vec<GroupId> {
    let mut listed: HashMap<GroupId, Vec<String>> = HashMap::new();
    for alternative in plain.split('|') {
        let word = alternative.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase();
        let Some(group) = cfg.group_of(&word).filter(|g| cfg.groups[g.0].domain) else {
            continue;
        };
        let words = listed.entry(group).or_default();
        if !words
            .iter()
            .any(|w| w.starts_with(&word) || word.starts_with(w.as_str()))
        {
            words.push(word);
        }
    }
    listed.retain(|_, words| words.len() >= 2);
    listed.into_keys().collect()
}

/// A search that found text gets only what its synonyms name under another word. An empty one gets what shares two
/// groups with it.
fn concept(
    cfg: &Config,
    conn: &Connection,
    search: &Search,
    plain: &str,
    words: &[String],
) -> rusqlite::Result<Vec<Hit>> {
    let terms = Terms::of(cfg, plain);
    let synonyms = synonym_groups(cfg, plain);
    if terms.groups.is_empty() || (!search.empty && synonyms.is_empty()) {
        return Ok(Vec::new());
    }
    let lowered: Vec<String> = words.iter().map(|w| w.to_lowercase()).collect();
    let mut hits = Vec::new();
    for (mut h, bm25) in fts_rows(conn, &terms.fts(cfg))? {
        let (groups, raw) = terms.shared(cfg, &h);
        let domain = groups.iter().filter(|g| cfg.groups[g.0].domain).count();
        let name = h.symbol.to_lowercase();
        let enough = if search.empty {
            groups.len() >= 2
        } else {
            groups.iter().any(|g| synonyms.contains(g)) && !lowered.iter().any(|w| name.contains(w.as_str()))
        };
        if !enough {
            continue;
        }
        h.detail = detail(cfg, &groups, &raw);
        h.score += groups.len() as f64 * 10.0 + raw.len() as f64 * 4.0 + domain as f64 * 3.0 - bm25 * 0.2;
        hits.push(h);
    }
    Ok(hits)
}

pub fn for_pattern(
    cfg: &Config,
    conn: &Connection,
    search: &Search,
    seen: &dyn Fn(&str) -> bool,
) -> rusqlite::Result<Outcome> {
    let (plain, words) = literals(search.pattern);
    let mut hits = Vec::new();
    // A search of one file that found text is reading that file, not looking for code.
    let one_file = search.scopes.iter().all(|s| crate::config::is_hook_target(s));
    if !search.empty && !search.scopes.is_empty() && one_file {
        return Ok(Outcome::default());
    }
    if search.empty {
        hits.extend(same_name(cfg, conn, search, &words)?);
    }
    if !search.scopes.is_empty() {
        hits.extend(platform(cfg, conn, search, &plain)?);
    }
    hits.extend(concept(cfg, conn, search, &plain, &words)?);
    let mut unique = HashSet::new();
    hits.retain(|h| unique.insert(h.id));

    // A file with several matches is where the concept lives, so it goes ahead of a lone match.
    let mut files: HashMap<String, (f64, usize)> = HashMap::new();
    for h in &hits {
        let file = files.entry(h.file_path.clone()).or_insert((f64::MIN, 0));
        *file = (file.0.max(h.score), file.1 + 1);
    }
    let rank = |h: &Hit| {
        let (best, count) = files[&h.file_path];
        best + (count.min(PER_FILE) - 1) as f64 * 3.0
    };
    hits.sort_by(|a, b| {
        rank(b)
            .total_cmp(&rank(a))
            .then_with(|| a.file_path.cmp(&b.file_path))
            .then(b.score.total_cmp(&a.score))
    });

    let mut outcome = Outcome {
        candidates: hits.iter().take(12).cloned().collect(),
        ..Outcome::default()
    };
    let mut taken: HashMap<String, usize> = HashMap::new();
    for h in hits {
        let in_file = taken.get(&h.file_path).copied();
        let reason = match in_file {
            Some(count) if count >= PER_FILE => Some("same file"),
            Some(_) => None,
            None if taken.len() >= MAX_POINTERS => Some("over limit"),
            None if seen(&h.file_path) => Some("seen"),
            None => None,
        };
        match reason {
            Some("seen") if outcome.suppressed.iter().any(|(s, _)| s.file_path == h.file_path) => {}
            Some(reason) => outcome.suppressed.push((h, reason)),
            None => {
                *taken.entry(h.file_path.clone()).or_default() += 1;
                outcome.injected.push(h);
            }
        }
    }
    Ok(outcome)
}

pub fn render(cfg: &Config, hits: &[Hit]) -> String {
    let mut out = String::from(
        "Related code this search may not match (found by concept, not by text; reuse, adapt or ignore as fits):",
    );
    let mut at = 0;
    while at < hits.len() {
        let file = &hits[at].file_path;
        let group: Vec<&Hit> = hits[at..].iter().take_while(|h| &h.file_path == file).collect();
        at += group.len();
        let first = group[0];
        if group.len() == 1 {
            out.push_str(&pointer(cfg, first, None));
            continue;
        }
        let mut names: Vec<&str> = group.iter().take(NAMES_SHOWN).map(|h| h.symbol.as_str()).collect();
        let more = format!("+{} more", group.len() - names.len());
        if group.len() > NAMES_SHOWN {
            names.push(&more);
        }
        out.push_str(&format!("\n- project {}: {file} — {}", first.project, names.join(", ")));
    }
    out
}

#[derive(Default)]
struct Ranked {
    hits: Vec<Hit>,
    /// Score and id of the hits the generated descriptions speak for.
    described: Vec<(f64, i64)>,
}

/// The matches for a few words in one index, scored, and those among them that the generated descriptions speak for.
/// `near` says how much closer a match is to the file being written, and whether that file can use it.
fn ranked(
    cfg: &Config,
    conn: &Connection,
    text: &str,
    asked: &[String],
    near: &dyn Fn(&Hit) -> (f64, bool),
) -> rusqlite::Result<Ranked> {
    let terms = Terms::of(cfg, text);
    let fts = terms.fts(cfg);
    let mut ranked = Ranked::default();
    if fts.is_empty() {
        return Ok(ranked);
    }
    let rarity = crate::describe::rarity(conn, asked)?;
    for (mut h, bm25) in fts_rows(conn, &fts)? {
        let (groups, raw) = terms.shared(cfg, &h);
        // A name made up of little else than what was asked for is the helper itself, not a user of it.
        let covered = (groups.len() + raw.len()) as f64 / tokens::split_ident(&h.symbol).len().max(1) as f64;
        let inside = tokens::words(&format!("{} {}", h.signature, h.excerpt));
        let inside_groups = tokens::groups_of(cfg, &inside);
        let also_words = terms.raw.iter().filter(|t| !raw.contains(t) && inside.contains(t));
        let also_groups = terms
            .groups
            .iter()
            .filter(|g| !groups.contains(g) && inside_groups.contains(g));
        let also = also_words.count() + also_groups.count();
        let about = crate::describe::matched(asked, &rarity, &format!("{} {}", h.description, h.phrases));
        let (closer, usable) = near(&h);
        h.score += groups.len() as f64 * 10.0
            + raw.len() as f64 * 4.0
            + also as f64 * 2.0
            + about.iter().map(|r| 1.0 + 5.0 * r).sum::<f64>()
            + covered.min(1.0) * 12.0
            - bm25 * 0.2
            + f64::from(h.exported)
            + if h.excerpt.is_empty() { 0.0 } else { 3.0 }
            + closer;
        // A rare word in the description says more than several common ones in a name.
        let telling = about.len() >= 2 && about.iter().any(|r| *r >= RARE);
        if telling && usable {
            let score = about.iter().sum::<f64>() + f64::from(h.exported) * 0.1;
            ranked.described.push((score, h.id));
        }
        ranked.hits.push(h);
    }
    Ok(ranked)
}

/// What `code-index search` prints: the best matches for a few words, with what each says about itself.
/// `project` is the one being written in, whose exported code goes first because it can be imported.
pub fn by_words(
    cfg: &Config,
    conn: &Connection,
    links: &[Linked],
    text: &str,
    project: Option<&str>,
) -> rusqlite::Result<String> {
    if Terms::of(cfg, text).fts(cfg).is_empty() {
        return Ok("(no words to search for)".to_string());
    }
    let mut asked = tokens::words(text);
    asked.retain(|w| !tokens::is_stopword(w));
    asked.sort();
    asked.dedup();
    let here = |h: &Hit| match project {
        Some(p) if p == h.project => (3.0 + 3.0 * f64::from(h.exported), true),
        Some(p) if h.exported && cfg.can_import(p, &h.project) => (4.0, true),
        Some(_) => (0.0, false),
        None => (0.0, true),
    };
    let Ranked {
        mut hits,
        mut described,
    } = ranked(cfg, conn, text, &asked, &here)?;
    for link in links {
        // Importable code in a linked repo ranks just below this repo's own; the rest below everything here.
        let there = |h: &Hit| if link.importable(h) { (2.0, true) } else { (-4.0, false) };
        let Ok(mut found) = ranked(&link.cfg, &link.conn, text, &asked, &there) else {
            continue;
        };
        found.hits.iter_mut().for_each(|h| link.tag(h));
        hits.extend(found.hits);
        let about = found.described.into_iter();
        described.extend(about.map(|(score, id)| (score, id + link.offset)));
    }
    hits.sort_by(|a, b| b.score.total_cmp(&a.score));
    let all = hits.clone();
    let floor = hits.first().map_or(0.0, |h| h.score * 0.6);
    hits.retain(|h| h.score >= floor);
    hits.truncate(SEARCH_RESULTS);
    described.retain(|(_, id)| hits.iter().all(|h| h.id != *id));
    described.sort_by(|a, b| b.0.total_cmp(&a.0));
    described.truncate(BY_DESCRIPTION);
    if hits.is_empty() && described.is_empty() {
        return Ok("(nothing in the index matches)".to_string());
    }
    let mut out: String = hits.iter().map(|h| pointer(cfg, h, project)).collect();
    if !described.is_empty() {
        out.push_str("\nBy what they are described to do:");
        for (_, id) in &described {
            out.extend(all.iter().filter(|h| h.id == *id).map(|h| pointer(cfg, h, project)));
        }
    }
    Ok(out.trim().to_string())
}
