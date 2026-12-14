# <b>`tinywasm-parser`</b>

`tinywasm-parser` parses WebAssembly binaries and translates them into [TinyWasm](https://docs.rs/tinywasm) bytecode.

## Parse a module

Use `parse_bytes`, `parse_file`, or `parse_stream` for the default settings. To change how the parser handles a module, pass `ParserOptions` to `Parser::new`:

```rust
use tinywasm_parser::{Parser, ParserOptions};

let options = ParserOptions::new().with_optimize(false);
let parser = Parser::new(options);
let module = parser.parse_module_bytes(include_bytes!("add.wasm"))?;
```

For untrusted modules, keep validation enabled and configure [`ParseLimits`](https://docs.rs/tinywasm-parser/latest/tinywasm_parser/struct.ParseLimits.html).

## Cargo features

The default features are `std`, `validate`, `parallel`, `debug`, and `log`.

- `std` enables parsing from files and streams.
- `validate` checks modules with `wasmparser` during parsing.
- `parallel` parses function bodies in parallel and enables `std`.
- `debug` enables detailed error messages.
- `log` enables logging through the `log` crate.
- `portable-atomic` supports targets without native atomic compare-and-swap.
