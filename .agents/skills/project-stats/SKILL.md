---
name: project-stats
description: Use when user asks about project size, lines of code, test coverage, codebase comparison, or "how big is the project"
---

# Project Stats

Report Lucidos project size, test coverage, and comparison to similar projects.

## Counting Rules

**Count code lines the conventional way: blank lines and comment lines are NOT code.**
This is cloc's / tokei's / scc's definition, and it is what every benchmark in the
comparison table below is quoted in. A line is code OR comment OR blank, never two at
once; a line carrying both code and a trailing comment counts as code.

`wc -l` is **not** an acceptable substitute and must not appear in a reported figure.
It counts prose as code, and it does so unevenly. Comment share runs about 21% across
the engine's Rust as a whole, but above 45% in a dozen of the most recently rewritten
files. So a raw total overstates by roughly 40%, and overstates hardest in exactly the
modules that grew last. Quoting that against ripgrep's ~50K would be comparing two
different units.

Nothing in the cloc family is installed here, so the counter is bundled with this skill:
[`sloc.awk`](sloc.awk). It reads a newline-separated file list on stdin, never argv, and
prints `code=<n> comment=<n> blank=<n> total=<n> files=<n>`. Reading stdin is what makes
the count whole: the old `… | xargs wc -l | tail -1` idiom breaks silently once the file
list exceeds `ARG_MAX`, because xargs then runs `wc` more than once and `tail -1` keeps
only the LAST batch's total. Measuring VS Code caught it in the act, reporting 973,759
lines for a tree that has 2,474,634. It undercounts without any sign that it did. With `-v per_file=1` it prints
`code comment blank total path` per file instead.

It does five things beyond splitting on a comment token, each because the naive version
was measurably wrong:

- **Skips string literals.** The `/*` inside `engine/command_guard.rs`'s `"/" | "/*"`
  match arm reads as a block-comment open otherwise, and with no `*/` later in the file
  that one misread booked 944 lines of code as comment.
- **Tracks shell heredocs.** A `#` in a heredoc body is payload the script emits, or a
  comment in an embedded language, never a comment in the `.sh` file: 122 lines here.
- **Counts the shebang as code.** Deleting a comment cannot change how a file behaves and
  deleting `#!/usr/bin/env bash` changes what runs it: 110 scripts.
- **Reads `{/* … */}` as a comment in TSX.** Those braces exist only to host the comment:
  151 comment-only lines here were reading as code.
- **Books a Python docstring as comment**, which is cloc's rule. This tree holds two
  Python files, so it earns its place on foreign repos: without it a scanner reads every
  `#` line as code, which is most of what a Python tree writes.

Fixtures for all five, and for the shapes that must NOT trigger them (`<<<` here-strings,
`1 << 20` shifts, a `<<` inside a quoted string, `<div>{/* x */}`, `} /* note */`), are in
[`sloc_test.sh`](sloc_test.sh); run it after touching the counter. Three canaries turn a
misparse into a non-zero exit plus a named file rather than a quietly wrong number:
unterminated block comment, unterminated heredoc, and more than one heredoc opened on a
line. Watch stderr. The limits that remain are deliberate and measured, and the reasoning
is in the counter's header and in `docs/code-review-priors.md`, so check there before
"fixing" one.

**Count tracked files only, and let git decide which those are.** `git ls-files` excludes
`target/`, `node_modules/`, `dist/` and `.lucidos/` because all four are gitignored. That
last one is the one worth naming: it holds every coding-agent worktree
(`.lucidos/worktrees/`) and the release worktrees beside them, each a full copy of the
tree. Counting them inflates by 3-4x.

Do not hand-write an exclusion list instead. One did exist here, and it named
`.worktrees/`, a directory this repo has never had. The real path is `.lucidos/worktrees/`
(`engine/git_ops/worktree.rs`), so the entry excluded nothing.

## Commands

Run all from repo root.

**Ask the tree for its structure. Never write it down here.** This page names no crate,
module or directory of the project. Crates are wherever a tracked `Cargo.toml` is, and the
frontend is wherever a tracked `vitest.config.*` is. A path written into this file goes
stale with the next refactor, and the report then comes back short in silence.

This skill has failed that way three times. A literal path list hid eleven crates and 19K
lines of engine code. A `crates/*/ signers/*/` glob then missed every crate under
`scripts/`. A description table named twelve engine modules after the engine had split
into sixty crates, leaving four modules under `src/`. Nothing failed, so nothing said so.

Paste this preamble first. It caches the tracked-file list once, and every later command
is a `grep` over it. So no command carries its own idea of what to exclude, and nothing
walks `node_modules`.

