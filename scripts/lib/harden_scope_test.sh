#!/bin/bash
# Tests for scripts/harden-scope.sh: how much a re-run of `/harden` must
# review, given what the last hardening already covered.
#
# Hermetic: every case builds a throwaway git repo under a temp dir. Nothing
# reads the engine, the real checkout, or the network.
#
# Covered: no SHA, an unknown SHA, a SHA off HEAD's history, nothing new, a
# clean merge, a conflicted merge with an extra edit to a clean file, two
# merges, a merge of a branch that is not the base, and branch commits after
# the hardening (alone, two, before a merge and after one). Then integrated
# children's reviewed heads (ADR 0465): a child merge under its head, a child
# that moved past it, an unknown head, the overlap of a child merge, and a
# branch with no marker of its own, merging or fast-forwarding. Then a lane
# batch on its members' certified heads (ADR 0829), its --suite-paths, an
# uncertified member, and a clean batch with nothing resolved.
#
# Run: ./scripts/lib/harden_scope_test.sh
set -u

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CLI="$SCRIPT_DIR/../harden-scope.sh"

PASS=0
FAIL=0
pass() { echo "  ok:   $*"; PASS=$((PASS + 1)); }
fail() { echo "  FAIL: $*"; FAIL=$((FAIL + 1)); }
expect_eq() { # <name> <expected> <actual>
    if [ "$2" = "$3" ]; then pass "$1"; else fail "$1: expected [$2], got [$3]"; fi
}
expect_has() { # <name> <needle> <haystack>
    case "$3" in
        *"$2"*) pass "$1" ;;
        *) fail "$1: [$2] not in [$3]" ;;
    esac
}
expect_lacks() { # <name> <needle> <haystack>
    case "$3" in
        *"$2"*) fail "$1: [$2] unexpectedly in [$3]" ;;
        *) pass "$1" ;;
    esac
}

# mktemp is checked before the cd: `cd ""` succeeds where it stands, and the
# trap would then delete that directory.
MADE="$(mktemp -d)" || exit 1
[ -n "$MADE" ] && [ -d "$MADE" ] || exit 1
TMP="$(cd "$MADE" && pwd -P)" || exit 1
trap 'rm -rf "$TMP"' EXIT
# Git never walks above TMP, so a case that lost its cd finds no repo at all.
export GIT_CEILING_DIRECTORIES="$TMP"
cd "$TMP" || exit 1

# Every write goes through g, which refuses outside TMP. A cd inside $(...)
# never reaches this shell, and that once ran a case in the real checkout.
g() {
    case "$PWD/" in
        "$TMP"/?*/) ;;
        *)
            echo "refusing git outside the test repos: $PWD" >&2
            exit 1
            ;;
    esac
    git -c user.name=t -c user.email=t@example.com -c commit.gpgsign=false "$@" >/dev/null 2>&1
}
commit_file() { # <path> <content> <message>
    printf '%s\n' "$2" > "$1" && g add "$1" && g commit -m "$3"
}

# A repo with main (a.txt, shared.txt) and a hardened branch that edits
# branch.txt and shared.txt's first line. Leaves this shell inside it, on
# the branch, and sets H to the hardened SHA. Never call it inside $(...).
new_repo() { # <name>
    mkdir -p "$TMP/$1" && cd "$TMP/$1" || exit 1
    g init -q -b main
    printf 'line1\nline2\nline3\n' > shared.txt
    commit_file a.txt a "main: init" && g add shared.txt && g commit -m "main: shared"
    g checkout -q -b feature
    commit_file branch.txt b "feature: branch file"
    printf 'feature1\nline2\nline3\n' > shared.txt && g commit -am "feature: shared"
    H=$(git rev-parse HEAD)
}

scope() { "$CLI" "$@" 2>&1; }

