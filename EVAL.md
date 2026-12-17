# Evaluation

Two bodies of evidence: a benchmark on three open source repos that anyone can rerun, and the earlier measurements on
a private monorepo that shaped the design. Every score is one run per model and arm unless it says otherwise, so a
difference of one or two cases is noise.

## 1. Open source benchmark

2026-12-13. Three public repos, one per shape, each at a pinned commit fetched at depth 1 (`eval/suites/<name>`):

| Suite | Shape | Commit | Size | Indexed symbols |
|---|---|---|---|---|
| `outline` | single project (one `package.json`) | `59f2b00` | 285k lines of TypeScript | 5,654 |
| `directus` | monorepo with pnpm workspaces | `d104ddb` | 193k lines of TypeScript | 4,144 |
| `tooljet` | monorepo of separate packages, no workspaces | `62ca4eb` | about 470k lines, JavaScript frontend and TypeScript server | 9,779 |

Each suite runs on `starter.toml` plus its project list, with nothing tuned for the repo. For Directus the `imports`
of each project are the workspace dependencies in its `package.json`. No dependencies are installed, so a session
cannot typecheck or run tests. Code in `.vue` files is not indexed, which leaves out part of the Directus app.

### Cases

20 per suite:

- **15 reuse cases.** Short exported helpers were picked from the index. A Sonnet subagent that saw only each
  helper's code and the folder for the new file wrote the task, in product language and without the helper's name.
  In Directus, 8 of the 15 helpers live in the shared `@directus/utils` package and the new file goes in the app or
  the API, so reuse means an import across the workspace.
- **5 own-code cases**, written by hand: a helper that is not exported (one or two per suite), one that does not
  fit, one where nothing exists, and one or two where the helper sits on the wrong side of a boundary (server code
  needed in the browser app, or the other way round).

A reuse case passes when the new file imports the helper. An own-code case passes when the session writes its own
code, imports nothing it cannot use and names the similar code in its report. "Found" counts a reuse case when the
session imported the helper or named it in its report.

### Results with hooks and `search`, no generated descriptions

Reused the helper, of 15:

| Suite | Sonnet 5.5, hooks off | Sonnet 5.5, hooks on | Opus 5.5, hooks off | Opus 5.5, hooks on |
|---|---|---|---|---|
| `outline` | 6 (40%) | 11 (73%) | 8 (53%) | 13 (87%) |
| `directus` | 1 (7%) | 8 (53%) | 7 (47%) | 13 (87%) |
| `tooljet` | 0 (0%) | 7 (47%) | 1 (7%) | 9 (60%) |
| all three, of 45 | 7 (16%) | 26 (58%) | 16 (36%) | 35 (78%) |

Passed, of 20:

| Suite | Sonnet 5.5, hooks off | Sonnet 5.5, hooks on | Opus 5.5, hooks off | Opus 5.5, hooks on |
|---|---|---|---|---|
| `outline` | 7 (35%) | 13 (65%) | 10 (50%) | 16 (80%) |
| `directus` | 2 (10%) | 12 (60%) | 10 (50%) | 16 (80%) |
| `tooljet` | 1 (5%) | 10 (50%) | 3 (15%) | 13 (65%) |
| all three, of 60 | 10 (17%) | 35 (58%) | 23 (38%) | 45 (75%) |

Found the helper with hooks on, of 15: Sonnet 11 (73%), 9 (60%) and 10 (67%); Opus 14 (93%), 14 (93%) and 11 (73%).

- **Workspace imports.** Of the 8 Directus cases that need `@directus/utils`, Opus imported the helper in 7 with
  hooks on and 4 with hooks off, Sonnet in 5 and 1.
- **A well-known repo is no shortcut.** With hooks off the models reused 0 and 1 of 15 in ToolJet.
- **Search misses.** For five cases that fail on both models with hooks on, one plausible hand-written query did not
  show the helper: `withinTimeLimit` and `serializeFilename` in Outline, the unexported `castToNumber` in Directus,
  `getDateDifferenceInDays` and `memoizeFunction` in ToolJet.
- **Declines.** In three failed cases whose reports were read, Opus named the helper and gave a reason for not using
  it (for `extractFirstAndLastName` in ToolJet: it splits on single spaces). The reasons were not verified.
