#![doc(test(
    no_crate_inject,
    attr(deny(warnings, rust_2018_idioms), allow(dead_code, unused_assignments, unused_variables))
))]
#![warn(rust_2018_idioms, unreachable_pub)]
#![no_std]
#![deny(unsafe_code)]

//! Modules, instructions, and values shared by [`tinywasm`](https://docs.rs/tinywasm)
//! and [`tinywasm-parser`](https://docs.rs/tinywasm-parser).

extern crate alloc;
use alloc::boxed::Box;
use core::ops::{Deref, Range};

#[cfg(all(not(feature = "portable-atomic"), not(target_has_atomic = "ptr")))]
compile_error!(
    "this target does not support atomic operations, enable the `portable-atomic` feature to use `portable-atomic`"
);

/// An atomically reference-counted pointer.
#[cfg(not(feature = "portable-atomic"))]
pub use alloc::sync::Arc as Shared;
/// A non-owning pointer paired with [`Shared`].
#[cfg(not(feature = "portable-atomic"))]
pub use alloc::sync::Weak as WeakShared;
/// An atomically reference-counted pointer.
#[cfg(feature = "portable-atomic")]
pub use portable_atomic_util::Arc as Shared;
/// A non-owning pointer paired with [`Shared`].
#[cfg(feature = "portable-atomic")]
pub use portable_atomic_util::Weak as WeakShared;

// Memory defaults
const MEM_PAGE_SIZE: u64 = 65536;
const fn max_page_count(arch: MemoryArch, page_size: u64) -> u64 {
    match arch {
        MemoryArch::I32 => (1u64 << 32) / page_size,
        MemoryArch::I64 => u64::MAX / page_size,
    }
}

mod instructions;
mod operands;
mod operations;
mod reference;
mod types;
mod value;
pub use instructions::*;
pub use operands::*;
pub use operations::*;
pub use reference::*;
pub use types::*;
pub use value::*;

#[cfg(feature = "archive")]
pub mod archive;

#[cfg(not(feature = "archive"))]
pub mod archive {
    #[derive(Debug, PartialEq, Eq)]
    pub enum TwasmError {}
    impl core::fmt::Display for TwasmError {
        fn fmt(&self, _: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            Err(core::fmt::Error)
        }
    }
    impl core::error::Error for TwasmError {}
}

/// A WebAssembly module translated to TinyWasm bytecode.
///
/// Because a store holds the runtime state of its instances, you can reuse a
/// `Module` across stores without having to parse the Wasm again.
///
/// The parser validates Wasm by default. Loading a `.twasm` archive skips
/// validation, so load archives only from sources you trust.
///
/// See <https://webassembly.github.io/spec/core/syntax/modules.html#syntax-module>
#[derive(Clone, Default, PartialEq)]
#[cfg_attr(feature = "debug", derive(Debug))]
#[cfg_attr(feature = "archive", derive(serde::Serialize, serde::Deserialize))]
pub struct Module(Shared<ModuleInner>);

impl From<ModuleInner> for Module {
    fn from(inner: ModuleInner) -> Self {
        Self(Shared::new(inner))
    }
}

impl Deref for Module {
    type Target = ModuleInner;

    fn deref(&self) -> &ModuleInner {
        &self.0
    }
}

#[doc(hidden)]
#[derive(Clone, Default, PartialEq)]
#[cfg_attr(feature = "debug", derive(Debug))]
#[cfg_attr(feature = "archive", derive(serde::Serialize, serde::Deserialize))]
pub struct ModuleInner {
    /// Optional address of the start function
    ///
    /// Corresponds to the `start` section of the original WebAssembly module.
    pub start_func: Option<FuncAddr>,

    /// Optimized WebAssembly functions
    ///
    /// Contains data from to the `code`, `func`, and `type` sections of the original WebAssembly module.
    pub funcs: Box<[Shared<WasmFunction>]>,

