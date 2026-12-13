# TinyWasm CLI

Use [TinyWasm](https://github.com/explodingcamera/tinywasm) to inspect a WebAssembly module, call an exported function, or run a WASI program.

For best performance, use nightly Rust.

```sh
cargo +nightly install tinywasm-cli

tinywasm inspect add.wasm
tinywasm run --invoke add add.wasm 2 3
tinywasm run app.wasm -- arg1 arg2

# Run CPython with WASI from an empty directory
curl -fsSL https://github.com/brettcannon/cpython-wasi-build/releases/download/v3.15.2/python-3.15.2-wasi_sdk-33.zip | bsdtar -xf -
tinywasm run --dir "$PWD/lib::/lib" --env PYTHONHOME=/ python.wasm -- -B -c 'import sys; print(sys.platform)'
```

Run `tinywasm --help` for the full list of commands.

## WASI Preview 1

WASI programs inherit standard input, output, and error. They start with no host directories or environment variables. Use `--dir HOST[::GUEST]` to share a directory and `--env NAME=VALUE` to set a variable. You can repeat both flags.
