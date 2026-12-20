# Invoked with bash from either provider after checkout.
set -euo pipefail
version='@VERSION@'
report=.ayni/ci-report.md
evidence=.ayni/last/signals.json
for path in .ayni .ayni/last .ayni/environment .ayni/ci-cache "$report" "$evidence" .ayni.lock .ayni.toml; do
  [[ ! -L "$path" ]] || { echo "Refusing symbolic link $path" >&2; exit 2; }
done
mkdir -p .ayni
rm -f -- "$report" "$evidence"
echo 'Ayni setup failed. See the job log.' > "$report"
scratch=$(mktemp -d)
container=''
finish() {
  if [[ -n "$container" ]]; then docker rm "$container" >/dev/null || true; fi
  rm -rf -- "$scratch"
  if [[ -n "${GITHUB_STEP_SUMMARY:-}" && -f "$report" && ! -L "$report" ]]; then
    cat "$report" >> "$GITHUB_STEP_SUMMARY"
  fi
}
trap finish EXIT
[[ -f .ayni.lock && -f .ayni.toml ]]

download_cli() {
  local target package url expected
  case "$(uname -sm)" in
    'Linux x86_64') target=x86_64-unknown-linux-gnu ;;
    'Linux aarch64'|'Linux arm64') target=aarch64-unknown-linux-gnu ;;
    *) echo 'Ayni requires a supported Linux runner.' >&2; return 2 ;;
  esac
  package="ayni-ayni-v$version-$target"
  url="https://github.com/ayni-oss/ayni/releases/download/ayni-v$version"
  curl --proto '=https' --tlsv1.2 -fsSL "$url/SHA256SUMS" -o "$scratch/sums"
  expected=$(awk -v name="$package.tar.gz" '$2 == name {print $1}' "$scratch/sums")
  [[ "$expected" =~ ^[0-9a-f]{64}$ ]]
  curl --proto '=https' --tlsv1.2 -fsSL "$url/$package.tar.gz" -o "$scratch/cli.tar.gz"
  (cd "$scratch" && printf '%s  cli.tar.gz\n' "$expected" | sha256sum -c -)
  tar -xOzf "$scratch/cli.tar.gz" "$package/ayni" > "$scratch/ayni"
  chmod 700 "$scratch/ayni"
}

build() {
  local cache="$PWD/.ayni/ci-cache" image
  local options=()
  # Local cache export requires a compatible builder. The classic Docker
  # image store can still reuse engine-local layers on persistent runners.
  if [[ "$cache" != *,* ]] && { docker buildx inspect | grep -Eq '^Driver:[[:space:]]+docker-container' ||
      docker info --format '{{json .DriverStatus}}' | grep -q containerd.snapshotter; }; then
    if [[ -f "$cache/index.json" ]]; then
      options+=(--cache-from "type=local,src=$cache")
    elif [[ "${AYNI_CACHE_POLICY:-pull-push}" == pull-push ]]; then
      options+=(--cache-to "type=local,dest=$cache,mode=min,ignore-error=true")
    fi
  fi
  AYNI_OCI_RUNTIME=docker "$cli" env build --repo-root . "${options[@]}"
  image=$(jq -er '.image_id' .ayni/environment/build.json)
  [[ "$image" =~ ^sha256:[0-9a-f]{64}$ ]]
  docker image inspect "$image" | jq -e --arg lock "$fingerprint" '
    .[0].Config | .Entrypoint == ["/usr/local/bin/ayni-entrypoint"] and
    .Labels["dev.ayni.environment.lock-fingerprint"] == $lock' >/dev/null
  container=$(docker create "$image")
  docker cp "$container:/usr/local/bin/ayni" "$scratch/image-cli"
  cmp "$cli" "$scratch/image-cli"
  docker rm "$container" >/dev/null
  container=''
  launch=(docker run --rm --user "$(id -u):$(id -g)"
    --env HOME=/tmp/home --env XDG_CACHE_HOME=/tmp/cache --env MISE_CACHE_DIR=/tmp/mise
    --env CARGO_TARGET_DIR=/tmp/target --env "CARGO_BUILD_JOBS=$(getconf _NPROCESSORS_ONLN || echo 1)"
    --mount "type=bind,source=$PWD,target=/workspace" --workdir /workspace "$image")
}

# Ayni emits a compact canonical lock. The last fingerprint is the lock's.
fingerprint=$(sed -n 's/^.*"fingerprint":"\(sha256:[0-9a-f]\{64\}\)".*$/\1/p' .ayni.lock)
targets=$(grep -o '"target":{"language":' .ayni.lock | wc -l | tr -d ' ')
[[ "$fingerprint" =~ ^sha256:[0-9a-f]{64}$ && "$targets" =~ ^[1-9][0-9]*$ ]]
case "$1" in
  docker)
    download_cli
    cli="$scratch/ayni"
    [[ "$("$cli" --version)" == "ayni $version" ]]
    build
    ;;
  prebuilt)
    # The CI runner has already started the job image. Prepare only now,
    # after the checkout has been attached in the actual working directory.
    cli=/usr/local/bin/ayni
    [[ "$("$cli" --version)" == "ayni $version" ]]
    launch=(env HOME="$scratch/home" XDG_CACHE_HOME="$scratch/cache" MISE_CACHE_DIR="$scratch/mise"
      /usr/local/bin/ayni-entrypoint)
    ;;
  *) exit 2 ;;
esac
status=0
"${launch[@]}" /usr/local/bin/ayni check --output markdown > "$scratch/report" || status=$?
[[ ! -L .ayni && ! -L "$report" ]]
if [[ -s "$scratch/report" ]]; then
  tee "$report" < "$scratch/report"
elif (( status == 0 )); then
  exit 4
fi
if (( status != 0 )); then exit "$status"; fi
[[ -s "$report" && -s "$evidence" && ! -L "$evidence" && ! -L .ayni/last ]]
# Validate the complete current schema, including the derived aggregate.
# The pinned CLI's formatted fields bind the result to this run's scope and
# lock even in a prebuilt job image without jq or a language interpreter.
"$cli" results compare --baseline "$evidence" --candidate "$evidence" >/dev/null
grep -Fxq '  "execution_mode": "managed",' "$evidence"
grep -Fxq "  \"environment_lock_fingerprint\": \"$fingerprint\"," "$evidence"
grep -Fxq '    "scope": "repository",' "$evidence"
grep -Fxq "    \"completed_targets\": $targets," "$evidence"
grep -Fxq '    "status": "pass",' "$evidence"
