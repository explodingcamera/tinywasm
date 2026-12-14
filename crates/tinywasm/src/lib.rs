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

//! TinyWasm is a small, fast WebAssembly interpreter written in safe Rust.[^simd]
//! It fully supports WebAssembly 3.0, including WasmGC and SIMD, as well as the
//! threads, custom page sizes, and wide arithmetic proposals.
//!
//! You can embed TinyWasm in applications that use `std` or `no_std` with `alloc`.
//!
//! [^simd]: The interpreter uses `unsafe` only for optional, platform-specific SIMD optimizations.

#![cfg_attr(docsrs, feature(doc_cfg))]
//!
//! ## Getting started
//!
//! To call a WebAssembly function from Rust, parse the module, instantiate it in
//! a [`Store`], and look up the export by name. Here, `add` takes two `i32`
//! arguments and returns an `i32`.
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
//! The example passes `None` to [`ModuleInstance::instantiate`] because `add.wasm`
//! has no imports. To supply host functions, memories, tables, globals, tags, or
//! exports from other modules, register them in [`Imports`] and pass `Some(&imports)`.
//!
//! [`ModuleInstance::func`] checks the signature when you look up the export.
//! If you only know the signature at runtime, use [`ModuleInstance::func_untyped`]
//! and pass arguments as [`WasmValue`]s.
//!
//! See the [examples](https://github.com/explodingcamera/tinywasm/tree/next/examples)
//! for more ways to connect a module to its host.
//!
//! ## Stores and references
//!
//! You can instantiate the same [`Module`] in multiple stores. Each store owns
//! its runtime state. Passing a reference from one store to another returns
//! [`Trap::InvalidStore`]. In typed calls, `Option<T>` represents a nullable
//! reference. For untyped calls, use [`RefValue`].
//!
//! Handles such as [`StructRef`] and [`ExternRef`] keep the referenced object
//! alive. Once the last handle is dropped and the guest can no longer reach
//! the object, the garbage collector can reclaim it. Use [`Store::gc`] to
//! request a collection.
//!
//! ## Validation and resource limits
//!
//! When loading Wasm from an untrusted source, keep the `validate` feature and
//! `ParserOptions::validation` enabled. Both are on by default. Without validation,
//! malformed modules can cause a panic during instantiation or execution.
//!
//! Validation doesn't limit resource use. Set `parser::ParseLimits` to bound
//! input size and expansion during parsing. When creating an [`Engine`], use
//! [`engine::Config`] to set stack limits and attach a [`ResourceLimiter`]
//! to control memory growth, table growth, and GC allocations.
//!
//! To give control back to the host periodically, use [`Function::call_resumable`]
//! and [`FuncExecution::resume_with_fuel`]. By default, fuel counts interpreter
//! steps. If you have a deadline, check it between calls to `resume_with_fuel`.
//!
//! ## Precompiled modules
//!
//! TinyWasm translates Wasm into interpreter bytecode during parsing. With the
//! `archive` feature, you can save that bytecode with `Module::serialize_twasm`
//! and load it with `Module::try_from_twasm` on subsequent runs.
//!
//! Only load `.twasm` archives from trusted sources. The loader checks the header
//! and encoding but skips WebAssembly validation. Regenerate archives when you
//! upgrade to an incompatible bytecode version.
//!
//! ## Cargo features
//!
//! The default features are `full`, `std`, `nightly`, and `simd-intrinsics`.
//! For a `no_std` build, disable default features and enable the ones you need.
//! For example, an application that only loads `.twasm` archives can enable
//! `archive` alone to omit the parser and validator.
//!
//! ### Features included in `full`
//!
//! - **`parser`:** Parses WebAssembly binaries with `tinywasm-parser`.
//! - **`validate`:** Validates modules during parsing. Configure it with `parser::ParserOptions`.
//! - **`parallel-parser`:** Parses function bodies in parallel when `std` is enabled.
//! - **`archive`:** Reads and writes `.twasm` archives.
//! - **`state`:** Lets host callbacks access application state stored in a [`Store`].
//! - **`debug`:** Derives `Debug` for runtime types and enables detailed error messages.
//!
//! ### Other features
//!
//! - **`std`:** Enables parsing from files and streams, shared memory handles, and blocking atomic wait/notify across stores.
//! - **`nightly`:** Enables the nightly optimizations supported by your compiler.
//! - **`simd-intrinsics`:** Uses platform-specific SIMD instructions where available.
//! - **`send`:** Makes stores and store-local handles movable across threads.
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
#[cfg(feature = "external-host-calls")]
pub use func::{HostExecProgress, HostExecution, PendingHostCall};
pub use imports::*;
pub use instance::{ExternItem, ModuleInstance};
pub use reference::*;
pub use store::*;

#[cfg(feature = "diagnostics")]
pub mod diagnostics;
mod func;
mod imports;
mod instance;
mod reference;
mod shared;
mod store;

mod interpreter;
use interpreter::InterpreterRuntime;

/// Global configuration for the WebAssembly interpreter
pub mod engine;
pub use engine::{Engine, StackConfig};

#[cfg(feature = "parser")]
/// Re-export of [`tinywasm_parser`]. Requires `parser` feature.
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
