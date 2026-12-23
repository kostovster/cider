#!/usr/bin/env bash
# Enforce cider-import's blocking-pool discipline. Four
# rules, none of which the type system can express:
#
#  1. NO UNWRAPPED BLOCKING CORE. The synchronous cores are module-private, so a
#     caller OUTSIDE `cider-import` cannot reach one — that half IS a compile
#     error. INSIDE the crate they are freely callable from any async fn in the
#     same module, which is exactly where every wrap lives: writing
#     `fs::compare::same_bytes_blocking(a, b)` instead of
#     `files_have_same_bytes(a, b).await` compiles clean and puts a multi-gigabyte
#     copy back on a tokio worker thread. A `*_blocking(` call — or a bare
#     `Type::method_blocking` path handed to a combinator — is allowed only inside
#     a `blocking(` / `spawn_blocking(` closure, or inside another `*_blocking`
#     core (already on the pool).
#
#  2. NO FAN-OUT. The blocking pool is capped (512 threads by default). Turning a
#     per-file `for … .await` into a `join_all` would put hundreds of multi-GB
#     copies on it at once and starve every other blocking consumer. Per-file
#     loops stay sequential — one closure per file. Every primitive that fans a
#     loop body out over the pool is banned: `join_all` / `try_join_all` /
#     `FuturesUnordered` / `JoinSet` / `buffer_unordered` / `buffered` /
#     `tokio::spawn` / `join!` / `try_join!`.
#
#  3. NO RAW `std::fs` IN AN ASYNC FN. Rule 1 keys on a naming convention, so it
#     is blind to a `std::fs::copy(...)` written inline in an async fn — no core
#     is called at all, and the copy is back on a worker thread. A `std::fs::…()`
#     call (and `lofty::read_from_path`, which opens and parses the file, and a
#     lofty tag write, `.save_to_path(` / `.save_to(`, which rewrites it) is
#     allowed inside an async fn ONLY within a `blocking(` / `spawn_blocking(`
#     closure.
#
#  4. NO RAW `std::fs` IN AN UNSUFFIXED SYNC HELPER. Rule 3 is lexical, so it is
#     blind to `fn stat_it(p) { std::fs::symlink_metadata(p) }` called from an
#     async fn — the syscall is one hop away from the async body and still lands
#     on a worker thread. Every `std::fs::…()` call in production code must
#     therefore sit inside a `*_blocking` fn, a `blocking(` closure, or a `Drop`
#     body (destructor unlink work; `StagedMoves` / `ProbeCleanup` are confined
#     to a pool closure by construction). A sync helper that touches the
#     filesystem carries the `_blocking` suffix, so rule 1 then guards its call
#     sites.
#
# Line-based, not an AST walk: string literals, `//` comments and `/* … */` spans
# are blanked out first, then paren/brace depth tracks the allowed contexts.
# `#[cfg(test)]` items are skipped entirely, a module in a file of its own
# included — a test drives the raw cores on purpose. Permissive on exotic
# shapes, catches the drift that review misses.
#
# What it deliberately does NOT catch, so the docs do not overclaim: a filesystem
# call reached through a `std::path::Path` inherent method (`p.exists()`,
# `p.is_file()`, `p.metadata()`), or through an alias / re-export that does not
# spell `std::fs::`. Those still stat on the calling thread. Each is a single
# `stat(2)`, not a multi-gigabyte copy, which is why the bar is drawn at the
# `std::fs::` spelling.
#
# Reports every violation across every file before exiting (does NOT short-
# circuit on the first match), so CI surfaces the full picture in one run.
#
# Exit 0 = clean, exit 1 = violations found.

set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

CRATE="crates/cider-import/src"

# Union the tracked set with a filesystem walk: `git ls-files` alone silently
# skips a newly-added, not-yet-staged `.rs` — a false green on exactly the file
# you just wrote.
mapfile -t files < <(
  {
    git ls-files "$CRATE" | grep '\.rs$' || true
    find "$CRATE" -type f -name '*.rs'
  } | sort -u | scripts/without-test-files.sh
)

