# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

This release introduces accumulator registers and improves both instruction dispatch and memory access. On an AMD Ryzen 7 5800X with Rust nightly, tail calls, and SIMD, CoreMark scored 68% higher and execution benchmarks took 42% less time on average compared with 0.11.0.

### Breaking Changes

- Simplified and renamed trap variants, and moved host callback errors to `Error::HostFunction`, preserving their sources.
- Renamed the `simd-x86` Cargo feature to `simd-intrinsics`.
- Enabled `nightly` and `simd-intrinsics` by default. `full` is unchanged.
- Removed `resume_with_time_budget`. Use `resume_with_fuel` and application-managed deadlines.
- Stack limits now enforce `StackConfig::max_size` even when the allocation has spare capacity.
- Changed public bytecode/module types and the `.twasm` format. Regenerate archives created with 0.11.0.

### Added

- Added compact error diagnostics when the `debug` feature is disabled.
- Added initial WebAssembly threads support, including atomic wait/notify and cross-store shared memory with `MemoryShared`.
- Added an experimental C API in `tinywasm-c-api`.
- Added new `Memory::data` and `Memory::data_mut` methods for direct access to linear memory.
- Added `Function::from_func_ref` to resolve a function reference into a callable handle.
- Added `ParseLimits` to configure parse-time resource limits.
- Added `ParserOptions::with_checkpoint_interval` to configure how often execution checks its fuel budget.
- Added `nightly` to enable all supported nightly optimizations, with automatic compiler capability detection.
- Added nightly float intrinsics and portable Wasm math for `no_std`, removing the `libm` dependency.
- Added automatic WASI Preview 1 support to the CLI, with `--dir` for directory access and `--env` for guest environment variables.
- `Function::call_resumable_with_host_calls` and `HostExecution` for externally serviced host calls,
  with checked results, rooted arguments, and access to the calling module's context, behind the
  opt-in `external-host-calls` feature.
- Experimental numeric C continuations in `wasm_ext.h`, with a shared WAMR fixture and
  disabled-feature linked-artifact measurements. The shared fixtures also exercise guest GC
  and SIMD across suspension, cancellation and indirect host calls.

### Fixed

- Restore store state after a panic in a function call, allowing subsequent calls and preventing invalid resumption.
- Reject imported memories without a declared maximum when the importing module requires one.
- Fix `tinywasm-wasi` compilation on Windows.

## [0.11.0] - 2026-09-19

This release adds garbage collection and typed function reference support, single-pass parsing, and an optional tail-call dispatch backend. The internal instruction representation is now 8 bytes, down from 16, and pluggable memory backends were removed for performance reasons (however, `ResourceLimiter` was added to allow, reject, or trap memory allocation and growth requests).

### Breaking Changes

#### Functions and references

- `Function::call` and `Function::call_resumable` now write to caller-provided result slices. Untyped host callbacks also receive a result slice and return `Result<()>`.
- Creating a `HostFunction` no longer requires a `Store`. Definitions require `Send + Sync` and can be reused across stores.
- Module instantiation now borrows `Imports`, allowing the same imports to be reused.
- `HostFunction::ty` and `WasmFunction::ty` were removed. Use `Function::ty(&Store)` for runtime types.
- Function and managed reference handles are tied to their originating `Store`. Managed references keep their referents live, so `WasmValue` is no longer `Copy`.
- Nullable typed references use `Option<T>`, while bare typed references are non-null.
- `WasmTupleChain` was removed. Use direct tuples up to arity 20 or untyped functions for larger signatures.
- `ToWasmTypes` was renamed to `WasmTypes`, and `ToWasmType` was renamed to `WasmValueType`.
- Conversion traits now include `WasmTypes`, and `FromWasmValues::from_wasm_values` rejects unconsumed values directly.

#### Memory, tables, and stores

- Pluggable memory backends and `Config::with_trap_on_oom` were removed for performance reasons. Linear memory is always `Vec`-backed. Use `ResourceLimiter` to allow, reject, or trap memory allocation and growth requests.
- The `Memory`, `Table`, `Global`, and `Tag` constructors were renamed from `new` to `try_new`.
- Element types now use `RefType`, and module definitions use `TableDefinition { ty, init }`.
- `Table::grow` now returns `Result<Option<usize>>`, matching `Memory::grow`.
- `Store::id` now returns `u32`, and `ModuleInstanceAddr` was renamed to `ModuleInstanceId`.

