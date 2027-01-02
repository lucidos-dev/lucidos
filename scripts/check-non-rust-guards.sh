#!/usr/bin/env bash
#
# check-non-rust-guards.sh: fast static checks for non-Rust tree invariants
# mirrored from Rust guard_tests (ADR 0854), so pure TS/CSS/e2e/docs diffs get
# pre-Apply coverage in milliseconds without compiling Rust engine-touched.
#
# Usage:
#   ./scripts/check-non-rust-guards.sh [--root <repo-root>]

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(dirname "$SCRIPT_DIR")"

if [ "${1:-}" = "--root" ]; then
    ROOT="${2:-}"
    shift 2
fi

if [ $# -ne 0 ] || [ ! -d "$ROOT" ]; then
    echo "usage: $0 [--root <repo-root>]" >&2
    exit 2
fi

python3 - "$ROOT" <<'PYTHON'
import json
import os
import re
import sys
from pathlib import Path

root = Path(sys.argv[1])
errors = []

# 1. No model price / rate literal outside model_prices.{json,rs} in non-Rust files
crates_dir = root / "crates"
per_million = re.compile(r"\d+\.\d+\s*/\s*(1e6|1_000_000(\.0)?)\b")
price_exact_keys = {"uncached_in", "cache_read", "cache_write", "cache_write_1h"}
skipped_dirs = {"target", "node_modules", "dist", "lucidos-eval"}


def collect_price_keys(value, rel, path_prefix):
    if isinstance(value, dict):
        for k, v in value.items():
            low = k.lower()
            if "price" in low or k in price_exact_keys:
                errors.append(f"rate key outside price table: {rel}: {path_prefix}.{k}")
            collect_price_keys(v, rel, f"{path_prefix}.{k}")
    elif isinstance(value, list):
        for idx, item in enumerate(value):
            collect_price_keys(item, rel, f"{path_prefix}[{idx}]")


if crates_dir.is_dir():
    for dirpath, dirnames, filenames in os.walk(crates_dir):
        dirnames[:] = [
            d for d in dirnames if d not in skipped_dirs and not d.startswith(".")
        ]
        for name in filenames:
            path = Path(dirpath) / name
            rel = path.relative_to(crates_dir).as_posix()
            if rel.endswith("llm/model_prices.json") or rel.endswith("llm/model_prices.rs"):
                continue
            if name.endswith(".json"):
                try:
                    data = json.loads(path.read_text(encoding="utf-8"))
                except Exception:
                    continue
                collect_price_keys(data, rel, "$")
            elif name.endswith(".ts") or name.endswith(".tsx"):
                try:
                    lines = path.read_text(encoding="utf-8").splitlines()
                except Exception:
                    continue
                for idx, line in enumerate(lines, 1):
                    if per_million.search(line) or ("ModelPrice {" in line and "->" not in line):
                        errors.append(f"rate literal outside price table: {rel}:{idx}: {line.strip()}")

# 2. Frontend model picker offers no retired model from migrations
migrations_dir = root / "crates/lucidos-store/migrations"
models_ts_path = root / "crates/lucidos-app/src/store/models.ts"
if migrations_dir.is_dir() and models_ts_path.is_file():
    retire_re = re.compile(r"^SELECT retire_model\('([^']+)'", re.MULTILINE)
    retired = set()
    for sql_file in sorted(migrations_dir.glob("*.sql")):
        retired.update(retire_re.findall(sql_file.read_text(encoding="utf-8")))
    models_ts = models_ts_path.read_text(encoding="utf-8")
    for old in sorted(retired):
        if f"value: '{old}'" in models_ts:
            errors.append(f"crates/lucidos-app/src/store/models.ts still offers retired model {old}")

# 3. Frontend promptFootprint.ts carries the audit prompt anchor words
footprint_ts = root / "crates/lucidos-app/src/components/settings/promptFootprint.ts"
if footprint_ts.is_file():
    prompt_line = None
    for line in footprint_ts.read_text(encoding="utf-8").splitlines():
        if line.startswith("export const PROMPT_FOOTPRINT_AUDIT_PROMPT = "):
            prompt_line = line.lower()
            break
    if prompt_line is None:
        errors.append("promptFootprint.ts dropped PROMPT_FOOTPRINT_AUDIT_PROMPT")
    else:
        for word in ("audit", "workspace", "prompt footprint"):
            if word not in prompt_line:
                errors.append(f"promptFootprint.ts audit prompt dropped {word!r}")

# 4. Frontend compose.ts carries the setup-interview seeded phrase anchor
compose_ts = root / "crates/lucidos-app/src/store/actions/compose.ts"
if compose_ts.is_file():
    anchor = "help me get the most out of lucidos"
    if anchor not in compose_ts.read_text(encoding="utf-8").lower():
        errors.append(f"compose.ts dropped setup-interview anchor {anchor!r}")

if errors:
    for err in errors:
        print(f"FAIL: {err}", file=sys.stderr)
    sys.exit(1)

print("✓ non-rust tree guards clean")
PYTHON