    /// The dense type definitions, indexed by `TypeAddr`.
    ///
    /// Corresponds to the `type` section of the original WebAssembly module.
    pub types: TypeSection,

    /// Function index to type index mapping in module index space, including imports.
    pub func_type_idxs: Box<[TypeAddr]>,

    /// Exported items of the WebAssembly module.
    ///
    /// Corresponds to the `export` section of the original WebAssembly module.
    pub exports: Shared<[Export]>,

    /// Global components of the WebAssembly module.
    ///
    /// Corresponds to the `global` section of the original WebAssembly module.
    pub globals: Box<[Global]>,

    /// Table components of the WebAssembly module used to initialize tables.
    ///
    /// Corresponds to the `table` section of the original WebAssembly module.
    pub tables: Box<[TableDefinition]>,

    /// Memory components of the WebAssembly module used to initialize memories.
    ///
    /// Corresponds to the `memory` section of the original WebAssembly module.
    pub memory_types: Box<[MemoryType]>,

    /// Whether instantiation should omit unexported local memories that guest code cannot access.
    pub skip_local_memory_allocation: bool,

    /// Tag components of the WebAssembly module.
    ///
    /// Corresponds to the `tag` section of the original WebAssembly module.
    pub tags: Box<[TagType]>,

    /// Imports of the WebAssembly module.
    ///
    /// Corresponds to the `import` section of the original WebAssembly module.
    pub imports: Box<[Import]>,

    /// Data segments of the WebAssembly module.
    ///
    /// Corresponds to the `data` section of the original WebAssembly module.
    pub data: Box<[Data]>,

    /// Element segments of the WebAssembly module.
    ///
    /// Corresponds to the `elem` section of the original WebAssembly module.
    pub elements: Box<[Element]>,
}