#### Parser and archives

- `Parser::new` now takes `ParserOptions`. Use `Parser::default()` for default settings.
- `Parser::with_options` was removed.
- `ParserOptions::optimize_rewrite` was renamed to `ParserOptions::optimize`.
- `ParserOptions::parser_threads` was renamed to `ParserOptions::threads`.
- The `.twasm` format changed. Regenerate archives created by earlier TinyWasm versions.

### Added

- Optional store-owned host state through `Store::with_state`, `Store::state`, and `Store::state_mut`.
- Support for the typed function references, garbage collection, exception handling, and compact import section proposals.
- `ResourceLimiter` callbacks for memory and table allocation or growth.
- A default-enabled `validate` Cargo feature and a parser option to skip WebAssembly validation.
- Optional parse-time operand deduplication to reduce `.twasm` archive size.
- Optional `send` support for moving stores and store-local handles across threads.
- Optional portable atomic shared pointers and counters for targets without native compare-and-swap.
- Optional `nightly-tail-calls` backend using Rust's unstable explicit tail calls for interpreter dispatch.

### Changed

- Parsing now uses a single pass.
- Typed functions now support tuples up to arity 20 and `[u8; 16]` values for `v128`.
- Module types now use one recursive type space.
- Linear memory now uses contiguous `Vec`-backed storage.
- The internal instruction representation was reduced from 16 to 8 bytes.
- The minimum supported Rust version increased from 1.95 to 1.98.

### Fixed

- Failed instantiation now preserves complete element and data segment mappings for functions exposed through imported tables, and stops data initialization when element initialization traps.
- Stream parsing now bounds read increments instead of allocating declared section sizes up front, and retries interrupted reads.
- Reentrant host calls now enforce a separate depth limit based on the configured call-stack size instead of allowing unbounded native-stack recursion.
- Instantiation now rejects directly defined imports that contain handles from another `Store`.
- Tail calls to host functions now return directly to the caller frame.
- Memory64 bulk-memory operations and optimized stores now use the correct value-stack lanes.
- `memory.init` now performs correct bounds checks and operand lowering.
- Memory64 now uses the correct default limits and host-size conversions, including on 32-bit targets.

## [0.10.0] - 2026-07-24

**All Commits**: https://github.com/explodingcamera/tinywasm/compare/v0.9.1...v0.10.0

### Added

- Added `ParserOptions::validation` to optionally skip wasmparser validation.

### Changed

- Improved parser, lazy-memory, and interpreter performance.

### Fixed

