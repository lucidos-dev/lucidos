#!/usr/bin/env bash
# Couple branch surface changes to knowhow and declared audit sources.
#
#   ./scripts/check-knowhow-coupling.sh                 # vs merge-base with main
#   ./scripts/check-knowhow-coupling.sh --base <ref>    # vs another base ref
#   ./scripts/check-knowhow-coupling.sh --base <ref> --defer <surface>...
#
# Registry format and trailer names live in docs/knowhow-surfaces.tsv.
# Reads committed inputs only. Missing or malformed inputs fail closed.
set -euo pipefail

BASE_REF="main"
HAS_BASE=0
HAS_DEFER=0
DEFERRED=()
while [ "$#" -gt 0 ]; do
    case "$1" in
        --base)
            if [ "$#" -lt 2 ] || [ -z "$2" ] || [[ "$2" == -* ]]; then
                echo 'check-knowhow-coupling: --base needs a commit ref.' >&2
                exit 1
            fi
            BASE_REF="$2"
            HAS_BASE=1
            shift 2
            ;;
        --defer)
            if [ "$#" -lt 2 ] || [ -z "$2" ] || [[ "$2" == -* ]]; then
                echo 'check-knowhow-coupling: --defer needs a surface name.' >&2
                exit 1
            fi
            DEFERRED+=("$2")
            HAS_DEFER=1
            shift 2
            ;;
        -h | --help)
            awk 'NR == 1 { next } /^#/ { sub(/^# ?/, ""); print; next } { exit }' "${BASH_SOURCE[0]}"
            exit 0
            ;;
        *)
            echo "check-knowhow-coupling: unknown argument: $1" >&2
            exit 1
            ;;
    esac
done

if [ "$HAS_DEFER" -eq 1 ] && [ "$HAS_BASE" -ne 1 ]; then
    echo 'check-knowhow-coupling: --defer requires --base.' >&2
    exit 1
fi

python3 - "$BASE_REF" "$HAS_BASE" ${DEFERRED[@]+"${DEFERRED[@]}"} <<'PY'
import fnmatch
import json
import pathlib
import re
import subprocess
import sys


def git(*args, data=None):
    return subprocess.check_output(['git', *args], input=data, stderr=subprocess.PIPE)


def paths(ref):
    return {p.decode() for p in git('ls-tree', '-r', '--name-only', '-z', ref).split(b'\0') if p}


def read(ref, path):
    return git('show', f'{ref}:{path}').decode()


def pattern(value):
    if (not value or value.startswith('/') or any(c.isspace() for c in value)
            or any(c in value for c in '\\[]{}:')
            or any(p in ('', '.', '..') for p in value.split('/'))):
        raise ValueError(f'invalid repository glob: {value!r}')
    return value


def matches(path, globs):
    return any(fnmatch.fnmatchcase(path, glob) for glob in globs)


def declarations(ref, tracked):
    registry = 'docs/knowhow-surfaces.tsv'
    if registry not in tracked:
        raise ValueError(f'{ref}: missing tracked {registry}')
    rules = {}
    for number, line in enumerate(read(ref, registry).splitlines(), 1):
        if not line or line.startswith('#'):
            continue
        row = line.split('\t')
        if len(row) != 4 or any(not c.strip() for c in row):
            raise ValueError(f'{registry}:{number}: expected four nonempty TSV fields')
        name, sources, targets, guidance = row
        if not re.fullmatch(r'[a-z][a-z0-9-]*', name) or name in rules:
            raise ValueError(f'{registry}:{number}: invalid or duplicate surface: {name}')
        sources = [pattern(p) for p in sources.split()]
        targets = targets.split()
        for target in targets:
            pattern(target)
            # A glob target names the parts of a doc split over the size cap.
            if not any(matches(p, [target]) for p in tracked):
                raise ValueError(f'{registry}:{number}: missing tracked documentation: {target}')
            if matches(target, sources):
                raise ValueError(f'{registry}:{number}: documentation and sources overlap: {target}')
        rules[name] = (sources, targets, guidance)
    if not rules:
        raise ValueError(f'{registry}: empty registry')
    # A section is a file directly under workspace-audit/. Its folder holds its
    # parts when it is split over the size cap, and they share its declaration.
    sections = sorted(p for p in tracked if p.startswith('system-knowhow/workspace-audit/')
                      and p.endswith('.md') and p.count('/') == 2)
    if not sections:
        raise ValueError('missing workspace-audit sections')
    for section in sections:
        lines = read(ref, section).splitlines()
        if not lines or lines[0] != '---' or '---' not in lines[1:]:
            raise ValueError(f'{section}: missing frontmatter')
        fields = [line[len('sources:'):].strip() for line in lines[1:lines.index('---', 1)]
                  if line.startswith('sources:')]
        if len(fields) != 1:
            raise ValueError(f'{section}: expected one sources declaration')
        sources = json.loads(fields[0])
        if (not isinstance(sources, list) or not sources
                or any(not isinstance(p, str) for p in sources) or len(set(sources)) != len(sources)):
            raise ValueError(f'{section}: sources must be a nonempty JSON array of unique repository globs')
        # Unique: one folder level, and a registry name never holds a slash.
        name = f'audit/{pathlib.PurePosixPath(section).stem}'
        parts = f'{section[:-len(".md")]}/*.md'
        rules[name] = ([pattern(p) for p in sources], [section, parts],
                       f'Review {section} and its parts against its declared sources.')
        if matches(section, sources) or any(matches(p, sources) for p in tracked if matches(p, [parts])):
            raise ValueError(f'{section}: cannot declare itself as a source')
    for name, (sources, _, _) in rules.items():
        for glob in sources:
            if not any(matches(p, [glob]) for p in tracked):
                raise ValueError(f'{name}: source glob matches no tracked path: {glob}')
    return rules