impl Module {
    /// Returns an iterator over the module's import descriptors.
    ///
    /// The returned data mirrors the module's import section and preserves order.
    pub fn imports(&self) -> impl Iterator<Item = ModuleImport<'_>> {
        self.0.imports.iter().filter_map(|import| {
            let ty = match &import.kind {
                ImportKind::Function(type_idx) => Some(ImportType::Func(self.0.types.get(*type_idx)?.as_func()?)),
                ImportKind::Table(table_ty) => Some(ImportType::Table(table_ty)),
                ImportKind::Memory(memory_ty) => Some(ImportType::Memory(memory_ty)),
                ImportKind::Global(global_ty) => Some(ImportType::Global(global_ty)),
                ImportKind::Tag(tag_ty) => Some(ImportType::Tag(self.0.types.get(tag_ty.type_idx)?.as_func()?)),
            }?;

            Some(ModuleImport { module: import.module.as_ref(), name: import.name.as_ref(), ty })
        })
    }

    /// Returns an iterator over the module's export descriptors.
    ///
    /// The returned data mirrors the module's export section and preserves order.
    pub fn exports(&self) -> impl Iterator<Item = ModuleExport<'_>> {
        fn imported_count(module: &ModuleInner, kind: ExternalKind) -> usize {
            module
                .imports
                .iter()
                .filter(|import| {
                    matches!(
                        (kind, &import.kind),
                        (ExternalKind::Func, ImportKind::Function(_))
                            | (ExternalKind::Table, ImportKind::Table(_))
                            | (ExternalKind::Memory, ImportKind::Memory(_))
                            | (ExternalKind::Global, ImportKind::Global(_))
                            | (ExternalKind::Tag, ImportKind::Tag(_))
                    )
                })
                .count()
        }

        fn imported_type(module: &ModuleInner, kind: ExternalKind, index: usize) -> Option<ExportType<'_>> {
            let mut imports = module.imports.iter().filter(|import| {
                matches!(
                    (kind, &import.kind),
                    (ExternalKind::Func, ImportKind::Function(_))
                        | (ExternalKind::Table, ImportKind::Table(_))
                        | (ExternalKind::Memory, ImportKind::Memory(_))
                        | (ExternalKind::Global, ImportKind::Global(_))
                        | (ExternalKind::Tag, ImportKind::Tag(_))
                )
            });
            let import = imports.nth(index)?;

            match &import.kind {
                ImportKind::Function(type_idx) => Some(ExportType::Func(module.types.get(*type_idx)?.as_func()?)),
                ImportKind::Table(table_ty) => Some(ExportType::Table(table_ty)),
                ImportKind::Memory(memory_ty) => Some(ExportType::Memory(memory_ty)),
                ImportKind::Global(global_ty) => Some(ExportType::Global(global_ty)),
                ImportKind::Tag(tag_ty) => Some(ExportType::Tag(module.types.get(tag_ty.type_idx)?.as_func()?)),
            }
        }

        self.0.exports.iter().filter_map(move |export| {
            let idx = export.index as usize;
            let ty = match export.kind {
                ExternalKind::Func => {
                    let imported_funcs = imported_count(&self.0, ExternalKind::Func);
                    if idx < imported_funcs {
                        imported_type(&self.0, ExternalKind::Func, idx)?
                    } else {
                        let type_idx = *self.0.func_type_idxs.get(idx)?;
                        ExportType::Func(self.0.types.get(type_idx)?.as_func()?)
                    }
                }
                ExternalKind::Table => {
                    let imported_tables = imported_count(&self.0, ExternalKind::Table);
                    if idx < imported_tables {
                        imported_type(&self.0, ExternalKind::Table, idx)?
                    } else {
                        ExportType::Table(&self.0.tables.get(idx - imported_tables)?.ty)
                    }
                }
                ExternalKind::Memory => {
                    let imported_memories = imported_count(&self.0, ExternalKind::Memory);
                    if idx < imported_memories {
                        imported_type(&self.0, ExternalKind::Memory, idx)?
                    } else {
                        ExportType::Memory(self.0.memory_types.get(idx - imported_memories)?)
                    }
                }
                ExternalKind::Global => {
                    let imported_globals = imported_count(&self.0, ExternalKind::Global);
                    if idx < imported_globals {
                        imported_type(&self.0, ExternalKind::Global, idx)?
                    } else {
                        ExportType::Global(&self.0.globals.get(idx - imported_globals)?.ty)
                    }
                }
                ExternalKind::Tag => {
                    let imported_tags = imported_count(&self.0, ExternalKind::Tag);
                    if idx < imported_tags {
                        imported_type(&self.0, ExternalKind::Tag, idx)?
                    } else {
                        let tag_ty = self.0.tags.get(idx - imported_tags)?;
                        ExportType::Tag(self.0.types.get(tag_ty.type_idx)?.as_func()?)
                    }
                }
            };

            Some(ModuleExport { name: export.name.as_ref(), ty })
        })
    }
}

/// The name and declared type of an export
///
/// See <https://webassembly.github.io/spec/core/syntax/modules.html#syntax-export>.
pub struct ModuleExport<'a> {
    /// Export name.
    pub name: &'a str,
    /// Export type.
    pub ty: ExportType<'a>,
}

/// The module name, item name, and required type of a WebAssembly import.
///
/// See <https://webassembly.github.io/spec/core/syntax/modules.html#syntax-import>.
pub struct ModuleImport<'a> {
    /// The module name requested by the import, such as `"host"`.
    pub module: &'a str,
    /// Import name.
    pub name: &'a str,
    /// Import type.
    pub ty: ImportType<'a>,
}

