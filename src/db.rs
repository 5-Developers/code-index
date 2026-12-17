use rusqlite::Connection;

use crate::config::Config;

const SCHEMA_VERSION: i64 = 6;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS files(file_path TEXT PRIMARY KEY, project TEXT NOT NULL, mtime INTEGER NOT NULL, hash TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS symbols(
  id INTEGER PRIMARY KEY, project TEXT NOT NULL, file_path TEXT NOT NULL, line INTEGER NOT NULL,
  symbol TEXT NOT NULL, kind TEXT NOT NULL, signature TEXT NOT NULL, doc TEXT NOT NULL,
  groups TEXT NOT NULL, lines INTEGER NOT NULL, exported INTEGER NOT NULL, excerpt TEXT NOT NULL, hash TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS symbols_hash ON symbols(hash);
CREATE TABLE IF NOT EXISTS descriptions(hash TEXT PRIMARY KEY, description TEXT NOT NULL, phrases TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS symbols_file ON symbols(file_path);
CREATE INDEX IF NOT EXISTS symbols_name ON symbols(symbol);
CREATE VIRTUAL TABLE IF NOT EXISTS symbols_fts USING fts5(symbol, name_tokens, doc, detail, about, tokenize='porter unicode61');
CREATE TABLE IF NOT EXISTS fingerprints(symbol_id INTEGER NOT NULL, fingerprint TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS fingerprints_fp ON fingerprints(fingerprint);
CREATE INDEX IF NOT EXISTS fingerprints_symbol ON fingerprints(symbol_id);
CREATE TABLE IF NOT EXISTS session_seen(
  session_id TEXT NOT NULL, agent_id TEXT NOT NULL, file_path TEXT NOT NULL, reason TEXT NOT NULL,
  UNIQUE(session_id, agent_id, file_path));
CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
";

pub fn path(cfg: &Config) -> std::path::PathBuf {
    cfg.state_dir().join("index.db")
}

pub fn open(cfg: &Config, create: bool) -> rusqlite::Result<Connection> {
    let path = path(cfg);
    if create {
        let _ = std::fs::create_dir_all(cfg.state_dir());
    } else if !path.is_file() {
        return Err(rusqlite::Error::InvalidPath(path));
    }
    let conn = Connection::open(path)?;
    conn.busy_timeout(std::time::Duration::from_millis(500))?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    if create {
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version != SCHEMA_VERSION {
            // The index is derived, so a schema change drops it; what sessions have seen and the descriptions are kept.
            conn.execute_batch(
                "DROP TABLE IF EXISTS files; DROP TABLE IF EXISTS symbols; DROP TABLE IF EXISTS symbols_fts;
                 DROP TABLE IF EXISTS fingerprints; DROP TABLE IF EXISTS meta;",
            )?;
            conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        }
        conn.execute_batch(SCHEMA)?;
    }
    Ok(conn)
}

pub fn remove_file(conn: &Connection, file_path: &str) -> rusqlite::Result<()> {
    conn.execute(
        "DELETE FROM fingerprints WHERE symbol_id IN (SELECT id FROM symbols WHERE file_path = ?1)",
        [file_path],
    )?;
    conn.execute(
        "DELETE FROM symbols_fts WHERE rowid IN (SELECT id FROM symbols WHERE file_path = ?1)",
        [file_path],
    )?;
    conn.execute("DELETE FROM symbols WHERE file_path = ?1", [file_path])?;
    conn.execute("DELETE FROM files WHERE file_path = ?1", [file_path])?;
    Ok(())
}
