# Configuration

`.ayni.toml` defines repository signals, language roots, thresholds, and
environment inputs. `.ayni.lock` records the resolved tools and dependency
preparation inputs. Commit both files.

Use `ayni contract show` to inspect the effective quality contract and `ayni
env show` to inspect the environment plan. Run `ayni env lock` intentionally
after changing environment inputs; neither `check` nor `env build` updates it.

Native test, build and analysis configuration remains project-owned. Ayni
inspects the prerequisites documented by each adapter; `tools reconcile` does
not edit them. See [Runtime and tool compatibility](compatibility.md) for the
planned exact-combination support policy and current enforcement limits.

## Quality commands

`ayni check` evaluates every configured target. `ayni verify <signal>` runs a
focused signal, and `ayni impact run --base <revision>` runs the checks selected
by an explicit Git change. All execute in the current workspace and execution
environment. Missing local tools produce setup failures; a verified image
supplies the locked tools.

Each quality command replaces its prior evidence before it starts, so an old
artifact cannot be mistaken for the current result. `check` writes
`.ayni/last/signals.json`; focused verification writes
`.ayni/verify/last/signals.json`.

## Quality work and cleanup

`check`, `verify <signal>` and `impact run` give each target a private
`AYNI_WORK_DIR` under `.ayni/work/run-…/`. Tool overrides that write raw
reports should use that environment variable. The directory can include
source copies, build output and test logs. Treat retained work as private.

Ayni removes this work on success, failed checks and cooperative cancellation.
The next quality run reclaims abandoned runs whose owner marker is intact and
whose process lock has been released. Pass `--keep-work` to retain that
invocation for debugging until an explicit prune. New runs never reuse
retained evidence.

```sh
ayni verify test --language python --keep-work
ayni storage --output json
ayni prune --output json
ayni prune --apply
```

Both commands accept `--repo-root` and work without an engine or lock.
`storage` inventories logical bytes under `.ayni/`. `prune` previews byte
counts and candidates by default. `prune --apply` removes only recognized,
inactive quality work, including manually retained runs. JSON reports give
per-entry paths, classifications, logical bytes and removal status, aggregate
byte counts and any failures. A partial failure returns exit code 4. Logical
sizes can differ from physical disk savings on shared or compressed storage.

Active work, unrecognized directories, old unmarked reports and normalized
evidence under `.ayni/last`, `.ayni/verify` and `.ayni/impact` are preserved.
Project build trees, tool caches and externally configured output locations
remain project-owned. Use `ayni env storage` and `ayni env prune` separately
for managed environment generations and OCI images.

## Environment inputs

Use `[environment.tools]` for repository-wide pinned tools and
`[environment.debian]` for pinned Debian packages. Adapter-owned runtime,
package-manager, and dependency metadata is discovered from the configured
language roots. Container launch policy, network access, Docker sockets, and
resource limits belong to the platform running the image, not this file.

After changing an environment input, run:

```sh
ayni env lock
ayni env build
```

`env build` requires a current lock and never pushes an image. Use registry and
container tooling to publish and launch the resulting image.
