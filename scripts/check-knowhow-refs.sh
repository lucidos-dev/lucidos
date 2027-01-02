#!/usr/bin/env bash
#
# check-knowhow-refs.sh: fail if system-knowhow/ points at something that is
# not there, or names an event the engine does not have.
#
#   ./scripts/check-knowhow-refs.sh
# Checks references and reverse event, CLI and SDK documentation coverage.
# Checks local MkDocs include sources and Settings breadcrumbs.
# Reads docs/generated/agent-surface.json without Cargo. Missing inputs fail.
# Domain examples declare `<!-- domain-event: Name: reason -->` in their file.
# A `system-knowhow/<file>.md` followed by `§ <section>` must name a file that
# holds the section, in every tracked file except docs/plans/, docs/adr/,
# CHANGELOG.md and applied migrations. A section is a heading, the text before
# its first colon, a `§N` or `N.` number, or a bold lead-in.
# Semantic currency still needs the review in .agents/rules/system-knowhow.md.

set -uo pipefail

while [ $# -gt 0 ]; do
    case "$1" in
        -h | --help)
            awk 'NR == 1 { next } /^#/ { sub(/^# ?/, ""); print; next } { exit }' "${BASH_SOURCE[0]}"
            exit 0
            ;;
        *)
            echo "ERROR: unknown argument: $1" >&2
            exit 1
            ;;
    esac
done

REPO_ROOT="$(git rev-parse --show-toplevel 2> /dev/null)"
if [ -z "$REPO_ROOT" ]; then
    echo "ERROR: not inside a git checkout, so the knowhow-reference check cannot run." >&2
    exit 1
fi
cd "$REPO_ROOT" || exit 1

if ! command -v python3 > /dev/null 2>&1; then
    echo "ERROR: python3 is missing, so the knowhow-reference check cannot run." >&2
    exit 1
fi

python3 - <<'PYTHON'
import bisect
import glob
import html
import json
import os
import pathlib
import re
import shlex
import subprocess
import sys
import urllib.parse

sys.excepthook = lambda kind, value, trace: sys.stderr.write("ERROR: knowhow references: %s\n" % value)

SURFACE = "docs/generated/agent-surface.json"
SETTINGS = "crates/lucidos-app/src/components/search/searchIndex.ts"
PROVIDER_PATH_SOURCE = "crates/lucidos-app/src/store/modelProviders.ts"
SYSTEM_ONE_PROVIDERS_SOURCE = "crates/lucidos-app/src/components/settings/judgmentBackend.ts"
AUDIT = "system-knowhow/workspace-audit.md"
LEARNING = "system-knowhow/workspace-learning.md"
AUDIT_SECTIONS_GLOB = "system-knowhow/workspace-audit/**/*.md"

# Prefixes that name a real tracked path. A backtick span starting with
# anything else is prose, a data/ path inside a workspace, or a shell snippet.
PREFIXES = (
    "crates/",
    "docs/",
    "scripts/",
    "packages/",
    ".agents/",
    ".claude/",
    "system-knowhow/",
)

problems = []


def fatal(message):
    sys.stderr.write("ERROR: %s, so the knowhow-reference check cannot run.\n" % message)
    sys.exit(1)


def read(path):
    if not os.path.isfile(path):
        fatal("%s is missing" % path)
    with open(path, encoding="utf-8") as handle:
        return handle.read()


def names(value, label):
    if not isinstance(value, list) or not value or any(not isinstance(v, str) or not v for v in value):
        fatal("%s is empty or malformed in %s" % (label, SURFACE))
    if len(value) != len(set(value)):
        fatal("%s has duplicate names" % label)
    return set(value)


def cli_tree(node):
    if not isinstance(node, dict) or not node.get("name") or not isinstance(node.get("hidden"), bool):
        fatal("CLI command is malformed")
    for field in ("flags", "aliases", "commands"):
        if not isinstance(node.get(field), list):
            fatal("CLI %s is missing" % field)
    if any(not isinstance(flag, str) or not flag for flag in node["flags"] + node["aliases"]):
        fatal("CLI flags or aliases are malformed")
    for child in node["commands"]:
        cli_tree(child)


def legacy_qualified(line):
    return re.search(r"\b(alias(?:es)?|legacy|retired)\b", line, re.I) is not None


def cli_reference(snippet, line):
    try:
        tokens = shlex.split(snippet.replace("\\\n", " "), comments=True)
    except ValueError:
        # Documentation placeholders can contain unmatched quotes.
        tokens = snippet.split()
    if not tokens or tokens[0] != "lucidos" or (len(tokens) > 1 and tokens[1].endswith(":")):
        return
    if tokens[1:3] == ["events", "emit"] and len(tokens) > 3:
        name = tokens[3]
        if name in legacy_events and not legacy_qualified(line):
            yield "event %s is legacy; qualify it on this line" % name
        if re.fullmatch(r"[A-Z][A-Za-z0-9]+", name) and name not in known_events and name not in domain_events:
            yield "event %s is not live, legacy or declared" % name
    node = surface["cli"]
    # A bare `--flag` may take the next token as its value. The surface does
    # not say which flags take one, so a token that names no subcommand
    # right after a bare flag counts as its value.
    after_bare_flag = False
    for token in tokens[1:]:
        if token in ("--", "|", ";", "&&", ">", "2>"):
            break
        if token.startswith(("<", "$", "[", "{", "…")):
            after_bare_flag = False
            continue
        if token.startswith("--"):
            flag = token[2:].split("=", 1)[0].rstrip(".,;:")
            if flag and flag not in node["flags"]:
                yield "CLI flag --%s is not on lucidos %s" % (flag, node["name"])
            after_bare_flag = "=" not in token
            continue
        if token.startswith("-"):
            continue
        value_of_flag, after_bare_flag = after_bare_flag, False
        children = {name: child for child in node["commands"] for name in [child["name"]] + child["aliases"]}
        if token in children:
            node = children[token]
        elif value_of_flag:
            continue
        elif children:
            yield "CLI subcommand %s does not exist below %s" % (token, node["name"])
            break