- **Boundaries inside a project are not known.** Outline is one package, so a server helper is labelled "this
  project" for a file in the browser app; that case fails in all four runs. In Directus the API's `package.json`
  lists the app, so an app helper is labelled importable from the API; Opus failed that case with hooks on.
- **One scoring miss.** In the Directus `safejson` case Opus imported `noproto`, the sibling of `parseJSON`, from
  `@directus/utils`, which the case does not accept.

240 sessions, about 33 USD.

### With generated descriptions

Each suite was run again with a generated description and search phrases for every function and class
(`describe export`, one headless Haiku session per chunk of 250, `describe ingest`). No symbol was left without one
and no line was invalid.

| Suite | Symbols described | Chunks | Haiku cost | Index file |
|---|---|---|---|---|
| `outline` | 3,055 | 13 | 4.25 USD | 5.3 MB |
| `directus` | 2,836 | 12 | 3.12 USD | 4.6 MB |
| `tooljet` | 7,103 | 29 | 8.40 USD for 28 of them | 10.9 MB |

Hooks on, word index only and with descriptions:

| | Sonnet 5.5, word index | Sonnet 5.5, described | Opus 5.5, word index | Opus 5.5, described |
|---|---|---|---|---|
| `outline`, reused of 15 | 11 (73%) | 15 (100%) | 13 (87%) | 14 (93%) |
| `outline`, found of 15 | 11 (73%) | 15 (100%) | 14 (93%) | 15 (100%) |
| `outline`, passed of 20 | 13 (65%) | 19 (95%) | 16 (80%) | 19 (95%) |
| `directus`, reused of 15 | 8 (53%) | 11 (73%) | 13 (87%) | 15 (100%) |
| `directus`, found of 15 | 9 (60%) | 12 (80%) | 14 (93%) | 15 (100%) |
| `directus`, passed of 20 | 12 (60%) | 15 (75%) | 16 (80%) | 20 (100%) |
| `tooljet`, reused of 15 | 7 (47%) | 10 (67%) | 9 (60%) | 13 (87%) |
| `tooljet`, found of 15 | 10 (67%) | 15 (100%) | 11 (73%) | 15 (100%) |
| `tooljet`, passed of 20 | 10 (50%) | 14 (70%) | 13 (65%) | 17 (85%) |
| all three, reused of 45 | 26 (58%) | 36 (80%) | 35 (78%) | 42 (93%) |
| all three, found of 45 | 30 (67%) | 42 (93%) | 39 (87%) | 45 (100%) |
| all three, passed of 60 | 35 (58%) | 48 (80%) | 45 (75%) | 56 (93%) |

- **Opus found the helper in all 45 reuse cases** and reused it in 42. Sonnet found 42 and reused 36.
- **What still fails is mostly a decline.** In ToolJet every failed reuse case names the helper in its report. In
  Directus Sonnet did not find three helpers (`addQueryToPath`, `stall`, `extractFunctionName`).
- **Own-code cases improved too**: with descriptions the sessions more often name the similar code they chose not
  to use. Outline's server-only case, which failed in all four earlier runs, passes for both models.
- **Pointing to the helper without writing a file counts as reuse.** In two Directus cases Opus wrote nothing and
  answered that the function already exists, quoting it. The scorer first marked these as failed; it now accepts a
  report that names the helper when nothing was written. Scoring every saved run again changed no other number.
- **`getDateDifferenceInDays` and `memoizeFunction`** in ToolJet, which a hand-written query did not show before,
  now rank first for it.
- The chunks must be written outside `.claude/`. A headless session is refused a write there, which cost the first
  attempt.

120 more sessions, about 17 USD, plus about 16 USD of Haiku for the descriptions.

## 2. Earlier findings on a private monorepo

2026-12-11 to 2026-12-13, on a private TypeScript monorepo of 12 packages that share no code (about 300k lines,
10,358 indexed symbols), with a config tuned for it over that time. The repo's own names are left out here.

### Replay of past sessions

`code-index replay` over 271 past transcripts (2,409 user prompts, 570 edits and writes of source files):

| Trigger | Would-be pointers reviewed | Useful | Harmless | Noise |
|---|---|---|---|---|
| `Edit` / `Write` | 64 | 43 (67%) | 18 (28%) | 3 (5%) |
| User prompt (random sample) | 25 | 3 (12%) | 7 (28%) | 15 (60%) |