```bash
SLOC=.agents/skills/project-stats/sloc.awk
FILES=/tmp/sloc-files.$$
git ls-files | sort > "$FILES"
src() { grep -E "$1" "$FILES"; }
```

The `$$` is not decoration. Coding-agent sessions share the host, so a fixed
`/tmp/sloc-files.txt` lets a concurrent run overwrite this one's list mid-report. The
figures would then describe another branch's tree, with nothing to say they do. Same
hazard class as the `pgrep` warning in `AGENTS.md`.

**Use `git ls-files`, not `find` with a prune list.** A prune list is itself a
hand-maintained list of paths, which is the exact failure this page is written against.
The version that shipped first pruned `-name .worktrees` and matched nothing. A run from
the main checkout then walked into `.lucidos/worktrees/`, counting every agent worktree as
extra source. A run from inside a worktree looked clean, because there that directory is
nearly empty. Git already knows what is ignored, so ask it.

The tradeoff is explicit: an untracked new file is not counted. That is the right default
for a project-size figure, and it applies to a foreign repo too.

`src` takes a **regex**, not a glob, so one language can span several extensions. Do not
rewrite it to take a list of extensions and loop with `for e in $exts`. The Bash tool
runs zsh, which does not word-split an unquoted expansion, so that loop silently searches
for the literal `*.ts tsx` and reports zero. Both multi-extension rows read 0 when this
file first shipped that version.

Write `command find` and `command npx`, not bare `find` and `npx`. The `command` builtin
runs the real binary and skips any shell alias or function shadowing the name. A wrapper
that does not accept compound `find` predicates otherwise breaks these commands.

### Size by language

One row per language, every file counted exactly once. Two things are outside the total
by design. There is no `.html` row, because the counter has no HTML mode and would fall
back to C-style tokens on the four HTML files. Markdown is documentation, not code.

One thing is inside it, deliberately. Generated sources under `src/generated/` are
tracked code and cloc counts them, and they are about 3K lines.

```bash
for lang in 'Rust:\.rs$' 'TypeScript:\.tsx?$' 'Shell:\.sh$' 'CSS:\.css$' \
            'SQL:\.sql$' 'JavaScript:\.(js|mjs|cjs)$' 'Python:\.py$'; do
  printf '%-12s %s\n' "${lang%%:*}" "$(src "${lang#*:}" | awk -f "$SLOC")"
done
```

### Rust by crate, with tests

A crate is a directory holding a tracked `Cargo.toml`, other than the root one. That covers
crates outside the cargo workspace and outside any conventional parent directory. Each Rust
file goes to the deepest crate directory that contains it. A file under no crate goes to
the `(outside any crate)` row, which lists its files. That row is the coverage check: the
decomposition is whole by construction, and the residue is printed, never dropped.

```bash
git ls-files '*Cargo.toml' | grep -v '^Cargo.toml$' | sed 's#/Cargo.toml$##' > /tmp/sloc-crates.$$
src '\.rs$' | awk 'NR == FNR { c[++n] = $0; next }
  { o = ""; for (i = 1; i <= n; i++)
      if (index($0, c[i] "/") == 1 && length(c[i]) > length(o)) o = c[i]
    print (o == "" ? "(outside any crate)" : o) "\t" $0 }' /tmp/sloc-crates.$$ - \
  > /tmp/sloc-owner.$$

cut -f1 /tmp/sloc-owner.$$ | sort -u | while IFS= read -r c; do
  awk -F'\t' -v c="$c" '$1 == c { print $2 }' /tmp/sloc-owner.$$ > /tmp/sloc-one.$$
  t=$(xargs grep -hE '#\[(tokio::)?test\b' /dev/null < /tmp/sloc-one.$$ | wc -l | tr -d ' ')
  echo "$c $(awk -f "$SLOC" < /tmp/sloc-one.$$) tests=$t"
done
awk -F'\t' '$1 == "(outside any crate)" { print "  " $2 }' /tmp/sloc-owner.$$
```

Name every file in the residue row in the report. A residue is not a failure, but an
unexplained one is. Say what the files are, such as fixtures or a build helper.

**Never rebuild the check as a complement or a hand-written glob.** One earlier check
defined its last row as "everything not matched above", so it always printed OK. Another
mirrored a fixed glob, so a crate anywhere else reached no row. Assignment by owner makes
neither mistake possible.

### Modules inside one crate

Only when the report wants a closer look at one crate, such as the largest. The split is
the crate's top-level `src/` directories, plus a row for files directly under `src/`.

