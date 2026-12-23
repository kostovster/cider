#!/usr/bin/env bash
# Runs check-allow-attrs.sh and check-blocking-discipline.sh over a small tree
# of files and compares the lines each one reports with the lines it must: code
# that ships is checked wherever it stands, a file only tests compile is not.
#
# Exit 0 = both report exactly those lines, exit 1 = one does not.

set -euo pipefail

SCRIPTS="$(cd "$(dirname "$0")" && pwd)"
tree="$(mktemp -d)"
trap 'rm -rf "$tree"' EXIT

src="$tree/crates/cider-import/src"
mkdir -p "$tree/scripts" "$src/copy" "$src/fixtures"
cp "$SCRIPTS"/*.sh "$tree/scripts/"

# Code after an out-of-line test module, which has no block that could close.
cat > "$src/lib.rs" <<'RS'
#[cfg(test)]
#[rustfmt::skip]
pub(crate) mod fixtures;
#[cfg(all(test, feature = "slow"))]
mod slow;
pub mod copy;
pub mod tests;

pub async fn after_the_declarations() {
    std::fs::copy("a", "b");
}
RS

# Code after an out-of-line module named `tests`, and an inline one behind it.
cat > "$src/copy.rs" <<'RS'
#[cfg(test)]
mod tests;

#[allow(clippy::panic)]
pub fn shipped() {
    std::fs::copy("a", "b");
}

#[cfg(test)]
mod test {
    #[allow(clippy::panic)]
    fn inline() {
        std::fs::copy("a", "b");
    }
}
RS

# Files only tests compile: declared so above, or a module of one that is.
for file in fixtures.rs fixtures/deeper.rs slow.rs copy/tests.rs; do
  cat > "$src/$file" <<'RS'
#[allow(clippy::panic)]
fn test_only() {
    std::fs::copy("a", "b");
}
RS
done

# Named like a test file, declared as code that ships.
cat > "$src/tests.rs" <<'RS'
#[allow(clippy::panic)]
pub fn shipped() {
    std::fs::copy("a", "b");
}
RS

git -C "$tree" init --quiet
git -C "$tree" add --all

failed=0
expect() { # expect <script> <path:line it must report>...
  local script=$1 reported wanted
  shift
  reported="$("$tree/scripts/$script" 2>&1 | grep -oE '^crates/[^:]+:[0-9]+' | sort || true)"
  wanted="$(printf 'crates/cider-import/src/%s\n' "$@" | sort)"
  if [ "$reported" != "$wanted" ]; then
    echo "scripts/$script does not report what it must (< missed, > too much):" >&2
    diff <(echo "$wanted") <(echo "$reported") >&2 || true
    failed=1
  fi
}

expect check-allow-attrs.sh copy.rs:4 tests.rs:1
expect check-blocking-discipline.sh copy.rs:6 lib.rs:10 tests.rs:3

[ "$failed" -eq 0 ] || exit 1
echo "scripts/check-guards.test.sh: both guards report what they must"