echo "no hardening to build on"
new_repo none
expect_eq "empty sha" "FULL no harden marker" "$(scope "")"
expect_has "unknown sha" "FULL hardened commit not found" "$(scope 0123456789abcdef0123456789abcdef01234567)"
g checkout -q main && commit_file off.txt o "main: off"
OFF=$(git rev-parse HEAD) && g checkout -q feature
expect_has "sha off HEAD's history" "FULL hardened commit is not in HEAD's history" "$(scope "$OFF")"
expect_has "HEAD is the hardened commit" "FULL no commit since the last hardening" "$(scope "$H")"

echo "a clean overlapping lane catch-up"
new_repo lane-overlap
g branch -m lane/test
g checkout -q main
commit_file shared.txt $'line1\nline2\nmain3' "main: edit shared"
commit_file a.txt changed "main: edit a"
g checkout -q lane/test
g merge --no-ff -m "Catch up with main" main
expect_eq "suite scope covers overlap only" "shared.txt" "$(scope --lane-suite-paths "$H")"
commit_file branch.txt later "lane: edit after catch-up"
if scope --lane-suite-paths "$H" >/dev/null; then
    fail "a subsequent edit must widen suites"
else
    pass "a subsequent edit widens suites"
fi

echo "a clean merge"
new_repo clean
g checkout -q main && commit_file a.txt a2 "main: edit a" && g checkout -q feature
g merge -q --no-edit main
M=$(git rev-parse HEAD)
OUT=$(scope "$H")
expect_eq "first line" "MERGE_ONLY" "$(printf '%s\n' "$OUT" | head -1)"
expect_has "names the merge" "merge $M" "$OUT"
expect_lacks "a.txt is main's alone, no overlap" "overlap a.txt" "$OUT"

echo "a conflicted merge, plus an edit to a clean file"
new_repo conflict
g checkout -q main
printf 'main1\nline2\nline3\n' > shared.txt && g commit -am "main: shared"
commit_file a.txt a2 "main: edit a"
g checkout -q feature
g merge -q --no-edit main
printf 'feature1 main1\nline2\nline3\n' > shared.txt
printf 'evil\n' > branch.txt
g add shared.txt branch.txt && g commit --no-edit
M=$(git rev-parse HEAD)
OUT=$(scope "$H")
expect_eq "first line" "MERGE_ONLY" "$(printf '%s\n' "$OUT" | head -1)"
expect_has "names the merge" "merge $M" "$OUT"
expect_has "overlap on the conflicted file" "overlap shared.txt" "$OUT"
expect_lacks "no overlap on main's file" "overlap a.txt" "$OUT"
RESOLUTION=$(git show --remerge-diff --format= "$M")
expect_has "resolution diff shows the resolved line" "+feature1 main1" "$RESOLUTION"
expect_has "resolution diff shows the clean-file edit" "+evil" "$RESOLUTION"

echo "overlap paths whose order depends on the locale"
new_repo collation
g checkout -q main
for f in a-b.txt a_b.txt B.txt; do printf 'main\n' > "$f"; done
g add a-b.txt a_b.txt B.txt && g commit -m "main: collation files"
g checkout -q feature
for f in a-b.txt a_b.txt B.txt; do printf 'feature\n' > "$f"; done
g add a-b.txt a_b.txt B.txt && g commit -m "feature: collation files"
H=$(git rev-parse HEAD)
g merge -q --no-edit main
for f in a-b.txt a_b.txt B.txt; do printf 'both\n' > "$f"; done
g add a-b.txt a_b.txt B.txt && g commit --no-edit
OUT=$(scope "$H")
expect_lacks "sort and comm agree on order" "not in sorted order" "$OUT"
for f in a-b.txt a_b.txt B.txt; do
    expect_has "overlap on $f" "overlap $f" "$OUT"
done

echo "two merges"
new_repo two
g checkout -q main && commit_file m1.txt 1 "main: one" && g checkout -q feature
g merge -q --no-edit main
M1=$(git rev-parse HEAD)
g checkout -q main && commit_file m2.txt 2 "main: two" && g checkout -q feature
g merge -q --no-edit main
M2=$(git rev-parse HEAD)
expect_eq "both merges, oldest first" "MERGE_ONLY
merge $M1
merge $M2" "$(scope "$H")"

