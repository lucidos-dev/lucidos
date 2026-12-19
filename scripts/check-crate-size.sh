#!/usr/bin/env bash
# Check compilation target sizes against soft targets and hard ceilings (ADR 0738).
set -euo pipefail
exec python3 "$(dirname "$0")/lib/crate_guardrails.py" size "$@"
