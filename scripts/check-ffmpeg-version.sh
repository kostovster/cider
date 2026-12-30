#!/usr/bin/env bash
# Fail when ffmpeg has published a newer point release of the line the image is
# built from (9.1 → 9.1.1): that is where its security fixes come out. A new line
# (9.2) is no finding.
#
# Exit 0 = the pinned version is the newest of its line, exit 1 = it is not, or
# the list of releases did not name it.
# Any other = the list could not be read.

set -euo pipefail

cd "$(dirname "$0")/.."

RELEASES="https://ffmpeg.org/releases/"

pinned="$(awk '$1 == "ffmpeg" { print $2 }' scripts/media-tools-sources.txt)"
: "${pinned:?scripts/media-tools-sources.txt names no ffmpeg}"
line="$(cut -d. -f1,2 <<<"$pinned")"

published="$(curl --fail --silent --show-error --location --retry 3 "$RELEASES" \
  | { grep -oE "ffmpeg-${line//./\\.}(\.[0-9]+)?\.tar\.xz" || true; } \
  | sed -E 's/^ffmpeg-(.*)\.tar\.xz$/\1/' \
  | sort -uV)"

if ! grep -qxF -- "$pinned" <<<"$published"; then
  echo "error: ${RELEASES} does not list ffmpeg ${pinned}" >&2
  exit 1
fi

newest="$(tail -n 1 <<<"$published")"
if [ "$newest" != "$pinned" ]; then
  echo "error: ffmpeg ${newest} is out, the image is built from ${pinned}." >&2
  echo "       Raise it, with its checksum, in the Dockerfile and in" >&2
  echo "       scripts/media-tools-sources.txt." >&2
  exit 1
fi

echo "ffmpeg ${pinned} is the newest of ${line}."