echo "a merge of a branch that is not the base"
new_repo other
g checkout -q -b side main && commit_file s.txt s "side: work"
g checkout -q feature && g merge -q --no-edit side
expect_has "side is not the base" "FULL a merge brought in commits no hardening reviewed" "$(scope "$H")"

echo "an explicit base"
new_repo base
g checkout -q -b trunk main && commit_file t.txt t "trunk: work"
g checkout -q feature && g merge -q --no-edit trunk
expect_eq "trunk as base" "MERGE_ONLY" "$(scope "$H" trunk | head -1)"

echo "a branch commit after the hardening"
new_repo own
commit_file late.txt l "feature: late fix"
C=$(git rev-parse HEAD)
expect_eq "own commit alone" "INCREMENTAL
commit $C
other-model-base $H" "$(scope "$H")"

echo "two branch commits"
new_repo owntwo
commit_file late1.txt 1 "feature: fix one"
C1=$(git rev-parse HEAD)
commit_file late2.txt 2 "feature: fix two"
C2=$(git rev-parse HEAD)
expect_eq "both commits, oldest first" "INCREMENTAL
commit $C1
commit $C2
other-model-base $H" "$(scope "$H")"

echo "a branch commit, then a merge"
new_repo ownmerge
commit_file late.txt l "feature: late fix"
C=$(git rev-parse HEAD)
g checkout -q main && commit_file m.txt m "main: moved" && g checkout -q feature
g merge -q --no-edit main
M=$(git rev-parse HEAD)
OUT=$(scope "$H")
expect_eq "first line" "INCREMENTAL" "$(printf '%s\n' "$OUT" | head -1)"
expect_has "names the commit" "commit $C" "$OUT"
expect_has "names the merge" "merge $M" "$OUT"
expect_lacks "main's commit is not the branch's" "main: moved" "$OUT"
expect_lacks "no review base once main's code is in range" "other-model-base" "$OUT"

echo "a merge, then a fix (the merge session that finds a failing suite)"
new_repo mergeown
g checkout -q main
printf 'main1\nline2\nline3\n' > shared.txt && g commit -am "main: shared"
g checkout -q feature
g merge -q --no-edit main
printf 'feature1 main1\nline2\nline3\n' > shared.txt
g add shared.txt && g commit --no-edit
M=$(git rev-parse HEAD)
commit_file fix.txt f "feature: fix a failing suite"
C=$(git rev-parse HEAD)
OUT=$(scope "$H")
expect_eq "commit, merge, overlap, in that order" "INCREMENTAL
commit $C
merge $M
overlap shared.txt" "$OUT"

# An integrated child forked from the branch at the hardened SHA: it edits
# child.txt and shared.txt's last line. Leaves this shell on the branch and
# sets CH to the child's head. Never call it inside $(...).
child_branch() { # <child name>
    g checkout -q -b "$1" feature
    commit_file child.txt c "child: work"
    printf 'feature1\nline2\nchild3\n' > shared.txt && g commit -am "child: shared"
    CH=$(git rev-parse HEAD)
    g checkout -q feature
}

echo "a child merge under its reviewed head"
new_repo childmerge
child_branch child
g merge -q --no-ff --no-edit "$CH"
M=$(git rev-parse HEAD)
expect_eq "an exact hand-up SHA without a review certificate forces FULL" \
    "FULL a merge brought in commits no hardening reviewed" "$(HARDEN_REVIEWED_HEADS='' scope "$H")"
OUT=$(HARDEN_REVIEWED_HEADS="$CH" scope "$H")
expect_eq "reviewed, only the merge is new" "MERGE_ONLY
merge $M" "$OUT"
expect_lacks "the child's commits are not the branch's" "child: work" "$OUT"
expect_eq "heads may come one per line" "MERGE_ONLY" \
    "$(HARDEN_REVIEWED_HEADS="$(printf '%s\n%s\n' "$H" "$CH")" scope "$H" | head -1)"
expect_has "an unknown head is ignored, which only widens the review" "FULL" \
    "$(HARDEN_REVIEWED_HEADS="0123456789abcdef0123456789abcdef01234567" scope "$H")"

