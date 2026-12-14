# <b>`tinywasm-cli`</b>

## Install

Use nightly Rust for best performance:

```sh
cargo +nightly install tinywasm-cli@0.12.0-beta.2
```

## Usage

```sh
tinywasm inspect add.wasm
tinywasm run --invoke add add.wasm 2 3
tinywasm run app.wasm -- arg1 arg2

# Run CPython with WASI from an empty directory
curl -fsSL https://github.com/brettcannon/cpython-wasi-build/releases/download/v3.15.2/python-3.15.2-wasi_sdk-33.zip | bsdtar -xf -
tinywasm run --dir "$PWD/lib::/lib" --env PYTHONHOME=/ python.wasm -- -B -c 'import sys; print(sys.platform)'
```

WASI Preview 1 programs inherit standard input, output, and error. Use `--dir` to share host directories and `--env` to set guest environment variables.

## Commands

```text
# Execute a WebAssembly module or call an exported function.
tinywasm run [--invoke EXPORT] [--dir HOST[::GUEST]]... [--env NAME=VALUE]... MODULE [ARG...]

# Compile a module to a .twasm archive.
tinywasm compile [-o OUTPUT | --output OUTPUT] [-f | --force] INPUT

# List a module's imports and exports.
tinywasm inspect MODULE

# Show the module's TinyWasm bytecode.
tinywasm dump MODULE

# Generate shell completions.
tinywasm completion SHELL

# Run WebAssembly spec scripts.
tinywasm wast [--fuel UNITS] PATH...
```

The `wast` command requires the `wast` Cargo feature. Global options are `--log-level LEVEL`, `-h` / `--help`, and `-V` / `--version`. Run `tinywasm <command> --help` for details.
