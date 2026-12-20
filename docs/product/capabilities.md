# Adapter capability tiers

Ayni does not imply identical measurement depth merely because an adapter can detect a language. Capabilities are published per signal so repository policy can distinguish reproducible evidence from experimental support.

## Tier definitions

- **Supported** — the adapter runs a real ecosystem tool or deterministic source analysis and parses typed evidence for the documented project shape.
- **Experimental** — the adapter runs a real tool, but normalization is not yet semantically comparable enough for a stable cross-language claim. Opt in only after reviewing the adapter guide and resulting artifact.
- **Unavailable** — Ayni refuses the signal for that adapter. It does not substitute a proxy command or fabricate a score.

## Current matrix

| Adapter | Test | Coverage | Size | Complexity | Dependencies | Mutation |
| --- | --- | --- | --- | --- | --- | --- |
| Rust | Supported | Supported | Supported | Supported | Supported | Experimental |
| Node | Supported | Supported | Supported | Supported | Supported | Experimental |
| Go | Supported | Supported | Supported | Supported | Supported | Experimental |
| Python | Supported | Supported | Supported | Supported | Supported | Supported |
| Kotlin | Supported | Supported | Supported | Supported | Supported | Supported |

“Supported” applies only to the project shapes documented in each adapter guide. Unsupported package managers, missing native locks, ambiguous workspaces, and unavailable signal tools fail explicitly.

## Mutation checks

Enable `mutation = true` under `[checks]` only when every configured target
has a compatible engine. Use `ayni tools reconcile` to review tool needs,
refresh the lock and run `ayni verify mutation --language rust` (or the
selected language) before making it part of the repository gate.

The experimental adapters use [cargo-mutants](../adapters/rust.md),
[StrykerJS with Vitest](../adapters/node.md) and [Gremlins](../adapters/go.md).
They count uncovered mutants as survivors. Timeouts fail separately. Excluded
or nonviable mutants earn no credit. The score is the percentage killed among
killed, surviving and timed-out mutants. Empty or malformed reports cannot pass.
Compare runs from the same engine and configuration. The engines generate
different mutations and do not provide equivalent measures of test quality.

## Version qualification

A supported signal requires the documented project shape and tool integration.
It does not imply support for every runtime or tool version. Exact managed
resolution and the planned qualified-combination catalog have different
guarantees; see [Runtime and tool compatibility](compatibility.md).

## Product rule

Ayni prioritizes truthful evidence over a visually complete matrix. A signal is advertised only when it answers the canonical signal question with real, parsed measurement. New languages and broader project shapes are deferred until existing supported capabilities remain reproducible and semantically honest.
