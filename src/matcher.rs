use std::collections::{HashMap, HashSet};

use regex::Regex;
use rusqlite::{Connection, Row, params};

use crate::config::{Config, GroupId};
use crate::linked::Linked;
use crate::{indexer, tokens};

pub const MAX_POINTERS: usize = 3;
const PROXIMITY: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Signal {
    Name,
    Domain,
    Platform,
}

impl Signal {
    pub fn label(self) -> &'static str {
        match self {
            Signal::Name => "name",
            Signal::Domain => "domain-fingerprint",
            Signal::Platform => "platform-fingerprint",
        }
    }
}

#[derive(Clone)]
pub struct Hit {
    pub id: i64,
    pub project: String,
    pub file_path: String,
    pub line: i64,
    pub symbol: String,
    pub signature: String,
    pub groups: String,
    pub exported: bool,
    pub doc: String,
    pub excerpt: String,
    /// A generated line on what the code does, and phrases someone would search it by; empty until described.
    pub description: String,
    pub phrases: String,
    pub signal: Signal,
    pub detail: String,
    pub score: f64,
    /// Set for code in a linked repo: where it is and whether it can be imported, as the pointer says it.
    pub place: Option<String>,
}

#[derive(Clone, Copy, PartialEq)]
pub enum TextKind {
    Prompt,
    Code,
}

pub struct Request<'a> {
    pub text: &'a str,
    pub kind: TextKind,
    pub project: Option<&'a str>,
    pub target_file: Option<&'a str>,
}

