# <b>`tinywasm-types`</b>

`tinywasm-types` defines the modules, instructions, and values shared by [`tinywasm`](https://crates.io/crates/tinywasm) and [`tinywasm-parser`](https://crates.io/crates/tinywasm-parser).

If you embed the interpreter, use the types re-exported by `tinywasm`. Depend on `tinywasm-types` directly to work with parsed modules or `.twasm` archives without the runtime.

## API stability

The `tinywasm-types` API can change in any release. When you use these types through `tinywasm`, its compatibility policy applies.