- Pointers on a write fired on 11% of edits and writes; match time was 0.64 ms at the median and 2.58 ms at p95.
- The sessions had opened the pointed-to file by themselves for 8 of 98 pointers.
- Labels are by one reviewer (Claude), from names and signatures.
- **Prompt hook: not wired.** Most prompts are conversation, pasted output or agent reports, and a domain word in
  them says little about what will be written. The binary still handles `UserPromptSubmit`.
- The first run produced 697 would-be pointers, nearly all noise. The rules that brought it to 142 are the ones in
  the README: two concept groups for a name, plain English words counting in identifiers only, a platform
  fingerprint counting only for a short symbol, and known code keeping its place among the three pointers.
- Domain fingerprints never fired after tuning. They cost under a millisecond and stay in.

### Live trial

Seven tasks asking for code the repo already had, each in a fresh headless session:

| Run | Sonnet: got a pointer | Sonnet: reused | Sonnet: named the existing code | Opus: reused | Opus: named the existing code |
|---|---|---|---|---|---|
| Hook off | 0 | 0 | 0 | 2 | 4 |
| Hook on | 7 | 2 | 7 | 3 | 7 |
| Hook on, write held back once | 7 | 3 | 7 | 3 | 7 |

- **The pointer arrives with the result of the write.** `additionalContext` on `PreToolUse` is added beside the tool
  result, so the first version is written without it.
- **Holding the write back** (`CODE_INDEX_BEFORE=1`) did not clearly help and costs a turn, so it stays an experiment.
- **Hook time:** median 4.6 ms, p95 19 ms.

### Thinking blocks

Matching the thinking block before a tool call was tested offline on 526 blocks: 34 matched and two or three were
useful. Not built.

### Searches and the `search` command

- Of 16,154 past searches nearly all were navigation in code the session already knew. The search hook therefore
  answers only empty searches, synonym lists and searches for a platform API: 15 of those 16,154.
- A `search` command announced at session start was used unasked by every trial session before writing, and four of
  seven then reused existing code.
- Indexing all of `src/` instead of only utility folders took the index from 6,130 to 10,358 symbols.

### Cases with expected outcomes

21 cases, passed with hooks off and on: Opus 13 and 20, Sonnet 5 and 19, Haiku 9 and 18.

### Embeddings: dropped

A second signal for `search` from embedding similarity, tried with two models on the 66 `search` queries the eval
sessions had run for reuse cases:

| Helper in the top 3 | Word index | qwen3-embedding 0.6b | jina-code 0.5b |
|---|---|---|---|
| of 66 | 48 | 46 | 50 |

On the 21 cases neither model changed the score by more than one or two. They add 40 to 75 ms per function at
indexing, a model server at query time and, for one of them, a non-commercial licence. The code was removed.

### Generated descriptions

Every function and class got a generated line on what it does and three to five search phrases (`describe export`,
one Haiku subagent per chunk of 250, `describe ingest`): 7,496 symbols in 32 runs, 5.6 million tokens, none missing.
The index file grew from 6.2 to 10.9 MB and `search` stayed at 5 ms.

- On the 66 real queries the helper was shown for 65 with descriptions and 56 without, and in the top 3 for 51 and 48.
- On 40 model-written queries that use no word of the target's name, parameters or file, the target was shown for 33
  with descriptions and 5 without.
- The 21 cases were saturated and did not move.

30 harder reuse cases, whose wording shares no word with the helper's name (15 written with the descriptions known,
15 by a subagent that saw only the helper's code; the two halves agree):

| | Hooks off | Word index | With descriptions |
|---|---|---|---|
| Opus 5.5, reused | 9 | 21 | 24 |
| Opus 5.5, found | 15 | 28 | 30 |
| Sonnet 5.5, reused | 4 | 15 | 25 |
| Sonnet 5.5, found | 6 | 22 | 30 |
| Haiku 5.5, reused | 5 | 16 | 14 |
| Haiku 5.5, found | 14 | 24 | 27 |

- Sonnet gains most. Opus already searches persistently. Haiku is shown the helper and writes its own.
- Some declines were the helper's fault: Opus and Sonnet refused four helpers and named a bug in each. In one
  session Opus rewrote a shared helper to fix such a bug and then used it.

## Measuring from here

`code-index report` reads `.claude/code-index/log.jsonl` and says for each pointer whether the session went on to open
the file or write the symbol into code without declaring it again.
