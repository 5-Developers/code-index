# code-index

Claude Code often writes a helper that already exists somewhere else in the repo. code-index is a small Rust tool that
indexes the functions, hooks and classes of a TypeScript or JavaScript repo, with one package or many, and tells
Claude Code about related code at the moment it is about to write something similar.

It works through Claude Code hooks and does two things:

- **It gives sessions a `search` command.** Every session and subagent is told at start that it can look up existing
  code by what it does (`search format currency`), not only by exact name.
- **It adds pointers when code is written.** When an `Edit` or `Write` contains code that resembles something in the
  index, Claude gets up to three pointers along with the result of the write.

```
Related code already in this repo (for reference; reuse, adapt or ignore as fits):
- this project: formatCurrency(amount: number, currency?: string) — dashboard/src/util/currency.ts:14
- project app, not importable here: formatCurrency(amount: number, currency?: string | null) — app/src/util/price.ts:10
- this project, not exported: sleep(ms: number) — dashboard/src/jobs/sync.ts:27
    = new Promise<void>((resolve) => setTimeout(resolve, ms))
```

It only informs. It never blocks a tool call, and Claude decides whether to reuse, adapt or ignore what it is shown.
Matching takes a few milliseconds and uses no model and no network: the index is a local SQLite file.

## Does it help?

Three open source repos, one per shape, each with 15 tasks that an existing helper already solves. The tasks were
written by a model that saw only the helper's code, in product language and without the helper's name. Each number
is how many of the 15 the session solved by importing the helper, with the stock [starter.toml](starter.toml) and
nothing tuned for the repo:

