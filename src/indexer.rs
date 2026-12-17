use std::collections::HashSet;
use std::path::Path;
use std::time::UNIX_EPOCH;

use regex::Regex;
use rusqlite::{Connection, params};

use crate::config::Config;
use crate::extract::{Symbol, extract};
use crate::{db, tokens};

type Res<T> = Result<T, Box<dyn std::error::Error>>;

pub struct Stats {
    pub scanned: usize,
    pub reindexed: usize,
    pub removed: usize,
}

pub(crate) fn fnv1a(bytes: &[u8]) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

fn mtime(path: &Path) -> i64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis() as i64)
}

pub fn index_all(cfg: &Config, conn: &mut Connection) -> Res<Stats> {
    let tx = conn.transaction()?;
    let config_hash = fnv1a(cfg.source.as_bytes());
    let stored: Option<String> = tx
        .query_row("SELECT value FROM meta WHERE key = 'config'", [], |r| r.get(0))
        .ok();
    if stored.as_deref() != Some(config_hash.as_str()) {
        // Groups and fingerprints are baked into the rows, so a config change rebuilds everything.
        tx.execute_batch("DELETE FROM fingerprints; DELETE FROM symbols_fts; DELETE FROM symbols; DELETE FROM files;")?;
        tx.execute(
            "INSERT OR REPLACE INTO meta(key, value) VALUES ('config', ?1)",
            [&config_hash],
        )?;
    }
    let mut stats = Stats {
        scanned: 0,
        reindexed: 0,
        removed: 0,
    };
    let mut present = HashSet::new();
    for project in &cfg.projects {
        let root = cfg.root.join(&project.root);
        if !root.is_dir() {
            continue;
        }
        for entry in ignore::WalkBuilder::new(&root).build().flatten() {
            let Ok(rel) = entry.path().strip_prefix(&cfg.root) else {
                continue;
            };
            let rel = rel.to_string_lossy().into_owned();
            if !entry.file_type().is_some_and(|t| t.is_file()) || !cfg.is_indexed(&rel) {
                continue;
            }
            stats.scanned += 1;
            if index_one(cfg, &tx, &rel)? {
                stats.reindexed += 1;
            }
            present.insert(rel);
        }
    }
    let known: Vec<String> = tx
        .prepare("SELECT file_path FROM files")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for file_path in known.iter().filter(|f| !present.contains(*f)) {
        db::remove_file(&tx, file_path)?;
        stats.removed += 1;
    }
    if stats.reindexed + stats.removed > 0 {
        prune_common_types(&tx)?;
    }
    tx.commit()?;
    Ok(stats)
}

pub fn index_file(cfg: &Config, conn: &mut Connection, rel: &str) -> Res<bool> {
    let tx = conn.transaction()?;
    let changed = if cfg.is_indexed(rel) && cfg.root.join(rel).is_file() {
        index_one(cfg, &tx, rel)?
    } else {
        let known: i64 = tx.query_row("SELECT count(*) FROM files WHERE file_path = ?1", [rel], |r| r.get(0))?;
        db::remove_file(&tx, rel)?;
        known > 0
    };
    if changed && !cfg.domains_of(rel).is_empty() {
        prune_common_types(&tx)?;
    }
    tx.commit()?;
    Ok(changed)
}

