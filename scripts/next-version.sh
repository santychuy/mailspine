#!/usr/bin/env bash
# Prints the next version for a stage: alpha (default), beta or stable.
set -euo pipefail

stage="${1:-alpha}"
# Without a tag, cog starts at 0.1.0. Our first line of releases is 1.0.0.
if [ -n "$(git tag --list 'v*')" ]; then
  args=(--auto)
else
  args=(--major)
fi
case "$stage" in
  alpha | beta) args+=(--pre "$stage.*") ;;
  stable) ;;
  *)
    echo "unknown stage: $stage" >&2
    exit 1
    ;;
esac
mise exec -- cog bump "${args[@]}" --dry-run --skip-untracked