#[derive(Default)]
pub struct Outcome {
    pub candidates: Vec<Hit>,
    pub suppressed: Vec<(Hit, &'static str)>,
    pub injected: Vec<Hit>,
}

pub(crate) const COLUMNS: &str = "s.id, s.project, s.file_path, s.line, s.symbol, s.signature, s.groups, s.kind, s.exported, s.doc, s.excerpt, \
     coalesce((SELECT d.description FROM descriptions d WHERE d.hash = s.hash), ''), \
     coalesce((SELECT d.phrases FROM descriptions d WHERE d.hash = s.hash), '')";

pub(crate) fn hit(row: &Row, signal: Signal) -> rusqlite::Result<Hit> {
    Ok(Hit {
        id: row.get(0)?,
        project: row.get(1)?,
        file_path: row.get(2)?,
        line: row.get(3)?,
        symbol: row.get(4)?,
        signature: row.get(5)?,
        groups: row.get(6)?,
        exported: row.get(8)?,
        doc: row.get(9)?,
        excerpt: row.get(10)?,
        description: row.get(11)?,
        phrases: row.get(12)?,
        signal,
        detail: String::new(),
        score: if row.get::<_, String>(7)? == "function" {
            2.0
        } else {
            0.0
        },
        place: None,
    })
}

fn collect(cfg: &Config, conn: &Connection, req: &Request) -> rusqlite::Result<Vec<Hit>> {
    let mut hits = platform_hits(cfg, conn, req)?;
    hits.extend(domain_hits(cfg, conn, req)?);
    hits.extend(match req.kind {
        TextKind::Code => code_name_hits(cfg, conn, req)?,
        TextKind::Prompt => prompt_name_hits(cfg, conn, req)?,
    });
    Ok(hits)
}

pub fn find(
    cfg: &Config,
    conn: &Connection,
    links: &[Linked],
    req: &Request,
    seen: &dyn Fn(&str) -> bool,
) -> rusqlite::Result<Outcome> {
    let mut hits = collect(cfg, conn, req)?;
    for h in &mut hits {
        if req.project == Some(h.project.as_str()) {
            h.score += 5.0;
        } else if h.exported && req.project.is_some_and(|p| cfg.can_import(p, &h.project)) {
            h.score += 3.0;
        }
    }
    for link in links {
        let elsewhere = Request {
            project: None,
            target_file: None,
            ..*req
        };
        // A linked index that cannot be read costs its pointers, not the ones from this repo.
        let Ok(mut found) = collect(&link.cfg, &link.conn, &elsewhere) else {
            continue;
        };
        for h in &mut found {
            // Importable code competes with this repo's; the rest only fills places nothing here takes.
            h.score += if link.importable(h) { 1.0 } else { -50.0 };
            link.tag(h);
        }
        hits.extend(found);
    }
    hits.sort_by(|a, b| b.signal.cmp(&a.signal).then(b.score.total_cmp(&a.score)));
    let mut unique = HashSet::new();
    hits.retain(|h| unique.insert(h.id));
    hits.truncate(12);

    let mentioned: HashSet<&str> = req.text.split(|c: char| !(c.is_alphanumeric() || c == '_')).collect();
    let mut outcome = Outcome {
        candidates: hits.clone(),
        ..Outcome::default()
    };
    let declared: HashSet<String> = match req.kind {
        TextKind::Code => declared_names(req.text).into_iter().collect(),
        TextKind::Prompt => HashSet::new(),
    };
    // Code Claude already knows still takes one of the three places, so weaker matches never move up to fill them.
    let mut files = HashSet::new();
    for h in hits {
        let reason = if files.contains(&h.file_path) {
            Some("same file")
        } else if files.len() >= MAX_POINTERS {
            Some("over limit")
        } else if req.target_file == Some(h.file_path.as_str()) {
            Some("target file")
        } else if seen(&h.file_path) {
            Some("seen")
        } else if mentioned.contains(h.symbol.as_str()) && !declared.contains(&h.symbol) {
            Some("already referenced")
        } else {
            None
        };
        if files.len() < MAX_POINTERS {
            files.insert(h.file_path.clone());
        }
        match reason {
            Some(reason) => outcome.suppressed.push((h, reason)),
            None => outcome.injected.push(h),
        }
    }
    Ok(outcome)
}

fn platform_hits(cfg: &Config, conn: &Connection, req: &Request) -> rusqlite::Result<Vec<Hit>> {
    let mut hits = Vec::new();
    let sql = format!(
        "SELECT {COLUMNS} FROM fingerprints f JOIN symbols s ON s.id = f.symbol_id
         WHERE f.fingerprint = ?1
         ORDER BY s.lines - 4 * (s.project = ?2) - 2 * (s.exported AND s.project IN (SELECT value FROM json_each(?3)))
         LIMIT 6"
    );
    let imports = req.project.and_then(|p| cfg.project(p)).map_or(&[][..], |p| &p.imports);
    let imports = serde_json::to_string(imports).unwrap_or_else(|_| "[]".to_string());
    for (rank, fp) in cfg
        .fingerprints
        .iter()
        .enumerate()
        .filter(|(_, fp)| fp.is_match(req.text))
    {
        let mut stmt = conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(
            params![format!("p:{}", fp.name), req.project.unwrap_or(""), imports],
            |r| hit(r, Signal::Platform),
        )?;
        for (position, row) in rows.enumerate() {
            let mut h = row?;
            h.detail = fp.name.clone();
            h.score += 100.0 - rank as f64 - position as f64;
            hits.push(h);
        }
    }
    Ok(hits)
}

fn term_assignments(text: &str) -> Vec<String> {
    let re = Regex::new(r"(?m)\b([A-Za-z_]\w*)\s*(?::[^=\n]+)?[-+*/]?=\s*[^=>\n][^\n]*[-+*/%]").unwrap();
    re.captures_iter(text).map(|c| c[1].to_string()).collect()
}

/// Two of constants, types and terms must agree on the same domain module.
fn domain_hits(cfg: &Config, conn: &Connection, req: &Request) -> rusqlite::Result<Vec<Hit>> {
    if cfg.domains.is_empty() {
        return Ok(Vec::new());
    }
    let mut known: HashMap<String, HashSet<String>> = HashMap::new();
    let mut stmt = conn.prepare_cached(
        "SELECT DISTINCT fingerprint FROM fingerprints WHERE fingerprint LIKE 'c:%' OR fingerprint LIKE 't:%'",
    )?;
    for row in stmt.query_map([], |r| r.get::<_, String>(0))? {
        let row = row?;
        if let Some((key, value)) = row.rsplit_once(':') {
            known.entry(key.to_string()).or_default().insert(value.to_string());
        }
    }
    let literals: HashSet<String> = indexer::domain_constants(req.text).into_iter().collect();
    let type_words: HashSet<&str> = req.text.split(|c: char| !(c.is_alphanumeric() || c == '_')).collect();
    let assigned: Vec<Vec<GroupId>> = term_assignments(req.text)
        .iter()
        .map(|name| tokens::groups_of(cfg, &tokens::split_ident(name)))
        .collect();
    let text_tokens: HashSet<String> = tokens::words(req.text).into_iter().collect();

    let mut hits = Vec::new();
    for domain in &cfg.domains {
        let any = |prefix: &str, present: &dyn Fn(&String) -> bool| {
            known
                .get(&format!("{prefix}:{}", domain.name))
                .is_some_and(|set| set.iter().any(present))
        };
        let terms: Vec<GroupId> = domain.terms.iter().filter_map(|t| cfg.group_by_name(t)).collect();
        let mut signals = Vec::new();
        if any("c", &|c| literals.contains(c)) {
            signals.push("constants");
        }
        if any("t", &|t| type_words.contains(t.as_str())) {
            signals.push("types");
        }
        if assigned.iter().any(|groups| groups.iter().any(|g| terms.contains(g))) {
            signals.push("terms");
        }
        if signals.len() < 2 {
            continue;
        }
        let sql = format!(
            "SELECT {COLUMNS} FROM fingerprints f JOIN symbols s ON s.id = f.symbol_id
             WHERE f.fingerprint = ?1 AND s.kind = 'function'"
        );
        let mut stmt = conn.prepare_cached(&sql)?;
        for row in stmt.query_map([format!("d:{}", domain.name)], |r| hit(r, Signal::Domain))? {
            let mut h = row?;
            let overlap = tokens::split_ident(&h.symbol)
                .iter()
                .filter(|t| text_tokens.contains(*t))
                .count();
            h.detail = format!("{} ({})", domain.name, signals.join(" + "));
            h.score += signals.len() as f64 * 10.0 + overlap as f64;
            hits.push(h);
        }
    }
    hits.sort_by(|a, b| b.score.total_cmp(&a.score));
    hits.truncate(6);
    Ok(hits)
}

fn group_names(cfg: &Config, groups: &[GroupId]) -> String {
    groups
        .iter()
        .map(|g| cfg.groups[g.0].name.as_str())
        .collect::<Vec<_>>()
        .join("+")
}

#[derive(Clone, Copy, PartialEq)]
enum Rule {
    /// Two generic groups, or a domain group plus any second shared word.
    Code,
    /// Two groups close together in the prose, one of them a domain group.
    Prompt,
}

struct Wanted<'a> {
    groups: &'a [GroupId],
    /// Groups named only by the parameters of the declared function; they count beside a domain group.
    param_groups: &'a [GroupId],
    raw: &'a [String],
    rule: Rule,
    close: &'a dyn Fn(&[GroupId]) -> bool,
}

