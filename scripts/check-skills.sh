#!/usr/bin/env bash
# Validate the canonical Agent Skills and Claude Code compatibility links.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
exec node "$SCRIPT_DIR/lib/check_skills.mjs" "${1:-$(dirname "$SCRIPT_DIR")}"
