use std::cell::OnceCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use globset::{Glob, GlobSet, GlobSetBuilder};
use regex::Regex;
use serde::Deserialize;

pub const CONFIG_PATH: &str = ".claude/code-index.toml";
pub const STATE_DIR: &str = ".claude/code-index";

#[derive(Deserialize)]
struct RawConfig {
    #[serde(default)]
    exclude: Vec<String>,
    #[serde(default = "default_platform_max_lines")]
    platform_max_lines: usize,
    #[serde(default)]
    prompt_ignore: Vec<String>,
    #[serde(default)]
    ignore_names: Vec<String>,
    #[serde(default)]
    project: Vec<RawProject>,
    #[serde(default)]
    concepts: RawConcepts,
    #[serde(default)]
    fingerprint: Vec<RawFingerprint>,
    #[serde(default)]
    domain: Vec<RawDomain>,
    #[serde(default)]
    linked: Vec<Link>,
}

/// Another repo whose index `search` and the pointers on a write also look in.
#[derive(Deserialize, Clone)]
pub struct Link {
    pub name: String,
    /// A checkout on this machine, absolute or relative to this repo's root.
    pub path: Option<String>,
    /// A repo to fetch at depth 1 into the cache instead.
    pub git: Option<String>,
    /// The branch, tag or commit to fetch; the remote's default branch when left out.
    pub rev: Option<String>,
    /// The name this repo imports it by. Without one its code can be read but not imported.
    pub package: Option<String>,
    /// What to index when the linked repo has no config of its own.
    #[serde(default)]
    pub include: Vec<String>,
}

fn default_platform_max_lines() -> usize {
    20
}

#[derive(Deserialize)]
struct RawProject {
    name: String,
    root: String,
    include: Vec<String>,
    #[serde(default)]
    exclude: Vec<String>,
    #[serde(default)]
    package: Option<String>,
    #[serde(default)]
    imports: Vec<String>,
}

#[derive(Deserialize, Default)]
struct RawConcepts {
    #[serde(default)]
    generic: HashMap<String, Vec<String>>,
    #[serde(default)]
    domain: HashMap<String, Vec<String>>,
}

#[derive(Deserialize)]
struct RawFingerprint {
    name: String,
    pattern: String,
    max_lines: Option<usize>,
    #[serde(default)]
    hints: Vec<String>,
    #[serde(default)]
    search: Vec<String>,
}

#[derive(Deserialize)]
struct RawDomain {
    name: String,
    project: String,
    paths: Vec<String>,
    #[serde(default)]
    terms: Vec<String>,
}

/// Globs compiled on first use: a hook call needs one project's at most, and compiling all of them costs milliseconds.
struct LazyGlobs {
    patterns: Vec<String>,
    compiled: OnceCell<GlobSet>,
}

impl LazyGlobs {
    fn new(patterns: Vec<String>) -> LazyGlobs {
        LazyGlobs {
            patterns,
            compiled: OnceCell::new(),
        }
    }

    fn is_match(&self, path: &str) -> bool {
        self.compiled
            .get_or_init(|| {
                let mut builder = GlobSetBuilder::new();
                for glob in self.patterns.iter().filter_map(|p| Glob::new(p).ok()) {
                    builder.add(glob);
                }
                builder.build().unwrap_or_else(|_| GlobSet::empty())
            })
            .is_match(path)
    }
}

pub struct Project {
    pub name: String,
    /// The folder below the repo root, or empty when the project is the repo itself.
    pub root: String,
    /// The name other projects import it by, such as `@acme/shared`.
    pub package: Option<String>,
    /// The projects whose exported code this one can import.
    pub imports: Vec<String>,
    include: LazyGlobs,
    exclude: LazyGlobs,
}

pub struct Fingerprint {
    pub name: String,
    pub max_lines: usize,
    pattern: String,
    hints: Vec<String>,
    /// Substrings of a search pattern that show the search is after this API.
    pub search: Vec<String>,
    regex: OnceCell<Option<Regex>>,
}

impl Fingerprint {
    /// The hints are plain substrings checked first, so most texts never pay for compiling the pattern.
    pub fn is_match(&self, text: &str) -> bool {
        if !self.hints.is_empty() && !self.hints.iter().any(|hint| text.contains(hint.as_str())) {
            return false;
        }
        self.regex
            .get_or_init(|| Regex::new(&self.pattern).ok())
            .as_ref()
            .is_some_and(|r| r.is_match(text))
    }
}