/// Functions and classes whose name, name tokens, doc, parameters or short body match any of the terms, best first.
pub(crate) fn fts_rows(conn: &Connection, terms: &[String]) -> rusqlite::Result<Vec<(Hit, f64)>> {
    let query = terms
        .iter()
        .map(|t| format!("\"{t}\""))
        .collect::<Vec<_>>()
        .join(" OR ");
    let sql = format!(
        "SELECT {COLUMNS}, bm25(symbols_fts, 4.0, 2.0, 1.0, 0.5, 1.0) FROM symbols_fts
         JOIN symbols s ON s.id = symbols_fts.rowid
         WHERE symbols_fts MATCH ?1 AND s.kind != 'constant' ORDER BY bm25(symbols_fts, 4.0, 2.0, 1.0, 0.5, 1.0) LIMIT 300"
    );
    let mut stmt = conn.prepare_cached(&sql)?;
    let rows = stmt.query_map([query], |r| Ok((hit(r, Signal::Name)?, r.get::<_, f64>(13)?)))?;
    rows.collect()
}

fn fts_candidates(cfg: &Config, conn: &Connection, wanted: &Wanted) -> rusqlite::Result<Vec<Hit>> {
    let all_groups: Vec<GroupId> = wanted.groups.iter().chain(wanted.param_groups).copied().collect();
    let mut terms: Vec<String> = all_groups.iter().map(|g| cfg.group_token(*g)).collect();
    terms.extend(wanted.raw.iter().take(40).cloned());
    if all_groups.is_empty() {
        return Ok(Vec::new());
    }
    let mut hits = Vec::new();
    for (mut h, bm25) in fts_rows(conn, &terms)? {
        let in_symbol = |g: &GroupId| h.groups.split(',').any(|name| name == cfg.groups[g.0].name);
        let mut shared: Vec<GroupId> = wanted.groups.iter().copied().filter(in_symbol).collect();
        let named = shared.len();
        let named_domain = shared.iter().filter(|g| cfg.groups[g.0].domain).count();
        shared.extend(wanted.param_groups.iter().copied().filter(in_symbol));
        let domain = shared.iter().filter(|g| cfg.groups[g.0].domain).count();
        let name_tokens = tokens::split_ident(&h.symbol);
        let raw: Vec<&String> = wanted.raw.iter().filter(|t| name_tokens.contains(t)).collect();
        let enough = match wanted.rule {
            Rule::Code => named - named_domain >= 2 || (domain >= 1 && shared.len() + raw.len() >= 2),
            Rule::Prompt => domain >= 1 && shared.len() >= 2,
        };
        if !enough || !(wanted.close)(&shared) {
            continue;
        }
        h.detail = group_names(cfg, &shared);
        for token in &raw {
            h.detail.push_str(&format!("+'{token}'"));
        }
        h.score += shared.len() as f64 * 10.0 + raw.len() as f64 * 4.0 + domain as f64 * 3.0 - bm25 * 0.2;
        hits.push(h);
    }
    Ok(hits)
}

