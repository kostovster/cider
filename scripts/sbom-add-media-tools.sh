#!/usr/bin/env bash
# Usage: sbom-add-media-tools.sh <SPDX JSON file>
# Add ffmpeg, zlib and LAME to the SBOM of the image, in place, each with its
# version, licence and source address. They are built from source, so no package
# database in the image names them; one the SBOM already names is left as it is.
#
# Exit 0 = the SBOM names all three, exit 2 = usage, any other = it could not be changed.

set -euo pipefail

if [ "$#" -ne 1 ]; then
  echo "usage: $0 <SPDX JSON file>" >&2
  exit 2
fi
sbom="$(realpath -- "$1")"

cd "$(dirname "$0")/.."

changed="$(mktemp)"
trap 'rm -f "$changed"' EXIT

while read -r name version license; do
  if ! source="$(grep -oE "https://[^ ]+/${name}-${version//./\\.}\.tar\.[a-z]+" Dockerfile)"; then
    echo "error: the Dockerfile fetches no ${name} ${version}" >&2
    exit 1
  fi
  jq --arg name "$name" --arg version "$version" --arg license "$license" --arg source "$source" '
    if any(.packages[]; .name == $name and .versionInfo == $version) then .
    else
      "SPDXRef-Package-source-\($name)" as $id
      | (first(.relationships[]
          | select(.spdxElementId == "SPDXRef-DOCUMENT" and .relationshipType == "DESCRIBES")
          | .relatedSpdxElement)
        // error("the SBOM does not say what it describes")) as $image
      | .packages += [{
          SPDXID: $id,
          name: $name,
          versionInfo: $version,
          supplier: "NOASSERTION",
          downloadLocation: $source,
          filesAnalyzed: false,
          licenseConcluded: $license,
          licenseDeclared: $license,
          copyrightText: "NOASSERTION"
        }]
      | .relationships += [{
          spdxElementId: $image,
          relatedSpdxElement: $id,
          relationshipType: "CONTAINS"
        }]
    end' "$sbom" > "$changed"
  cat "$changed" > "$sbom"
done < scripts/media-tools-sources.txt
