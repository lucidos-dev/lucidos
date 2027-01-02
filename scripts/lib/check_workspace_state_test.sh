#!/usr/bin/env bash
# Fixture tests for scripts/check-workspace-state.sh.
# shellcheck disable=SC2016 # the fixtures are TypeScript, where ${API} is a template
set -euo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
GATE="$REPO/scripts/check-workspace-state.sh"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
failures=0

fixture() {
    rm -rf "$WORK/tree"
    mkdir -p "$WORK/tree/crates/lucidos-app/src/store" "$WORK/tree/scripts/workspace-state"
    git -C "$WORK/tree" init -q
    echo '{}' >"$WORK/tree/package.json"
    ln -s "$REPO/node_modules" "$WORK/tree/node_modules"
    printf '%s\n' "$1" >"$WORK/tree/crates/lucidos-app/src/store/a.ts"
}

expect() { # <description> <wanted exit> <wanted text, may be empty>
    local status=0 output
    output="$("$GATE" "$WORK/tree" 2>&1)" || status=$?
    if [ "$status" -ne "$2" ] || { [ -n "$3" ] && ! grep -qF -- "$3" <<<"$output"; }; then
        echo "FAIL: $1 (exit $status)"
        printf '%s\n' "$output"
        failures=$((failures + 1))
    fi
}

refuses() {
    fixture "$1"
    expect "refuses: $1" 1 "$2"
}

accepts() {
    fixture "$1"
    expect "accepts: $1" 0 ''
}

refuses "export const s = signal(0);" 'use workspaceSignal or pageSignal'
refuses "let n = 0;" 'is a module variable, n'
refuses "export let n = 0;" 'is a module variable, n'
refuses "const m = new Map();" 'keeps state in m'
refuses "const seen = new WeakSet();" 'keeps state in seen'
refuses "const known = { a: 1 }; export const f = () => { known.a = 2; };" 'keeps state in known'
refuses "const list = [1]; export const f = () => list.push(2);" 'keeps state in list'
refuses "export const tags = new Set(['a']);" 'keeps state in tags'
refuses "effect(() => {});" 'use workspaceEffect or pageEffect'
refuses 'const url = `${API}/x`;' 'reads API once at load'
refuses "const store = createStore();" 'calls createStore at load'
refuses "const saved = localStorage.getItem('a');" 'calls localStorage.getItem at load'
refuses "const store = make(); function make() { let n = 0; return () => n++; }" 'calls make at load'
refuses "export const f = () => setTimeout(f, 1);" 'use runTimeout or pageTimeout'
refuses "export const f = () => window.setInterval(f, 1);" 'use runInterval or pageInterval'
refuses "export const f = () => fetch('/x');" 'runFetch or pageFetch'
refuses "export const f = () => navigator.locks?.request('a', f);" 'use runLock or pageLock'
refuses "export const f = () => indexedDB.open('a');" 'use openDeviceDatabase'
refuses "export const f = async () => (await import('./b')).b;" 'use lazyModule, inRun or pageWait'
refuses "export const f = (file: File) => file.arrayBuffer();" 'wrap it in inRun or pageWait'
refuses "export const f = () => new EventSource('/x');" 'wrap it in closeWithRun or pageOwned'

accepts "export const s = workspaceSignal(() => new Map()); export const p = pageSignal(0);"
accepts "export let n = 0; workspaceReset(() => { n = 0; });"
accepts "const c = workspaceState(() => 0); workspaceEffect(() => {}); pageSetup(() => install());"
accepts "const m = workspaceMap(); const w = pageOwned(new WeakMap());"
accepts "const TABLE = { a: 1 }; const NAMES = new Set(['a']); export const R: ReadonlySet<string> = new Set(['a']);"
accepts "const LABELS = names(['a']); function names(all: string[]) { return all.map((n) => n.trim()); }"
accepts 'const url = () => `${API}/x`; const home = `${HOME_BASE_PATH}/x`;'
accepts "export const f = () => { runTimeout(f, 1); clearTimeout(1); }; const double = computed(() => 2);"
accepts "const View = lazyComponent(() => import('./b').then((m) => m.B)); const lib = lazyModule(() => import('./c'));"
accepts "export const f = async (file: File) => { await inRun(file.text()); await inRun(import('./b')); };"
accepts "export const f = () => closeWithRun(new EventSource('/x'));"

fixture "let n = 0;"
echo 'crates/lucidos-app/src/store/a.ts' >"$WORK/tree/scripts/workspace-state/store.txt"
expect 'a listed file may wait' 0 '1 files still to sort'
fixture "export const n = 0;"
echo 'crates/lucidos-app/src/store/a.ts' >"$WORK/tree/scripts/workspace-state/store.txt"
expect 'a sorted file leaves the list' 1 'is sorted or gone'

[ "$failures" -eq 0 ] || exit 1
echo '✓ check-workspace-state fixtures'