/// The type a WebAssembly import requires.
///
/// See <https://webassembly.github.io/spec/core/syntax/modules.html#syntax-importdesc>.
#[cfg_attr(feature = "debug", derive(Debug))]
pub enum ImportType<'a> {
    /// Imported function type.
    Func(&'a FuncType),
    /// Imported table type.
    Table(&'a TableType),
    /// Imported memory type.
    Memory(&'a MemoryType),
    /// Imported global type.
    Global(&'a GlobalType),
    /// Imported tag type.
    Tag(&'a FuncType),
}

/// The declared type of a WebAssembly export.
///
/// See <https://webassembly.github.io/spec/core/syntax/types.html#syntax-externtype>.
#[cfg_attr(feature = "debug", derive(Debug))]
pub enum ExportType<'a> {
    /// Exported function type.
    Func(&'a FuncType),
    /// Exported table type.
    Table(&'a TableType),
    /// Exported memory type.
    Memory(&'a MemoryType),
    /// Exported global type.
    Global(&'a GlobalType),
    /// Exported tag type.
    Tag(&'a FuncType),
}

/// The kind of WebAssembly item named by an import or export.
///
/// See <https://webassembly.github.io/spec/core/syntax/types.html#external-types>
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "debug", derive(Debug))]
#[cfg_attr(feature = "archive", derive(serde::Serialize, serde::Deserialize))]
pub enum ExternalKind {
    /// A WebAssembly Function.
    Func,
    /// A WebAssembly Table.
    Table,
    /// A WebAssembly Memory.
    Memory,
    /// A WebAssembly Global.
    Global,
    /// A WebAssembly Tag.
    Tag,
}

/// A WebAssembly Address.
///
/// These are indexes into the respective stores.
///
/// See <https://webassembly.github.io/spec/core/exec/runtime.html#addresses>
pub type Addr = u32;

// aliases for clarity
pub type FuncAddr = Addr;
pub type TableAddr = Addr;
pub type MemAddr = Addr;
pub type GlobalAddr = Addr;
pub type TagAddr = Addr;
pub type ElemAddr = Addr;
pub type DataAddr = Addr;

// additional internal addresses
/// A function index in a WebAssembly module's function index space.
///
/// This remains module-local until instantiation resolves it to a [`FuncAddr`].
///
/// See <https://webassembly.github.io/spec/core/syntax/modules.html#syntax-funcidx>.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "debug", derive(Debug))]
#[cfg_attr(feature = "archive", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "archive", serde(transparent))]
pub struct ModuleFuncIdx(u32);

impl ModuleFuncIdx {
    /// Creates a module-local function index.
    #[inline]
    pub const fn new(index: u32) -> Self {
        Self(index)
    }

    /// Returns the module-local function index.
    #[inline]
    pub const fn index(self) -> u32 {
        self.0
    }
}

/// A type index, relative to a module before instantiation and to a store afterward.
///
/// See <https://webassembly.github.io/spec/core/syntax/modules.html#syntax-typeidx>
/// for module-local indices.
pub type TypeAddr = Addr;
pub type LocalAddr = u16; // there can't be more than 50.000 locals in a function
pub type ModuleInstanceId = Addr;

/// The store address of a WebAssembly external value, with its kind.
///
/// See <https://webassembly.github.io/spec/core/exec/runtime.html#external-addresses>.
#[derive(Clone)]
#[cfg_attr(feature = "debug", derive(Debug))]
pub enum ExternVal {
    Func(FuncAddr),
    Table(TableAddr),
    Memory(MemAddr),
    Global(GlobalAddr),
    Tag(TagAddr),
}

impl ExternVal {
    #[inline]
    pub const fn kind(&self) -> ExternalKind {
        match self {
            Self::Func(_) => ExternalKind::Func,
            Self::Table(_) => ExternalKind::Table,
            Self::Memory(_) => ExternalKind::Memory,
            Self::Global(_) => ExternalKind::Global,
            Self::Tag(_) => ExternalKind::Tag,
        }
    }

    #[inline]
    pub const fn new(kind: ExternalKind, addr: Addr) -> Self {
        match kind {
            ExternalKind::Func => Self::Func(addr),
            ExternalKind::Table => Self::Table(addr),
            ExternalKind::Memory => Self::Memory(addr),
            ExternalKind::Global => Self::Global(addr),
            ExternalKind::Tag => Self::Tag(addr),
        }
    }
}

/// The physical storage lane used by a [`WasmType`].
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "debug", derive(Debug))]
pub enum ValueLane {
    /// A 32-bit value or reference.
    S32,
    /// A 64-bit value.
    S64,
    /// A 128-bit SIMD value.
    S128,
}

impl ValueLane {
    /// Selects one of three values based on this lane.
    pub fn select<T>(self, s32: T, s64: T, s128: T) -> T {
        match self {
            Self::S32 => s32,
            Self::S64 => s64,
            Self::S128 => s128,
        }
    }
}

/// A set of physical operand lanes.
#[derive(Default, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "debug", derive(Debug))]
pub struct ValueLanes(u8);

impl ValueLanes {
    /// No operand lanes.
    pub const EMPTY: Self = Self(0);

    /// Includes a lane in the set.
    pub const fn with(self, lane: ValueLane) -> Self {
        Self(self.0 | (1 << lane as u8))
    }

    /// Returns whether the set includes a lane.
    pub const fn contains(self, lane: ValueLane) -> bool {
        self.0 & (1 << lane as u8) != 0
    }
}

impl From<&WasmType> for ValueLane {
    fn from(ty: &WasmType) -> Self {
        match ty {
            WasmType::I32 | WasmType::F32 | WasmType::Ref(_) => Self::S32,
            WasmType::I64 | WasmType::F64 => Self::S64,
            WasmType::V128 => Self::S128,
        }
    }
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "debug", derive(Debug))]
#[cfg_attr(feature = "archive", derive(serde::Serialize, serde::Deserialize))]
pub struct ValueCounts {
    pub c32: u16,
    pub c64: u16,
    pub c128: u16,
}

impl ValueCounts {
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.c32 == 0 && self.c64 == 0 && self.c128 == 0
    }
}

impl<'a> FromIterator<&'a WasmType> for ValueCounts {
    #[inline]
    fn from_iter<I: IntoIterator<Item = &'a WasmType>>(iter: I) -> Self {
        let mut counts = Self::default();

        for ty in iter {
            match ValueLane::from(ty) {
                ValueLane::S32 => counts.c32 += 1,
                ValueLane::S64 => counts.c64 += 1,
                ValueLane::S128 => counts.c128 += 1,
            }
        }
        counts
    }
}

/// A lowered WebAssembly function body
///
/// See <https://webassembly.github.io/spec/core/syntax/modules.html#syntax-func>.
#[derive(Clone, PartialEq, Default)]
#[cfg_attr(feature = "debug", derive(Debug))]
#[cfg_attr(feature = "archive", derive(serde::Serialize, serde::Deserialize))]
pub struct WasmFunction {
    pub instructions: Box<[Instruction]>,
    pub data: WasmFunctionData,
    pub locals: ValueCounts,
    pub params: ValueCounts,
    pub results: ValueCounts,
    /// The highest operand stack the body reaches in each lane, on top of its locals.
    pub max_stack: ValueCounts,
}

#[derive(Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "debug", derive(Debug))]
#[cfg_attr(feature = "archive", derive(serde::Serialize, serde::Deserialize))]
pub struct WasmFunctionData {
    pub operands64: Box<[Operand64]>,
    pub operands128: Box<[Operand128]>,
    pub branch_table_targets: Box<[u32]>,
    pub exception_handlers: Box<[ExceptionHandler]>,
}

/// A WebAssembly Module Export
///
/// See <https://webassembly.github.io/spec/core/syntax/modules.html#syntax-export>.
#[derive(Clone, PartialEq, Eq)]
#[cfg_attr(feature = "debug", derive(Debug))]
#[cfg_attr(feature = "archive", derive(serde::Serialize, serde::Deserialize))]
pub struct Export {
    /// The name of the export.
    pub name: Box<str>,
    /// The kind of the export.
    pub kind: ExternalKind,
    /// The index of the exported item.
    pub index: u32,
}

/// A global definition
///
/// See <https://webassembly.github.io/spec/core/syntax/modules.html#syntax-global>.
#[derive(Clone, PartialEq)]
#[cfg_attr(feature = "debug", derive(Debug))]
#[cfg_attr(feature = "archive", derive(serde::Serialize, serde::Deserialize))]
pub struct Global {
    pub ty: GlobalType,
    pub init: Box<[ConstInstruction]>,
}

/// A WebAssembly global type.
///
/// See <https://webassembly.github.io/spec/core/syntax/types.html#syntax-globaltype>
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "debug", derive(Debug))]
#[cfg_attr(feature = "archive", derive(serde::Serialize, serde::Deserialize))]
pub struct GlobalType {
    pub mutable: bool,
    pub ty: WasmType,
}