pub struct Domain {
    pub name: String,
    pub project: String,
    paths: LazyGlobs,
    pub terms: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct GroupId(pub usize);

pub struct Group {
    pub name: String,
    pub domain: bool,
}

pub struct Config {
    pub root: PathBuf,
    /// Where the index and the log are kept.
    state: PathBuf,
    /// The config as written; the index is rebuilt when it changes.
    pub source: String,
    pub links: Vec<Link>,
    pub projects: Vec<Project>,
    pub fingerprints: Vec<Fingerprint>,
    pub domains: Vec<Domain>,
    pub groups: Vec<Group>,
    prompt_ignore: std::collections::HashSet<String>,
    /// Names a framework dictates, so two files declaring one says nothing about shared code.
    pub ignore_names: std::collections::HashSet<String>,
    members: HashMap<String, GroupId>,
}

type Res<T> = Result<T, Box<dyn std::error::Error>>;

const CODE_EXTENSIONS: &[&str] = &[".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs"];

/// Code the hook reacts to: source files, but not tests, whose helpers are meant to be local.
pub fn is_hook_target(path: &str) -> bool {
    let test = ["/__test__/", "/__tests__/", "/__mocks__/", ".test.", ".spec."]
        .iter()
        .any(|m| path.contains(m));
    !test && CODE_EXTENSIONS.iter().any(|e| path.ends_with(e))
}

pub fn find_root() -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("CLAUDE_PROJECT_DIR") {
        let dir = PathBuf::from(dir);
        if dir.join(CONFIG_PATH).is_file() {
            return Some(dir);
        }
    }
    let mut dir = std::env::current_dir().ok()?;
    loop {
        if dir.join(CONFIG_PATH).is_file() {
            return Some(dir);
        }
        if !dir.pop() {
            return None;
        }
    }
}

impl Config {
    pub fn load(root: &Path) -> Res<Config> {
        let source = std::fs::read_to_string(root.join(CONFIG_PATH))?;
        Config::parse(root, source, root.join(STATE_DIR))
    }

    /// A config from text, for a repo whose config and index are kept outside it.
    pub fn parse(root: &Path, source: String, state: PathBuf) -> Res<Config> {
        let raw: RawConfig = toml::from_str(&source)?;
        let mut projects = Vec::new();
        for p in raw.project {
            projects.push(Project {
                name: p.name,
                root: p
                    .root
                    .trim_start_matches("./")
                    .trim_end_matches('/')
                    .trim_end_matches('.')
                    .to_string(),
                package: p.package,
                imports: p.imports,
                include: LazyGlobs::new(p.include),
                exclude: LazyGlobs::new(p.exclude.into_iter().chain(raw.exclude.iter().cloned()).collect()),
            });
        }
        // The longest root wins, so firebase/functions is not swallowed by a "firebase" project, nor by one at the
        // repo root.
        projects.sort_by_key(|p| std::cmp::Reverse(p.root.len()));

        let mut groups = Vec::new();
        let mut members = HashMap::new();
        for (domain, map) in [(false, raw.concepts.generic), (true, raw.concepts.domain)] {
            let mut names: Vec<_> = map.into_iter().collect();
            names.sort();
            for (name, words) in names {
                let id = GroupId(groups.len());
                groups.push(Group { name, domain });
                for word in words {
                    members.insert(word.to_lowercase(), id);
                }
            }
        }

        let mut fingerprints = Vec::new();
        for f in raw.fingerprint {
            fingerprints.push(Fingerprint {
                name: f.name,
                pattern: f.pattern,
                hints: f.hints,
                search: f.search,
                regex: OnceCell::new(),
                max_lines: f.max_lines.unwrap_or(raw.platform_max_lines),
            });
        }
        let mut domains = Vec::new();
        for d in raw.domain {
            domains.push(Domain {
                name: d.name,
                project: d.project,
                paths: LazyGlobs::new(d.paths),
                terms: d.terms,
            });
        }
        Ok(Config {
            root: root.to_path_buf(),
            state,
            source,
            links: raw.linked,
            projects,
            fingerprints,
            domains,
            groups,
            prompt_ignore: raw.prompt_ignore.into_iter().collect(),
            ignore_names: raw.ignore_names.into_iter().collect(),
            members,
        })
    }