- Fixed addressing and operand widths for 64-bit tables.
- Fixed branch stack shaping that could corrupt execution or panic (fixes [#47](https://github.com/explodingcamera/tinywasm/issues/47)).

### Breaking Changes

- The embedding API's `instantiate` / `start` / `start_func` no longer fall back to `_start` if the module has no start section. The CLI still uses `_start` as its default entry point (fixes [#46](https://github.com/explodingcamera/tinywasm/issues/46)).
- Removed the parser's `optimize_remove_nop` option and accessors.
- Changed public `Instruction` variants and the `.twasm` format. Existing archives must be regenerated.
- `TableType` limits now use `u64`. Use `TableType::new` or `TableType::new64` instead of struct literals.
- `ToWasmTypes` now uses an associated constant, and `wasm_types` returns `Cow`.
- `LinearMemory` now uses a single `usize` address and changed its fixed-width read/write signatures.

## [0.9.1] - 2026-06-29

**All Commits**: https://github.com/explodingcamera/tinywasm/compare/v0.9.0...v0.9.1

### Added

- Added blocking reentrant Wasm calls from host functions through `FuncContext::call` and `FuncContext::call_untyped`.

### Fixed

- Direct `Function::call` and `Function::call_resumable` calls during an active invocation now trap instead of corrupting the active call/value stacks. While this is technically a breaking change, it prevents stack corruption and is a necessary safety fix. Use `FuncContext::call` or `FuncContext::call_untyped` for reentrant calls instead.

## [0.9.0] - 2026-05-05

**All Commits**: https://github.com/explodingcamera/tinywasm/compare/v0.8.0...v0.9.0

This release is a major runtime and API rework. It adds support for several newer WebAssembly proposals, introduces the new `Engine` configuration API, rewrites large parts of execution and validation, and changes the internal `twasm` archive format. Benchmarks in the repository currently show roughly 30-90% improvement over 0.8.0 depending on workload and execution mode.

### Added

- Support for the `custom_page_sizes` proposal ([#22](https://github.com/explodingcamera/tinywasm/pull/22) by [@danielstuart14](https://github.com/danielstuart14))
- Support for the `tail_call`, `memory64`, `simd`, `relaxed_simd`, `wide_arithmetic`, and `extended_const` proposals ([#37](https://github.com/explodingcamera/tinywasm/pull/37), [#38](https://github.com/explodingcamera/tinywasm/pull/38), [#39](https://github.com/explodingcamera/tinywasm/pull/39))
- New `Engine` API (`tinywasm::Engine` and `engine::Config`) for runtime configuration
- Resumable execution APIs: `call_resumable`, `resume_with_fuel`, `resume_with_time_budget`, and `ExecProgress`
- Host-function fuel APIs: `FuncContext::charge_fuel` and `FuncContext::remaining_fuel`
- `engine::Config` support for fuel policy, stack sizing, memory backend selection, and trap-on-OOM behavior
- New feature flags: `canonicalize-nans`, `simd-x86`, `guest-debug`, `debug`, and `parallel-parser`
- Top-level parser re-exports behind the `parser` feature: `parse_bytes`, `parse_file`, and `parse_stream`
- Completely new `tinywasm` cli

### Changed

- `Store::new` now takes an `Engine`, use `Store::default()` for default settings.
- `ModuleInstance::func` now validates exact Wasm signatures at lookup time and fails immediately on mismatches.
- Stack and call-stack limits can now be defined with `engine::Config`
- Module-internal by-index inspection APIs are now gated behind `guest-debug`
- `Debug` implementations are now gated behind `debug`.
- MSRV increased to 1.95 and the crate now uses Rust 2024.
- `Error`, `Trap`, and `LinkingError` are now `#[non_exhaustive]`.
- `HostFunction::new`, `HostFunction::func`, and `HostFunction::typed` now require `&mut Store`, and `Imports::link_module` now takes a `ModuleInstance` instead of a raw module instance id.
- Cargo features were renamed from `tinywasm-parser` to `parser` and from `logging` to `log`.
- `Error::ParseError` was renamed to `Error::Parser`, and `Error::Twasm` was added.
- `FuncHandle` and `FuncHandleTyped` were renamed to `Function` and `FunctionTyped`, and module export lookups moved from `exported_*` to `func_untyped`, `func`, and `memory`.
- The `twasm` archive format is now based on postcard (backwards-incompatible with previous versions) (thanks [@dragonnn](https://github.com/dragonnn)).
- The interpreter was refactored around more superinstruction fusion, lower-overhead dispatch, typed-stack locals, jump-oriented lowering, and optional parallel parsing.

### Removed

- Cargo feature `simd` was removed.
- `RefNull` was removed and replaced with `FuncRef` and `ExternRef`.
- `tinywasm::interpreter` is no longer a public module.
- `InterpreterRuntime` and `TinyWasmValue` are no longer public API.
- `FuncHandle::name` was removed.
- Mutable `ModuleInstance` export lookup variants `memory_mut`, `table_mut`, `global_mut`, and `extern_item_mut` were removed.

### Fixed

- Fixed archive **no_std** support, which was broken in the previous release, and added tests to ensure it stays working.
- `ModuleInstance::memory` and `FuncContext::memory` now take a non-mut reference to self ([#41](https://github.com/explodingcamera/tinywasm/pull/41)).
- Untyped host functions now check return values correctly ([#27](https://github.com/explodingcamera/tinywasm/pull/27)) by [@WhaleKit](https://github.com/WhaleKit).
- `MemoryRefMut::copy_within(src, dst, len)` now follows its documented argument order.
- Imported tables created with `Extern::table(ty, init)` now honor the provided init value.
- Fixed unchecked memory offsets causing issues on 32-bit platforms.

### Migration Notes

- Replace `Store::new()` with `Store::default()` for default settings, or `Store::new(Engine::new(config))` for custom runtime configuration.
- Rename the cargo features `tinywasm-parser` to `parser` and `logging` to `log`.
- Rename `FuncHandle` to `Function` and `FuncHandleTyped` to `FunctionTyped`.
- Rename module export lookups from `exported_*` methods to `func`, `func_untyped`, and `memory`.
- Regenerate any pre-existing `twasm` archives, the format is not backwards compatible with earlier releases.

## [0.8.0] - 2024-08-29

**All Commits**: https://github.com/explodingcamera/tinywasm/compare/v0.7.0...v0.8.0

### Added

- Full support for Multi-Memory proposal
- Improved support for WebAssembly 2.0 features

### Changed

- Extern tables now correctly update their type after growing
- Increased MSRV to 1.80.0
- Simplify and optimize the interpreter loop
- Use a separate stack and locals for 32, 64 and 128 bit values and references (#21)
- Updated to latest `wasmparser` version
- Removed benchmarks comparing TinyWasm to other WebAssembly runtimes to reduce build dependencies
- Memory and Data Instances are no longer reference counted

## [0.7.0] - 2024-05-15

**All Commits**: https://github.com/explodingcamera/tinywasm/compare/v0.6.0...v0.7.0

### Changed

- Remove all unsafe code
- Refactor interpreter loop
- Optimize Call-frames
- Remove unnecessary reference counter data from store

## [0.6.1] - 2024-05-10

**All Commits**: https://github.com/explodingcamera/tinywasm/compare/v0.6.0...v0.6.1

### Changed

- Switched back to the original `wasmparser` crate, which recently added support for `no_std`
- Performance improvements
- Updated dependencies

## [0.6.0] - 2024-03-27

**All Commits**: https://github.com/explodingcamera/tinywasm/compare/v0.5.0...v0.6.0

### Added

- `Imports` and `Module` are now cloneable (#9)

### Changed

- Improved documentation and added more tests
- Tests can now be run on more targets (#11)
- Nightly version has been updated to fix broken builds in some cases (#12)
- Add `aarch64-apple-darwin` and `armv7-unknown-linux-gnueabihf` targets to CI (#12)

### Removed

- Removed the `EndFunc` instruction, as it was already covered by the `Return` instruction\
  This also fixes a weird bug that only occurred on certain nightly versions of Rust

## [0.5.0] - 2024-03-01

**All Commits**: https://github.com/explodingcamera/tinywasm/compare/v0.4.0...v0.5.0

### Added

- Added this `CHANGELOG.md` file to the project
- Added merged instructions for improved performance and reduced bytecode size

### Changed

- Now using a custom `wasmparser` fork
- Switched to a visitor pattern for parsing WebAssembly modules
- Reduced the overhead of control flow instructions
- Reduced the size of bytecode instructions
- Fixed issues on the latest nightly Rust compiler
- Simplified a lot of the internal macros

### Removed

- Removed duplicate internal code

## [0.4.0] - 2024-02-04

**All Commits**: https://github.com/explodingcamera/tinywasm/compare/v0.3.0...v0.4.0

### Added

- Added benchmarks for comparison with other WebAssembly runtimes
- Added support for pre-processing WebAssembly modules into tinywasm bytecode
- Improved examples and documentation
- Implemented the bulk memory operations proposal

### Changed

- Overall performance improvements

## [0.3.0] - 2024-01-26

**All Commits**: https://github.com/explodingcamera/tinywasm/compare/v0.2.0...v0.3.0

- Better trap handling
- Implement linker
- Element instantiation
- Table Operations
- FuncRefs
- Typesafe host functions
- Host function context
- Spec compliance improvements
- Wasm 2.0 testsuite
- Usage examples
- End-to-end tests
- Lots of bug fixes
- Full `no_std` support

## [0.2.0] - 2024-01-11

**All Commits**: https://github.com/explodingcamera/tinywasm/compare/v0.1.0...v0.2.0

- Support for `br_table`
- Memory trapping improvements
- Implicit function label scopes
- else Instructions
- All Memory instructions
- Imports
- Basic linking
- Globals
- Fix function addr resolution
- Reference Instructions