pub fn declared_names(text: &str) -> Vec<String> {
    let re = Regex::new(r"\b(?:function\*?|const|let|class)\s+([A-Za-z_$][\w$]*)").unwrap();
    let mut names: Vec<String> = re.captures_iter(text).map(|c| c[1].to_string()).collect();
    names.sort();
    names.dedup();
    names
}

/// Parameter names of the functions declared in the text, by function name.
fn declared_params(text: &str) -> HashMap<String, Vec<String>> {
    let function = Regex::new(
        r"(?:function\*?\s+([A-Za-z_$][\w$]*)\s*(?:<[^>(]*>)?|(?:const|let)\s+([A-Za-z_$][\w$]*)\s*(?::[^=]+)?=\s*(?:async\s+)?(?:<[^>(]*>)?)\(([^)]*)\)",
    )
    .unwrap();
    let param = Regex::new(r"([A-Za-z_$][\w$]*)\s*\??\s*(?::|,|=|$)").unwrap();
    let mut params = HashMap::new();
    for capture in function.captures_iter(text) {
        let Some(name) = capture.get(1).or(capture.get(2)) else {
            continue;
        };
        let names = param
            .captures_iter(&capture[3])
            .flat_map(|c| tokens::split_ident(&c[1]))
            .collect();
        params.insert(name.as_str().to_string(), names);
    }
    params
}

fn code_name_hits(cfg: &Config, conn: &Connection, req: &Request) -> rusqlite::Result<Vec<Hit>> {
    let mut hits = Vec::new();
    let params = declared_params(req.text);
    let in_component_file = req.target_file.is_some_and(|f| f.ends_with("sx"));
    for name in declared_names(req.text) {
        if cfg.ignore_names.contains(&name) {
            continue;
        }
        let name_tokens = tokens::split_ident(&name);
        let groups = tokens::groups_of(cfg, &name_tokens);
        let param_groups: Vec<GroupId> = params
            .get(&name)
            .map(|tokens| tokens::groups_of(cfg, tokens))
            .unwrap_or_default()
            .into_iter()
            .filter(|g| !groups.contains(g))
            .collect();
        if name_tokens.len() < 2 && param_groups.is_empty() {
            continue;
        }
        if name_tokens.len() >= 2 && name.len() >= 8 {
            let sql = format!("SELECT {COLUMNS} FROM symbols s WHERE s.symbol = ?1 AND s.kind != 'constant' LIMIT 6");
            let mut stmt = conn.prepare_cached(&sql)?;
            for row in stmt.query_map([&name], |r| hit(r, Signal::Name))? {
                let mut h = row?;
                h.detail = "same name".to_string();
                h.score += 60.0;
                hits.push(h);
            }
        }
        // A component is named for what it shows, not what it computes, so its name says little about helpers.
        if in_component_file && name.starts_with(|c: char| c.is_uppercase()) {
            continue;
        }
        let raw: Vec<String> = name_tokens
            .iter()
            .filter(|t| tokens::is_telling(t) && cfg.group_of(t).is_none())
            .cloned()
            .collect();
        let wanted = Wanted {
            groups: &groups,
            param_groups: &param_groups,
            raw: &raw,
            rule: Rule::Code,
            close: &|_| true,
        };
        hits.extend(fts_candidates(cfg, conn, &wanted)?);
    }
    Ok(hits)
}