/// Returns false when the file is unchanged since it was last indexed.
fn index_one(cfg: &Config, conn: &Connection, rel: &str) -> Res<bool> {
    let abs = cfg.root.join(rel);
    let modified = mtime(&abs);
    let stored: Option<(i64, String)> = conn
        .query_row("SELECT mtime, hash FROM files WHERE file_path = ?1", [rel], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .ok();
    if stored.as_ref().is_some_and(|(m, _)| *m == modified) {
        return Ok(false);
    }
    let Ok(source) = std::fs::read_to_string(&abs) else {
        return Ok(false);
    };
    let hash = fnv1a(source.as_bytes());
    if stored.as_ref().is_some_and(|(_, h)| *h == hash) {
        conn.execute(
            "UPDATE files SET mtime = ?1 WHERE file_path = ?2",
            params![modified, rel],
        )?;
        return Ok(false);
    }
    let project = cfg.project_of(rel).map_or(String::new(), |(p, _)| p.name.clone());
    db::remove_file(conn, rel)?;
    conn.execute(
        "INSERT INTO files(file_path, project, mtime, hash) VALUES (?1, ?2, ?3, ?4)",
        params![rel, project, modified, hash],
    )?;
    let domains = cfg.domains_of(rel);
    for symbol in extract(rel, &source) {
        let hash = fnv1a(crate::describe::text(&source, symbol.line, symbol.lines).as_bytes());
        insert_symbol(cfg, conn, rel, &project, &domains, &symbol, &hash)?;
    }
    Ok(true)
}

/// Words of the parameters and of a short body: what a function works on, beyond what its name says.
fn detail_tokens(symbol: &Symbol) -> Vec<String> {
    let after_name = symbol.signature.split_once('(').map_or("", |(_, rest)| rest);
    let mut tokens = tokens::words(&format!("{after_name} {}", symbol.excerpt));
    tokens.retain(|t| t.len() >= 3 && !tokens::is_stopword(t));
    tokens.sort();
    tokens.dedup();
    tokens
}

fn insert_symbol(
    cfg: &Config,
    conn: &Connection,
    rel: &str,
    project: &str,
    domains: &[usize],
    symbol: &Symbol,
    hash: &str,
) -> Res<()> {
    let name_tokens = tokens::split_ident(&symbol.name);
    let groups: Vec<String> = tokens::groups_of(cfg, &name_tokens)
        .iter()
        .map(|g| cfg.groups[g.0].name.clone())
        .collect();
    conn.execute(
        "INSERT INTO symbols(project, file_path, line, symbol, kind, signature, doc, groups, lines, exported, excerpt, hash)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            project,
            rel,
            symbol.line as i64,
            symbol.name,
            symbol.kind,
            symbol.signature,
            symbol.doc,
            groups.join(","),
            symbol.lines as i64,
            symbol.exported,
            symbol.excerpt,
            hash
        ],
    )?;
    let id = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO symbols_fts(rowid, symbol, name_tokens, doc, detail, about)
         VALUES (?1, ?2, ?3, ?4, ?5, coalesce((SELECT description || ' ' || phrases FROM descriptions WHERE hash = ?6), ''))",
        params![
            id,
            symbol.name,
            tokens::expanded(cfg, &name_tokens),
            symbol.doc,
            tokens::expanded(cfg, &detail_tokens(symbol)),
            hash
        ],
    )?;
    let mut fingerprints = Vec::new();
    for fp in &cfg.fingerprints {
        if symbol.lines <= fp.max_lines && fp.is_match(&symbol.body) {
            fingerprints.push(format!("p:{}", fp.name));
        }
    }
    for &domain in domains {
        let name = &cfg.domains[domain].name;
        fingerprints.push(format!("d:{name}"));
        if symbol.kind == "constant" {
            fingerprints.extend(
                domain_constants(&symbol.body)
                    .into_iter()
                    .map(|c| format!("c:{name}:{c}")),
            );
        } else {
            fingerprints.extend(
                signature_types(&symbol.signature)
                    .into_iter()
                    .map(|t| format!("t:{name}:{t}")),
            );
        }
    }
    fingerprints.sort();
    fingerprints.dedup();
    for fingerprint in fingerprints {
        conn.execute(
            "INSERT INTO fingerprints(symbol_id, fingerprint) VALUES (?1, ?2)",
            params![id, fingerprint],
        )?;
    }
    Ok(())
}

/// Numeric literals worth recognising again; small integers and round numbers appear everywhere.
pub fn domain_constants(text: &str) -> Vec<String> {
    let re = Regex::new(r"(?:^|[^\w.])(\d[\d_]*(?:\.\d+)?)\b").unwrap();
    re.captures_iter(text)
        .map(|c| c[1].replace('_', ""))
        .filter(|literal| {
            let value: f64 = literal.parse().unwrap_or(0.0);
            let trivial = [12.0, 24.0, 30.0, 60.0, 100.0, 1000.0, 1024.0, 3600.0].contains(&value);
            value != 0.0 && !trivial && (value.fract() != 0.0 || value > 10.0) && value != 0.5
        })
        .collect()
}

const BUILTIN_TYPES: &[&str] = &[
    "Promise",
    "Record",
    "Array",
    "Date",
    "Map",
    "Set",
    "Partial",
    "Pick",
    "Omit",
    "Readonly",
    "ReadonlyArray",
    "Required",
    "ObjectId",
    "Error",
    "Object",
    "String",
    "Number",
    "Boolean",
    "Buffer",
    "Function",
    "Filter",
    "Document",
    "WithId",
    "Collection",
    "NonNullable",
    "ReturnType",
    "Awaited",
    "Exclude",
    "Extract",
    "RegExp",
];

pub fn signature_types(signature: &str) -> Vec<String> {
    let re = Regex::new(r"\b[A-Z][a-z]\w+\b").unwrap();
    re.find_iter(signature)
        .map(|m| m.as_str().to_string())
        .filter(|t| !BUILTIN_TYPES.contains(&t.as_str()))
        .collect()
}

/// A type used all over the repo says nothing about a domain, so only types rare outside it stay fingerprints.
fn prune_common_types(conn: &Connection) -> Res<()> {
    let rows: Vec<String> = conn
        .prepare("SELECT DISTINCT fingerprint FROM fingerprints WHERE fingerprint LIKE 't:%'")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for fingerprint in rows {
        let mut parts = fingerprint.splitn(3, ':');
        let (Some(_), Some(domain), Some(type_name)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        let outside: i64 = conn.query_row(
            "SELECT count(DISTINCT file_path) FROM symbols
             WHERE instr(signature, ?1) > 0
               AND id NOT IN (SELECT symbol_id FROM fingerprints WHERE fingerprint = ?2)",
            params![type_name, format!("d:{domain}")],
            |r| r.get(0),
        )?;
        if outside > 3 {
            conn.execute("DELETE FROM fingerprints WHERE fingerprint = ?1", [&fingerprint])?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_only_telling_constants() {
        assert_eq!(
            domain_constants("const VAT = 0.25, DAYS = 7, PCT = 100, CAP = 2500, x = a1"),
            ["0.25", "2500"]
        );
    }
}