| Repo | Model | Hooks off | Hooks on | Hooks on, with [generated descriptions](#generated-descriptions) |
|---|---|---|---|---|
| Outline (single project) | Sonnet 5.5 | 6 (40%) | 11 (73%) | 15 (100%) |
| | Opus 5.5 | 8 (53%) | 13 (87%) | 14 (93%) |
| Directus (pnpm workspaces) | Sonnet 5.5 | 1 (7%) | 8 (53%) | 11 (73%) |
| | Opus 5.5 | 7 (47%) | 13 (87%) | 15 (100%) |
| ToolJet (separate packages) | Sonnet 5.5 | 0 (0%) | 7 (47%) | 10 (67%) |
| | Opus 5.5 | 1 (7%) | 9 (60%) | 13 (87%) |
| **All three, of 45** | Sonnet 5.5 | 7 (16%) | 26 (58%) | 36 (80%) |
| | Opus 5.5 | 16 (36%) | 35 (78%) | 42 (93%) |

These are single runs, so treat differences of one or two cases as noise. Anyone can rerun them (see
[Open source suites](#open-source-suites)). [EVAL.md](EVAL.md) has the full record, including what was tried and
dropped (prompt hooks, embeddings).

## Requirements

- Claude Code
- macOS or Linux, on Apple silicon, Intel or ARM. There is no Windows build.
- To build from source instead of downloading: Rust 1.85 or later. The eval runner also needs Node.js and git.

## Quick start

1. Install the binary:

   ```bash
   curl -fsSL https://raw.githubusercontent.com/5-Developers/code-index/main/install.sh | sh
   ```

   This downloads the latest release for your machine into `~/.local/bin` and checks its checksum. Set
   `CODE_INDEX_DIR` for another folder.

2. In the repo you want indexed, write a first config and wire it in:

   ```bash
   code-index init
   code-index setup
   ```

   `init` writes `.claude/code-index.toml` from [starter.toml](starter.toml) with the repo as one project. `setup`
   indexes the repo and writes the hooks into `.claude/settings.local.json`, keeping any other hooks already there.
   It also adds `.claude/code-index/` to `.git/info/exclude`, since the index and its logs live there.

3. Start a new Claude Code session in that repo. To check the index by hand:

   ```bash
   code-index search format currency
   ```

For a monorepo, edit the config between `init` and `setup`: see [Projects](#projects). After any later change to the
config, run `code-index index`.

The hooks call the binary where it is installed, so every checkout and worktree shares it. If the binary is missing,
the hooks exit 0 and say nothing. To update, run the install line again.

To turn it off for a session without unwiring it, set `CODE_INDEX_OFF=1` in the environment.

### Building from source

Clone this repo and, from the repo you want indexed, run `/path/to/code-index/setup.sh`. It builds the binary with
cargo and then does what `code-index setup` does, with the hooks pointing at the build.

### Projects

`init` writes a config for a repo that is one package:

```toml
[[project]]
name = "site"
root = "."
include = ["src/**"]
```

For a monorepo, list each package instead. `imports` names the projects a package can import from, and `package` is
the name it is imported by:

```toml
[[project]]
name = "app"
root = "packages/app"
include = ["src/**"]
imports = ["shared"]

[[project]]
name = "backend"
root = "packages/backend"
include = ["src/**"]
imports = ["shared"]

[[project]]
name = "shared"
root = "packages/shared"
include = ["src/**"]
package = "@acme/shared"
```

## Configuration

Everything is in `.claude/code-index.toml` in the indexed repo. Only `[[project]]` is required; the rest makes the
write-time pointers smarter.

| Key | What it is for |
|---|---|
| `[[project]]` | A package: `name`, `root` (folder relative to the repo root, or `"."` for the repo itself), `include` and optional `exclude` globs relative to that folder. |
| `imports`, `package` | Per project. `imports` lists the names of the projects whose exported code this one can import; it is one-way and not inherited. `package` is the name a project is imported by. Without `imports`, code in another project is marked "not importable here". |
| `exclude` | Globs excluded from every project, such as tests, generated files and type declarations. |
| `[concepts.generic]` | Groups of words that mean the same thing in a name. With `format = ["format", "pretty", "render"]` and `currency = ["currency", "amount", "money", "price"]`, a new `prettyAmount` matches an existing `formatCurrency`. |
| `[concepts.domain]` | The same for your business terms, such as `tax = ["tax", "vat"]`. A domain group counts for more than a generic one. |
| `[[fingerprint]]` | A regex for a platform API used in a telling way, such as `Intl.NumberFormat` with `style: 'currency'`. New code that matches is pointed to a short existing function that matches too. `hints` are plain substrings checked before the regex; `search` lists substrings that show a grep is after this API; `max_lines` limits how long the existing function may be. |
| `platform_max_lines` | The default `max_lines` for fingerprints (20). |
| `[[domain]]` | Files that own a piece of business logic (`project`, `paths`, `terms`), so new code that uses their constants, types or terms is pointed there. |
| `[[linked]]` | Another repo to search as well, by `path` or `git` URL. See [Linked repos](#linked-repos). |
| `ignore_names` | Names a framework dictates, such as `GET` or `generateMetadata`. Two files declaring one says nothing about shared code. |
| `prompt_ignore` | Group words that are ordinary English. Only used by the prompt hook, which is not wired by default. |

### Linked repos

`search` and the pointers on a write can also look in other repos. Each linked repo keeps an index of its own, so
nothing is indexed twice:

```toml
[[linked]]
name = "kit"
path = "../kit"                  # a checkout on this machine
package = "@acme/kit"            # the name this repo imports it by

[[linked]]
name = "billing"
git = "https://github.com/acme/billing.git"
rev = "main"                     # branch, tag or commit; the default branch when left out
include = ["src/**"]
```

- **`path`** is a checkout you already have, absolute or relative to this repo's root. Its index is refreshed at
  the start of every session, so a `git pull` there is picked up.
- **`git`** is fetched at depth 1 into `~/.cache/code-index/linked/` by `code-index index`, using your own git
  access. It is fetched again only when you run `code-index index --fetch`. A session start never uses the network.
- **`package`** decides the label. With one, exported code is shown as `repo kit, import from @acme/kit` and ranks
  just below this repo's own code. Without one it is shown as `repo kit, not importable here` and ranks below
  everything in this repo: you can read it and copy from it, but not import it.
- **Config.** A linked repo that has its own `.claude/code-index.toml` is indexed by it, and the `package` of each of
  its projects is used. One without is indexed with this repo's concept groups and fingerprints, as one project of
  the `include` globs (everything by default), and its index is kept in the cache. Nothing is written into the
  other checkout.
- **Descriptions** for a linked repo without its own config: add `--linked <name>` to `describe export` and
  `describe ingest`.

Pointers to linked code show the full path of the file. To let a session read it without asking, add the folder to
`permissions.additionalDirectories` in the Claude Code settings.

A fingerprint looks like this:

```toml
[[fingerprint]]
name = "sleep promise"
hints = ["setTimeout"]
search = ["setTimeout(resolve"]
max_lines = 3
pattern = '''new Promise(?:<\w+>)?\(\s*\(?\s*\w+\s*\)?\s*=>\s*setTimeout\('''
```

After changing the config, run `code-index index`. A changed config rebuilds the whole index.

## Commands

Run them from inside the indexed repo.

| Command | What it does |
|---|---|
| `init` | Writes a first `.claude/code-index.toml` for the current folder, from the starter config. |
| `setup` | Indexes the repo and writes the hooks into `.claude/settings.local.json`. |
| `index [--file <path>] [--fetch]` | Builds or refreshes `.claude/code-index/index.db`, and the index of each [linked repo](#linked-repos). Unchanged files are skipped by mtime, then by hash. `--fetch` fetches the linked git repos again. |
| `search [--for <file>] <words>` | Finds indexed functions, hooks and classes by what they do, from their names, doc comments, parameter names and the bodies of short functions. `--for` names the file being written, so code it can import comes first and every result says whether it can be imported. |
| `query [--project <name>] [--code] <text>` | Shows what a prompt, or with `--code` a piece of code, would be pointed to, with every candidate and its score. Useful when tuning the config. |
| `describe export <dir> [--project <name>] [--size <n>] [--linked <repo>]` | Writes the functions and classes that have no generated description yet as chunk files (see [Generated descriptions](#generated-descriptions)). |
| `describe ingest <dir> [--linked <repo>]` | Reads the descriptions written for those chunks, stores the valid ones and lists the ids still missing. |
| `replay <transcript-dir>... [--out <file>]` | Runs past Claude Code sessions through the matcher and writes each would-be pointer to `.claude/code-index/replay.jsonl`. |
| `report` | For each pointer the hooks have logged, whether the session went on to open the file or use the symbol. |
| `hook` | Handles a Claude Code hook payload on stdin. This is what the hooks call. |

## How it works

### Hooks

`code-index setup` wires these in `.claude/settings.local.json`, which is local to your machine and not committed:

| Event | Matcher | What happens |
|---|---|---|
| `SessionStart` | | Refreshes the index and tells the session about `search`. After a compaction, forgets what the session had seen. |
| `SubagentStart` | | Tells the subagent about `search`. |
| `PreToolUse` | `Edit\|Write\|MultiEdit` | Matches the code about to be written and adds up to three pointers as context. |
| `PostToolUse` | `Read\|Edit\|Write\|MultiEdit` | Records the file as seen, and re-indexes it after an edit. |
| `PostToolUse` | `Grep\|Bash` | Answers a search from the index in the three cases below, and records files a command printed as seen. |

A file is never pointed to once the session has read it, edited it or been pointed to it. This is tracked per agent, so
what a subagent saw is not taken as known to the main agent. Test files get no pointers. Every hook call appends a
line to `.claude/code-index/log.jsonl`.

### Pointers on a write

A match is made in this order of strength, with at most three pointers and one per file:

1. **Platform fingerprint.** The new code matches a configured fingerprint and a short indexed symbol does too.
2. **Domain fingerprint.** Two of three signs point to one configured domain module: a constant defined there, a type
   from its function signatures, or a variable named with its terms and assigned from arithmetic.
3. **Name.** A declared name equals an existing function or class, or shares two concept groups with one, or shares a
   domain group and a second telling word. The parameter names of a declared function count too.

Each pointer says whether the file being written can import the code:

| Label | Meaning |
|---|---|
| `this project` | Exported, in the same project. |
| `this project, not exported` | In the same project, but the file does not export it. |
| `project <name>, import from <package>` | Exported, in a project this one lists in `imports`. Without a `package` name it reads `importable here`. |
| `project <name>, not exported` | In a listed project, but not exported. |
| `project <name>, not importable here` | In a project this one does not list, so it is there to copy or adapt. |

Importable code ranks above code that is not, and below code in the same project. Under the label comes the first
line of the symbol's doc comment, when it has one, and the body of a function of five lines or fewer.

The pointer reaches Claude with the result of the write, not before it. The first version is written without it, and
Claude then decides whether to revise.

### Pointers on a search

Nearly every search in a session goes to code Claude already knows about, so a `Grep`, `grep`, `rg` or `git grep`
gets pointers in three cases only:

1. **It found nothing**, and the name it looked for exists outside the paths it searched, or code elsewhere shares two
   concept groups with the pattern.
2. **It lists synonyms** of one domain group (`vat|moms`), and code exists under another word of that group (`tax`).
3. **It looks for a platform API** (a fingerprint's `search` words) in some paths, and a short wrapper of that API
   exists outside them.

## Generated descriptions

This step is optional. `search` finds code by the words in its name, doc comment, parameters and short body, so a
function named `standardizeLetters` is not found by "remove accents". To close that gap, each function can get a
generated line on what it does and a few phrases someone would search it by. `search` then matches on that text too.
It still needs no model at query time.

In the benchmark above it raised reuse on all three repos and both models: over the 45 tasks Sonnet went from 26
to 36 and Opus from 35 to 42, and Opus found the helper in every one. On a private repo Haiku did not gain: it was
shown the helper and wrote its own code anyway.

The tool does the bookkeeping and a model writes the text:

1. Export the code that has no description yet, 250 symbols per chunk by default:

   ```bash
   code-index describe export ~/.cache/code-index/descriptions/my-repo
   ```

   This writes `chunk-NN.md` (the code, each symbol under an id such as `f001`) and `chunk-NN.map.json` per chunk.
   Use a folder outside `.claude/`: Claude Code asks for approval before writing there, which a headless session
   cannot give.

2. Have a model write `chunk-NN.out.jsonl` next to each chunk, with one line per id:

   ```
   {"id":"f001","description":"Rounds a number to a given count of decimal places.","phrases":["round number to decimals","fixed precision number"]}
   ```

   One way is to ask Claude Code to start one Haiku subagent per chunk with an instruction like: "Read `chunk-03.md`.
   For every id, write one JSON line to `chunk-03.out.jsonl` with `id`, a one-sentence `description` of what the code
   does, and three to five `phrases` a developer would search it by, in words the code's own name does not use."

3. Store the results:

   ```bash
   code-index describe ingest ~/.cache/code-index/descriptions/my-repo
   ```

   It reports how many were stored, how many lines were invalid and which ids are still missing, so you can rerun
   only those.

For the three benchmark repos this cost 3 to 9 USD of Haiku each (2,836 to 7,103 symbols) and roughly doubled the
index file.

Descriptions are stored by the hash of the code. An unchanged function keeps its description across reindexing. A new
or changed function has none until the next export and ingest, and is still found by its name in the meantime.

## Evaluating on your own repo

`eval/run.mjs` runs a set of tasks in headless Claude Code sessions and scores whether each session reused the
existing helper or correctly wrote its own code. The tasks live in `.claude/code-index.cases.json` in the indexed
repo. Each case names the outcome it should have: reuse a named helper, or write own code because the helper is in
another package, is not exported, does not fit or does not exist.

```bash
node /path/to/code-index/eval/run.mjs [--only <id,id>] [--runs <n>] [--model <id>] [--off] [--out <dir>] [--score-only]
```

- A reuse case passes when the written code imports the helper.
- An own-code case passes when the session writes its own code, imports nothing from another package and names the
  similar code in its report.
- `--off` runs without the hooks for a baseline, and `--score-only` scores saved runs again.

It discards what each session wrote, so it refuses to start while the package folders have uncommitted changes. It
also uses real Claude Code sessions, so it costs tokens. The case format is easiest to learn from the scorer in
`eval/run.mjs`.

### Open source suites

`eval/suites/<name>/` holds a benchmark on a public repo that anyone can rerun: `suite.json` names the repo and a
pinned commit, `projects.toml` lists its projects, and `cases.json` has the tasks. The config a suite runs with is
`starter.toml` plus those projects, with nothing tuned for the repo.

```bash
node eval/run.mjs --suite outline [--model <id>] [--off] [--workdir <dir>]
```

The first run fetches that one commit at depth 1 into `~/.cache/code-index/suites/<name>`, indexes it and wires the
hooks there. Results go to `~/.cache/code-index/runs/<name>/<model>-<on|off>`. No dependencies are installed, so a
session cannot typecheck or run tests. `--workdir` names another checkout folder, so several runs can go in parallel.

## Limits

- **TypeScript and JavaScript only** (`.ts`, `.tsx`, `.js`, `.jsx`, `.mjs`, `.cjs`).
- **Workspace imports are listed by hand.** The tool does not read `package.json`, pnpm or tsconfig files to work
  out which package can import which.
- **"Exported" means exported from its file.** A package may expose only part of that from its entry point, so a
  pointer to another package can name code that needs a deep import or is not reachable.
- **Linked repos are not part of the answer to a text search.** The pointers after an empty `grep` come from this
  repo only.
- **Hooks are per machine.** Each developer installs the binary and runs `code-index setup` once.
- **The results above are single runs** on three repos. Linked repos have not been benchmarked.

## Development

```bash
cargo fmt --check
cargo clippy --tests -- -D warnings
cargo test
```

The tests index a small fixture repo under `target/` and run the matcher on it.

## License

[MIT](LICENSE)