echo "a child that moved past its reviewed head"
new_repo childmoved
child_branch child
REVIEWED=$CH
g checkout -q child && commit_file late.txt l "child: after its hardening" && g checkout -q feature
g merge -q --no-ff --no-edit child
expect_has "the unreviewed child commit forces FULL" "FULL a merge brought in commits no hardening reviewed" \
    "$(HARDEN_REVIEWED_HEADS="$REVIEWED" scope "$H")"

echo "the overlap of a child merge"
new_repo childoverlap
child_branch child
commit_file branch.txt b2 "feature: edit branch.txt after the fork"
printf 'feature1\nparent2\nline3\n' > shared.txt && g commit -am "feature: shared"
g merge -q --no-ff --no-edit child
printf 'feature1\nparent2\nchild3\n' > shared.txt
g add shared.txt && g commit --no-edit
OUT=$(HARDEN_REVIEWED_HEADS="$CH" scope "$H")
expect_eq "first line" "INCREMENTAL" "$(printf '%s\n' "$OUT" | head -1)"
expect_has "both sides changed shared.txt" "overlap shared.txt" "$OUT"
expect_lacks "child.txt is the child's alone" "overlap child.txt" "$OUT"
expect_lacks "branch.txt is the parent's alone" "overlap branch.txt" "$OUT"

echo "a branch with no marker of its own"
new_repo nomarker
FORK=$(git merge-base main HEAD)
child_branch child
commit_file own.txt o "feature: after the child forked"
C=$(git rev-parse HEAD)
g merge -q --no-ff --no-edit child
M=$(git rev-parse HEAD)
expect_eq "no heads: FULL as before" "FULL no harden marker" "$(scope "")"
OUT=$(HARDEN_REVIEWED_HEADS="$CH" scope "")
expect_eq "its own unreviewed commit, the merge, and the fork point" "INCREMENTAL
commit $C
merge $M
fork-point $FORK" "$OUT"
expect_lacks "the child reviewed what it forked from, so that is not listed" "commit $H" "$OUT"

echo "a branch with no marker that fast-forwarded to its child"
mkdir -p "$TMP/fastforward" && cd "$TMP/fastforward" || exit 1
g init -q -b main
commit_file a.txt a "main: init"
FORK=$(git rev-parse HEAD)
g checkout -q -b parent
g checkout -q -b child
commit_file child.txt c "child: work"
CH=$(git rev-parse HEAD)
g checkout -q parent && g merge -q --ff-only child
expect_eq "nothing is the branch's own" "MERGE_ONLY
fork-point $FORK" "$(HARDEN_REVIEWED_HEADS="$CH" scope "")"

# Two children fork after P1. The second merges a side branch before review.
parent_forked_children() { # <name> <disjoint|overlap>
    mkdir -p "$TMP/$1" && cd "$TMP/$1" || exit 1
    g init -q -b main
    commit_file shared.txt $'first\nkeep1\nkeep2\nkeep3\nlast' "main: shared"
    BASE=$(git rev-parse HEAD)
    g checkout -q -b parent
    commit_file parent.txt p "parent: unreviewed before the fork"
    P1=$(git rev-parse HEAD)

    g checkout -q -b child-one "$P1"
    commit_file one.txt one "child one: work"
    if [ "$2" = overlap ]; then
        commit_file shared.txt $'one\nkeep1\nkeep2\nkeep3\nlast' "child one: shared"
    fi
    ONE=$(git rev-parse HEAD)

    g checkout -q -b child-side "$P1"
    commit_file side.txt side "child two: side work"
    g checkout -q -b child-two "$P1"
    commit_file two.txt two "child two: work"
    if [ "$2" = overlap ]; then
        commit_file shared.txt $'first\nkeep1\nkeep2\nkeep3\ntwo' "child two: shared"
    fi
    g merge -q --no-ff --no-edit child-side
    TWO=$(git rev-parse HEAD)

    g checkout -q parent && g merge -q --no-ff --no-edit child-one
    M1=$(git rev-parse HEAD)
    g merge -q --no-ff --no-edit child-two
    M2=$(git rev-parse HEAD)
    RANGES=$(printf '%s..%s\n%s..%s' "$P1" "$ONE" "$P1" "$TWO")
}