impl GlobalType {
    /// Create a new global type.
    pub const fn new(ty: WasmType, mutable: bool) -> Self {
        Self { mutable, ty }
    }

    /// Set a different value type.
    pub const fn with_ty(mut self, ty: WasmType) -> Self {
        self.ty = ty;
        self
    }

    /// Set global mutability.
    pub const fn with_mutable(mut self, mutable: bool) -> Self {
        self.mutable = mutable;
        self
    }
}

impl Default for GlobalType {
    fn default() -> Self {
        Self::new(WasmType::I32, false)
    }
}

/// A WebAssembly table type.
///
/// Table sizes count elements. Use [`Self::new`] for a table with 32-bit
/// indices or [`Self::new64`] for one with 64-bit indices.
///
/// See <https://webassembly.github.io/spec/core/syntax/types.html#syntax-tabletype>.
#[derive(Copy, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "debug", derive(Debug))]
#[cfg_attr(feature = "archive", derive(serde::Serialize, serde::Deserialize))]
pub struct TableType {
    arch: MemoryArch,
    /// The kind of reference the table holds.
    pub element_type: RefType,
    /// The number of elements the table starts with.
    pub size_initial: u64,
    /// The declared maximum number of elements, or `None` if omitted.
    pub size_max: Option<u64>,
}

