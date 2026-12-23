#!/usr/bin/env bash
# Flag any #[allow(...)] in production code without an adjacent rationale
# comment. The rationale must be on the line immediately above, formatted as:
#
#   // allow-reason: <why this allow is correct here>
#   // SAFETY: <invariant being upheld>   (for unsafe-related allows)
#
# Production code is anything not inside a `#[cfg(test)]` module, whether it is
# written in its parent or in a file of its own, and not under a `tests/`
# directory. The check is line-based — not a full AST walk — so it is
# permissive on edge cases but catches the common drift.
#
# Reports every violation across every file before exiting (does NOT short-
# circuit on the first match), so CI surfaces the full picture in one run.
#
# Exit 0 = clean, exit 1 = violations found.

set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

mapfile -t files < <(
  git ls-files '*.rs' \
    | grep -Ev '^(target|tests)/' \
    | grep -Ev '/tests/' \
    | scripts/without-test-files.sh
)

# Use a temp file to accumulate awk-emitted violation lines from each file.
violations_file="$(mktemp)"
trap 'rm -f "$violations_file"' EXIT

for f in "${files[@]}"; do
  awk -v out="$violations_file" '
    BEGIN { in_test = 0; cfg_test_next = 0 }

    # Track #[cfg(test)] module entries — naive but matches the common shape.
    /^[[:space:]]*#\[cfg\(test\)\]/ { cfg_test_next = 1; prev = $0; next }
    /^[[:space:]]*mod[[:space:]]+test[^;]*$/ && cfg_test_next == 1 { in_test = 1; cfg_test_next = 0; prev = $0; next }
    /./ { if (cfg_test_next == 1 && !/^[[:space:]]*$/) { cfg_test_next = 0 } }

    in_test == 1 { prev = $0; next }

    /^[[:space:]]*#\[allow\(/ {
      # Look back one line for an allow-reason: / SAFETY: comment.
      if (prev !~ /\/\/[[:space:]]*(allow-reason:|SAFETY:)/) {
        printf("%s:%d: #[allow(...)] without `// allow-reason:` or `// SAFETY:` on the preceding line\n", FILENAME, NR) >> out
      }
    }

    { prev = $0 }
  ' "$f"
done

if [ -s "$violations_file" ]; then
  cat "$violations_file" >&2
  count=$(wc -l < "$violations_file")
  echo "scripts/check-allow-attrs.sh: ${count} unjustified #[allow(...)] attribute(s)" >&2
  exit 1
fi

echo "scripts/check-allow-attrs.sh: clean"