```bash
CRATE=$(cut -f1 /tmp/sloc-owner.$$ | sort | uniq -c | sort -rn | awk 'NR == 1 { print $2 }')
for d in "$CRATE"/src/*/; do
  echo "${d%/} $(src "^${d%/}/.*\.rs$" | awk -f "$SLOC")"
done
echo "$CRATE/src root $(src "^$CRATE/src/[^/]*\.rs$" | awk -f "$SLOC")"
```

That picks the crate with the most files. Set `CRATE` by hand to look at another one.

### Production versus test split

The skill asks you to compare production against production, so here is the command for
it. Rust keeps unit tests inline, so its split is the region from the first
`#[cfg(test)]` to end of file.

```bash
OUT=$(mktemp -d); mkdir -p "$OUT/prod" "$OUT/test"; n=0
src '\.rs$' > "$OUT/files.txt"

while IFS= read -r f; do n=$((n+1))
  awk -v p="$OUT/prod/$n.rs" -v t="$OUT/test/$n.rs" \
    '/^[[:space:]]*#\[cfg\(test\)\]/ && !it { it=1 } { print > (it ? t : p) }' "$f"
done < "$OUT/files.txt"

echo "Rust prod  $(command find "$OUT/prod" -name '*.rs' | awk -f "$SLOC")"
echo "Rust test  $(command find "$OUT/test" -name '*.rs' | awk -f "$SLOC")"
rm -rf "$OUT"

TESTPAT='(__tests__/|\.test\.tsx?$|\.spec\.tsx?$|/e2e/|/tests/)'
src '\.tsx?$' > /tmp/sloc-ts.$$

echo "TS prod  $(grep -vE "$TESTPAT" /tmp/sloc-ts.$$ | awk -f "$SLOC")"
echo "TS test  $(grep -E  "$TESTPAT" /tmp/sloc-ts.$$ | awk -f "$SLOC")"
echo "sh prod  $(src '\.sh$' | grep -vE '_test\.sh$' | awk -f "$SLOC")"
echo "sh test  $(src '_test\.sh$' | awk -f "$SLOC")"
```

### Test counts

`#[tokio::test]` is about 27% of the Rust tests here, so a bare `#[test]` grep drops
roughly a quarter of them. Match both attributes.

```bash
src '\.rs$' | xargs grep -hE '#\[(tokio::)?test\b' /dev/null | wc -l

src '(^|/)vitest\.config\.[mc]?[jt]s$' | while IFS= read -r cfg; do
  echo "== ${cfg%/*}"
  ( cd "${cfg%/*}" && command npx vitest --run --reporter=dot 2>&1 | tail -5 )
done

src '_test\.sh$' | xargs grep -hcE '^[[:space:]]*(test_|it_)[a-z_]*\(\)' /dev/null \
  | awk '{s+=$1} END {print s+0}'
```

The per-crate Rust counts come from the crate loop above. Three things here are
load-bearing. Keep each `cd` inside a subshell, or later commands run from the wrong
directory and `$SLOC` stops resolving. Use `--reporter=dot`, not `verbose`, which prints
every test name through the pipe. A frontend is wherever a vitest config is, and each one
gets its own row.

### Comment density

Only when asked about it.

```bash
src '\.rs$' | awk -v per_file=1 -f "$SLOC" \
  | awk '$4 > 300 { printf "%3.0f%% %6d %s\n", $2 * 100 / $4, $4, $5 }' | sort -rn | head -12
```

## Describing a crate

This page keeps no description table. One that existed here went stale as the code
moved, and it named modules long gone. When a report needs a one-line description, read it
from the source at report time, in this order:

1. The `description` field in the crate's `Cargo.toml`.
2. The `//!` doc at the top of its `src/lib.rs` or `src/main.rs`.
3. Otherwise, leave the cell blank. Do not guess from the name.

## Comparison Benchmarks

Present total **code lines**: the sum of every row the by-language loop printed, excluding
docs and markdown. Name the languages the run actually found, rather than repeating a list
from here. The set grows.

**Every figure below was measured with `sloc.awk` itself**, on 2026-08-03, at each
project's default-branch HEAD, over the scope named in the row. That provenance is the
point of the table. It previously carried remembered round numbers of unknown origin and
unknown unit (ripgrep ~50K, bat ~30K, delta ~40K, GitLens ~200K, VS Code ~600K), and
measuring them found every one wrong, in both directions: bat and delta were about
double the truth, VS Code was low by a factor of 2.3. A comparison is only worth making
when both sides were counted the same way, so re-measure rather than quoting a figure
from memory, and record the scope when you do.

| Project | Scope measured | Code lines |
|---|---|---:|
| bat | all `*.rs` | 14.8K |
| delta | all `*.rs` | 22.5K |
| ripgrep | all `*.rs` | 39.7K |
| GitLens | `src/**/*.{ts,tsx}` | 276K |
| VS Code | `src/**/*.{ts,tsx}`, excluding `*.test.ts` | 1.36M |
| VS Code | `src/**/*.{ts,tsx}`, tests included | 1.88M |