/// A table definition with an optional initializer for its entries.
///
/// See <https://webassembly.github.io/spec/core/syntax/modules.html#syntax-table>.
#[derive(Clone, PartialEq)]
#[cfg_attr(feature = "debug", derive(Debug))]
#[cfg_attr(feature = "archive", derive(serde::Serialize, serde::Deserialize))]
pub struct TableDefinition {
    pub ty: TableType,
    pub init: Option<Box<[ConstInstruction]>>,
}

impl TableType {
    pub const fn empty() -> Self {
        Self::new(RefType::FUNCREF, 0, None)
    }

    /// Create a table with 32-bit indices.
    pub const fn new(element_type: RefType, size_initial: u64, size_max: Option<u64>) -> Self {
        Self { arch: MemoryArch::I32, element_type, size_initial, size_max }
    }

    /// Create a table with 64-bit indices.
    pub const fn new64(element_type: RefType, size_initial: u64, size_max: Option<u64>) -> Self {
        Self { arch: MemoryArch::I64, element_type, size_initial, size_max }
    }

    #[inline]
    pub const fn arch(&self) -> MemoryArch {
        self.arch
    }
}

/// The address width, page size, and page limits of a WebAssembly linear memory.
///
/// Memory limits count pages, which are 64 KiB by default. If a memory has no
/// declared maximum, [`Self::page_count_max`] uses the limit for its address
/// width and page size. Use [`Self::page_count_max_declared`] when you need to
/// tell whether the module declared a maximum.
///
/// ```
/// use tinywasm_types::MemoryType;
///
/// let memory = MemoryType::default().with_page_count_initial(2);
/// assert_eq!(memory.page_count_initial() * memory.page_size(), 128 * 1024);
/// assert_eq!(memory.page_count_max_declared(), None);
/// assert_eq!(memory.page_count_max(), 65_536);
/// ```
///
/// See <https://webassembly.github.io/spec/core/syntax/types.html#syntax-memtype>.
#[derive(Copy, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "debug", derive(Debug))]
#[cfg_attr(feature = "archive", derive(serde::Serialize, serde::Deserialize))]
pub struct MemoryType {
    arch: MemoryArch,
    page_count_initial: u64,
    page_count_max: Option<u64>,
    page_size: Option<u64>,
    shared: bool,
}

