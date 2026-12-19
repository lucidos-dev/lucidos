#!/usr/bin/env bash
set -euo pipefail

LOOKUP="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/rules-for.sh"
R=$(mktemp -d)
trap 'rm -rf "$R"' EXIT
mkdir -p "$R/.agents/rules/nested" "$R/src"
git -C "$R" init -q
cd "$R"
write() { local name=$1; shift; printf '%s\n' "$@" > ".agents/rules/$name.md"; }
write always '# Always'
write broad '---' 'paths: ["**"]' '---' '# Always too'
write build '---' 'paths: ["Makefile", "src/**/*.{ts,tsx}"]' '---'
write nested/db '---' 'paths:' '  - "**/*.sql"' '---'
write widget '---' 'paths:' '  - "src/*/widget?.js" # one directory' '---'
write staged '# Staged'
write untracked '# Untracked'
git add .agents/rules/always.md .agents/rules/broad.md .agents/rules/build.md \
    .agents/rules/nested/db.md .agents/rules/widget.md .agents/rules/staged.md

expect() {
    local expected=$1 actual
    shift
    actual=$("$LOOKUP" "$@" | LC_ALL=C sort)
    if [ "$actual" != "$expected" ]; then
        printf 'FAIL: expected:\n%s\ngot:\n%s\n' "$expected" "$actual" >&2
        return 1
    fi
}
always=$'.agents/rules/always.md\n.agents/rules/broad.md\n.agents/rules/staged.md'
expect "$always"
expect "$always" 'docs/guide.md' 'src/Makefile' 'src/widget1.js' 'src/a/b/widget1.js'
expect "$always"$'\n.agents/rules/widget.md' 'src/a/widget1.js'
expect $'.agents/rules/always.md\n.agents/rules/broad.md\n.agents/rules/build.md\n.agents/rules/nested/db.md\n.agents/rules/staged.md' \
    'Makefile' './src/a.ts' 'src/deep/a.tsx' 'migration.sql' 'db/deep/migration.sql'
expect $'.agents/rules/always.md\n.agents/rules/broad.md\n.agents/rules/build.md\n.agents/rules/staged.md' 'src/a.tsx'
(cd src && expect "$always" 'src/a.js')
for invalid in '/absolute/file' '../escaping/file' 'src//file'; do
    if "$LOOKUP" "$invalid" > /dev/null 2>&1; then
        printf 'FAIL: accepted invalid path %s\n' "$invalid" >&2
        exit 1
    fi
done
write broken '---' 'paths:' '  - "src/a.js' '---'
git add .agents/rules/broken.md
if out=$("$LOOKUP" 'src/a.js' 2>&1) || [[ "$out" != *'.agents/rules/broken.md'* ]]; then
    printf 'FAIL: malformed scoped rule was not diagnosed:\n%s\n' "$out" >&2
    exit 1
fi
echo 'Rule lookup fixtures passed.'
