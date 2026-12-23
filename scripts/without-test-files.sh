#!/usr/bin/env bash
# Usage: ... | without-test-files.sh
# Reads .rs paths from stdin, one per line, and prints those whose code ships.
#
# Left out is a file that only tests compile: one that a `mod x;` right under
# `#[cfg(test)]` (or `#[cfg(all(test, ...))]`) declares, and every module below
# it. The declaration decides, never the file's name, so the paths of the files
# that declare must be among those read.

set -euo pipefail

awk '
  { files[++count] = $0 }

  END {
    for (i = 1; i <= count; i++) {
      folder = files[i]
      if (folder !~ /(^|\/)(mod|lib|main)\.rs$/) { sub(/\.rs$/, "", folder) }
      else if (!sub(/\/[^\/]*$/, "", folder)) { folder = "." }

      test_item = 0
      while ((getline line < files[i]) > 0) {
        if (line ~ /^#\[cfg\((test\)|all\(test[,)])/) { test_item = 1; continue }
        # Between the attribute and its item only more attributes and comments.
        if (!test_item || line ~ /^(#\[|\/\/)/) { continue }
        test_item = 0
        if (line ~ /^(pub(\([^)]*\))?[ ]+)?mod[ ]+[A-Za-z0-9_]+;/) {
          sub(/;.*$/, "", line)
          sub(/^.*mod[ ]+/, "", line)
          only_tests[folder "/" line] = 1
        }
      }
      close(files[i])
    }

    for (i = 1; i <= count; i++) {
      module = files[i]
      sub(/\.rs$/, "", module)
      ships = 1
      while (ships) {
        if (module in only_tests) { ships = 0 }
        if (!sub(/\/[^\/]*$/, "", module)) { break }
      }
      if (ships) { print files[i] }
    }
  }
'