impl MemoryType {
    /// Create a new memory type.
    pub const fn new(
        arch: MemoryArch,
        page_count_initial: u64,
        page_count_max: Option<u64>,
        page_size: Option<u64>,
    ) -> Self {
        Self { arch, page_count_initial, page_count_max, page_size, shared: false }
    }

    /// Whether this memory is shared.
    pub const fn shared(&self) -> bool {
        self.shared
    }

    /// Sets whether this memory is shared.
    pub const fn with_shared(mut self, shared: bool) -> Self {
        self.shared = shared;
        self
    }

    #[inline]
    pub const fn arch(&self) -> MemoryArch {
        self.arch
    }

    #[inline]
    pub const fn page_count_initial(&self) -> u64 {
        self.page_count_initial
    }

    /// The declared maximum page count, or the limit for this address width
    /// and page size if no maximum was declared.
    #[inline]
    pub const fn page_count_max(&self) -> u64 {
        if let Some(page_count_max) = self.page_count_max {
            page_count_max
        } else {
            max_page_count(self.arch, self.page_size())
        }
    }

    /// Returns the declared maximum page count, or `None` if no maximum was declared.
    #[inline]
    pub const fn page_count_max_declared(&self) -> Option<u64> {
        self.page_count_max
    }

    /// The size of one memory page in bytes.
    #[inline]
    pub const fn page_size(&self) -> u64 {
        if let Some(page_size) = self.page_size { page_size } else { MEM_PAGE_SIZE }
    }

    /// Set a different memory architecture.
    pub const fn with_arch(mut self, arch: MemoryArch) -> Self {
        self.arch = arch;
        self
    }

    /// Set a different initial page count.
    pub const fn with_page_count_initial(mut self, page_count_initial: u64) -> Self {
        self.page_count_initial = page_count_initial;
        self
    }

    /// Set a different maximum page count.
    pub const fn with_page_count_max(mut self, page_count_max: Option<u64>) -> Self {
        self.page_count_max = page_count_max;
        self
    }

    /// Set a different page size.
    pub const fn with_page_size(mut self, page_size: Option<u64>) -> Self {
        self.page_size = page_size;
        self
    }
}

impl Default for MemoryType {
    fn default() -> Self {
        Self::new(MemoryArch::I32, 0, None, None)
    }
}

/// The width of a WebAssembly memory address or table index.
///
/// See <https://webassembly.github.io/spec/core/syntax/types.html#syntax-addrtype>.
#[derive(Copy, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "debug", derive(Debug))]
#[cfg_attr(feature = "archive", derive(serde::Serialize, serde::Deserialize))]
pub enum MemoryArch {
    /// Uses `i32` operands for addresses or indices.
    I32,
    /// Uses `i64` operands for addresses or indices.
    I64,
}

/// A WebAssembly tag type.
///
/// See <https://webassembly.github.io/spec/core/syntax/types.html#syntax-tagtype>
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "debug", derive(Debug))]
#[cfg_attr(feature = "archive", derive(serde::Serialize, serde::Deserialize))]
pub struct TagType {
    /// The module-local function type index used by this tag.
    pub type_idx: TypeAddr,
}