violations_file="$(mktemp)"
trap 'rm -f "$violations_file"' EXIT

for f in "${files[@]}"; do
  awk -v out="$violations_file" '
    BEGIN {
      depth = 0; paren = 0
      pool = 0
      sync = 0; sync_entered = 0
      async_fn = 0; async_entered = 0
      in_test = 0; test_entered = 0; pending_test = 0
      in_block_comment = 0
    }

    {
      line = $0

      # Blank out escaped quotes, then string literals, then line comments, then
      # `/* … */` spans (which may run across lines) — so a brace or paren inside
      # a message never moves the depth counters, and prose naming `join_all` is
      # not a violation.
      gsub(/\\"/, "", line)
      gsub(/"[^"]*"/, "\"\"", line)
      sub(/\/\/.*$/, "", line)
      kept = ""
      rest = line
      while (length(rest) > 0) {
        if (in_block_comment) {
          idx = index(rest, "*/")
          if (idx == 0) { rest = "" } else { rest = substr(rest, idx + 2); in_block_comment = 0 }
        } else {
          idx = index(rest, "/*")
          if (idx == 0) { kept = kept rest; rest = "" }
          else {
            kept = kept substr(rest, 1, idx - 1)
            rest = substr(rest, idx + 2)
            in_block_comment = 1
          }
        }
      }
      line = kept

      # `#[cfg(test)]` items are skipped whole: a test drives the raw cores on
      # purpose. The attribute arms the skip; the item it decorates opens it, and
      # the item body closes it on brace depth. An item that ends in a semicolon
      # (`mod tests;`) has no body and closes it at once.
      if (in_test) {
        opens = gsub(/\{/, "{", line); closes = gsub(/\}/, "}", line)
        opens_p = gsub(/\(/, "(", line); closes_p = gsub(/\)/, ")", line)
        depth += opens - closes
        paren += opens_p - closes_p
        if (depth > test_brace) { test_entered = 1 }
        else if (test_entered) { in_test = 0 }
        next
      }
      if (line ~ /#\[cfg\(test\)\]/ || line ~ /#\[cfg\(all\(test[,)]/) { pending_test = 1; next }
      if (pending_test && line ~ /(fn|mod|struct|enum|impl|trait)[ \t]/) {
        pending_test = 0
        in_test = 1; test_brace = depth; test_entered = 0
        opens = gsub(/\{/, "{", line); closes = gsub(/\}/, "}", line)
        opens_p = gsub(/\(/, "(", line); closes_p = gsub(/\)/, ")", line)
        depth += opens - closes
        paren += opens_p - closes_p
        if (depth > test_brace) { test_entered = 1 }
        else if (test_entered || line ~ /;[ \t]*$/) { in_test = 0 }
        next
      }

      # A synchronous `*_blocking` core DEFINITION (or a `Drop::drop` body) opens
      # the on-the-pool context: its body already runs there, so it may call other
      # cores and touch `std::fs` freely. An `async fn *_blocking` does NOT — the
      # suffix is a lie there, and the body is on a worker thread.
      is_async_def = (line ~ /async[ \t]+fn[ \t]/)
      is_sync_def = (!is_async_def && (line ~ /fn[ \t]+[A-Za-z0-9_]*_blocking[ \t]*[(<]/ || line ~ /fn[ \t]+drop[ \t]*\(/))
      if (is_sync_def) { sync = 1; sync_brace = depth; sync_entered = 0 }
      if (is_async_def) { async_fn = 1; async_brace = depth; async_entered = 0 }

      # A `blocking(` / `spawn_blocking(` call opens the pool context. The leading
      # non-word char keeps `read_tags_blocking(` from matching.
      if (line ~ /(^|[^A-Za-z0-9_])blocking[ \t]*\(/ || line ~ /spawn_blocking[ \t]*\(/) {
        pool = 1; pool_paren = paren
      }

      # Rule 2: no fan-out over the blocking pool.
      if (line ~ /(join_all|FuturesUnordered|JoinSet|tokio::spawn|join!)/ ||
          line ~ /\.(buffer_unordered|buffered)[ \t]*\(/) {
        printf("%s:%d: fan-out over the capped blocking pool (`join_all` / `FuturesUnordered` / `JoinSet` / `buffer_unordered` / `buffered` / `tokio::spawn` / `join!`) — per-file loops stay sequential (the cider-import blocking-pool discipline)\n", FILENAME, NR) >> out
      }

      # Rule 1: a core reached outside both allowed contexts is on a worker thread.
      calls_core = (line ~ /[A-Za-z0-9_]+_blocking[ \t]*\(/)
      # `.try_for_each(leftover::settle_leftover_blocking)` — the core handed to
      # a combinator as a function pointer, never spelled with its own `(`.
      refs_core = (line ~ /::[A-Za-z0-9_]+_blocking[ \t]*[,)]/)
      if (!is_sync_def && !is_async_def && !pool && !sync && (calls_core || refs_core)) {
        printf("%s:%d: `*_blocking` core reached outside a `blocking(` / `spawn_blocking(` closure — this runs a blocking filesystem call on a tokio worker thread (the cider-import blocking-pool discipline)\n", FILENAME, NR) >> out
      }

      # Rules 3 + 4: a raw filesystem call outside the pool. Call forms only
      # (`std::fs::copy(`, `std::fs::File::open(`), so a type in a signature
      # (`&std::fs::DirEntry`, `&mut std::fs::File`) is not a hit.
      fs_call = (line ~ /std::fs::[a-z_]+[ \t]*\(/ ||
                 line ~ /std::fs::[A-Z][A-Za-z0-9_]*::[a-z_]+[ \t]*\(/ ||
                 line ~ /lofty::read_from_path[ \t]*\(/ ||
                 line ~ /\.save_to(_path)?[ \t]*\(/)
      if (fs_call && !pool) {
        if (async_fn) {
          printf("%s:%d: raw `std::fs` / `lofty::read_from_path` / lofty `save_to` call inside an `async fn`, outside a `blocking(` / `spawn_blocking(` closure — this blocks a tokio worker thread (the cider-import blocking-pool discipline)\n", FILENAME, NR) >> out
        } else if (!sync) {
          printf("%s:%d: raw `std::fs` / `lofty::read_from_path` / lofty `save_to` call in a helper that is neither a `*_blocking` core nor a `blocking(` closure — an async caller one hop away puts it on a tokio worker thread; give the helper the `_blocking` suffix so its call sites are guarded too (the cider-import blocking-pool discipline)\n", FILENAME, NR) >> out
        }
      }

      # Advance the depth counters over this line, then close whichever contexts
      # this line ended.
      opens = gsub(/\{/, "{", line); closes = gsub(/\}/, "}", line)
      opens_p = gsub(/\(/, "(", line); closes_p = gsub(/\)/, ")", line)
      depth += opens - closes
      paren += opens_p - closes_p

      if (pool && paren <= pool_paren) { pool = 0 }
      if (sync) {
        if (depth > sync_brace) { sync_entered = 1 }
        else if (sync_entered) { sync = 0 }
      }
      if (async_fn) {
        if (depth > async_brace) { async_entered = 1 }
        else if (async_entered) { async_fn = 0 }
      }
    }
  ' "$f"
done

if [ -s "$violations_file" ]; then
  sort "$violations_file" >&2
  count=$(wc -l < "$violations_file")
  echo "scripts/check-blocking-discipline.sh: ${count} blocking-discipline violation(s)" >&2
  exit 1
fi

echo "scripts/check-blocking-discipline.sh: clean"