| Range | Category |
|---|---|
| 5K-30K | Typical solo/side project (bat sits here) |
| 30K-100K | Substantial open-source tool (ripgrep, delta) |
| 100K-500K | Mid-size product (GitLens) |
| 500K+ | Large product (VS Code) |

Two caveats that survive correct counting, so state them when you report:

- **Scope differs.** The Lucidos figure sums every language the run found; the VS Code and GitLens
  rows are TypeScript only, and the Rust rows are one language by definition. A
  multi-language total is structurally larger than a single-language one.
- **Tests differ.** Rust keeps unit tests inline in the source files, so every Rust row
  here (Lucidos included) counts its tests. The VS Code rows show both, which is why
  they are 520K apart.

State the unit once when reporting ("code lines, comments and blanks excluded") so the
comparison is not read as a raw file-length total.

Measuring a foreign repo needs two flags this repo never does: run the counter under
`LC_ALL=C` (a non-UTF-8 source file, such as bat's `tests/snapshots/sample.modified.rs`,
aborts awk outright otherwise), and read stderr, since fixture files that embed `/*`
inside a string trip the unterminated-block warning and make that project's comment
column unreliable.

Stderr carries a third thing there: an extension missing from `set_style`'s table falls
back to `//` plus `/* */` and warns per file. Treat that warning as a result, not noise.
For a C-family language the fallback is right, so list the extension and the warning
stops drowning the canaries. Otherwise the column is wrong until the language is added.
That is why `.py` is in the table rather than left to the fallback.

Compare production code with production code. A path split on `src/test/`, `tests/` and
`*.test.ts` gets most of it. Rust hides its unit tests inline, so the Rust side needs the
region from each `#[cfg(test)]` to end of file counted separately. Skip that and a repo
with inline tests looks larger than one keeping them in a test tree.

## Reporting Shape

Lead with code lines. Carry comment lines as their own column rather than folding them in
or dropping them: comment share is the interesting secondary signal, and showing it is
what keeps the headline number honest.

| Crate | Code | Comments | Comment share | Files |
|--------|-----:|---------:|--------------:|------:|
| `some-crate` | … | … | …% | … |

Comment share is `comment / total`, matching the comment-density command above, so blanks
are in the denominator.

Report the production and test split too. Test code is a large share of this tree, and a
single headline number reads as behavior when much of it is assertions.

## Test Density Assessment

Ratios are **code lines per test**, using the same code-only figure as everything else.
Produce a per-crate assessment table:

| Crate | Code | Tests | Ratio | Rating |
|--------|-----:|------:|-------|--------|
| `some-crate` | 16,029 | 150 | 1:107 | Good |
| `other-crate` | 9,728 | 0 | n/a | Needs tests |
| Frontend (TS/TSX) | 26,056 | 687 | 1:38 | Excellent |
| **Overall** | **70K** | **1,059** | **1:66** | **Production-grade** |

The names and numbers there show the table's shape. They are not current figures, and
they are not claims about any real crate. Always recompute.

Write `n/a` in an empty ratio cell, never a bare dash. A lone em dash reads as a hyphen in a monospace font
(`.claude/rules/em-dashes.md`), and a hyphen reads as a minus beside numbers.

### Rating scale

| Ratio | Rating |
|---|---|
| 1:1–1:50 | Excellent |
| 1:50–1:100 | Production-grade |
| 1:100–1:200 | Good |
| 1:200–1:500 | Adequate, room to improve |
| 1:500+ | Needs more coverage |
| 0 tests | Needs tests |

### Rules
- Rate **every crate and every frontend** individually, not just totals. The set comes from the loops, so a crate added tomorrow gets a row without editing this file
- Crates with **0 tests** always get "Needs tests" regardless of size
- **Exclude a crate that is itself a test suite**, such as an end-to-end suite, and say why in the report. Rating a suite against itself measures nothing
- **Judge an exclusion by the numbers, never by the name.** An earlier rule dropped a crate as a shell "not expected to have tests", and it had hundreds. Check the test count before excluding anything
- Ratios move when the counting unit does. A ratio on code lines is roughly 20-40% tighter than one on `wc -l`. So never compare a fresh ratio with one an older session computed on raw lines
- Rust code columns include inline tests, because `#[cfg(test)]` lives in the source file. Give the frontend row the same treatment so the two are comparable, then note the production-only ratio beside it
- After the table, add a **Summary** paragraph: overall assessment, which crates are strongest, which need the most attention, and whether overall density is appropriate for the project's stage