def negative_reference(line, reference):
    """A qualifier must describe this span, not another clause on its line."""
    quoted = re.search(r"`" + re.escape(reference) + r"`", line)
    if not quoted:
        return False
    before, after = line[:quoted.start()], line[quoted.end():]
    words = r"(?:no|not|nonexistent|invalid|removed|retired|deleted|refused|misspelled|gone)"
    noun = r"(?:(?:events?|tools?|commands?|types?|names?)\s+)?"
    return (re.search(r"\b" + words + r"\s+" + noun + r"$", before, re.I) is not None
            or re.search(r"\bno\s+(?:`[^`]+`,?\s*(?:or\s+)?)+$", before, re.I) is not None
            or re.match(r"\s*" + noun + r"(?:(?:is|was|are|were)\s+)?(?:not\s+(?:a|an|offered|live)|" + words + r")\b", after, re.I) is not None)


def is_placeholder(path):
    """A deliberately generic path, which resolves to nothing by design."""
    if any(char in path for char in "<>*{}|…") or "..." in path:
        return True
    # A final segment written in capitals stands in for a name: `system-knowhow/X`.
    return re.match(r"^[A-Z][A-Z_]*$", path.rsplit("/", 1)[-1]) is not None


def table_cells(line):
    stripped = line.strip()
    if not stripped.startswith("|"):
        return []
    return [cell.strip() for cell in stripped.strip("|").split("|")]


SETTINGS_START = re.compile(r"\bSettings[ \t]*→")
WS = r"(?:[ \t]|\\\n[ \t]*)"
WS_MD = r"(?:[ \t]|(?<!\n)\n[ \t]*(?!\n))"
GT = r"(?:>|&gt;|›|&rsaquo;)"


def _old_settings_separator(ws):
    seg = r"(?:[\w &;-]|(?<=\w)['’](?=\w)|\((?:[\w &;-]|(?<=\w)['’](?=\w))+\))"
    return re.compile(
        r"(?<![<:])\bSettings(?:" + ws + r"*→(?:(?!\bSettings\b)" + seg + r")+)*"
        r"(?:" + ws + r"*-" + GT + r"|" + ws + r"+" + GT + ws + r"*(?=[*_`]*\w|\$?\{|$)|"
        + GT + ws + r"*(?=[*_`]*[A-Za-z]|\$\{))",
        re.M,
    )


OLD_SETTINGS_SEPARATOR = _old_settings_separator(WS)
OLD_SETTINGS_SEPARATOR_MD = _old_settings_separator(WS_MD)
THIRD_PARTY_SETTINGS = re.compile(r"\b(?:System|iOS|macOS|Safari|ChatGPT)(?:['’]s)?\s*(?:\*\*)?$")
SETTINGS_TAIL = re.compile(
    r'''(?:(?!\n[ \t]*\n|\bSettings[ \t]*→)'''
    r'''(?:&amp;|\\'|\((?:(?!\n[ \t]*\n|\bSettings[ \t]*→)[^()"`*|.,;:<>[\]\\])+\)|[^"`*|.,;:()<>\[\]\\]))*''',
)
COMMENTS = r"(?P<comment>//[^\n]*|/\*.*?(?:\*/|\Z))"
RUST_TOKENS = re.compile(
    COMMENTS
    + r'''|(?P<char>(?:\bb)?'(?:\\(?:x[0-9a-fA-F]{2}|u\{[0-9a-fA-F_]+\}|.)|[^'\\\n])')'''
    + r'|\b(?:b|c)?r(?P<hashes>\#*)"(?P<raw>.*?)"(?P=hashes)|"(?P<string>(?:\\.|[^"\\])*)"',
    re.S,
)
TS_LITERAL_BODY = r'''(?P<string>(?:\\.|(?!(?P=quote))[^\\\n])*)(?P=quote)|`(?P<template>(?:\\.|[^`\\])*)`'''
TS_TOKENS = re.compile(COMMENTS + r'''|(?P<quote>["'])''' + TS_LITERAL_BODY, re.S)
TSX_TOKENS = re.compile(COMMENTS + r'''|(?P<quote>"|(?<!\w)')''' + TS_LITERAL_BODY, re.S)


