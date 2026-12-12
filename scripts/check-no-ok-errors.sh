#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
python3 -B scripts/lib/tool_outcome_guard_test.py
exec python3 -B scripts/lib/tool_outcome_guard.py
