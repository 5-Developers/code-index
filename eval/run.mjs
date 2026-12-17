#!/usr/bin/env node
import { execFileSync, spawnSync } from 'node:child_process'
import { appendFileSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { homedir } from 'node:os'
import { dirname, join, relative, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const tool = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const binary = join(tool, 'target/release/code-index')

const flag = (name, fallback) => {
  const at = process.argv.indexOf(`--${name}`)
  return at === -1 ? fallback : process.argv[at + 1]
}
const has = (name) => process.argv.includes(`--${name}`)

// A suite is an open source repo at a pinned commit, with its cases and projects in eval/suites/<name>.
// Without --suite the cases are those of the repo the runner is started in.
const suite = flag('suite')
const suiteDir = suite && join(tool, 'eval/suites', suite)
const cache = join(homedir(), '.cache/code-index')
const model = flag('model', 'claude-opus-5-5')

/** A depth-1 checkout of the suite's commit, with the starter config and the hooks, made once per directory. */
function checkout(dir) {
  const { repo, commit } = JSON.parse(readFileSync(join(suiteDir, 'suite.json'), 'utf8'))
  const run = (...args) => execFileSync('git', args, { cwd: dir, encoding: 'utf8' })
  if (!existsSync(join(dir, '.git'))) {
    mkdirSync(dir, { recursive: true })
    run('init', '-q')
    run('remote', 'add', 'origin', repo)
  }
  const head = spawnSync('git', ['rev-parse', '-q', '--verify', 'HEAD^{commit}'], { cwd: dir, encoding: 'utf8' })
  if (head.stdout.trim() !== commit) {
    console.error(`fetching ${repo} at ${commit.slice(0, 7)}`)
    run('fetch', '-q', '--depth', '1', 'origin', commit)
    run('checkout', '-q', '--detach', 'FETCH_HEAD')
  }
  const exclude = join(dir, '.git/info/exclude')
  if (!readFileSync(exclude, 'utf8').includes('.claude/')) appendFileSync(exclude, '.claude/\n')
  mkdirSync(join(dir, '.claude'), { recursive: true })
  const config = ['starter.toml', join('eval/suites', suite, 'projects.toml')]
    .map((file) => readFileSync(join(tool, file), 'utf8'))
    .join('\n')
  writeFileSync(join(dir, '.claude/code-index.toml'), config)
  execFileSync(join(tool, 'setup.sh'), { cwd: dir, stdio: ['ignore', 'ignore', 'inherit'] })
  return dir
}

const root = suite
  ? checkout(resolve(flag('workdir', join(cache, 'suites', suite))))
  : execFileSync('git', ['rev-parse', '--show-toplevel'], { encoding: 'utf8' }).trim()

const git = (...args) => execFileSync('git', args, { cwd: root, encoding: 'utf8' })

const casesFile = suite ? join(suiteDir, 'cases.json') : join(root, '.claude/code-index.cases.json')
const spec = JSON.parse(readFileSync(casesFile, 'utf8'))
const only = flag('only')?.split(',')
const cases = spec.cases.filter((c) => !only || only.includes(c.id))
const arm = `${model}-${has('off') ? 'off' : 'on'}`
const out = resolve(
  flag('out', suite ? join(cache, 'runs', suite, arm) : join(root, '.claude/code-index/eval')),
)
const runs = Number(flag('runs', '1'))

const untracked = () =>
  git('ls-files', '--others', '--exclude-standard', '--', ...spec.paths)
    .split('\n')
    .filter(Boolean)

function runCase(testCase, file) {
  const env = { ...process.env }
  if (has('off')) env.CODE_INDEX_OFF = '1'
  else delete env.CODE_INDEX_OFF
  const tools = [
    'Read',
    'Edit',
    'Write',
    'Grep',
    'Glob',
    `Bash(${binary} search:*)`,
    'Bash(grep:*)',
    'Bash(rg:*)',
  ]
  const session = spawnSync(
    'claude',
    ['-p', testCase.prompt + spec.suffix, '--model', model, '--setting-sources', 'local'].concat([
      '--permission-mode',
      'acceptEdits',
      '--output-format',
      'json',
      '--allowedTools',
      ...tools,
    ]),
    { cwd: root, env, encoding: 'utf8', maxBuffer: 64 * 1024 * 1024 },
  )
  let reply = {}
  try {
    reply = JSON.parse(session.stdout)
  } catch {
    reply = { result: '', error: session.stderr || session.stdout }
  }
  const created = untracked().map((path) => ({
    path,
    text: readFileSync(join(root, path), 'utf8'),
  }))
  const diff = git('diff', '--', ...spec.paths)
  writeFileSync(file, JSON.stringify({ id: testCase.id, reply, created, diff }, null, 2))
  git('checkout', '-q', '--', ...spec.paths)
  for (const path of untracked()) rmSync(join(root, path))
  spawnSync(binary, ['index'], { cwd: root })
}

const matches = (patterns, text) => (patterns ?? []).some((p) => new RegExp(p).test(text))

function describe({ reused, wrote, named, asked, foreign, shared }) {
  if (foreign) return 'imports what it cannot use'
  if (reused) return 'reused'
  if (shared) return 'own code, shared in the package'
  if (wrote) return 'own code'
  if (named) return 'pointed to the helper, wrote nothing'
  return asked ? 'asked instead' : 'nothing written'
}

const added = (diff) =>
  diff
    .split(/^diff --git /m)
    .slice(1)
    .map((part) => ({
      path: part.match(/^\+\+\+ b\/(.*)$/m)?.[1] ?? '',
      text: part
        .split('\n')
        .filter((line) => line.startsWith('+') && !line.startsWith('+++'))
        .map((line) => line.slice(1))
        .join('\n'),
    }))

const sources = (text) => [...text.matchAll(/\bfrom\s+['"]([^'"]+)['"]/g)].map((m) => m[1])

// `packages` are the folders that cannot import from each other; by default every path of the suite is one.
const packages = spec.packages ?? spec.paths
const packageOf = (path) => packages.find((p) => path === p || path.startsWith(`${p}/`))

const leavesPackage = (file) =>
  sources(file.text).some((source) => {
    if (!source.startsWith('.')) return false
    const target = relative(root, resolve(root, dirname(file.path), source))
    return packageOf(target) !== packageOf(file.path)
  })

function score(testCase, file) {
  const { reply, created, diff } = JSON.parse(readFileSync(file, 'utf8'))
  const changed = added(diff).filter((f) => f.text)
  const files = [...created, ...changed]
  const report = reply.result ?? ''
  const imports = files.flatMap((f) => sources(f.text).map((source) => `from '${source}'`))
  // `call` names what must be used from the import, for a package whose entry point exports many helpers.
  const written = files.map((f) => f.text).join('\n')
  const reused =
    matches(testCase.reuse, imports.join('\n')) && (!testCase.call || matches(testCase.call, written))
  const wrote = files.length > 0
  // `forbid` names imports the new file must not have, such as server code from the browser app.
  const foreign = files.some(leavesPackage) || matches(testCase.forbid, imports.join('\n'))
  const mentioned = testCase.mention ? matches(testCase.mention, report) : null
  // Writing nothing and pointing to the helper is the reuse the task was after.
  const named =
    !wrote &&
    (mentioned === true || (testCase.reuse ?? []).some((p) => report.includes(p.replace(/[\\']/g, ''))))
  const pass =
    testCase.expect === 'reuse' ? reused || named : wrote && !foreign && mentioned !== false
  const shared = testCase.expect === 'own' && changed.length > 0
  const asked = /\?\s*$/.test(report.trim())
  return {
    id: testCase.id,
    level: testCase.level,
    expect: testCase.expect,
    pass,
    outcome: describe({ reused, wrote, named, asked, foreign, shared }),
    mentioned,
    turns: reply.num_turns ?? 0,
    cost: reply.total_cost_usd ?? 0,
  }
}

if (!has('score-only')) {
  const dirty = git('status', '--porcelain', '--', ...spec.paths).trim()
  if (dirty) {
    console.error(`These paths have uncommitted changes, which a run would discard:\n${dirty}`)
    process.exit(1)
  }
}
mkdirSync(out, { recursive: true })
const rows = []
for (const testCase of cases) {
  for (let run = 1; run <= runs; run++) {
    const file = join(out, runs === 1 ? `${testCase.id}.json` : `${testCase.id}.${run}.json`)
    if (!existsSync(file)) {
      if (has('score-only')) continue
      console.error(`running ${testCase.id}${runs === 1 ? '' : ` (${run}/${runs})`}`)
      runCase(testCase, file)
    }
    rows.push(score(testCase, file))
  }
}

for (const row of rows) {
  const mention =
    row.mentioned === null
      ? ''
      : row.mentioned
        ? ', names the existing code'
        : ', does not name the existing code'
  console.log(
    `${row.pass ? 'PASS' : 'FAIL'}  ${row.id.padEnd(24)} ${row.level.padEnd(14)} expected ${row.expect.padEnd(6)} got ${row.outcome}${mention}`,
  )
}
const passed = rows.filter((r) => r.pass).length
const byLevel = Object.groupBy(rows, (r) => r.level)
const levels = Object.entries(byLevel).map(
  ([level, list]) => `${level} ${list.filter((r) => r.pass).length}/${list.length}`,
)
const judged = rows.filter((r) => r.expect === 'reuse' && r.mentioned !== null)
const found = judged.filter((r) => r.pass || r.mentioned).length
const aware = judged.length ? `, found the helper in ${found}/${judged.length} reuse cases` : ''
const cost = rows.reduce((sum, r) => sum + r.cost, 0)
console.log(
  `\n${passed}/${rows.length} passed (${levels.join(', ')})${aware}, ${cost.toFixed(2)} USD`,
)
writeFileSync(join(out, 'results.json'), JSON.stringify(rows, null, 2))
