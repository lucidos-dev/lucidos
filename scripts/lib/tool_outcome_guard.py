"""Reject in-band tool failures and discarded status in production Rust."""

from pathlib import Path
import re
import sys

from crate_guardrails import _is_test_rust_path, _strip_cfg_test_blocks, tracked_sources

LEXEME = re.compile(
    r'//[^\n]*|/\*|r(?P<hashes>\#*)"(?P<raw>.*?)"(?P=hashes)'
    r'|"(?P<string>(?:\\.|[^"\\])*)"|\'(?:\\.|[^\\\'\n])\'',
    re.DOTALL,
)
BLOCK_DELIMITER = re.compile(r'/\*|\*/')
RULES = {
    'in_band': 'return a typed error instead of putting an error message in Ok',
    'legacy': 'convert the result at its source instead of inferring status from text',
    'status': 'handle tool status instead of ignoring it',
}
VIOLATION = re.compile(
    r'(?P<in_band>\bOk\s*\(\s*(?:format\s*!\s*\(\s*)?@failure@)'
    r'|(?P<legacy>\blift_legacy_string\b)|(?P<status>\bstatus\s*:\s*_\b)'
)


def mask_literals_and_comments(source):
    parts = []
    pos = 0
    while match := LEXEME.search(source, pos):
        start, end = match.span()
        parts.append(source[pos:start])
        token = match[0]
        if token == '/*':
            depth = 1
            for delimiter in BLOCK_DELIMITER.finditer(source, end):
                depth += 1 if delimiter[0] == '/*' else -1
                if depth == 0:
                    end = delimiter.end()
                    break
            else:
                end = len(source)
        if not token.startswith(('/', "'")):
            content = match['raw'] if match['raw'] is not None else match['string']
            parts.append('@failure@' if content.lstrip().startswith(('Error:', 'HTTP Error')) else '""')
        parts.append('\n' * source.count('\n', start, end) or ' ')
        pos = end
    parts.append(source[pos:])
    return ''.join(parts)


def violations(source):
    production = _strip_cfg_test_blocks(mask_literals_and_comments(source))
    for match in VIOLATION.finditer(production):
        yield production.count('\n', 0, match.start()) + 1, RULES[match.lastgroup]


def main():
    root = Path.cwd()
    crates = root / 'crates'
    found = False
    for path in sorted(tracked_sources(root)):
        if not path.is_relative_to(crates):
            continue
        relative = path.relative_to(root).as_posix()
        if _is_test_rust_path(relative):
            continue
        for line, reason in violations(path.read_text(encoding='utf-8')):
            print(f'{relative}:{line}: {reason}', file=sys.stderr)
            found = True
    return int(found)


if __name__ == '__main__':
    sys.exit(main())