echo "two reviewed ranges forked from the same unreviewed parent commit"
parent_forked_children ranged-disjoint disjoint
expect_eq "only P1 and the parent merges need review" "INCREMENTAL
commit $P1
merge $M1
merge $M2
fork-point $BASE" "$(HARDEN_REVIEWED_HEADS="$RANGES" scope "")"
expect_eq "both merges need review after P1 was hardened" "MERGE_ONLY
merge $M1
merge $M2" "$(HARDEN_REVIEWED_HEADS="$RANGES" scope "$P1")"
expect_eq "a forked branch can use its fork as the review base" "MERGE_ONLY
merge $M1
merge $M2
fork-point $P1" "$(HARDEN_REVIEWED_HEADS="$RANGES" scope "" "$P1")"
expect_eq "an uncertified range still widens review" "FULL a merge brought in commits no hardening reviewed" \
    "$(HARDEN_REVIEWED_HEADS="$P1..$TWO" scope "$BASE")"

g checkout -q -b unmerged child-one && commit_file late.txt l "child one: unmerged follow-up"
UNMERGED=$(git rev-parse HEAD)
g checkout -q parent
expect_eq "an unmerged head cannot certify its merged ancestors" "FULL a merge brought in commits no hardening reviewed" \
    "$(HARDEN_REVIEWED_HEADS="$P1..$UNMERGED $P1..$TWO" scope "$BASE")"
expect_eq "an unrelated fork cannot certify the other child's history" "FULL a merge brought in commits no hardening reviewed" \
    "$(HARDEN_REVIEWED_HEADS="$TWO..$ONE $P1..$TWO" scope "$BASE")"

echo "parallel children that edit the same file and merge cleanly"
parent_forked_children ranged-overlap overlap
expect_eq "the shared file still needs review" "INCREMENTAL
commit $P1
merge $M1
merge $M2
overlap shared.txt
fork-point $BASE" "$(HARDEN_REVIEWED_HEADS="$RANGES" scope "")"
expect_eq "suite paths keep the parent change and the overlap" "parent.txt
shared.txt" "$(HARDEN_REVIEWED_HEADS="$RANGES" scope --suite-paths main)"

g checkout -q -b main-based main && commit_file bare.txt b "main-based child: work"
BARE=$(git rev-parse HEAD)
g checkout -q parent && g merge -q --no-ff --no-edit main-based
M3=$(git rev-parse HEAD)
expect_eq "bare and ranged entries work together" "INCREMENTAL
commit $P1
merge $M1
merge $M2
merge $M3
overlap shared.txt
fork-point $BASE" "$(HARDEN_REVIEWED_HEADS="$RANGES $BARE" scope "")"

echo "a lane batch whose members carry full markers at their snapshots"
mkdir -p "$TMP/lanebatch" && cd "$TMP/lanebatch" || exit 1
g init -q -b main
commit_file index.txt base "main: init"
FORK=$(git rev-parse HEAD)
for member in one two; do
    g checkout -q -b "member-$member" main
    commit_file "$member.txt" "$member" "$member: work"
    commit_file index.txt "$member" "$member: claims the index entry"
done
ONE=$(git rev-parse member-one)
TWO=$(git rev-parse member-two)
g checkout -q -b lane/batch main
g merge -q --no-ff --no-edit member-one
M1=$(git rev-parse HEAD)
g merge -q --no-ff --no-edit member-two
printf 'one\ntwo\n' > index.txt
g add index.txt && g commit --no-edit
M2=$(git rev-parse HEAD)
expect_eq "certified members: only the landing merges are new" "MERGE_ONLY
merge $M1
merge $M2
overlap index.txt
fork-point $FORK" "$(HARDEN_REVIEWED_HEADS="$ONE $TWO" scope "")"
expect_eq "suites read only the resolution and the overlap" "index.txt" \
    "$(HARDEN_REVIEWED_HEADS="$ONE $TWO" scope --suite-paths main)"