def _skip_js_comment_or_string(source, i, n, allow_single_quote=True):
    ch = source[i]
    if ch == "/" and i + 1 < n and source[i + 1] == "/":
        j = source.find("\n", i + 2)
        return n if j == -1 else j
    if ch == "/" and i + 1 < n and source[i + 1] == "*":
        j = source.find("*/", i + 2)
        return n if j == -1 else j + 2
    if ch == '"' or (ch == "'" and allow_single_quote):
        j = i + 1
        while j < n and source[j] != "\n":
            if source[j] == "\\":
                j += 2
            elif source[j] == ch:
                return j + 1
            else:
                j += 1
        return min(j, n)
    if ch == "`":
        j = i + 1
        while j < n:
            if source[j] == "\\":
                j += 2
            elif source[j] == "`":
                return j + 1
            else:
                j += 1
        return min(j, n)
    return i


INLINE_JSX_TAGS = frozenset({
    "a", "abbr", "b", "bdi", "bdo", "button", "cite", "code", "data", "del", "dfn",
    "em", "i", "ins", "kbd", "mark", "q", "s", "samp", "small", "span",
    "strong", "sub", "sup", "time", "u", "var", "wbr",
})


def mask_tsx_jsx_text(source):
    n = len(source)
    out = list(source)

    def blank(start, end, fill=" "):
        for k in range(start, end):
            if out[k] != "\n":
                out[k] = fill

    i = 0
    while i < n:
        ch = source[i]
        allow_sq = i == 0 or not (source[i - 1].isalnum() or source[i - 1] == "_")
        end = _skip_js_comment_or_string(source, i, n, allow_single_quote=allow_sq)
        if end > i:
            blank(i, end)
            i = end
            continue
        if ch == "<" and i + 1 < n and (source[i + 1] in "/>" or source[i + 1].isalpha() or source[i + 1] == "_"):
            j = i + 1
            angle = 1
            brace = 0
            while j < n and angle > 0:
                c = source[j]
                skip = _skip_js_comment_or_string(source, j, n, allow_single_quote=True)
                if skip > j:
                    j = skip
                    continue
                if c == "{":
                    brace += 1
                elif c == "}" and brace > 0:
                    brace -= 1
                elif brace == 0:
                    if c == "<":
                        angle += 1
                    elif c == ">":
                        angle -= 1
                    elif c == ";":
                        break
                j += 1
            if angle == 0:
                name_start = i + 2 if source[i + 1] == "/" else i + 1
                name_end = name_start
                while name_end < j and (source[name_end].isalnum() or source[name_end] in "_-"):
                    name_end += 1
                tag_name = source[name_start:name_end]
                is_self_closing = j - i >= 3 and source[j - 2] == "/"
                is_inline = tag_name in INLINE_JSX_TAGS and not is_self_closing
                blank(i, j, " " if is_inline else "|")
                i = j
                continue
        i += 1
    return "".join(out)


def read_settings_chains():
    text = read(SETTINGS)
    provider_path = None
    if re.search(r"\bPROVIDERS_SETTINGS_PATH\b", text):
        match = re.search(r"\bconst PROVIDERS_SETTINGS_PATH\s*=\s*(['\"])(.*?)\1", read(PROVIDER_PATH_SOURCE))
        if not match:
            fatal("PROVIDERS_SETTINGS_PATH has no string value in %s" % PROVIDER_PATH_SOURCE)
        provider_path = match[2]
        text = text.replace("${PROVIDERS_SETTINGS_PATH}", provider_path)
    chains = []
    for entry in re.findall(r"\{[^{}]*\}", text):
        label = re.search(r"\blabel:\s*(['\"])(.*?)\1", entry)
        path = re.search(r"\bpath:\s*(?:(['\"`])(.*?)\1|(PROVIDERS_SETTINGS_PATH)\b)", entry)
        if label and path and (not path[2] or "${" not in path[2]):
            chains.append((path[2] or provider_path).split(" → ") + [label[2]])
    if provider_path and re.search(r"\bSYSTEM_ONE_PROVIDERS\b", text):
        catalog = read(SYSTEM_ONE_PROVIDERS_SOURCE)
        block = re.search(r"\bconst SYSTEM_ONE_PROVIDERS\b[^=]*=\s*(?:pageOwned<.*?>\()?\{(.*?)\n\}\)?;", catalog, re.S)
        if not block:
            fatal("SYSTEM_ONE_PROVIDERS block not found in %s" % SYSTEM_ONE_PROVIDERS_SOURCE)
        base_parts = provider_path.split(" → ")
        labels = [m[2] for m in re.finditer(r"\blabel:\s*(['\"])(.*?)\1", block[1])]
        labels.extend(m[2] for m in re.finditer(r"\bchatProviderRow\(\s*['\"][^'\"]+['\"]\s*,\s*(['\"])(.*?)\1", block[1]))
        if not labels:
            fatal("SYSTEM_ONE_PROVIDERS has no labels in %s" % SYSTEM_ONE_PROVIDERS_SOURCE)
        for label in labels:
            chains.append(base_parts + [label, "%s: in use by" % label])
    if not chains:
        fatal("Settings search index parsed to nothing")
    return chains


def resolves_settings_chain(chain):
    for candidate in settings_chains:
        length = len(chain)
        if length > len(candidate) or chain[:-1] != candidate[:length - 1]:
            continue
        label = candidate[length - 1]
        if chain[-1] == label or re.match(re.escape(label) + r"(?:\s+[a-z]|\s+/|\s+\()", chain[-1]):
            return True
    return False