impl TagType {
    /// Creates a tag type from a module-local function type index.
    pub const fn new(type_idx: TypeAddr) -> Self {
        Self { type_idx }
    }
}

/// An import declaration as stored in a parsed module.
///
/// See <https://webassembly.github.io/spec/core/syntax/modules.html#syntax-import>.
#[derive(Clone, PartialEq, Eq)]
#[cfg_attr(feature = "debug", derive(Debug))]
#[cfg_attr(feature = "archive", derive(serde::Serialize, serde::Deserialize))]
pub struct Import {
    pub module: Box<str>,
    pub name: Box<str>,
    pub kind: ImportKind,
}

/// The kind and type expected by an import declaration.
///
/// See <https://webassembly.github.io/spec/core/syntax/modules.html#syntax-importdesc>.
#[derive(Clone, PartialEq, Eq)]
#[cfg_attr(feature = "debug", derive(Debug))]
#[cfg_attr(feature = "archive", derive(serde::Serialize, serde::Deserialize))]
pub enum ImportKind {
    Function(TypeAddr),
    Table(TableType),
    Memory(MemoryType),
    Global(GlobalType),
    Tag(TagType),
}

impl From<&ImportKind> for ExternalKind {
    fn from(kind: &ImportKind) -> Self {
        match kind {
            ImportKind::Function(_) => Self::Func,
            ImportKind::Table(_) => Self::Table,
            ImportKind::Memory(_) => Self::Memory,
            ImportKind::Global(_) => Self::Global,
            ImportKind::Tag(_) => Self::Tag,
        }
    }
}

/// A data segment containing bytes for linear memory.
///
/// See <https://webassembly.github.io/spec/core/syntax/modules.html#syntax-data>.
#[derive(Clone, PartialEq)]
#[cfg_attr(feature = "debug", derive(Debug))]
#[cfg_attr(feature = "archive", derive(serde::Serialize, serde::Deserialize))]
pub struct Data {
    pub data: Shared<[u8]>,
    pub range: Range<u64>,
    pub kind: DataKind,
}

/// Whether a data segment initializes memory during instantiation or is
/// available to copy later.
///
/// See <https://webassembly.github.io/spec/core/syntax/modules.html#syntax-datamode>.
#[derive(Clone, PartialEq)]
#[cfg_attr(feature = "debug", derive(Debug))]
#[cfg_attr(feature = "archive", derive(serde::Serialize, serde::Deserialize))]
pub enum DataKind {
    Active { mem: MemAddr, offset: Box<[ConstInstruction]> },
    Passive,
}

/// An element segment containing reference initializers.
///
/// See <https://webassembly.github.io/spec/core/syntax/modules.html#syntax-elem>.
#[derive(Clone, PartialEq)]
#[cfg_attr(feature = "debug", derive(Debug))]
#[cfg_attr(feature = "archive", derive(serde::Serialize, serde::Deserialize))]
pub struct Element {
    pub kind: ElementKind,
    pub items: Box<[ElementItem]>,
    pub range: Range<u64>,
    pub ty: RefType,
}

/// How a module uses an element segment.
///
/// See <https://webassembly.github.io/spec/core/syntax/modules.html#syntax-elemmode>.
#[derive(Clone, PartialEq)]
#[cfg_attr(feature = "debug", derive(Debug))]
#[cfg_attr(feature = "archive", derive(serde::Serialize, serde::Deserialize))]
pub enum ElementKind {
    Passive,
    Active { table: TableAddr, offset: Box<[ConstInstruction]> },
    Declared,
}

#[derive(Clone, PartialEq)]
#[cfg_attr(feature = "debug", derive(Debug))]
#[cfg_attr(feature = "archive", derive(serde::Serialize, serde::Deserialize))]
pub enum ElementItem {
    Func(FuncAddr),
    Expr(Box<[ConstInstruction]>),
}