expect_has "an uncertified member forces FULL" "FULL a merge brought in commits no hardening reviewed" \
    "$(HARDEN_REVIEWED_HEADS="$ONE" scope "")"
if HARDEN_REVIEWED_HEADS="$ONE" scope --suite-paths main >/dev/null; then
    fail "an uncertified member must widen suites"
else
    pass "an uncertified member widens suites"
fi
commit_file fix.txt f "lane: fix a failing suite"
expect_eq "a lane fix joins the suite paths" "fix.txt
index.txt" "$(HARDEN_REVIEWED_HEADS="$ONE $TWO" scope --suite-paths main)"

echo "a clean lane batch resolves nothing, so suites widen"
mkdir -p "$TMP/lanecleanbatch" && cd "$TMP/lanecleanbatch" || exit 1
g init -q -b main
commit_file a.txt a "main: init"
g checkout -q -b member main
commit_file m.txt m "member: work"
MEMBER=$(git rev-parse HEAD)
g checkout -q -b lane/clean main
g merge -q --no-ff --no-edit member
if HARDEN_REVIEWED_HEADS="$MEMBER" scope --suite-paths main >/dev/null; then
    fail "an empty path set must widen suites"
else
    pass "an empty path set widens suites"
fi

echo "an iteration successor retains its review head"
new_repo successor
mkdir -p .lucidos
git rev-parse HEAD^ > .lucidos/harden-review-head
commit_file fix.txt fix "feature: post-review fix"
C=$(git rev-parse HEAD)
cat > "$TMP/coverage" <<'COVERAGE'
#!/bin/sh
cat "$(dirname "$0")/answer"
COVERAGE
chmod +x "$TMP/coverage"
export HS_COVERAGE_CMD="$TMP/coverage"
answer() {
    printf '{"state":"%s","head_sha":"%s","covered_head":"%s","reason":"fixture","links":[]}\n' "${2:-uncovered}" "$C" "$1" > "$TMP/answer"
}
answer "$H"
OUT=$(scope --coverage main)
expect_eq "S5 successor uses covered_head, not the stale local file" "INCREMENTAL
commit $C
other-model-base $H" "$OUT"
expect_lacks "reviewed work is excluded" "commit $H" "$OUT"
answer "$C" covered
expect_eq "exact coverage needs no new review" "COVERED $C" "$(scope --coverage main)"
printf '{"state":"covered","head_sha":"%s","covered_head":"%s","links":[{"rule":"verdict","sha":"%s","event_id":"aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"}]}\n' "$C" "$C" "$C" > "$TMP/answer"
expect_has "a verdict without its triage history needs a new panel" "FULL " "$(unset LUCIDOS_DATABASE_URL; scope --coverage main)"
(
    set -e
    mkdir -p scripts bin
    cp "$SCRIPT_DIR/../harden-gates.sh" scripts/
    export PATH="$PWD/bin:$PATH"
    cat > bin/lucidos <<'STUB'
#!/bin/sh
case "$1 $2" in
    'events query') cat events.json ;;
    'events emit') : ;;
    *) exit 1 ;;
esac
STUB
    chmod +x bin/lucidos
    rounds=.lucidos/harden-rounds
    mkdir -p "$rounds/spawns"
    echo 2026-01-01T00:00:00Z > "$rounds/since"
    cp "$TMP/answer" "$TMP/blocked"
    for decision in 'continue' 'done'; do
        if [ "$decision" = 'done' ]; then
            commit_file resolved.txt resolved 'fix: resolve the blocker'
        fi
        python3 - "$H" "$C" "$(git rev-parse HEAD)" "$decision" "$TMP/answer" "$rounds" <<'PY'