def check_settings_region(path, region, start, newlines, source=False):
    for match in SETTINGS_START.finditer(region):
        prefix = region[region.rfind("\n", 0, match.start()) + 1:match.start()]
        if THIRD_PARTY_SETTINGS.search(prefix):
            continue
        tail = SETTINGS_TAIL.match(region, match.end())[0]
        if not source:
            tail = re.sub(r"\n[ \t]*//", "\n", tail)
        tail = html.unescape(tail).replace("\\'", "'")
        parts = [re.sub(r"\s+", " ", part).strip().rstrip("'") for part in tail.split("→")]
        if source and any(re.match(r"\$?\{", part) for part in parts):
            continue
        chain = ["Settings", *parts]
        if not resolves_settings_chain(chain):
            number = bisect.bisect_left(newlines, start + match.start()) + 1
            problems.append("%s:%d: Settings chain does not resolve: %s" % (path, number, " → ".join(chain)))


def source_text_regions(path, source):
    rust = path.endswith(".rs")
    jsx = path.endswith(".tsx")
    tokens = RUST_TOKENS if rust else TSX_TOKENS if jsx else TS_TOKENS
    for token in tokens.finditer(source):
        if token.group("comment") is not None or (rust and token.group("char") is not None):
            continue
        yield token[token.lastgroup], token.start(token.lastgroup)
    if jsx:
        yield mask_tsx_jsx_text(source), 0


def check_source_settings(path):
    source = read(path)
    if not SETTINGS_START.search(source):
        return
    newlines = [m.start() for m in re.finditer("\n", source)]
    rust = path.endswith(".rs")
    for region, start in source_text_regions(path, source):
        if rust:
            region = region.replace("\\\n", " \n")
        check_settings_region(path, region, start, newlines, source=True)


def check_old_settings_separator(path, number, line):
    for match in OLD_SETTINGS_SEPARATOR.finditer(line):
        if not THIRD_PARTY_SETTINGS.search(line[:match.start()]):
            problems.append("%s:%d: use Settings → with the exact UI labels" % (path, number))
            return


def check_old_settings_separators_md(path, text, newlines):
    reported = set()
    for match in OLD_SETTINGS_SEPARATOR_MD.finditer(text):
        prefix = text[text.rfind("\n", 0, match.start()) + 1:match.start()]
        if THIRD_PARTY_SETTINGS.search(prefix):
            continue
        number = bisect.bisect_left(newlines, match.start()) + 1
        if number not in reported:
            reported.add(number)
            problems.append("%s:%d: use Settings → with the exact UI labels" % (path, number))


def check_source_file_separators(path, added=None):
    file = pathlib.Path(path)
    if not file.is_file():
        return
    data = file.read_bytes()
    if b"\0" in data:
        return
    text = data.decode("utf-8", errors="replace")
    if path.endswith((".rs", ".ts", ".tsx")):
        newlines = [m.start() for m in re.finditer("\n", text)]
        reported = set()
        for region, start in source_text_regions(path, text):
            for match in OLD_SETTINGS_SEPARATOR.finditer(region):
                prefix = region[region.rfind("\n", 0, match.start()) + 1:match.start()]
                if THIRD_PARTY_SETTINGS.search(prefix):
                    continue
                first = bisect.bisect_left(newlines, start + match.start()) + 1
                last = bisect.bisect_left(newlines, start + match.end()) + 1
                if added is not None and not any(n in added for n in range(first, last + 1)):
                    continue
                if first not in reported:
                    reported.add(first)
                    problems.append("%s:%d: use Settings → with the exact UI labels" % (path, first))
    else:
        for number, line in enumerate(text.splitlines(), 1):
            if added is None or number in added:
                check_old_settings_separator(path, number, line)


def check_new_source_separators(paths):
    def resolve(*args):
        result = subprocess.run(["git", *args], capture_output=True, text=True)
        return result.stdout.strip() if result.returncode == 0 else ""

    head = resolve("rev-parse", "--verify", "HEAD")
    if not head:
        for path in paths:
            check_source_file_separators(path)
        return
    baseline = resolve("merge-base", "main", head) or head
    diff = subprocess.check_output([
        "git", "-c", "core.quotePath=false", "diff", "--no-ext-diff", "--no-textconv",
        "--no-color", "--no-prefix", "--unified=0", "--no-renames", baseline, "--", "crates/",
    ], text=True)
    added_by_path = {}
    path = None
    number = 0
    for line in diff.split("\n"):
        if line.startswith("diff --git "):
            number = 0
            path = None
        elif number == 0 and line.startswith("+++ "):
            raw = line[4:].rstrip("\t")
            path = None if raw == "/dev/null" else raw
        elif line.startswith("@@ "):
            number = int(re.search(r" \+(\d+)", line)[1])
        elif number and path and line.startswith(("+", " ")):
            if line.startswith("+"):
                added_by_path.setdefault(path, set()).add(number)
            number += 1
    for path, added in added_by_path.items():
        check_source_file_separators(path, added)


# --- inputs ----------------------------------------------------------------

knowhow_files = sorted(glob.glob("system-knowhow/**/*.md", recursive=True))
if len(knowhow_files) < 20:
    fatal("only %d system-knowhow markdown files found" % len(knowhow_files))

surface = json.loads(read(SURFACE))
if surface.get("schema_version") != 1:
    fatal("agent surface schema_version is unsupported")
