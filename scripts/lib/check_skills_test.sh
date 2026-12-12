#!/usr/bin/env bash
set -euo pipefail

GATE="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/check-skills.sh"
R=$(mktemp -d)
trap 'rm -rf "$R"' EXIT
SKILL="$R/.agents/skills/sample/SKILL.md"
mkdir -p "$(dirname "$SKILL")" "$R/.agents/rules" "$R/.agents/commands" "$R/.claude"
for kind in skills rules commands; do
    ln -s "../.agents/$kind" "$R/.claude/$kind"
done
write_skill() { printf '%s\n' '---' "$@" '---' '# Sample' > "$SKILL"; }
reject() {
    local needle=$1 out
    if out=$("$GATE" "$R" 2>&1) || [[ "$out" != *"$needle"* ]]; then
        printf 'FAIL: expected %s, got:\n%s\n' "$needle" "$out" >&2
        return 1
    fi
}

write_skill 'name: sample' 'description: "Use when deciding: yes or no."'
"$GATE" "$R"
write_skill 'name: sample' 'description: Use when deciding: yes or no.'
reject 'invalid YAML'
write_skill 'name: sample' 'description: >-' '  Use when deciding: yes or no.' '  Supports a folded description.'
"$GATE" "$R"
write_skill 'name: sample' 'name: sample' 'description: Sample skill.'
reject 'invalid YAML'
write_skill 'name: different' 'description: Sample skill.'
reject 'name must match'
write_skill 'name: sample' 'description: [not, a, string]'
reject 'description must be a non-empty string'
write_skill 'name: sample' "description: $(printf '%01025d' 1) chars"
reject '1024 characters'
printf '%s\n' '---' 'name: sample' 'description: Missing end fence.' > "$SKILL"
reject 'closing frontmatter fence'
write_skill 'name: sample' 'description: Sample skill.'
mv "$SKILL" "$SKILL.disabled"
reject 'SKILL.md'
mv "$SKILL.disabled" "$SKILL"

for kind in skills rules commands; do
    rm "$R/.claude/$kind"
    reject ".claude/$kind"
    mkdir "$R/.claude/$kind"
    reject ".claude/$kind"
    rmdir "$R/.claude/$kind"
    ln -s "$R/.agents/$kind" "$R/.claude/$kind"
    reject "must link to ../.agents/$kind"
    rm "$R/.claude/$kind"
    ln -s "../.agents/$kind" "$R/.claude/$kind"
done
mv "$R/.agents/commands" "$R/.agents/moved"
reject '.agents/commands'
mv "$R/.agents/moved" "$R/.agents/commands"
ln -s nowhere "$R/CLAUDE.md"
reject 'CLAUDE.md must not exist'
rm "$R/CLAUDE.md"
"$GATE" "$R"
echo 'Skill and adapter fixtures passed.'
