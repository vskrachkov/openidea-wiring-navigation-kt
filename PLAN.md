# Kotlin Wiring Navigation for OpenIDEA — Plan

Port of the factory-wiring part of `ideaPlugins/wiring-navigation-plugin` (IntelliJ) to OpenIDEA.
gRPC/proto navigation is out of scope.

## Platform facts that shape the design

- OpenIDEA is a Rust/Tauri IDE, not the IntelliJ Platform. Plugins are a `plugin.toml` manifest plus a
  WebAssembly component (`wasm32-wasip2`), written with the Rust SDK `openidea-plugin`. Installed IDE: 0.1.59, plugin API 1.22.
- No PSI and no Kotlin Analysis API. Kotlin semantics live in `kotlin-lsp`, and plugins may **not** send
  `textDocument/*` or `workspace/*` requests to it (only a server's custom methods).
  → Resolution has to be **syntactic**: we parse Kotlin ourselves.
- Editor providers (`line-markers`) get one document and a 50 ms budget, which is too little for cross-file search.
- **Document indexer** (`indexing.wit`, API 1.2+) fits the problem: the host calls `index(doc)` per `.kt` file
  in the background. We return `definitions`, `markers`, `aliases` keyed by strings we choose. The host resolves
  gutter markers → definitions across the project, with a chooser for several targets and no plugin call on click.
  `[[contributes.markerIcons]]` (API 1.3) brands our markers with our own icon and tooltip.

## Core design (to be validated in Phase 0)

For a top-level function `pkg.Fn(a, b)` and a call site `Fn(x, b = y)`:

| Document | Publishes |
|---|---|
| declaring file | `marker` on parameter `a` with key `wire#pkg.Fn#a#`; `alias` `wire#pkg.Fn#a#` → `wire#pkg.Fn#0#` (name → position) |
| call-site file | `definition` on `x` with key `wire#pkg.Fn#0#`; `definition` on `y` with key `wire#pkg.Fn#b#` |

- Callee FQN resolved syntactically: explicit imports, then same package, then the FQN written at the call.
  Star imports and unresolved names fall back to a simple-name key (open question).
- Deep-dive: instead of a definition on the argument, the call-site file publishes an alias
  `wire#pkg.Fn#a#` → `impl#pkg.GatherX#`, and the implementation's file defines `impl#pkg.GatherX#`.
- Test filtering: test call sites (path under a test source root) publish under `wiretest#…`; the declaring file adds a
  `wire#…` → `wiretest#…` alias only when "Show test targets" is on.

## Known regressions vs the IntelliJ plugin (accepted unless a spike finds a way)

- No semantic overload resolution: overloads only get arity / named-argument matching.
- Popup grouping, concise labels, test-row highlighting and the custom renderer are gone, because the host's chooser is used.
- Default-value targets can't know whether some call omits the argument, so they are shown always or never.
- Markers update only when indexing catches up, not on every keystroke.
- Host rule: "when a key has definitions in the same detected module, other modules' definitions are left out".
  This may hide wirings in other modules. Must be checked.

## Phases (roadmap from the IntelliJ plugin's history)

### Phase 0 — Spike (go/no-go)
1. Install the `wasm32-wasip2` target and `openidea-plugin` CLI; scaffold from the quickstart; `openidea-plugin link`.
2. Minimal indexer on `.kt` with hard-coded keys: verify marker → definition navigation, the multi-target chooser,
   **aliases from another document**, alias chains, and the same-module rule.
3. Pick the Kotlin parser: `tree-sitter-kotlin` compiled to `wasm32-wasip2` (needs wasi-sdk clang), or a small
   hand-written lexer + call/declaration parser. Measure size and time per file.

Exit criteria: aliases work across documents and module preference doesn't break multi-app wiring. If not, fall back to
`gutter-actions` + a command that scans the project (5 s budget, own picker).

### Phase 1 — Core wiring navigation (≈ `3a044f0`)
- Parse top-level `fun` declarations (package, parameters, defaults) and call expressions (named/positional args, imports).
- Publish markers, definitions and aliases. Use positional arguments (`78eee98`), imported calls (`8bea8f5`),
  fully qualified calls (`9bb6aad`), overloads by arity (`1f95737`, weakened).
- Unit tests against `MockHost` and pure parser tests, ported from `FactoryParameterLineMarkerProviderTest.kt` scenarios.

### Phase 2 — Gutter icon & tooltip (≈ `47776e0`, `3c7f3db`)
- `markerIcons` with the `circuitJunction` SVGs from the IntelliJ plugin, keyed on `wire#`.

### Phase 3 — Test-source filtering & settings (≈ `c312ed2`, `98b88bd`, `ee4f4e4`, `0476da0`)
- `contributes.settings` page: "Show only production targets" (default on).
- Classify by call-site path. Re-index on setting change.

### Phase 4 — Default parameter values (≈ `e641446`, `b7ed880`)
- Default expression as a target, within the limits above.

### Phase 5 — Deep-dive (≈ `8fd75ee`, `fa683ab`, `c20842a`, `664a826`, `082a9be`, `5e3740c`)
- Single top-level call, `::ref`, single-call lambda, `val` initializer. Project sources only.
  Shared-implementation collapse comes naturally from aliases pointing at one `impl#` key.

### Phase 6 — Function values (≈ `5e54d5a`, `4b9a525`)
- `p: (A) -> B = ::fn` → `fn`'s parameters navigate to `p(...)` / `p.invoke(...)` arguments.

### Phase 7 — Recursive deep-dive (≈ `e5fa299` … `b731601`, `5248f93`, `7c962a9`)
- Alias chains through factory chains / pass-through / function values. Depth limited by the host's alias depth;
  setting "Recursive deep dive".

### Phase 8 — Packaging & release (≈ `857f146`, `5c6dfe3`)
- `openidea-plugin build` → `.oiplugin`; GitHub Actions release asset; optional listing in `l0ng-ai/openidea-plugins`.

### Dropped
- gRPC/proto navigation, IntelliJ settings configurable, popup renderer/grouping/labels, K2 Analysis API caching.
