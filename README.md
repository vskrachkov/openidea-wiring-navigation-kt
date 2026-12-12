# Kotlin Wiring Navigation for OpenIDEA

OpenIDEA plugin that adds gutter navigation for plain Kotlin factory/wiring functions. It is a port of the factory-wiring part of an IntelliJ IDEA plugin of the same name.

The plugin is meant for Kotlin projects that wire dependencies through top-level functions instead of a DI framework. Each parameter of a top-level function gets a gutter action, "Navigate to factory wiring argument", that leads to the argument wired into that parameter at its call sites.

## Example

Given a top-level factory:

```kotlin
fun CreateOrderHandler(
    gatherInput: suspend (OrderRequest) -> OrderInput,
    produceOutput: suspend (OrderResult) -> OrderResponse,
) = TODO()
```

and a wiring call:

```kotlin
CreateOrderHandler(
    gatherInput = GatherOrderInput(...),
    produceOutput = ProduceOrderOutput(...),
)
```

clicking the gutter action next to `gatherInput` opens `GatherOrderInput(...)`. With several call sites, a chooser lists them, each row showing the argument and `Container.fn() · File.kt:line`.

## What it resolves

- named, positional and trailing-lambda arguments; calls with the wrong arity or a duplicate binding are skipped;
- imported, star-imported and fully qualified calls; private factories are searched only in their own file;
- default parameter values, when a call site omits the argument;
- overloads: when a call fits several overloads of the same name, the plugin asks `kotlin-lsp` for the argument types (custom request `intellij/expressionType`) and drops the call from overloads it does not match. Without `kotlin-lsp`, such calls are listed under every matching overload;
- function values: when a parameter `p: (A) -> B = ::fn` defaults to a reference to a top-level function, `fn`'s parameters navigate to the arguments of `p(...)` and `p.invoke(...)` invocations;
- deep-dive: when every visible target reaches the same project top-level function — through a call, a `::ref`, a single-call lambda or a same-file `val` initializer — navigation opens that function directly:

```kotlin
gatherInput = GatherOrderInput(...)
gatherInput = ::GatherOrderInput
gatherInput = { GatherOrderInput(it, dependency) }
```

### Recursive deep dive

With the `Recursive deep dive` setting on, navigation continues past the first hop, up to 5 hops in all:

- **pass-through** — an argument that is just a parameter of its own top-level factory (directly or via `val`s) is replaced by what is wired into that parameter:

```kotlin
fun Module(gather: (String) -> String) = Factory(input = gather)

Module(gather = GatherInput(...)) // Factory's `input` navigates here
```

- **chains** — the opened function is followed while its body is a single expression, or a single `return`, that resolves to another project function:

```kotlin
fun GatherInput(dependency: String) = GatherInputImpl(dependency) // skipped
fun GatherInputImpl(dependency: String): (String) -> String = ...  // navigation lands here
```

- **function values passed along** — a parameter defaulting to `::fn` and passed whole to another top-level function is followed into that function's invocations of the receiving parameter.

Cycles stop where they come back.

## Settings

- `Show only production targets` (default on) hides call sites in test sources: a folder after a `src` segment that starts with `test` or ends with `Test` (`src/test`, `src/integrationTest`, `src/jvmTest`, `src/testFixtures`). With it off, test targets follow production ones and are marked `· test`.
- `Recursive deep dive` (default off) — see above.

## How it works

OpenIDEA plugins have no PSI or Kotlin Analysis API, so resolution is syntactic. On click, the `navigate` command searches the project's `.kt` files for the factory name and parses candidate files with [tree-sitter-kotlin-ng](https://crates.io/crates/tree-sitter-kotlin-ng). `kotlin-lsp` is used only for argument types when overloads are ambiguous. The plugin reads the project (`project.read`) and optionally talks to `kotlin-lsp` (`lsp:kotlin-lsp`); unsaved editor buffers are included.

## Limitations

- Syntactic resolution can be fooled by implicit receivers: a scope function such as `with(c)` whose receiver has a member of the factory's name may open the wrong function.
- Deep-dive keeps the list instead of jumping when the name has several declarations (overloads, a class or a property), when the target is a private declaration in another file, or inside extension functions, classes with supertypes, or lambdas for parameters with a receiver type.
- Same-named factories in different files, and receivers behind a `typealias`, are not told apart.
- Constructors, member functions, local functions and Java call sites are not supported.
- gRPC/proto navigation from the IntelliJ plugin is not ported.

## Requirements

- OpenIDEA with plugin API `^1.22` (developed against OpenIDEA 0.1.59)
- Optional: `kotlin-lsp`, for overload disambiguation

## Building

The toolchain file pins Rust 1.96.0 with the `wasm32-wasip2` target. Building the C grammar needs the [WASI SDK](https://github.com/WebAssembly/wasi-sdk) and the `openidea-plugin` CLI.

```sh
cargo test --locked
WASI_SDK_PATH=/path/to/wasi-sdk openidea-plugin build
```

To load the folder in the IDE without installing it:

```sh
openidea-plugin link
```

To make an installable package:

```sh
openidea-plugin pack . --out dist/lety.wiring-navigation-0.1.0.oiplugin
openidea-plugin check dist/lety.wiring-navigation-0.1.0.oiplugin
```

## License

[Apache License 2.0](LICENSE)