cli_tree(surface.get("cli"))
if not surface["cli"]["commands"]:
    fatal("CLI tree is empty")
tools = surface.get("tools", {})
offered = names(tools.get("offered"), "offered tools")
retired = names(tools.get("retired"), "retired tools")
aliases = tools.get("aliases")
if not isinstance(aliases, dict) or not aliases or any(not k or v not in offered for k, v in aliases.items()):
    fatal("tool aliases are empty or malformed")
if offered & (retired | set(aliases)) or retired & set(aliases):
    fatal("tool classifications overlap")
sdk_exports = names(surface.get("sdk_exports"), "SDK exports")
legacy_events = names(surface.get("events", {}).get("legacy"), "legacy events")
known_events = set()
for kind in ("thread", "system", "legacy"):
    known_events |= names(surface.get("events", {}).get(kind), kind + " events")
thread_events = set(surface["events"]["thread"])
event_suffixes = {re.findall(r"[A-Z][a-z0-9]*", name)[-1] for name in known_events}
settings_chains = read_settings_chains()
read(LEARNING)

# The audit's sections carry its checks, so they share its event and severity
# rules. None found means the split went missing, which must not read as clean.
audit_sections = sorted(glob.glob(AUDIT_SECTIONS_GLOB, recursive=True))
if not audit_sections:
    fatal("no audit sections under %s" % AUDIT_SECTIONS_GLOB)

# --- arms 1 and 2: every path and knowhow id resolves ----------------------

for path in knowhow_files:
    with open(path, encoding="utf-8") as handle:
        for number, line in enumerate(handle, 1):
            for match in re.finditer(r"`([^`\s]+)`", line):
                target = match.group(1)
                if not target.startswith(PREFIXES) or is_placeholder(target):
                    continue
                # Trailing punctuation, and the `path.rs::function` form.
                target = target.split("::", 1)[0].rstrip(".,;:")
                if os.path.exists(target):
                    continue
                # A `system-knowhow/<name>` with no suffix is a knowhow id.
                if target.startswith("system-knowhow/") and os.path.exists(target + ".md"):
                    continue
                problems.append("%s:%d: `%s` does not exist" % (path, number, target))

# --- forward names and links across the whole corpus -----------------------

for path in knowhow_files:
    text = read(path)
    domain_events = {}
    for declaration in re.findall(r"<!--\s*domain-event:(.*?)-->", text):
        match = re.fullmatch(r"\s*([A-Z][A-Za-z0-9]+):\s*(\S.*?)\s*", declaration)
        if not match or match[1] in known_events:
            problems.append("%s: invalid domain-event declaration: %s" % (path, declaration))
        else:
            domain_events[match[1]] = match[2]
    fenced = False
    lines = text.splitlines()
    for number, line in enumerate(lines, 1):
        if line.strip().startswith(("```", "~~~")):
            fenced = not fenced
        spans = re.findall(r"`([^`]+)`", line)
        snippets = [span for span in spans if span.startswith("lucidos ")]
        if re.match(r"^\s*(?:\$ )?lucidos\s+", line):
            snippets.append(re.sub(r"^\s*(?:\$ )?", "", line))
        for snippet in snippets:
            reference = snippet
            cursor = number
            while snippet.rstrip().endswith("\\") and cursor < len(lines):
                snippet = snippet.rstrip()[:-1] + " " + lines[cursor].strip()
                cursor += 1
            if negative_reference(line, reference):
                continue
            for problem in cli_reference(snippet, line):
                problems.append("%s:%d: %s" % (path, number, problem))
        for span in spans:
            symbol = re.fullmatch(r"([^\s]+\.rs)::([A-Za-z_][A-Za-z0-9_:]*)(?:\(\))?", span)
            if symbol and not is_placeholder(symbol[1]):
                if not os.path.isfile(symbol[1]):
                    problems.append("%s:%d: symbol source does not exist: %s" % (path, number, symbol[1]))
                    continue
                source = read(symbol[1])
                for name in symbol[2].split("::"):
                    if not re.search(r"\b" + re.escape(name) + r"\b", source):
                        problems.append("%s:%d: symbol %s is absent from %s" % (path, number, name, symbol[1]))
            tool = re.fullmatch(r"([a-z][a-z0-9_]*)(?:\([^`]*\))?", span)
            if tool:
                reference = span
                span = tool[1]
                tool_context = re.search(r"(?:tools?\s+(?:named\s+)?`" + re.escape(span) + r"`|`" + re.escape(reference) + r"`\s+tools?\b)", line, re.I)
                if span in aliases or span in retired:
                    if not legacy_qualified(line):
                        problems.append("%s:%d: tool %s is an alias or retired; qualify it on this line" % (path, number, span))
                elif (tool_context or ("(" in reference and ("_" in span or "action=" in reference))) and span not in offered and not negative_reference(line, reference):
                    problems.append("%s:%d: tool %s is not offered" % (path, number, span))
            if re.fullmatch(r"[A-Z][a-z]+(?:[A-Z][A-Za-z0-9]+)+", span):
                event_form = (path in [AUDIT, LEARNING] + audit_sections or re.findall(r"[A-Z][a-z0-9]*", span)[-1] in event_suffixes
                              or re.search(r"\bevent(?:s| type)?\s+(?:named\s+)?`" + re.escape(span), line, re.I))
                negative = negative_reference(line, span)
                if span in legacy_events and not legacy_qualified(line):
                    problems.append("%s:%d: event %s is legacy; qualify it on this line" % (path, number, span))
                if span not in known_events and span not in domain_events and event_form and not negative and not re.search(r"(?:browser type\s+`" + re.escape(span) + r"`|`" + re.escape(span) + r"`\s+browser type)", line):
                    problems.append("%s:%d: %s is not a live event, legacy alias or declared domain example" % (path, number, span))
        for name in re.findall(r"\b(?:on_event|event_type)[\"']?\s*[:=]\s*[\"']?([A-Z][A-Za-z0-9]+)", line):
            if name in legacy_events and not legacy_qualified(line):
                problems.append("%s:%d: event %s is legacy; qualify it on this line" % (path, number, name))
            if name not in known_events and name not in domain_events:
                problems.append("%s:%d: event %s is not live, legacy or declared" % (path, number, name))
        link_line = re.sub(r"`[^`]*`", "", line)
        if fenced:
            continue
        for target in re.findall(r"!?\[[^\]]*\]\(([^\s)]+)(?:\s+[^)]*)?\)", link_line):
            target = target.strip("<>")
            if re.match(r"[A-Za-z][A-Za-z0-9+.-]*:", target) or target.startswith(("#", "//")) or is_placeholder(target):
                continue
            target = urllib.parse.unquote(target.split("#", 1)[0].split("?", 1)[0])
            if target and not (pathlib.Path(path).parent / target).exists():
                problems.append("%s:%d: relative markdown link does not resolve: %s" % (path, number, target))

    newlines = [m.start() for m in re.finditer("\n", text)]
    check_settings_region(path, text, 0, newlines)
    check_old_settings_separators_md(path, text, newlines)