fn prompt_name_hits(cfg: &Config, conn: &Connection, req: &Request) -> rusqlite::Result<Vec<Hit>> {
    let words: Vec<String> = tokens::words(req.text);
    let mut positions: HashMap<GroupId, Vec<usize>> = HashMap::new();
    for (at, word) in words.iter().enumerate() {
        if let Some(group) = cfg.prose_group_of(word) {
            positions.entry(group).or_default().push(at);
        }
    }
    let groups: Vec<GroupId> = positions.keys().copied().collect();
    if !groups.iter().any(|g| cfg.groups[g.0].domain) {
        return Ok(Vec::new());
    }
    let near = |a: GroupId, b: GroupId| {
        positions[&a]
            .iter()
            .any(|x| positions[&b].iter().any(|y| x.abs_diff(*y) <= PROXIMITY))
    };
    let close = |shared: &[GroupId]| {
        shared
            .iter()
            .enumerate()
            .any(|(i, a)| shared[i + 1..].iter().any(|b| near(*a, *b)))
    };
    fts_candidates(
        cfg,
        conn,
        &Wanted {
            groups: &groups,
            param_groups: &[],
            raw: &[],
            rule: Rule::Prompt,
            close: &close,
        },
    )
}

/// Where the code sits seen from the file being written, which decides whether it can be imported.
fn place(cfg: &Config, h: &Hit, project: Option<&str>) -> String {
    if let Some(place) = &h.place {
        return place.clone();
    }
    match (project, h.exported) {
        (Some(p), true) if p == h.project => "this project".to_string(),
        (Some(p), false) if p == h.project => "this project, not exported".to_string(),
        (Some(p), exported) if cfg.can_import(p, &h.project) => {
            match (exported, cfg.project(&h.project).and_then(|p| p.package.as_deref())) {
                (false, _) => format!("project {}, not exported", h.project),
                (true, Some(package)) => format!("project {}, import from {package}", h.project),
                (true, None) => format!("project {}, importable here", h.project),
            }
        }
        (Some(_), _) => format!("project {}, not importable here", h.project),
        (None, true) => format!("project {}", h.project),
        (None, false) => format!("project {}, not exported", h.project),
    }
}

/// One pointer: where the code is and, when the index knows, what it does.
pub fn pointer(cfg: &Config, h: &Hit, project: Option<&str>) -> String {
    let mut out = format!(
        "\n- {}: {} — {}:{}",
        place(cfg, h, project),
        h.signature,
        h.file_path,
        h.line
    );
    let trim = |c: char| c == '/' || c == '*' || c.is_whitespace();
    if let Some(doc) = h.doc.lines().map(|l| l.trim_matches(trim)).find(|l| !l.is_empty()) {
        out.push_str(&format!("\n    {doc}"));
    } else if !h.description.is_empty() {
        out.push_str(&format!("\n    {}", h.description));
    }
    if !h.excerpt.is_empty() {
        out.push_str(&format!("\n    = {}", h.excerpt));
    }
    out
}

pub fn render(cfg: &Config, hits: &[Hit], project: Option<&str>) -> String {
    let whose = if hits.iter().any(|h| h.place.is_some()) {
        "this repo or one linked to it"
    } else {
        "this repo"
    };
    let mut out = format!("Related code already in {whose} (for reference; reuse, adapt or ignore as fits):");
    for h in hits {
        out.push_str(&pointer(cfg, h, project));
    }
    out
}
