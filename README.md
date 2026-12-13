# <b>`tinywasm`</b>

[![Documentation](https://img.shields.io/badge/docs-latest-blue?style=flat-square)](https://docs.rs/tinywasm/latest/tinywasm/) [![Build](https://img.shields.io/github/actions/workflow/status/explodingcamera/tinywasm/test.yaml?branch=next&style=flat-square&label=build)](https://github.com/explodingcamera/tinywasm/actions/workflows/test.yaml?query=branch%3Anext) [![Crates.io](https://img.shields.io/crates/v/tinywasm.svg?logo=rust&style=flat-square)](https://crates.io/crates/tinywasm) [![License](https://img.shields.io/crates/l/tinywasm.svg?style=flat-square)](./LICENSE-APACHE)

TinyWasm is a small, fast WebAssembly interpreter written in safe Rust.[^simd] It fully supports WebAssembly 3.0, including [WasmGC](https://github.com/WebAssembly/gc) and [SIMD](https://github.com/WebAssembly/simd), as well as the [threads](https://github.com/WebAssembly/threads), [custom page sizes](https://github.com/WebAssembly/custom-page-sizes), and [wide arithmetic](https://github.com/WebAssembly/wide-arithmetic) proposals.

[^simd]: The interpreter uses `unsafe` only for optional, platform-specific SIMD optimizations.

## Rust API

```toml
[dependencies]
tinywasm = "0.12.0-beta.1"
```

For best performance, use nightly Rust, which lets TinyWasm dispatch instructions with explicit tail calls.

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

`parse_bytes` translates Wasm into TinyWasm's own bytecode. You can reuse the resulting module across stores or save it as a `.twasm` archive for later runs.

See the [API docs](https://docs.rs/tinywasm) and [Cargo features](https://docs.rs/tinywasm/latest/tinywasm/#cargo-features).

## Command line

You can call the same `add` function from the [CLI](./crates/cli/README.md):

```sh
cargo +nightly install tinywasm-cli
tinywasm run --invoke add add.wasm 2 3
```

To run a WASI Preview 1 program, omit `--invoke`:

```sh
tinywasm run app.wasm -- arg1 arg2
```

## Examples

- [Doom](./examples/doom) - Run the game in WebAssembly and handle input and graphics in Rust.
- [CPython](./crates/cli/README.md) - Run Python from the CLI

See the [examples directory](./examples) for more.

## Other WebAssembly runtimes

- [wasmi](https://github.com/wasmi-labs/wasmi) - Rust interpreter with `no_std` support
- [wasm3](https://github.com/wasm3/wasm3) - Lightweight interpreter written in C
- [wazero](https://wazero.io/) - Go runtime with no external dependencies or cgo requirement
- [WAMR](https://github.com/bytecodealliance/wasm-micro-runtime) - Embedded runtime with interpreter and ahead-of-time compilation support
- [Wasmtime](https://wasmtime.dev/) - Rust runtime with JIT compilation and Component Model support

## License

Licensed under either of [Apache License, Version 2.0](./LICENSE-APACHE) or [MIT license](./LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in `tinywasm` by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
