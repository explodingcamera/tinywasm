#![no_std]
#![doc(test(
    no_crate_inject,
    attr(deny(warnings, rust_2018_idioms), allow(dead_code, unused_assignments, unused_variables))
))]
#![warn(missing_docs, rust_2018_idioms, unreachable_pub)]
#![cfg_attr(tw_tail_calls, allow(incomplete_features))]
#![cfg_attr(tw_tail_calls, feature(explicit_tail_calls))]
#![cfg_attr(tw_tail_abi = "rust-preserve-none", feature(rust_preserve_none_cc))]
#![cfg_attr(tw_abort_immediate, feature(abort_immediate))]
#![cfg_attr(all(tw_core_float_math, not(feature = "std")), feature(core_float_math))]
#![cfg_attr(
    not(any(
        tw_simd_backend = "x86",
        tw_simd_backend = "neon",
        all(tw_tail_calls, target_arch = "aarch64", target_feature = "neon")
    )),
    forbid(unsafe_code)
)]
#![deny(unsafe_code)]
#![cfg_attr(docsrs, feature(doc_cfg))]

//! TinyWasm is a small, `no_std` compatible WebAssembly interpreter written in safe Rust.[^simd]
//! It fully supports WebAssembly 3.0, including [WasmGC] and [SIMD], as well as the
//! [threads][threads-proposal][^threads], [custom page sizes], and [wide arithmetic] proposals.
//!
//! [WasmGC]: https://github.com/WebAssembly/gc
//! [SIMD]: https://github.com/WebAssembly/simd
//! [threads-proposal]: https://github.com/WebAssembly/threads
//! [custom page sizes]: https://github.com/WebAssembly/custom-page-sizes
//! [wide arithmetic]: https://github.com/WebAssembly/wide-arithmetic
//!
//! [^simd]: The interpreter uses `unsafe` only for optional, platform-specific SIMD optimizations.
//! [^threads]: Shared memory handles and blocking atomic wait/notify require `std`.
//!
//! ## Getting started
//!
//! This example uses [`add.wasm`] to add two `i32` values from Rust.
//!
//! [`add.wasm`]: https://github.com/explodingcamera/tinywasm/blob/next/examples/wasm/add.wasm
//!
//! ```rust
//! # #[cfg(feature = "parser")]
//! # fn main() -> tinywasm::Result<()> {
//! use tinywasm::{ModuleInstance, Store};
//!
//! let module = tinywasm::parse_bytes(include_bytes!("../../../examples/wasm/add.wasm"))?;
//! let mut store = Store::default();
//! let instance = ModuleInstance::instantiate(&mut store, &module, None)?;
//!
//! let add = instance.func::<(i32, i32), i32>(&store, "add")?;
//! assert_eq!(add.call(&mut store, (2, 3))?, 5);
//! # Ok(())
//! # }
//! # #[cfg(not(feature = "parser"))]
//! # fn main() {}
//! ```
//!
//! The [examples directory] also shows how to [link two modules] and
//! [run a function with a fuel budget].
//!
//! [link two modules]: https://github.com/explodingcamera/tinywasm/blob/next/examples/linking.rs
//! [run a function with a fuel budget]: https://github.com/explodingcamera/tinywasm/blob/next/examples/resumable.rs
//! [examples directory]: https://github.com/explodingcamera/tinywasm/tree/next/examples
//!
//! ## Validation and resource limits
//!
//! When parsing Wasm from an untrusted source, keep the default validation
//! settings: leave the `validate` feature and
#![cfg_attr(
    feature = "parser",
    doc = "[`ParserOptions::validation`](parser::ParserOptions#structfield.validation) enabled."
)]
#![cfg_attr(not(feature = "parser"), doc = "`ParserOptions::validation` enabled.")]
//! This lets the parser reject invalid modules before you instantiate them.
#![cfg_attr(feature = "parser", doc = "\nTo bound the input the parser accepts, set [`parser::ParseLimits`].")]
#![cfg_attr(not(feature = "parser"), doc = "\nTo bound the input the parser accepts, set `parser::ParseLimits`.")]
//! You can set separate limits for execution through [`engine::Config`].
//!
//! ## Precompiled modules
#![cfg_attr(
    feature = "archive",
    doc = "To reuse a parsed [`Module`] across runs, save it as a `.twasm` archive\n\
           with [`Module::serialize_twasm`] and load it with [`Module::try_from_twasm`].[^archive]\n\
           Both methods require the `archive` feature."
)]
#![cfg_attr(
    not(feature = "archive"),
    doc = "Enable the `archive` feature to save a parsed [`Module`] as a `.twasm`\n\
           archive for later runs.[^archive]"
)]
//!
//! [^archive]: Load `.twasm` archives only from trusted sources. The loader checks
//!     the header and encoding but skips WebAssembly validation. Regenerate
//!     archives when you upgrade to an incompatible bytecode version.
//!
//! ## Cargo features
//!
//! TinyWasm enables `full`, `std`, `nightly`, and `simd-intrinsics` by default.
//! For a `no_std` build, set `default-features = false` and enable the features
//! you need.
//!
//! ### Features included in `full`
//!
//! - **`parser`:** Parses WebAssembly binaries with `tinywasm-parser`.
#![cfg_attr(
    feature = "parser",
    doc = "- **`validate`:** Validates modules during parsing. Configure it with [`parser::ParserOptions`]."
)]
#![cfg_attr(
    not(feature = "parser"),
    doc = "- **`validate`:** Validates modules during parsing. Configure it with `parser::ParserOptions`."
)]
//! - **`parallel-parser`:** Parses function bodies in parallel when `std` is enabled.
//! - **`archive`:** Reads and writes `.twasm` archives.
//! - **`state`:** Lets host callbacks access application state stored in a [`Store`].
//! - **`debug`:** Derives `Debug` for runtime types and enables detailed error messages.
//!
//! ### Other features
//!
//! - **`std`:** Adds shared memory handles and blocking atomic wait/notify across stores.
//!   With `parser`, it also lets you parse Wasm from files and streams.
//! - **`nightly`:** Enables the nightly optimizations supported by your compiler.
//!   For the best performance, use a nightly version of Rust so TinyWasm can
//!   dispatch instructions with explicit tail calls.
//! - **`simd-intrinsics`:** Uses platform-specific SIMD instructions where available.
//! - **`send`:** Lets you move stores and their handles between threads.
//! - **`portable-atomic`:** Supports targets without native atomic compare-and-swap.
//! - **`canonicalize-nans`:** Normalizes NaN results to a canonical NaN.
//! - **`guest-debug`:** Lets you inspect non-exported items by index with `*_by_index` methods.
//! - **`log`:** Enables logging through the `log` crate.