crate_paths = subprocess.check_output(["git", "ls-files", "-z", "--", "crates/"], text=True).split("\0")
for path in crate_paths:
    if (path.endswith((".rs", ".ts", ".tsx")) and not path.endswith(".d.ts")
            and not re.search(r"/(?:tests|__tests__|e2e|test_support)/|(?:[_.](?:tests?|spec)|/tests?)\.[^.]+$", path)
            and os.path.isfile(path)):
        check_source_settings(path)
check_new_source_separators(filter(None, crate_paths))


# --- arm 4: the audit's severity vocabulary is closed ----------------------

legend = set()
used = {}
for path in [AUDIT] + audit_sections:
    text = read(path)
    for line in text.splitlines():
        cells = table_cells(line)
        for index, cell in enumerate(cells):
            bold = re.match(r"^\*\*([a-z]+)\*\*", cell)
            if not bold:
                continue
            if index == 0 and cell == bold.group(0) and path == AUDIT:
                legend.add(bold.group(1))
            elif index > 0:
                used.setdefault(bold.group(1), path)
    for word in re.findall(r"[Ss]everity: \*\*([a-z]+)\*\*", text):
        used.setdefault(word, path)

# A missing legend is a finding, not an inability to run: reporting it as a
# problem keeps arms 1 to 3 visible in the same pass.
if not legend:
    problems.append("%s: no severity legend table, so no severity is defined" % AUDIT)
for word in sorted(set(used) - legend):
    problems.append(
        "%s: severity `%s` is used but not in %s's legend" % (used[word], word, AUDIT)
    )

# --- arm 5: every public surface has documentation -------------------------

def markdown_lines(path):
    """Examples and comments cannot stand in for reference documentation."""
    text = re.sub(r"<!--.*?(?:-->|\Z)", "", read(path), flags=re.S)
    fence = None
    for line in text.splitlines():
        marker = re.match(r"^\s{0,3}(`{3,}|~{3,})", line)
        if marker:
            if fence is None:
                fence = marker[1]
            elif (marker[1][0] == fence[0] and len(marker[1]) >= len(fence)
                  and not line[marker.end():].strip()):
                fence = None
            continue
        if fence is None and not re.match(r"^(?: {4}|\t)", line):
            yield line


def family_lines(path):
    """A doc over the size cap is an index plus parts in its folder: read them all."""
    for member in [path] + sorted(glob.glob(path[:-3] + "/**/*.md", recursive=True)):
        yield from markdown_lines(member)


event_doc = "system-knowhow/thread-events.md"
documented_events = set()
for line in family_lines(event_doc):
    cells = table_cells(line)
    if len(cells) >= 3 and re.fullmatch(r"`[A-Z][A-Za-z0-9]+`", cells[0]):
        documented_events.add(cells[0].strip("`"))
for name in sorted(thread_events - documented_events):
    problems.append("%s: live ThreadEvent %s has no event table row" % (event_doc, name))


def command_paths(node, prefix=()):
    if node["hidden"]:
        return
    path = prefix + (node["name"],)
    if node["name"] == "help":
        yield (surface["cli"]["name"], "help")
        return
    yield path
    # Clap mirrors the command tree below every generated help command.
    # One help section explains that syntax; the targets need their own sections.
    for child in node["commands"]:
        yield from command_paths(child, path)


