//! Other repos this one is linked to. Each has an index of its own, which `search` and the pointers on a write also
//! look in. A linked repo is a checkout on this machine or a git URL fetched at depth 1 into the cache.

use std::path::{Path, PathBuf};
use std::process::Command;

use rusqlite::Connection;

use crate::config::{CONFIG_PATH, Config, Link};
use crate::db;
use crate::indexer::{self, Stats, fnv1a};
use crate::matcher::Hit;

type Res<T> = Result<T, Box<dyn std::error::Error>>;

/// Apart from this, ids of different indexes would collide.
const ID_SPACE: i64 = 1 << 40;

pub struct Linked {
    pub name: String,
    pub cfg: Config,
    pub conn: Connection,
    package: Option<String>,
    /// Added to the id of every hit from this index.
    pub offset: i64,
}

impl Linked {
    fn package(&self, h: &Hit) -> Option<&str> {
        let own = self.cfg.project(&h.project).and_then(|p| p.package.as_deref());
        own.or(self.package.as_deref())
    }

    /// Whether the repo that links here can import the code: it is exported and its package has a name.
    pub fn importable(&self, h: &Hit) -> bool {
        h.exported && self.package(h).is_some()
    }

    /// Makes a hit from this index one the linking repo can show: an id of its own, a full path and where it sits.
    pub fn tag(&self, h: &mut Hit) {
        let mut whose = format!("repo {}", self.name);
        if self.cfg.projects.len() > 1 {
            whose.push_str(&format!(", project {}", h.project));
        }
        h.place = Some(match (h.exported, self.package(h)) {
            (false, _) => format!("{whose}, not exported"),
            (true, Some(package)) => format!("{whose}, import from {package}"),
            (true, None) => format!("{whose}, not importable here"),
        });
        h.id += self.offset;
        h.file_path = self.cfg.root.join(&h.file_path).to_string_lossy().into_owned();
    }
}

fn cache_dir() -> PathBuf {
    if cfg!(test) {
        return PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-fixtures/cache");
    }
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("code-index/linked")
}

/// Where the linked repo's files are: the path given, or the checkout the cache keeps for a git URL.
pub fn root(cfg: &Config, link: &Link) -> PathBuf {
    match (&link.path, &link.git) {
        (Some(path), _) => {
            let joined = cfg.root.join(path);
            joined.canonicalize().unwrap_or(joined)
        }
        (None, Some(url)) => {
            let rev = link.rev.as_deref().unwrap_or("HEAD");
            cache_dir().join(format!("{}-{}", link.name, fnv1a(format!("{url} {rev}").as_bytes())))
        }
        (None, None) => PathBuf::new(),
    }
}

/// The linked repo's own config when it has one. Otherwise this repo's, with the linked repo as its one project and
/// its index kept in the cache, so nothing is written into the other checkout.
fn config(cfg: &Config, link: &Link) -> Res<Config> {
    let root = root(cfg, link);
    if root.join(CONFIG_PATH).is_file() {
        return Config::load(&root);
    }
    let mut table: toml::Table = toml::from_str(&cfg.source)?;
    for key in ["project", "linked", "domain"] {
        table.remove(key);
    }
    let include = if link.include.is_empty() {
        vec!["**".to_string()]
    } else {
        link.include.clone()
    };
    let mut project = toml::Table::new();
    project.insert("name".to_string(), link.name.clone().into());
    project.insert("root".to_string(), ".".into());
    project.insert("include".to_string(), include.into());
    table.insert("project".to_string(), toml::Value::Array(vec![project.into()]));
    let state = cache_dir().join(format!(
        "{}-{}.state",
        link.name,
        fnv1a(root.to_string_lossy().as_bytes())
    ));
    Config::parse(&root, toml::to_string(&table)?, state)
}

fn git(dir: &Path, args: &[&str]) -> Res<()> {
    let output = Command::new("git").arg("-C").arg(dir).args(args).output()?;
    if output.status.success() {
        return Ok(());
    }
    Err(format!(
        "git {}: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr).trim()
    )
    .into())
}

fn fetch(dir: &Path, url: &str, rev: &str) -> Res<()> {
    std::fs::create_dir_all(dir)?;
    if !dir.join(".git").exists() {
        git(dir, &["init", "-q"])?;
    }
    git(dir, &["fetch", "-q", "--depth", "1", url, rev])?;
    git(
        dir,
        &[
            "-c",
            "advice.detachedHead=false",
            "checkout",
            "-q",
            "--detach",
            "FETCH_HEAD",
        ],
    )
}

/// The indexes of the linked repos that have one. A link that is not fetched or not indexed yet is left out.
pub fn open(cfg: &Config) -> Vec<Linked> {
    let mut linked = Vec::new();
    for (at, link) in cfg.links.iter().enumerate() {
        // An index in the cache can outlive the checkout it was made from.
        if !root(cfg, link).is_dir() {
            continue;
        }
        let Ok(theirs) = config(cfg, link) else { continue };
        let Ok(conn) = db::open(&theirs, false) else { continue };
        linked.push(Linked {
            name: link.name.clone(),
            cfg: theirs,
            conn,
            package: link.package.clone(),
            offset: (at as i64 + 1) * ID_SPACE,
        });
    }
    linked
}

/// The linked repo an absolute path lies in, by the root of that repo.
pub fn holds(cfg: &Config, path: &str) -> bool {
    cfg.links
        .iter()
        .any(|link| Path::new(path).starts_with(root(cfg, link)))
}

pub enum Fetch {
    /// Use what is on disk; a session start must not wait for the network.
    Never,
    /// Fetch a git link that has no checkout yet.
    Missing,
    /// Fetch every git link again.
    All,
}

/// Brings the index of every linked repo up to date, and says how that went for each.
pub fn index(cfg: &Config, fetching: &Fetch) -> Vec<(String, Res<Stats>)> {
    let one = |link: &Link| -> Res<Stats> {
        let dir = root(cfg, link);
        if let Some(url) = &link.git {
            let wanted = match fetching {
                Fetch::Never => false,
                Fetch::Missing => !dir.join(".git").exists(),
                Fetch::All => true,
            };
            if wanted {
                fetch(&dir, url, link.rev.as_deref().unwrap_or("HEAD"))?;
            }
        }
        if !dir.is_dir() {
            return Err(format!("{} is not there", dir.display()).into());
        }
        let theirs = config(cfg, link)?;
        theirs.check()?;
        let mut conn = db::open(&theirs, true)?;
        indexer::index_all(&theirs, &mut conn)
    };
    cfg.links.iter().map(|link| (link.name.clone(), one(link))).collect()
}

/// The config and index of one linked repo, for the commands that work on it directly.
pub fn named(cfg: &Config, name: &str) -> Res<Config> {
    let link = cfg.links.iter().find(|l| l.name == name);
    config(cfg, link.ok_or_else(|| format!("no linked repo is named {name}"))?)
}
