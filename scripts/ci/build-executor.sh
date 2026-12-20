#!/usr/bin/env bash
# Called for checkout candidates only, and only on a final-image cache miss.
set -euo pipefail
source .github/docker/ayni-builder.versions
output="$(dirname "$1")"
platform="$2"
version="$("$output/ayni" --version)"
version="${version#ayni }"
source_revision="$(git rev-parse HEAD)"
docker build --provenance=false --platform "$platform" \
  --build-arg "DEBIAN_IMAGE=$DEBIAN_IMAGE" --build-arg "AYNI_VERSION=$version" \
  --build-arg "SOURCE_REVISION=$source_revision" \
  --file .github/docker/ayni-builder.Dockerfile --tag ayni-candidate:checkout "$output"
test "$source_revision" = "$AYNI_CI_CHECKOUT_SHA"
docker run --detach --rm --name ayni-local-registry --publish 127.0.0.1:5000:5000 registry:2.8.3@sha256:a3d8aaa63ed8681a604f1dea0aa03f100d5895b6a58ace528858a7b332415373
curl --fail --silent --retry 10 --retry-connrefused --retry-delay 1 http://127.0.0.1:5000/v2/ >/dev/null
python3 scripts/ci/candidate.py --directory "$output" --source "$source_revision" --platform "$platform" --run-id "$GITHUB_RUN_ID"