import json, sys
from pathlib import Path
base, blocked, head, decision, answer, rounds = sys.argv[1:]
spawns = Path(rounds) / 'spawns'
number = 1 if decision == 'continue' else 2
peer = f'peer-{number}'
key = dict(parent_thread_id='parent', cycle='harden', round=number, base_sha=base if number == 1 else blocked, head_sha=head)
(spawns / f'{number}.json').write_text(json.dumps(dict(**key, spawned=[dict(thread_id=peer, coding_agent='pi')])))
issue = dict(file='a', line=1, category='correctness', severity='blocking', summary='wrong', failure_scenario='fails')
verdict = dict(status='reviewed', findings=[issue] if decision == 'continue' else [])
data = dict(**key, review_thread_id=peer, family='pi', verdict=verdict)
proof = json.loads(Path(answer).read_text())
events = []
if number == 2:
    events = json.loads(Path('events.json').read_text())
    finding = json.loads((Path(rounds) / 'report.json').read_text())['unresolved'][0]
    resolution = dict(status='fixed', round=1, fixed_sha=head, reason='resolved')
    (spawns / 'resolutions.json').write_text(json.dumps({finding['id']: resolution}))
    proof.update(head_sha=head, covered_head=head)
    proof['links'].insert(0, dict(rule='verdict', sha=head, event_id='bbbbbbbb-bbbb-cccc-dddd-eeeeeeeeeeee'))
    Path(answer).write_text(json.dumps(proof))
events.append(dict(id=proof['links'][0]['event_id'], event_type='ReviewVerdictRecorded', payload=dict(data=data)))
Path('events.json').write_text(json.dumps(events))
PY
        actual=$("$SCRIPT_DIR/../review-rounds.sh" decide --spawns "$rounds/spawns" --since "$(<"$rounds/since")" --cap 3 --report "$rounds/report.json")
        [ "$actual" = "$decision" ]
        if [ "$decision" = continue ]; then
            [[ $(scope --coverage main) = FULL* ]]
        fi
    done
    fixed=$(git rev-parse HEAD)
    cp "$TMP/answer" "$TMP/fixed"
    g checkout -q -b rollback "$C"
    cp "$TMP/blocked" "$TMP/answer"
    live=$(scope --coverage main)
    ./scripts/harden-gates.sh reset-rounds
    [ ! -e "$rounds" ]
    saved=$(scope --coverage main)
    g checkout -q feature
    cp "$TMP/fixed" "$TMP/answer"
    retained=$(scope --coverage main)
    g checkout -q -B feature "$C"
    echo "rollback live: $live; saved: $saved; retained: $retained"
    [[ $live = FULL* && $saved = FULL* && $retained = "COVERED $fixed" ]]
)
result=$?
if [ "$result" = 0 ]; then pass "fresh runs reuse only completed triage"; else fail "fresh runs reuse only completed triage"; fi
answer "$C"
expect_has "contradictory state widens review" "FULL " "$(scope --coverage main)"
answer "$H" unknown
expect_has "unknown coverage widens review" "FULL " "$(scope --coverage main)"
rm "$TMP/answer"
expect_has "missing continuation widens review" "FULL " "$(scope --coverage main)"
answer 0123456789abcdef0123456789abcdef01234567
expect_has "invalid continuation widens review" "FULL " "$(scope --coverage main)"
g checkout -q main && commit_file elsewhere.txt upstream "main: advance"
g checkout -q feature && g merge -q --no-edit main
expect_has "stale answer widens review" "FULL " "$(scope --coverage main)"
C=$(git rev-parse HEAD)
answer "$H"
expect_has "merge context keeps the frozen delta base" "other-model-base $H" "$(scope --coverage main)"
answer "$(git merge-base "$H" main)"
expect_has "first discovery excludes upstream changes after catch-up" "other-model-base $(git rev-parse main)" "$(scope --coverage main)"

for prompt in "$SCRIPT_DIR"/../../.claude/review-prompts/harden-{full,delta}.md; do
    expect_lacks "reviewers need no writable object store" '--remerge-diff' "$(<"$prompt")"
    expect_has "reviewers compare each parent" 'git diff --no-ext-diff --no-textconv' "$(<"$prompt")"
done

echo
echo "harden_scope: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]
