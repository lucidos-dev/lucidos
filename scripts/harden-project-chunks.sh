#!/usr/bin/env bash
# Split the live tree into chunks for /harden-project, and record what was read.
# Usage: ./scripts/harden-project-chunks.sh status|plan|record|cap --help
set -euo pipefail
exec python3 "$(dirname "${BASH_SOURCE[0]}")/lib/harden_project_chunks.py" "$@"
