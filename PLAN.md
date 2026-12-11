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

## Phase 0 results on OpenIDEA 0.1.59

The linked plugin indexes a small Kotlin fixture in `fixtures/spike`. Its five factory names are fixed so that each exercises a specific host rule. Opening `factory/src/main/kotlin/Factory.kt` in the fixture gives these gutter actions.

| Factory | Observed in the installed IDE |
|---|---|
| `direct` | Opens the argument in `Application.kt`, line 3, column 19. |
| `choose` | Opens the native chooser with both calls in `Wiring.kt`, lines 4 and 5. |
| `chained` | Follows two aliases published in the call-site file and opens `Application.kt`, line 5, column 25. |
| `modular` | Opens only `Wiring.kt`, line 3. The application module also wires this parameter. |
| `mixed` | Opens only the named argument on line 6 of `Application.kt`. A direct definition for the marker key hides the positional target reached through an alias. |

The original `wire#pkg.Fn#a#` alias scheme also assumed an arbitrary prefix match. The 0.1.59 resolver splits a key at its first `#` and looks up only that prefix. It expands aliases only if the current key has no direct definitions.

**Decision.** Use tree-sitter for Kotlin syntax. For the production navigation path, prototype an explicit gutter action that resolves candidates across all modules. The document indexer alone fails the multi-module acceptance case. The next acceptance check is one chooser containing both calls to `modular` and another containing both calls to `mixed`. Check for unsaved editor changes and measure project-scan latency before committing to the scan strategy.

**Gutter-action result.** The plugin now contributes a `gutter-actions` provider instead of a document indexer. Clicking a parameter's action runs the `navigate` command. The command searches the project's `.kt` files for the factory name, or only the declaring file when the factory is private. It parses each candidate file with tree-sitter and binds named, positional and trailing-lambda arguments. Calls with the wrong arity or a duplicate binding are skipped. The command opens one target directly, or shows a chooser anchored at the parameter. In the v0.1.59 host:

| Factory | Result |
|---|---|
| `modular` | The chooser lists both `Application.kt:4:23` and `Wiring.kt:3:21` (6.1 ms). |
| `mixed` | The chooser lists the named argument, the positional argument and a call that exists only in an unsaved editor buffer (3.8 ms). |

The acceptance check passes, so the gutter action becomes the navigation path. The timings cover the small fixture only.

**Real-project timing.** On `letyshops/notification-service` (541 `.kt` files, 1.8 MB), the v0.1.59 host indexed the project in 146 ms. Computing a file's gutter actions took under 6 ms. A click took 11–39 ms to reach its chooser or target. `ConnectDatabase.settings` listed all 9 app wirings in 39 ms.

**Overload gap found there.** `StoreNotificationStep(db: Database)` and `StoreNotificationStep(store: suspend …)` both take one argument, so each positional call such as `StoreNotificationStep(db)` is listed under both parameters. Arity and named arguments cannot tell these apart.

**Overloads via kotlin-lsp.** kotlin-lsp 271.3588 answers the custom request `intellij/expressionType`, which OpenIDEA lets plugins send because its `intellij/` prefix is not an LSP namespace. For `database` in `StoreNotificationStep(database)` it returned `<b>Database</b>` 1 s after a cold start and in 52 ms once warm. When a call also fits another overload of the same name in the declaring file, the command asks for the type of each argument whose declared types differ. It drops the call only when those types match a rival overload exactly and not the chosen one. A denied `lsp:kotlin-lsp` (optional), a stopped server or a subtype keeps the call listed. `intellij/qualifiedName` returned null at the call and is not used.

## Building the spike

The plugin pins the SDK to OpenIDEA v0.1.59. The Kotlin grammar is `tree-sitter-kotlin-ng` 1.1.0 with tree-sitter 0.25.10, the same pair used by this OpenIDEA release. Building the C grammar requires the WASI SDK. The project toolchain file supplies the Rust target. On the development machine:

```sh
cargo test --locked
WASI_SDK_PATH="$HOME/.local/opt/wasi-sdk-34" openidea-plugin build
openidea-plugin link
```

The release component grew from 165,325 to 3,748,460 bytes when the grammar was included. The fixture tests cover the generated keys and UTF-16 argument coordinates for a multiline call after an astral character.