    /// Compiles every pattern, so a typo in the config fails `index` instead of silently never matching.
    pub fn check(&self) -> Res<()> {
        for fp in &self.fingerprints {
            Regex::new(&fp.pattern).map_err(|e| format!("fingerprint {}: {e}", fp.name))?;
        }
        let globs = self.projects.iter().flat_map(|p| [&p.include, &p.exclude]);
        for pattern in globs
            .chain(self.domains.iter().map(|d| &d.paths))
            .flat_map(|g| &g.patterns)
        {
            Glob::new(pattern)?;
        }
        for project in &self.projects {
            for name in &project.imports {
                if !self.projects.iter().any(|p| &p.name == name) {
                    return Err(format!("project {}: imports {name}, which is not a project", project.name).into());
                }
            }
        }
        for (at, link) in self.links.iter().enumerate() {
            if link.path.is_some() == link.git.is_some() {
                return Err(format!("linked {}: give either path or git", link.name).into());
            }
            let taken = self.links[..at].iter().any(|l| l.name == link.name) || self.project(&link.name).is_some();
            if taken {
                return Err(format!("linked {}: the name is already used", link.name).into());
            }
        }
        Ok(())
    }

    pub fn state_dir(&self) -> PathBuf {
        self.state.clone()
    }

    /// The project a repo-relative path belongs to, and the path inside it.
    pub fn project_of<'a>(&'a self, rel: &'a str) -> Option<(&'a Project, &'a str)> {
        self.projects.iter().find_map(|p| {
            if p.root.is_empty() {
                return Some((p, rel));
            }
            let inner = rel.strip_prefix(p.root.as_str())?.strip_prefix('/')?;
            Some((p, inner))
        })
    }

    pub fn project(&self, name: &str) -> Option<&Project> {
        self.projects.iter().find(|p| p.name == name)
    }

    /// Whether code in project `from` can import what project `to` exports, as the config's `imports` say.
    pub fn can_import(&self, from: &str, to: &str) -> bool {
        self.project(from)
            .is_some_and(|p| p.imports.iter().any(|name| name == to))
    }

    pub fn is_indexed(&self, rel: &str) -> bool {
        let has_ext = CODE_EXTENSIONS.iter().any(|e| rel.ends_with(e));
        has_ext
            && self
                .project_of(rel)
                .is_some_and(|(p, inner)| p.include.is_match(inner) && !p.exclude.is_match(inner))
    }

    pub fn domains_of(&self, rel: &str) -> Vec<usize> {
        let Some((project, inner)) = self.project_of(rel) else {
            return Vec::new();
        };
        (0..self.domains.len())
            .filter(|&i| self.domains[i].project == project.name && self.domains[i].paths.is_match(inner))
            .collect()
    }

    /// Repo-relative form of a path from a hook payload or a transcript, whichever checkout it came from.
    pub fn relativize(&self, path: &str) -> Option<String> {
        if let Ok(rel) = Path::new(path).strip_prefix(&self.root) {
            return Some(rel.to_string_lossy().into_owned());
        }
        if !path.starts_with('/') {
            return Some(path.trim_start_matches("./").to_string());
        }
        self.projects
            .iter()
            .filter(|p| !p.root.is_empty())
            .filter_map(|p| path.find(&format!("/{}/", p.root)).map(|at| at + 1))
            .min()
            .map(|at| path[at..].to_string())
    }

    /// The repo-relative prefix a search of this absolute path covers; empty when it is the whole repo or unknown.
    pub fn scope_of(&self, absolute: &str) -> String {
        let rel = match Path::new(absolute).strip_prefix(&self.root) {
            Ok(rel) => Some(rel.to_string_lossy().into_owned()),
            Err(_) => self
                .relativize(&format!("{absolute}/"))
                .filter(|_| absolute.starts_with('/')),
        };
        rel.unwrap_or_default().trim_end_matches('/').to_string()
    }

    pub fn group_of(&self, token: &str) -> Option<GroupId> {
        if let Some(id) = self.members.get(token) {
            return Some(*id);
        }
        for suffix in ["s", "es", "ed", "d", "ing"] {
            if let Some(stem) = token.strip_suffix(suffix)
                && stem.len() >= 3
                && let Some(id) = self.members.get(stem)
            {
                return Some(*id);
            }
        }
        None
    }

    /// The group of a word met in prose, where ordinary English words do not count.
    pub fn prose_group_of(&self, token: &str) -> Option<GroupId> {
        if self.prompt_ignore.contains(token) {
            return None;
        }
        self.group_of(token)
    }

    pub fn group_token(&self, id: GroupId) -> String {
        format!("cg{}", self.groups[id.0].name.replace('_', ""))
    }

    pub fn group_by_name(&self, name: &str) -> Option<GroupId> {
        self.groups.iter().position(|g| g.name == name).map(GroupId)
    }
}
