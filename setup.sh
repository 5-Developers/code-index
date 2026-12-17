#!/bin/sh
# Builds code-index from this checkout, then indexes the repo it is run from and wires the hooks into its
# .claude/settings.local.json. With a downloaded binary, run `code-index setup` instead.
set -eu

tool=$(cd "$(dirname "$0")" && pwd)
(cd "$tool" && cargo build --release)
exec "$tool/target/release/code-index" setup