The v0.1.59 plugin host loaded the compiled tree-sitter component and returned the same five target lists shown above. In one debug-host run, indexing took 6.04 ms for the first fixture file and 0.25 ms and 0.16 ms for the next two. These timings include host overhead and cover only the small fixture files.

## Roadmap from the IntelliJ plugin's history

### Phase 1 — Core wiring navigation (≈ `3a044f0`)
- Parse top-level `fun` declarations (package, parameters, defaults) and call expressions (named/positional args, imports).
- Resolve and display all call-site targets through the gutter action. Use positional arguments (`78eee98`), imported calls (`8bea8f5`),
  fully qualified calls (`9bb6aad`), overloads by arity (`1f95737`, weakened).
- Unit tests against `MockHost` and pure parser tests, ported from `FactoryParameterLineMarkerProviderTest.kt` scenarios.

### Phase 2 — Tooltip (≈ `3a044f0`)
- The gutter action's tooltip is the IntelliJ text, "Navigate to factory wiring argument". A custom gutter icon is not needed; the host's `navigate` glyph stays.

### Phase 3 — Test-source filtering & settings (≈ `c312ed2`, `98b88bd`, `ee4f4e4`, `0476da0`)
- `contributes.settings` page: "Show only production targets" (default on). Done.
- OpenIDEA gives plugins no test-source roots, so a call site is a test when the folder after a `src` segment starts with `test` or ends with `Test` (`src/test`, `src/integrationTest`, `src/jvmTest`, `src/testFixtures`). The setting is read on each click, so no refresh is needed.
- With the setting off, test targets follow production ones and their rows end with "· test". If only test call sites exist, the notice points at the setting.
- Chooser rows as in the IntelliJ popup: concise argument (whitespace collapsed, lambdas as `{ a -> … }`, 48 chars), then `Container.fn() · File.kt:line`. Done.

### Phase 4 — Default parameter values (≈ `e641446`, `b7ed880`)
- Include the default expression when a call omits the argument. Done: it is listed once, classified by the omitting call sites (production wins), and its row reads `Factory() · Factory.kt:line`.

### Phase 5 — Deep-dive (≈ `8fd75ee`, `fa683ab`, `c20842a`, `664a826`, `082a9be`, `5e3740c`)
- Done. A call, `::ref`, single-call lambda or same-file `val` initializer leading to one project
  top-level function opens that function when every visible target reaches it. Resolution is
  syntactic: explicit imports, then the call's package, then star imports; any declaration of the
  name in an enclosing scope hides the function. Several declarations of the name (overloads, a
  class or a property), private declarations in other files, and arguments inside extension
  functions or classes with supertypes, or lambdas for parameters with a receiver type, where an
  implicit receiver may own the name, keep the list. Calls inside other lambdas (DI blocks, `run`)
  still jump, so a scope function such as `with(c)` whose receiver has the name opens the wrong one. Later: confirm with kotlin-lsp `textDocument/definition`
  to cover those and inherited members.

### Phase 6 — Function values (≈ `5e54d5a`, `4b9a525`)
- Done. When a top-level function's parameter `p: (A) -> B = ::fn` defaults to a reference to
  `fn`, `fn`'s parameters also list the positional arguments of `p(...)` and `p.invoke(...)` calls
  in that function's body. Calls where a local declaration hides `p` are skipped.

### Phase 7 — Recursive deep-dive (≈ `e5fa299` … `b731601`, `5248f93`, `7c962a9`) — Done
- Setting "Recursive deep dive", off by default. When on, up to 5 hops shared by:
  - pass-through: an argument that is a parameter of its own top-level factory (directly or via `val`s) is
    replaced by the arguments wired to that parameter, filtered by the test-source setting at each level;
  - function values: a parameter defaulting to `::fn` passed whole to another top-level function is followed
    into that function's invocations of the receiving parameter;
  - chains: the opened function is followed while its body is a single expression, or a single `return`,
    that resolves to another project function.
- Cycles stop where they come back. Pass-along needs the receiving function to resolve to exactly one
  declaration, so overloaded receivers are not followed.

### Phase 8 — Packaging (≈ `857f146`, `5c6dfe3`)
- The plugin stays private: no GitHub release, no marketplace listing, nothing published.
- Local only: `openidea-plugin build`, then a local `.oiplugin` package checked with `openidea-plugin check`.

### Dropped
- gRPC/proto navigation, IntelliJ settings configurable, popup renderer/grouping/labels, K2 Analysis API caching.
