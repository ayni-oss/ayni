# Python Adapter

## Installation

Managed Python support is intentionally bounded to uv-locked `pyproject.toml`
projects. Add an exact or bounded `[tool.uv].required-version`, a
`.python-version` or compatible `project.requires-python`, and commit `uv.lock`.
Every enabled project tool (`pytest`, `pytest-json-report`, `pytest-cov`,
`coverage`, `complexipy`, or opt-in `mutmut`) must be declared by the project
and have one unambiguous exact version in `uv.lock`.

`env build` warms uv's cache from staged, digest-checked workspace manifests and
the lock. Managed launch creates a fresh root-specific `.venv` offline, mounts
it over the checkout without modifying repository files, and forces uv's frozen,
no-sync, offline behavior. Poetry, PDM, Pipenv, Hatch, plain pip, excluded uv
workspace members, ambiguous locked tool versions, and undeclared project tools
fail closed. Install their documented prerequisites in the current environment.

## Signal Coverage

| Signal | Required tool or method | Version contract |
| --- | --- | --- |
| `test` | `pytest`; `pytest-json-report` | managed: exact `uv.lock`; host: no version enforced |
| `coverage` | `pytest`; `pytest-cov`; `coverage` | managed: exact `uv.lock`; host: no version enforced |
| `size` | built-in Python source scan | no external tool |
| `complexity` | `complexipy` through the resolved package manager | managed: exact `uv.lock`; host: no version enforced |
| `deps` | built-in Python import scan | no external tool |
| `mutation` | `mutmut` (opt-in) | managed: exact `uv.lock`; host: no version enforced |

## Reconciliation baselines

The adapter owns a catalog-complete baseline inventory in `tooling.rs`.
Use `ayni tools reconcile --check` to inspect required tools and native lock
resolutions. [Version selection](../contributing/tooling-reconciliation.md#version-selection)
explains how project versions and adapter baselines are used. Custom command
overrides exclude their default tools from inspection.

## Compatibility evidence

Python and uv versions resolve from native requirements; project tools retain
`uv.lock` resolutions. The mutation fixture records CPython 3.12 behavior, not a
complete exact-version managed Python/uv/tool combination.

See the [compatibility policy](../product/compatibility.md) for current limits
and planned exact-combination admission, and the
[baseline fixtures](../contributing/tooling-baseline-fixtures.md) for evidence
boundaries. Host collection does not enforce the managed version contract.
Native configuration remains project-owned; overrides do not inherit the
default integration's qualification.

## Focused verification

Shared artifact, completion, validation, and exact-command reuse semantics are
defined in [Completion and focused verification](../product/runtime.md#completion-and-focused-verification).
The accepted Python selectors are:

| Signal | `--file` | `--package` | `--name` |
| --- | --- | --- | --- |
| `test` | yes | yes | yes |
| `coverage` | no | no | no |
| `size` | yes | no | no |
| `complexity` | yes | no | no |
| `deps` | no | no | no |
| `mutation` | no | no | no |

Test selectors are translated to pytest node IDs and use the configured Python
test command when one exists. `--name` is test-only, and `--file` cannot be
combined with `--package`. Unsupported or ambiguous selectors are rejected
before a tool runs. Generated commands use the node ID from pytest, preserving
the test file, class, method and any parameter identifiers even when the crash
location points into application code.

Verification commands carry their originating contract and target, for example:
`ayni verify test --config './.ayni.toml' --language python --root '.' --file
'tests/test_api.py' --name 'test_create'`.

## Impact planning

Python impact mapping currently treats every changed input below the configured
root as relevant, along with governing ancestor project, package-manager lock,
requirements, and runtime inputs. Sibling changes under a shared `uv.lock` or
`pyproject.toml` also select the configured project. Because package topology
is not yet used for narrowing, every enabled
signal broadens to the configured Python root and records a `missing_topology`
uncertainty. This is intentionally conservative and does not replace the final
unscoped `ayni check`.

## Contract

Enabled checks come from `[checks]`. Configure roots in `[python].roots`
(default `["."]`), size budgets in `[python.size]`, cognitive complexity in `[python.complexity]`,
coverage in `[python.coverage]`, and forbidden edges in
`[python.deps.forbidden]`. Command overrides are optional in
`[python.tooling.test]`, `[python.tooling.coverage]`, and
`[python.tooling.mutation]`; each override requires `command` and may set `args`.
With both signals enabled, `[python.tooling].coverage_satisfies_test = true`
opts repository `check` into one pytest execution that emits both the
pytest-json-report test artifact and pytest-cov coverage JSON. A coverage
command with omitted arguments receives both Ayni-owned report paths. Explicit
arguments are an attestation that the command runs the complete suite and writes
both `$AYNI_WORK_DIR/pytest-report.json` and `$AYNI_WORK_DIR/coverage.json`.
Update wrappers that hard-code the former `.ayni/work/python/<root-slug>/`
location. Missing or malformed evidence in either report fails both rows.

[mutmut 2.5.1](https://pypi.org/project/mutmut/2.5.1/) edits files in place
and uses a local result cache. Ayni runs both phases inside a fresh copy of the
Python package owner's workspace. Git checkouts include tracked and unignored
untracked sources. The copy excludes Ayni and Git state, local environments,
Python caches, `.env` and `node_modules`. Symlinks and special files fail
preparation. The uv runner uses a private virtual environment in the copy so
editable installs reference the copied package. Keep mutation commands and
source paths relative to that workspace. This separation is for cleanup and
report freshness. Native tools still have the caller's permissions.
See [quality work and cleanup](../product/config.md#quality-work-and-cleanup).

Size requires a budget entry and complexity requires `fn_cognitive`; either
missing value produces a clear collector error. Coverage thresholds and
dependency rules are optional: without `line_percent`, coverage has no policy
threshold, and without `python.deps.forbidden`, no edges are forbidden.

Mutation uses the [mutmut 2.x JUnit contract](../contributing/tooling-baseline-fixtures.md).
The default runs `mutmut run --CI` so survivors and timeouts reach JUnit
collection. A failed baseline still stops the check.
An override with explicit arguments must invoke `run`. Ayni preserves the
runner prefix, replaces `run` and its arguments with `junitxml` and the report
policies, and verifies suite totals against individual mutants. Skipped mutants
or mismatched counts cannot produce a passing score.

Shared boundary rules are defined under [Threshold semantics](../product/config.md#threshold-semantics).
The default Python coverage collection requests branch evidence with
`--cov-branch`. Line and branch coverage are independently enforced, and a
configured metric with missing or unparseable evidence fails the row; overrides
must preserve evidence for every configured metric.

## Configuration Example

```toml
[languages]
enabled = ["python"]

[python]
roots = ["."]

[python.tooling]
coverage_satisfies_test = true

[python.size]
"**/*.py" = { warn = 400, fail = 800, exclude = [".venv/**", "venv/**", "__pycache__/**", ".git/**", ".ayni/**"] }

[python.complexity]
fn_cognitive = { warn = 10, fail = 15 }

[python.coverage]
line_percent = { warn = 80, fail = 60 }

[python.deps.forbidden]
"src/domain/**" = ["src/presentation/**"]
```