def changed(*args):
    return {p.decode() for p in git('diff', '--no-renames', '--name-only', '-z', *args).split(b'\0') if p}


def main():
    base_ref = sys.argv[1]
    has_base = sys.argv[2] == '1'
    deferred = set(sys.argv[3:])
    root = git('rev-parse', '--show-toplevel').decode().strip()
    # All following git calls use this checkout, including nested invocations.
    import os
    os.chdir(root)
    base_sha = git('rev-parse', '--verify', f'{base_ref}^{{commit}}').decode().strip()
    base = git('merge-base', base_sha, 'HEAD').decode().strip()
    before, after = paths(base), paths('HEAD')
    current = declarations('HEAD', after)
    versions = [current]
    # The first landing introduces the registry and declarations together.
    if 'docs/knowhow-surfaces.tsv' in before:
        versions.append(declarations(base, before))
    names = set().union(*(r.keys() for r in versions))
    unknown = sorted(deferred - names)
    if unknown:
        raise ValueError(f'unknown deferred surface: {", ".join(unknown)}')
    diff = changed(base, 'HEAD')
    doc_diff = diff
    if has_base:
        try:
            main_sha = git('rev-parse', '--verify', 'main^{commit}').decode().strip()
            main_base = git('merge-base', main_sha, 'HEAD').decode().strip()
        except subprocess.CalledProcessError:
            main_base = None
        if main_base:
            doc_diff = diff | changed(main_base, 'HEAD')
    commits = []
    for commit in git('rev-list', f'{base_sha}..HEAD').decode().splitlines():
        message = git('show', '-s', '--format=%B', commit)
        parsed = git('interpret-trailers', '--parse', data=message).decode().splitlines()
        exemptions = set()
        for line in parsed:
            key, _, value = line.partition(':')
            if key.lower() != 'knowhow-unchanged':
                continue
            name, colon, reason = value.strip().partition(':')
            if not colon or name not in names or not re.search(r'[A-Za-z0-9]', reason):
                raise ValueError(f'invalid Knowhow-unchanged trailer: {value.strip()}')
            exemptions.add(name)
        parents = git('rev-list', '--parents', '-n', '1', commit).decode().split()[1:]
        if len(parents) == 2:
            contribution = {p.decode() for p in git('show', '--remerge-diff', '--no-renames', '--format=',
                                                   '--name-only', '-z', commit).split(b'\0') if p}
        else:
            contribution = set.intersection(*(changed(parent, commit) for parent in parents))
        commits.append((commit, len(parents) == 2, contribution, exemptions))
    by_sha = {commit: exemptions for commit, _, _, exemptions in commits}
    # A merge commit can come from a tool that writes no trailers, and it is
    # never amended. A descendant commit in the range may vouch for it.
    for commit, merge, _, exemptions in commits:
        if merge:
            for later in git('rev-list', '--ancestry-path', f'{commit}..HEAD').decode().split():
                exemptions |= by_sha.get(later, set())
    commits = [(contribution, exemptions) for _, _, contribution, exemptions in commits]
    failures = set()
    for rules in versions:
        for name, (sources, targets, guidance) in rules.items():
            if name in deferred:
                continue
            touched = {p for p in diff if matches(p, sources)}
            if not touched or any(matches(p, targets) for p in doc_diff):
                continue
            for path in touched:
                related = [exempt for changes, exempt in commits if path in changes]
                if not related or any(name not in exemptions for exemptions in related):
                    failures.add(f'{name}: {path} needs {" or ".join(targets)} or a Knowhow-unchanged trailer'
                                 f'\n  Guidance: {guidance}')
    if failures:
        raise ValueError('\n'.join(sorted(failures)))
    print(f'knowhow-coupling: {len(diff)} changed paths checked against {len(names)} surfaces and audit sections')


try:
    main()
except (OSError, ValueError, UnicodeError, subprocess.CalledProcessError) as error:
    print(f'knowhow-coupling: {error}', file=sys.stderr)
    sys.exit(1)
PY
