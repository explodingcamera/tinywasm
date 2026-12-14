# <b>`tinywasm`</b>

[![Documentation](https://img.shields.io/badge/docs-latest-blue?style=flat-square)](https://docs.rs/tinywasm/latest/tinywasm/) [![Build](https://img.shields.io/github/actions/workflow/status/explodingcamera/tinywasm/test.yaml?branch=next&style=flat-square&label=build)](https://github.com/explodingcamera/tinywasm/actions/workflows/test.yaml?query=branch%3Anext) [![Crates.io](https://img.shields.io/crates/v/tinywasm.svg?logo=rust&style=flat-square)](https://crates.io/crates/tinywasm) [![License](https://img.shields.io/crates/l/tinywasm.svg?style=flat-square)](./LICENSE-APACHE)

TinyWasm is a small, `no_std` compatible WebAssembly interpreter fully written in safe Rust.[^simd] It fully supports WebAssembly 3.0, including [WasmGC](https://github.com/WebAssembly/gc) and [SIMD](https://github.com/WebAssembly/simd), as well as the [threads](https://github.com/WebAssembly/threads)[^threads], [custom page sizes](https://github.com/WebAssembly/custom-page-sizes), and [wide arithmetic](https://github.com/WebAssembly/wide-arithmetic) proposals.

[^simd]: The interpreter uses `unsafe` only for optional, platform-specific SIMD optimizations.

[^threads]: Shared memory handles and blocking atomic wait/notify require `std`.

## Rust API

```toml
[dependencies]
tinywasm = "0.12.0-beta.2"
```

For the best performance, use a nightly version of Rust so TinyWasm can dispatch instructions with explicit tail calls.

```rust
use tinywasm::{ModuleInstance, Store};

fn main() -> tinywasm::Result<()> {
    let module = tinywasm::parse_bytes(include_bytes!("add.wasm"))?;
    let mut store = Store::default();
    let instance = ModuleInstance::instantiate(&mut store, &module, None)?;

    let add = instance.func::<(i32, i32), i32>(&store, "add")?;
    assert_eq!(add.call(&mut store, (2, 3))?, 5);
    Ok(())
}
```

`parse_bytes` translates Wasm into TinyWasm's own bytecode format. You can reuse the resulting module across stores or save it as a `.twasm` archive for later runs.[^archive]

[^archive]: `.twasm` archives are version-specific and skip WebAssembly validation. Only load archives from trusted sources.

See the [API docs](https://docs.rs/tinywasm) and [Cargo features](https://docs.rs/tinywasm/latest/tinywasm/#cargo-features).

## External host-call scheduling

Enable the `external-host-calls` Cargo feature to include this API. It is excluded from both
`default` and `full`; disabled builds do not compile the continuation driver or its public types.

`Function::call_resumable_with_host_calls` returns a `HostExecution` that stops before each
host callback. On `HostExecProgress::HostCall`, obtain `host_call()` and either `invoke()` the
registered synchronous callback or `complete(&results)` with externally produced values.
Dropping the pending-call view leaves the call waiting; resuming does not replay it.

An external adapter can own futures, register wakeups, and resume Wasm only when work is ready.
It must cancel that work when its invocation is dropped. `PendingHostCall::with_context` gives
the adapter access to host state and the calling module's exported memory and functions,
including blocking calls to canonical ABI realloc and post-return functions. Arguments remain
rooted across collection, and completion checks result types and store ownership.

Component parsing, canonical ABI lowering, resource tables, and task scheduling remain outside
the runtime. Each execution handle exclusively borrows its store; nested calls are synchronous.
This seam does not implement the WASI 0.3 component concurrency model. The existing synchronous
and fuel-only execution APIs use their existing drivers and dispatch paths.

## Command line

You can call the same `add` function from the [CLI](./crates/cli/README.md):

```sh
cargo +nightly install tinywasm-cli@0.12.0-beta.2
tinywasm run --invoke add add.wasm 2 3
```

To run a WASI Preview 1 program, omit `--invoke`:

```sh
tinywasm run app.wasm -- arg1 arg2
```

## Demos

- [Doom](./examples/doom) - Run the game in WebAssembly and handle input and graphics in Rust.
- [CPython](./crates/cli/README.md) - Run Python from the CLI

See the [examples directory](./examples) for more.

## License

Licensed under either of [Apache License, Version 2.0](./LICENSE-APACHE) or [MIT license](./LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in `tinywasm` by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
