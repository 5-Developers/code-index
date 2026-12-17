#!/bin/sh
# Builds code-index, then indexes the repo it is run from and wires the hooks into its .claude/settings.local.json.
set -eu

tool=$(cd "$(dirname "$0")" && pwd)
root=$(git rev-parse --show-toplevel)
[ -f "$root/.claude/code-index.toml" ] || { echo "no .claude/code-index.toml in $root" >&2; exit 1; }
(cd "$tool" && cargo build --release)
binary="$tool/target/release/code-index"
(cd "$root" && "$binary" index)

settings="$root/.claude/settings.local.json"
node - "$settings" "$binary" <<'NODE'
const fs = require('fs')
const [file, binary] = process.argv.slice(2)
const command = `b='${binary}'; [ -x "$b" ] || exit 0; exec "$b" hook`
const wanted = {
  SessionStart: { timeout: 10 },
  SubagentStart: { timeout: 2 },
  PreToolUse: { matcher: 'Edit|Write|MultiEdit', timeout: 2 },
  PostToolUse: { matcher: 'Read|Edit|Write|MultiEdit|Grep|Bash', timeout: 2 },
}
const settings = fs.existsSync(file) ? JSON.parse(fs.readFileSync(file, 'utf8')) : {}
settings.hooks ??= {}
for (const [event, { matcher, timeout }] of Object.entries(wanted)) {
  const entries = (settings.hooks[event] ??= [])
  const others = entries.filter((e) => !e.hooks?.some((h) => h.command?.includes('code-index')))
  const entry = { hooks: [{ type: 'command', command, timeout }] }
  if (matcher) entry.matcher = matcher
  settings.hooks[event] = [...others, entry]
}
fs.writeFileSync(file, JSON.stringify(settings, null, 2) + '\n')
console.log(`hooks written to ${file}`)
NODE