def cli_heading_paths(snippet, parent=()):
    """Expand shorthand alternatives, ignoring pipes inside usage arguments."""
    depth = 0
    cleaned = ""
    for char in snippet:
        if char in "[<({":
            if depth == 0:
                cleaned += " "
            depth += 1
        elif char in "]>)}":
            depth = max(0, depth - 1)
        elif depth == 0:
            cleaned += char
    for alternative in re.split(r"\s*[|/]\s*", cleaned):
        words = []
        for word in alternative.split():
            if not re.fullmatch(r"[a-z][a-z0-9-]*", word):
                break
            words.append(word)
        words = tuple(words)
        if not words:
            continue
        path = words if words[0] == surface["cli"]["name"] else parent + words
        if words[0] == surface["cli"]["name"] or not parent:
            parent = path[:-1]
        yield path


cli_doc = "system-knowhow/lucidos-cli.md"
documented_commands = set()
for line in family_lines(cli_doc):
    if re.match(r"^#{2,6}\s", line):
        parent = ()
        previous_end = 0
        for snippet in re.finditer(r"`([^`]+)`", line):
            if not re.fullmatch(r"\s*[|/]\s*", line[previous_end:snippet.start()]):
                parent = ()
            paths = list(cli_heading_paths(snippet[1], parent))
            previous_end = snippet.end()
            if paths:
                parent = paths[0][:-1]
            for path in paths:
                for length in range(1, len(path) + 1):
                    documented_commands.add(path[:length])
for path in sorted(set(command_paths(surface["cli"])) - documented_commands):
    problems.append("%s: visible CLI command %s has no section" % (cli_doc, " ".join(path)))

sdk_doc = "system-knowhow/js-sdk.md"
documented_exports = set()
for line in family_lines(sdk_doc):
    heading = re.match(r"^## lucidos\.([A-Za-z][A-Za-z0-9_]*)(?=[:\s]|$)", line)
    if heading:
        documented_exports.add(heading[1])
for name in sorted(sdk_exports - documented_exports):
    problems.append("%s: SDK lucidos.%s has no ## section" % (sdk_doc, name))


# --- arm 6: every `§` reference names a file that holds the section --------

SECTION_REF_SKIP = ("docs/plans/", "docs/adr/", "CHANGELOG.md")
SECTION_REF_IMMUTABLE = re.compile(r"(?:^|/)migrations/.*\.sql$")
SECTION_REF = re.compile(r"(?<![\w/.-])(system-knowhow/[A-Za-z0-9_./-]+?)(?:\.md)?`?\s+§\s*(?P<rest>.*?)(?=system-knowhow/|$)")
COMMENT_PREFIX = re.compile(r"^\s*(?://[/!]?|\*|#+|--|<!--|>)?\s*")


def anchor_text(text):
    text = re.sub(r"[`\"“”*]", "", text)
    return re.sub(r"\s+", " ", text).strip().lower().rstrip(".,;:)")


def file_anchors(path, cache={}):
    """What a `§` reference may cite: headings, their aliases and bold lead-ins."""
    if path in cache:
        return cache[path]
    found = set()
    fenced = False
    for line in read(path).splitlines():
        if line.startswith("```"):
            fenced = not fenced
            continue
        if fenced:
            continue
        heading = re.match(r"^#{1,6}\s+(.*?)\s*#*\s*$", line)
        if heading:
            text = heading[1]
            # A continued section is cited at the part where it starts.
            if text.endswith("(continued)"):
                continue
            found.add(anchor_text(text))
            if ": " in text:
                found.add(anchor_text(text.split(": ", 1)[0]))
            if " (" in text:
                found.add(anchor_text(text.split(" (", 1)[0]))
            number = re.match(r"^§?(\d+(?:\.\d+)?)[.:]?\s", text + " ")
            if number:
                found.add("#" + number[1])
            if text.startswith("`"):
                command = re.split(r"\s[<\[(|-]|`", text.lstrip("`"), maxsplit=1)[0].split()
                for length in range(2, len(command) + 1):
                    found.add(anchor_text(" ".join(command[:length])))
            continue
        bold = re.match(r"^\s*(?:[-*]\s+|\d+\.\s+)?\*\*(.+?)[.:]?\*\*", line)
        if bold:
            found.add(anchor_text(bold[1]))
    cache[path] = found
    return found


def sibling_holds(file, key):
    """A numbered section lives in one part, so a sibling part may own it."""
    return any(
        "#" + key in file_anchors(other)
        for other in glob.glob(os.path.dirname(file) + "/*.md")
        if other != file
    )


def section_resolves(file, citation):
    anchors = file_anchors(file)
    numbers = re.match(r"^\d+(?:\.\d+)?(?:\s*(?:,|and|-|\u2013|to)\s*\d+(?:\.\d+)?)*", citation)
    if numbers:
        for key in re.findall(r"\d+(?:\.\d+)?", numbers[0]):
            if "#" + key in anchors:
                continue
            major = key.split(".")[0]
            if key != major and "#" + major in anchors and not sibling_holds(file, key):
                continue
            return False
        return True
    quoted = re.match(r"^[\"\u201c]([^\"\u201d]+)[\"\u201d]", citation)
    text = anchor_text(quoted[1] if quoted else citation)
    if not text:
        return False
    for anchor in anchors:
        if anchor.startswith("#"):
            continue
        if text == anchor or (text.startswith(anchor) and not text[len(anchor)].isalnum()):
            return True
        # A quoted title may abbreviate the heading it names.
        if quoted and anchor.startswith(text) and (len(anchor) == len(text) or not anchor[len(text)].isalnum()):
            return True
    return False


