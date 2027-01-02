#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "$SCRIPT_DIR/measure_probe.sh"

scratch="$(mktemp -d)"
trap 'rm -rf "$scratch"' EXIT
file="$scratch/mod.rs"

check_probe() {
    local before="$1" after="$2" line="$3" shifted="$4"
    printf '%s%s' "$before" "$after" > "$file"
    measure_probe "$file" 7 "${5:-}" > "$scratch/log"
    {
        printf '%s' "$before"
        printf '#[allow(dead_code)]\nfn measure_engine_build_probe_7() -> u32 {\n    7\n}\n\n'
        printf '%s' "$after"
    } > "$scratch/expected"
    diff -u "$scratch/expected" "$file"
    diff -u <(printf 'probe %s: line %s, %s code lines shifted\n' "$file" "$line" "$shifted") "$scratch/log"
}

check_probe $'#[cfg(test)]\nuse crate::fixture;\n\nasync fn production() {}\n' \
    $'#[cfg(test)]\nmod tests {\n    // fixture\n}\n' 5 3
check_probe $'fn production() {}\n' \
    $'#[allow(unused)]\n#[cfg(test)]\n#[path = "tests.rs"]\nmod tests;\n' 2 4
check_probe $'fn production() {}\n' \
    $'#[cfg(test)]\n#[cfg_attr(\n    unix,\n    path = "tests.rs"\n)]\nmod tests;\n' 2 6
check_probe $'#[allow(dead_code)] // fixture\nasync fn production() {}\n' \
    $'#[cfg(test)]\nmod tests;\n' 3 2
check_probe $'fn production() {}\n' \
    $'#[cfg(test)] // fixture\n#[cfg_attr(\n    unix,\n    path = "tests.rs"\n)] // fixture\nmod tests;\n' 2 6

check_probe $'#[cfg(test)]\npub(crate) mod stub_executable;\nfn production() {}\n' \
    $'#[cfg(test)]\nmod tests;\n' 4 2 tests

printf '#[cfg(test)]\nuse crate::fixture;\nfn production() {}\n' > "$file"
measure_probe "$file" 7 > "$scratch/log"
printf '#[cfg(test)]\nuse crate::fixture;\nfn production() {}\n\n#[allow(dead_code)]\nfn measure_engine_build_probe_7() -> u32 {\n    7\n}\n\n' > "$scratch/expected"
diff -u "$scratch/expected" "$file"
diff -u <(printf 'probe %s: line 5, 0 code lines shifted\n' "$file") "$scratch/log"

cp "$file" "$scratch/original"
if measure_probe "$file" 7 missing > "$scratch/log" 2>&1; then
    echo "expected missing test module to fail" >&2
    exit 1
fi
diff -u "$scratch/original" "$file"

row() { # <step> <seconds> <jobs> <rustc rss> <samples> [probe order]
    printf '%s\t%s\t%s\t?\t?\t%s\t%s\t%s\n' "$1" "$2" "$3" "$4" "$5" "${6-$MEASURE_PROBE_ORDER}"
}
gate_case() { # <expect pass|fail> <message pattern>
    if measure_gate "$scratch/base.tsv" "$scratch/cur.tsv" "$scratch/limits.tsv" 3 > "$scratch/log"; then
        [ "$1" = pass ] || { echo "expected the gate to fail: $2" >&2; exit 1; }
    else
        [ "$1" = fail ] || { echo "expected the gate to pass" >&2; cat "$scratch/log" >&2; exit 1; }
        grep -q "$2" "$scratch/log" || { echo "expected '$2' in:" >&2; cat "$scratch/log" >&2; exit 1; }
    fi
}
{ row cold_build 100 8 4000 3; row edit_server_build 20 8 3000 3; } > "$scratch/base.tsv"
{ row cold_build 105 8 4000 3; row edit_server_build 16 8 2900 3; } > "$scratch/cur.tsv"
printf '# step\twall\trss\ncold_build\t1.10\t1.00\nedit_server_build\t0.85\t-\n' > "$scratch/limits.tsv"
gate_case pass ""

printf 'cold_test\t1.10\t-\n' >> "$scratch/limits.tsv"
gate_case fail "missing row cold_test"

printf 'cold_build\t1.10\t1.00\n' > "$scratch/limits.tsv"
row cold_build 105 8 4000 2 > "$scratch/cur.tsv"
gate_case fail "missing sample in cold_build"
row cold_build 105 4 4000 3 > "$scratch/cur.tsv"
gate_case fail "ran with 8 and 4 jobs"
row cold_build 120 8 4000 3 > "$scratch/cur.tsv"
gate_case fail "wall 1.20x exceeds 1.10x"
row cold_build 100 8 4100 3 > "$scratch/cur.tsv"
gate_case fail "RSS 1.02x exceeds 1.00x"
row cold_build 100 8 0 3 > "$scratch/cur.tsv"
gate_case fail "missing RSS in cold_build"
row cold_build 0 8 4000 3 > "$scratch/base.tsv"
row cold_build 100 8 4000 3 > "$scratch/cur.tsv"
gate_case fail "missing wall time in cold_build"
: >"$scratch/limits.tsv"
gate_case fail "no limits"

order_case() { # <expect pass|fail> <message pattern>
    if measure_probe_order_check "$scratch/base.tsv" "$scratch/cur.tsv" > "$scratch/log"; then
        [ "$1" = pass ] || { echo "expected the order check to fail: $2" >&2; exit 1; }
    else
        [ "$1" = fail ] || { echo "expected the order check to pass" >&2; cat "$scratch/log" >&2; exit 1; }
        grep -q "$2" "$scratch/log" || { echo "expected '$2' in:" >&2; cat "$scratch/log" >&2; exit 1; }
    fi
}
{ row cold_build 100 8 4000 3; row noop_build 1 8 0 3; } > "$scratch/base.tsv"
row cold_build 105 8 4000 3 > "$scratch/cur.tsv"
order_case pass ""
row noop_build 1 8 0 3 "" >> "$scratch/base.tsv"
order_case fail "base.tsv step noop_build records probe order none"
row cold_build 100 8 4000 3 > "$scratch/base.tsv"
row cold_build 105 8 4000 3 interleaved > "$scratch/cur.tsv"
order_case fail "cur.tsv step cold_build records probe order interleaved"

echo "measure_probe tests passed"