#[macro_use]
mod macros;
pub(crate) use macros::{UnwrapExt, invariant_violated};
mod std;
extern crate alloc;

#[cfg(all(not(feature = "portable-atomic"), not(target_has_atomic = "32")))]
compile_error!("tinywasm requires native 32-bit atomics; enable the `portable-atomic` feature");

// log for logging (optional).
#[cfg(feature = "log")]
#[expect(clippy::single_component_path_imports)]
use log;

// noop fallback if logging is disabled.
#[cfg(not(feature = "log"))]
pub(crate) mod log {
    macro_rules! debug    ( ($($tt:tt)*) => {{}} );
    pub(crate) use debug;
}

mod collections;
mod error;
pub use error::*;
pub use func::{
    ExecProgress, FromWasmValues, FuncContext, FuncExecution, FuncExecutionTyped, Function, FunctionTyped,
    HostFunction, HostFunctionCallback, IntoWasmValues, WasmTypes, WasmValueType,
};
pub use imports::*;
pub use instance::{ExternItem, ModuleInstance};
pub use reference::*;
pub use store::*;

mod func;
mod imports;
mod instance;
mod reference;
mod shared;
mod store;

mod interpreter;
use interpreter::InterpreterRuntime;

/// Configuration shared by WebAssembly stores.
pub mod engine;
pub use engine::{Engine, StackConfig};

#[cfg(feature = "parser")]
/// Parse WebAssembly into TinyWasm modules. Requires the `parser` feature.
pub mod parser {
    pub use tinywasm_parser::*;
}

#[cfg(feature = "parser")]
pub use parser::parse_bytes;
#[cfg(all(feature = "parser", feature = "std"))]
pub use parser::{parse_file, parse_stream};

/// Re-export of [`tinywasm_types`].
pub mod types {
    pub use crate::{AnyRef, ArrayRef, EqRef, ExnRef, ExternRef, FuncRef, I31Ref, RefValue, StructRef, WasmValue};
    pub use tinywasm_types::*;
}

pub use tinywasm_types::Module;