def cited_sections(rest):
    """The first citation, then each `§` that continues a list of short titles: `, §`, `and §`, `§§`."""
    citations = []
    start = 0
    for marker in re.finditer(r"§+\s*", rest):
        before = rest[start:marker.start()]
        if before.strip():
            citations.append(before)
            # A list item is a short title. A longer span is prose, and its
            # next `§` may cite this document.
            if not re.fullmatch(r"(?:\S+\s+){0,4}\S+\s*(?:,|;|\band|\bor|-|–)\s*", before.strip() + " ") or re.search(r"\.md\b", before):
                return [c.strip() for c in citations if c.strip()]
        start = marker.end()
    citations.append(rest[start:])
    return [c.strip() for c in citations if c.strip()]


tracked = subprocess.run(["git", "ls-files", "-z"], capture_output=True, text=True, check=True).stdout.split("\0")
for path in tracked:
    if not path or path.startswith(SECTION_REF_SKIP) or SECTION_REF_IMMUTABLE.search(path) or not os.path.isfile(path):
        continue
    try:
        lines = read(path).split("\n")
    except UnicodeDecodeError:
        continue
    for number, line in enumerate(lines, 1):
        for match in SECTION_REF.finditer(line):
            file = match[1] + ".md"
            rest = match["rest"]
            if number < len(lines) and match.end() == len(line):
                rest += " " + COMMENT_PREFIX.sub("", lines[number], count=1)
            if not os.path.isfile(file):
                problems.append("%s:%d: § reference names a file that does not exist: %s" % (path, number, file))
                continue
            # `§ A, § B` and `§§1, 4` cite several sections of the one file.
            for citation in cited_sections(rest):
                if not section_resolves(file, citation):
                    problems.append("%s:%d: %s has no section `%s`" % (path, number, file, anchor_text(citation)[:50]))

# --- public docs transclusions ---------------------------------------------

include_directive = re.compile(r"\{%\s*(include(?:-markdown)?)\s+(.*?)%\}", re.DOTALL)
markdown_extensions = {".markdown", ".mdown", ".mkdn", ".mkd", ".md"}
repo_root = pathlib.Path.cwd()

def site_pages():
    # This config declares docs_dir as a top-level, single-line path.
    setting = re.search(r"^docs_dir:[ \t]*(.*)", read("mkdocs.yml"), re.MULTILINE)
    try:
        directory, = shlex.split(setting[1], comments=True) if setting else ["docs"]
    except ValueError:
        fatal("mkdocs.yml docs_dir is not a single path")
    root = pathlib.Path(directory).resolve()
    if not directory or not root.is_relative_to(repo_root):
        fatal(f"mkdocs.yml docs_dir {directory!r} is not a local directory")
    pages = sorted(
        page for page in root.relative_to(repo_root).rglob("*")
        if page.suffix in markdown_extensions and page.is_file()
    )
    if not pages:
        fatal(f"mkdocs.yml docs_dir {directory!r} has no Markdown pages")
    return pages


for page in site_pages():
    markdown = read(page)
    for directive in include_directive.finditer(markdown):
        line = markdown.count("\n", 0, directive.start()) + 1
        location = f"{page}:{line}: {directive[1]}"
        body = directive[2].strip()
        try:
            source, *arguments = shlex.split(body)
        except ValueError:
            problems.append(f"{location}: expected a local source and valid arguments")
            continue
        if body[0] not in "\"'" or not source:
            problems.append(f"{location}: expected a nonempty quoted source")
            continue
        target = (page.parent / source).resolve()
        if (pathlib.Path(source).is_absolute() or not target.is_relative_to(repo_root)
                or "://" in source or glob.has_magic(source)):
            problems.append(f"{location}: expected one repository-local source, got {source!r}")
            continue
        if not target.is_file():
            problems.append(f"{location}: source {source!r} does not exist")
            continue
        options = dict(argument.split("=", 1) for argument in arguments if "=" in argument)
        content = target.read_text(encoding=options.get("encoding", "utf-8"))
        offset = 0
        for delimiter in ("start", "end"):
            if delimiter not in options:
                continue
            marker = options[delimiter]
            index = content.find(marker, offset)
            if not marker or index < 0:
                position = " after the start marker" if offset else ""
                problems.append(f"{location}: {delimiter} marker {marker!r} missing{position} in {source!r}")
                break
            if delimiter == "end" and offset and not content[offset:index].strip():
                problems.append(f"{location}: empty range between markers in {source!r}")
            offset = index + len(marker)

# --- report ----------------------------------------------------------------

if not problems:
    print(
        "✓ %d system-knowhow files: references and site includes resolve, and public surfaces have documentation"
        % len(knowhow_files)
    )
    sys.exit(0)

sys.stderr.write("\n✗ BLOCKED: %d knowhow and docs reference problem(s).\n\n" % len(problems))
for problem in problems:
    sys.stderr.write("  %s\n" % problem)
sys.stderr.write(
    "\nsystem-knowhow/ ships to every install and the engine LLM reads it as\n"
    "fact. Fix the pointer, or the name, rather than the check. The rule is\n"
    ".agents/rules/system-knowhow.md.\n\n"
)
sys.exit(1)
PYTHON
