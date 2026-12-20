#!/usr/bin/env bash
# Usage: check-dev-only.sh <package>
# Fail if <package> reaches web/'s PRODUCTION tree.
#
# Some packages carry advisories that are accepted only because nothing
# shipped needs them at runtime: the build toolchain is their only sanctioned
# consumer. That bound is load-bearing, so it is checked rather than asserted
# in a comment: the moment the package appears in the prod tree, CI goes red
# and the new path has to be justified. Each CI step that runs this names its
# package's reason.
#
# `pnpm why` is a poor gate on its own: it exits 0 whether or not it finds a
# path, AND an absent or misspelled package name prints nothing exactly like a
# dev-only one does. So an empty `--prod` result only means something once the
# unfiltered query is known to resolve — both directions are checked below, and
# both fail closed.
#
# Exit 0 = clean, exit 1 = the dev-only bound no longer holds, exit 2 = usage.

set -euo pipefail

if [ "$#" -ne 1 ]; then
  echo "usage: $0 <package>" >&2
  exit 2
fi
PKG="$1"

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT/web"

all_paths="$(pnpm why "$PKG")"
if [ -z "$all_paths" ]; then
  echo "error: '$PKG' does not resolve anywhere in web/'s dependency tree." >&2
  echo "       This check guards a dependency that no longer exists — delete" >&2
  echo "       its CI steps if the dependency is truly gone." >&2
  exit 1
fi

prod_paths="$(pnpm why "$PKG" --prod)"
if [ -n "$prod_paths" ]; then
  echo "error: '$PKG' reached the PRODUCTION dependency tree:" >&2
  printf '%s\n' "$prod_paths" >&2
  echo >&2
  echo "       The package is sanctioned for the build toolchain only. Remove" >&2
  echo "       the new production path, or drop this check's CI step if a" >&2
  echo "       production consumer is genuinely intended." >&2
  exit 1
fi

echo "'$PKG' is dev-only."
