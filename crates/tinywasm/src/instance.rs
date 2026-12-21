use alloc::boxed::Box;
#[cfg(feature = "guest-debug")]
use alloc::format;
use alloc::string::ToString;
use core::hint::cold_path;
use core::ops::Range;
use tinywasm_types::*;

use crate::func::{FromWasmValues, IntoWasmValues, WasmTypes};
use crate::reference::StoreId;
use crate::shared::StoreShared;
use crate::{
    Error, Function, FunctionTyped, Global, Imports, Memory, Result, Store, StoreItem, Table, Tag, Trap, UnwrapExt,
    WasmValue,
};
#[cfg(feature = "std")]
use crate::{MemoryShared, store::SHARED_MEM_BIT};

/// A WebAssembly external value exported by a [`ModuleInstance`].
///
/// Use [`ModuleInstance::extern_item`] to look up an export by name without
/// specifying its kind.
pub enum ExternItem {
    /// Exported function handle.
    Func(Function),
    /// Exported memory reference.
    Memory(Memory),
    /// Exported shared memory.
    #[cfg(feature = "std")]
    MemoryShared(MemoryShared),
    /// Exported table reference.
    Table(Table),
    /// Exported global reference.
    Global(Global),
    /// Exported tag reference.
    Tag(Tag),
}

/// An instance of a WebAssembly module in a [`Store`].
///
/// Look up an exported function with [`Self::func`] and pass the same store
/// when you call it. Use [`Self::exports`] to inspect the available exports
/// if you don't know their names in advance.
///
/// ## Example
///
/// Two instances of the same module have separate copies of a global defined
/// by the module.
///
/// ```rust
/// # fn main() -> tinywasm::Result<()> {
/// use tinywasm::{ModuleInstance, Store, WasmValue};
///
/// let source = r#"(module (global (export "counter") (mut i32) (i32.const 0)))"#;
/// let wasm = wat::parse_str(source).expect("valid wat");
/// let module = tinywasm::parse_bytes(&wasm)?;
/// let mut store = Store::default();
/// let first = ModuleInstance::instantiate(&mut store, &module, None)?;
/// let second = ModuleInstance::instantiate(&mut store, &module, None)?;
///
/// first.global("counter")?.set(&mut store, WasmValue::I32(1))?;
/// assert_eq!(second.global("counter")?.get(&mut store)?, WasmValue::I32(0));
/// # Ok(())
/// # }
/// ```
///
/// Cloning an instance handle is cheap.
///
/// See <https://webassembly.github.io/spec/core/exec/runtime.html#module-instances>
#[derive(Clone)]
#[cfg_attr(feature = "debug", derive(Debug))]
pub struct ModuleInstance(StoreShared<ModuleInstanceInner>);

#[cfg_attr(feature = "debug", derive(Debug))]
struct ModuleInstanceInner {
    store_id: StoreId,
    id: ModuleInstanceId,
    type_addrs: Box<[TypeAddr]>,
    func_addrs: ModuleAddresses,
    table_addrs: ModuleAddresses,
    mem_addrs: Box<[MemAddr]>,
    #[cfg(feature = "std")]
    shared_backings: Box<[(MemAddr, MemoryShared)]>,
    global_addrs: Box<[GlobalAddr]>,
    tag_addrs: ModuleAddresses,
    elem_addrs: Range<ElemAddr>,
    data_addrs: Range<DataAddr>,
    func_start: Option<FuncAddr>,
    exports: Shared<[Export]>,
}

/// Store addresses for imports and a range for local definitions.
#[cfg_attr(feature = "debug", derive(Debug))]
pub(crate) struct ModuleAddresses {
    imports: Box<[Addr]>,
    locals: Range<Addr>,
}

impl ModuleAddresses {
    /// Looks up a module index. Imports come first.
    #[inline]
    pub(crate) fn get(&self, index: Addr) -> Option<Addr> {
        let imported = self.imports.len();
        if (index as usize) < imported {
            return self.imports.get(index as usize).copied();
        }
        let ordinal = index - imported as Addr;
        (ordinal < self.locals.end - self.locals.start).then(|| self.locals.start + ordinal)
    }
}

impl ModuleInstance {
    /// Resolves a module type index to its canonical store address.
    #[inline]
    pub(crate) fn resolve_type_addr(&self, type_addr: TypeAddr) -> TypeAddr {
        self.0.type_addrs.get(type_addr as usize).copied().unwrap_invariant()
    }

    /// Resolves a module function index to its store address.
    #[inline]
    pub(crate) fn resolve_func_addr(&self, addr: FuncAddr) -> FuncAddr {
        self.0.func_addrs.get(addr).unwrap_invariant()
    }

    /// Resolves the ordinal of a function defined in this instance's module.
    #[inline]
    pub(crate) fn resolve_local_func_addr(&self, ordinal: FuncAddr) -> FuncAddr {
        self.0.func_addrs.locals.start + ordinal
    }

    /// Resolves a module table index to its store address.
    #[inline]
    pub(crate) fn resolve_table_addr(&self, addr: TableAddr) -> TableAddr {
        self.0.table_addrs.get(addr).unwrap_invariant()
    }

    /// Resolves a module memory index to its store address.
    #[inline]
    pub(crate) fn resolve_mem_addr(&self, addr: MemAddr) -> MemAddr {
        self.0.mem_addrs.get(addr as usize).copied().unwrap_invariant()
    }

    /// Returns memory 0's store address, or `MemAddr::MAX` if absent.
    /// Validated memory instructions never use the absent-memory sentinel.
    #[inline]
    pub(crate) fn mem0_addr(&self) -> MemAddr {
        self.0.mem_addrs.first().copied().unwrap_or(MemAddr::MAX)
    }

    /// Resolves a module data index to its store address.
    #[inline]
    pub(crate) fn resolve_data_addr(&self, addr: DataAddr) -> DataAddr {
        Self::resolve_segment_addr(&self.0.data_addrs, addr)
    }

    /// Resolves a module element index to its store address.
    #[inline]
    pub(crate) fn resolve_elem_addr(&self, addr: ElemAddr) -> ElemAddr {
        Self::resolve_segment_addr(&self.0.elem_addrs, addr)
    }

    #[inline]
    fn resolve_segment_addr(range: &Range<Addr>, addr: Addr) -> Addr {
        if addr >= range.end - range.start {
            crate::invariant_violated();
        }
        range.start + addr
    }

    /// Resolves a module global index to its store address.
    #[inline]
    pub(crate) fn resolve_global_addr(&self, addr: GlobalAddr) -> GlobalAddr {
        self.0.global_addrs.get(addr as usize).copied().unwrap_invariant()
    }

    /// Resolves a module tag index to its store address.
    #[inline]
    pub(crate) fn resolve_tag_addr(&self, addr: TagAddr) -> TagAddr {
        self.0.tag_addrs.get(addr).unwrap_invariant()
    }

    #[inline]
    pub(crate) fn validate_store(&self, store: &Store) -> Result<()> {
        if self.0.store_id != store.id() {
            return cold!(Err(Trap::InvalidStore.into()));
        }
        Ok(())
    }

    /// Get the module instance's address
    pub fn id(&self) -> ModuleInstanceId {
        self.0.id
    }

    /// Create an instance in the given store and run the module's start function, if any.
    ///
    /// Use [`Imports`] to supply items from the host or exports from other
    /// instances. To create the instance without running its start function,
    /// use [`Self::instantiate_no_start`].
    ///
    /// See <https://webassembly.github.io/spec/core/exec/modules.html#exec-instantiation>
    pub fn instantiate(store: &mut Store, module: &Module, imports: Option<&Imports>) -> Result<Self> {
        let instance = ModuleInstance::instantiate_no_start(store, module, imports)?;
        let _ = instance.start(store)?;
        Ok(instance)
    }

    /// Instantiate the module in the given store (without running the start function)
    ///
    /// ## Example
    /// ```rust
    /// # fn main() -> tinywasm::Result<()> {
    /// # use tinywasm::{ModuleInstance, Store};
    /// # let wasm = wat::parse_str(r#"
    /// #     (module
    /// #       (global $g (mut i32) (i32.const 0))
    /// #       (func $start
    /// #         i32.const 42
    /// #         global.set $g)
    /// #       (start $start)
    /// #       (export "g" (global $g)))
    /// # "#).expect("valid wat");
    /// # let module = tinywasm::parse_bytes(&wasm)?;
    /// let mut store = Store::default();
    /// let instance = ModuleInstance::instantiate_no_start(&mut store, &module, None)?;
    ///
    /// assert_eq!(instance.global_get(&mut store, "g")?, 0.into());
    /// instance.start(&mut store)?;
    /// assert_eq!(instance.global_get(&mut store, "g")?, 42.into());
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// See <https://webassembly.github.io/spec/core/exec/modules.html#exec-instantiation>
    pub fn instantiate_no_start(store: &mut Store, module: &Module, imports: Option<&Imports>) -> Result<Self> {
        let default_imports = Imports::default();
        let imports = imports.unwrap_or(&default_imports).resolve(module)?;
        Self::instantiate_inner(store, module, &imports)
    }

    /// **Unstable**: This method is for internal use only and may change or be removed at any time.
    #[doc(hidden)]
    pub fn instantiate_ordered(store: &mut Store, module: &Module, imports: &[crate::Extern]) -> Result<Self> {
        let instance = Self::instantiate_inner(store, module, imports)?;
        instance.start(store)?;
        Ok(instance)
    }

    fn instantiate_inner(store: &mut Store, module: &Module, imports: &[crate::Extern]) -> Result<Self> {
        if module.memory_types.iter().any(|ty| ty.shared() && ty.page_count_max_declared().is_none())
            || module.imports.iter().any(|import| {
                matches!(import.kind, ImportKind::Memory(ty) if ty.shared() && ty.page_count_max_declared().is_none())
            })
        {
            return Err(Error::UnsupportedFeature("shared memory requires a maximum"));
        }
        #[cfg(not(feature = "std"))]
        if module.memory_types.iter().any(MemoryType::shared)
            || module.imports.iter().any(|import| matches!(import.kind, ImportKind::Memory(ty) if ty.shared()))
        {
            return Err(Error::UnsupportedFeature("shared memory requires std"));
        }
        let type_addrs = store.register_module_types(&module.types);
        let id = store.next_module_instance_id();
        let mut addrs = crate::imports::ResolvedImports::new(store, module, &type_addrs, imports)?;
        let imported_funcs = addrs.funcs.len();
        let local_funcs = store.init_funcs(&module.funcs, id, &module.func_type_idxs[imported_funcs..], &type_addrs);
        let func_addrs = ModuleAddresses { imports: addrs.funcs.into_boxed_slice(), locals: local_funcs };
        let tag_addrs = ModuleAddresses {
            imports: addrs.tags.into_boxed_slice(),
            locals: store.init_tags(&module.tags, &type_addrs),
        };
        if !module.skip_local_memory_allocation {
            let limiter = store.engine.config().resource_limiter.as_deref();
            for &ty in module.memory_types.iter() {
                addrs.memories.push(store.state.new_memory(ty, limiter)?);
            }
        }

        store.init_globals(&mut addrs.globals, &module.globals, &func_addrs, &type_addrs)?;
        let table_addrs = ModuleAddresses {
            imports: addrs.tables.into_boxed_slice(),
            locals: store.init_tables(&module.tables, &addrs.globals, &func_addrs, &type_addrs)?,
        };
        let elem_addrs = store.alloc_elements(&func_addrs, &addrs.globals, &module.elements, &type_addrs)?;
        let data_addrs = store.alloc_data(&module.data);

        #[cfg(feature = "std")]
        let shared_backings = addrs
            .memories
            .iter()
            .filter(|&&addr| addr & SHARED_MEM_BIT != 0)
            .map(|&addr| (addr, store.state.shared_memories[(addr & !SHARED_MEM_BIT) as usize].clone()))
            .collect();

        let instance = ModuleInstanceInner {
            store_id: store.id(),
            id,
            type_addrs,
            func_addrs,
            table_addrs,
            mem_addrs: addrs.memories.into_boxed_slice(),
            #[cfg(feature = "std")]
            shared_backings,
            global_addrs: addrs.globals.into_boxed_slice(),
            tag_addrs,
            elem_addrs,
            data_addrs,
            func_start: module.start_func,
            exports: module.exports.clone(),
        };

        let instance = ModuleInstance(StoreShared::new(instance));
        // Earlier table writes can expose functions even if a later segment traps.
        store.add_instance(instance.clone());

        // Segment initialization does not execute guest code or invoke host callbacks.
        // Successful active data segments can borrow their bytes directly from the module.
        store
            .init_elements(
                &instance.0.table_addrs,
                &instance.0.func_addrs,
                &instance.0.global_addrs,
                &module.elements,
                &instance.0.type_addrs,
                instance.0.elem_addrs.start,
            )
            .inspect_err(|_| store.retain_pending_active_data(&module.data, instance.0.data_addrs.start))?;
        store.init_data(
            &instance.0.mem_addrs,
            &instance.0.global_addrs,
            &instance.0.func_addrs,
            &module.data,
            &instance.0.type_addrs,
            instance.0.data_addrs.start,
        )?;
        Ok(instance)
    }

    fn export_value(&self, export: &Export) -> Option<ExternVal> {
        let addr = match export.kind {
            ExternalKind::Func => self.0.func_addrs.get(export.index),
            ExternalKind::Table => self.0.table_addrs.get(export.index),
            ExternalKind::Memory => self.0.mem_addrs.get(export.index as usize).copied(),
            ExternalKind::Global => self.0.global_addrs.get(export.index as usize).copied(),
            ExternalKind::Tag => self.0.tag_addrs.get(export.index),
        }?;
        Some(ExternVal::new(export.kind, addr))
    }

    /// Returns an iterator over all exported extern values for this instance.
    ///
    /// ## Example
    /// ```rust
    /// # fn main() -> tinywasm::Result<()> {
    /// # use tinywasm::{ExternItem, ModuleInstance, Store};
    /// # let wasm = wat::parse_str(r#"
    /// #     (module
    /// #       (func (export "f"))
    /// #       (memory (export "mem") 1))
    /// # "#).expect("valid wat");
    /// # let module = tinywasm::parse_bytes(&wasm)?;
    /// # let mut store = Store::default();
    /// let instance = ModuleInstance::instantiate(&mut store, &module, None)?;
    ///
    /// let mut saw_func = false;
    /// let mut saw_memory = false;
    /// for (name, item) in instance.exports() {
    ///     match (name, item) {
    ///         ("f", ExternItem::Func(_)) => saw_func = true,
    ///         ("mem", ExternItem::Memory(_)) => saw_memory = true,
    ///         _ => {}
    ///     }
    /// }
    /// assert!(saw_func && saw_memory);
    /// # Ok(())
    /// # }
    /// ```
    pub fn exports(&self) -> impl Iterator<Item = (&str, ExternItem)> + '_ {
        self.0.exports.iter().map(move |export| {
            let value = self.export_value(export).unwrap_invariant();
            let item = self.resolve_extern(value).expect("exported extern has a backing");
            (export.name.as_ref(), item)
        })
    }

    #[inline]
    fn require_export(&self, name: &str) -> Result<ExternVal> {
        self.0
            .exports
            .iter()
            .find(|export| *export.name == *name)
            .and_then(|export| self.export_value(export))
            .ok_or_else(|| {
                cold_path();
                Error::ExportNotFound(name.to_string())
            })
    }

    #[inline]
    #[cfg(feature = "guest-debug")]
    fn index_addr(addr: Option<Addr>, idx: u32, kind: &str) -> Result<Addr> {
        addr.ok_or_else(|| {
            cold_path();
            Error::Other(error_message!("index out of bounds" | "{} index out of bounds: {idx}", kind))
        })
    }

    /// Get any exported extern value by name.
    ///
    /// ## Example
    /// ```rust
    /// # fn main() -> tinywasm::Result<()> {
    /// # use tinywasm::{ExternItem, ModuleInstance, Store};
    /// # let wasm = wat::parse_str(r#"
    /// #     (module
    /// #       (global (export "answer") i32 (i32.const 42)))
    /// # "#).expect("valid wat");
    /// # let module = tinywasm::parse_bytes(&wasm)?;
    /// # let mut store = Store::default();
    /// let instance = ModuleInstance::instantiate(&mut store, &module, None)?;
    ///
    /// let ExternItem::Global(global) = instance.extern_item("answer")? else {
    ///     panic!("expected global export");
    /// };
    /// assert_eq!(global.get(&mut store)?, 42.into());
    /// # Ok(())
    /// # }
    /// ```
    pub fn extern_item(&self, name: &str) -> Result<ExternItem> {
        self.resolve_extern(self.require_export(name)?)
    }

    fn resolve_extern(&self, value: ExternVal) -> Result<ExternItem> {
        match value {
            ExternVal::Func(addr) => {
                Ok(ExternItem::Func(Function { item: StoreItem::new(self.0.store_id, addr), module_id: self.id() }))
            }
            ExternVal::Memory(addr) => {
                #[cfg(feature = "std")]
                if addr & SHARED_MEM_BIT != 0 {
                    return Ok(ExternItem::MemoryShared(self.shared_backing(addr)?));
                }
                Ok(ExternItem::Memory(Memory(StoreItem::new(self.0.store_id, addr))))
            }
            ExternVal::Table(addr) => Ok(ExternItem::Table(Table(StoreItem::new(self.0.store_id, addr)))),
            ExternVal::Global(addr) => Ok(ExternItem::Global(Global(StoreItem::new(self.0.store_id, addr)))),
            ExternVal::Tag(addr) => Ok(ExternItem::Tag(Tag(StoreItem::new(self.0.store_id, addr)))),
        }
    }

    /// Get a function export by name.
    ///
    /// ## Example
    /// ```rust
    /// # fn main() -> tinywasm::Result<()> {
    /// # use tinywasm::{ModuleInstance, Store};
    /// # use tinywasm::types::WasmValue;
    /// # let wasm = wat::parse_str(r#"
    /// #     (module
    /// #       (func (export "add") (param i32 i32) (result i32)
    /// #         local.get 0
    /// #         local.get 1
    /// #         i32.add))
    /// # "#).expect("valid wat");
    /// # let module = tinywasm::parse_bytes(&wasm)?;
    /// # let mut store = Store::default();
    /// let instance = ModuleInstance::instantiate(&mut store, &module, None)?;
    /// let add = instance.func_untyped(&store, "add")?;
    /// let mut results = [WasmValue::I32(0)];
    /// add.call(&mut store, &[WasmValue::I32(20), WasmValue::I32(22)], &mut results)?;
    /// assert_eq!(results, [WasmValue::I32(42)]);
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// For typed access, see [`Self::func`].
    pub fn func_untyped(&self, store: &Store, name: &str) -> Result<Function> {
        self.validate_store(store)?;
        let ExternVal::Func(func_addr) = self.require_export(name)? else {
            return cold!(Err(Error::InvalidExportType { name: name.into(), expected: "function" }));
        };

        Ok(Function { item: StoreItem::new(self.0.store_id, func_addr), module_id: self.id() })
    }

    /// Get a function by its module-local index.
    ///
    /// This exposes an internal module-owned function directly and bypasses the
    /// normal export boundary. It is mainly intended for tooling and
    /// introspection. Calling private functions can change behavior in ways the
    /// module author did not expose as part of the public API.
    #[cfg_attr(docsrs, doc(cfg(feature = "guest-debug")))]
    #[cfg(feature = "guest-debug")]
    pub fn func_by_index(&self, store: &Store, func_index: FuncAddr) -> Result<Function> {
        self.validate_store(store)?;
        let func_addr = Self::index_addr(self.0.func_addrs.get(func_index), func_index, "function")?;
        Ok(Function { item: StoreItem::new(self.0.store_id, func_addr), module_id: self.id() })
    }

    /// Get a typed function export by name.
    ///
    /// The requested parameter and result types must match the export's
    /// WebAssembly signature.
    ///
    /// ## Example
    /// ```rust
    /// # fn main() -> tinywasm::Result<()> {
    /// # use tinywasm::{ModuleInstance, Store};
    /// # let wasm = wat::parse_str(r#"
    /// #     (module
    /// #       (func (export "add") (param i32 i32) (result i32)
    /// #         local.get 0
    /// #         local.get 1
    /// #         i32.add))
    /// # "#).expect("valid wat");
    /// # let module = tinywasm::parse_bytes(&wasm)?;
    /// # let mut store = Store::default();
    /// let instance = ModuleInstance::instantiate(&mut store, &module, None)?;
    /// let add = instance.func::<(i32, i32), i32>(&store, "add")?;
    /// assert_eq!(add.call(&mut store, (20, 22))?, 42);
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// For untyped access, see [`Self::func_untyped`] and [`Self::extern_item`].
    ///
    /// Tuples are supported up to arity 20. Use [`Self::func_untyped`] for larger signatures.
    pub fn func<P: IntoWasmValues, R: FromWasmValues>(&self, store: &Store, name: &str) -> Result<FunctionTyped<P, R>> {
        let func = self.func_untyped(store, name)?;
        Self::validate_typed_func::<P, R>(store, &func, name)?;
        Ok(FunctionTyped { func, marker: core::marker::PhantomData })
    }

    /// Get a typed function by its module-local index.
    #[cfg_attr(docsrs, doc(cfg(feature = "guest-debug")))]
    #[cfg(feature = "guest-debug")]
    pub fn func_typed_by_index<P: IntoWasmValues, R: FromWasmValues>(
        &self,
        store: &Store,
        func_index: FuncAddr,
    ) -> Result<FunctionTyped<P, R>> {
        let func = self.func_by_index(store, func_index)?;
        Self::validate_typed_func::<P, R>(store, &func, &format!("function index {func_index}"))?;
        Ok(FunctionTyped { func, marker: core::marker::PhantomData })
    }

    #[inline]
    fn validate_typed_func<P: WasmTypes, R: WasmTypes>(store: &Store, func: &Function, func_name: &str) -> Result<()> {
        let params = P::WASM_TYPES;
        let results = R::WASM_TYPES;
        let ty = store.get_func_type(func.addr());
        if ty.params() != params || ty.results() != results {
            cold_path();

            return Err(Error::Other(error_message!(
                "function type mismatch" | "function type mismatch for {}: expected {:?}, actual {:?}",
                func_name,
                FuncType::new(params, results),
                ty
            )));
        }

        Ok(())
    }

    /// Get a memory export by name.
    pub fn memory(&self, name: &str) -> Result<Memory> {
        match self.require_export(name)? {
            ExternVal::Memory(mem_addr) if mem_addr & crate::store::SHARED_MEM_BIT == 0 => {
                Ok(Memory(StoreItem::new(self.0.store_id, mem_addr)))
            }
            _ => cold!(Err(Error::InvalidExportType { name: name.into(), expected: "memory" })),
        }
    }

    #[cfg(feature = "std")]
    fn shared_backing(&self, addr: MemAddr) -> Result<MemoryShared> {
        self.0
            .shared_backings
            .iter()
            .find(|(index, _)| *index == addr)
            .map(|(_, backing)| backing.clone())
            .ok_or_else(|| Error::Other("invalid shared memory address".into()))
    }

    /// Returns a shared memory export by name.
    #[cfg(feature = "std")]
    pub fn memory_shared(&self, name: &str) -> Result<MemoryShared> {
        match self.require_export(name)? {
            ExternVal::Memory(addr) if addr & SHARED_MEM_BIT != 0 => self.shared_backing(addr),
            _ => Err(Error::InvalidExportType { name: name.into(), expected: "shared memory" }),
        }
    }

    /// Get a memory by its module-local index.
    ///
    /// This exposes an internal module-owned memory directly and bypasses the
    /// normal export boundary. It is mainly intended for tooling and
    /// inspection. Mutating a private memory can change module behavior in ways
    /// that are not part of the module's public API.
    #[cfg_attr(docsrs, doc(cfg(feature = "guest-debug")))]
    #[cfg(feature = "guest-debug")]
    pub fn memory_by_index(&self, memory_index: MemAddr) -> Result<Memory> {
        let addr = Self::index_addr(self.0.mem_addrs.get(memory_index as usize).copied(), memory_index, "memory")?;
        if addr & crate::store::SHARED_MEM_BIT != 0 {
            return Err(Error::UnsupportedFeature("use shared memory access for this index"));
        }
        Ok(Memory(StoreItem::new(self.0.store_id, addr)))
    }

    /// Get a table export by name.
    pub fn table(&self, name: &str) -> Result<Table> {
        match self.require_export(name)? {
            ExternVal::Table(table_addr) => Ok(Table(StoreItem::new(self.0.store_id, table_addr))),
            _ => cold!(Err(Error::InvalidExportType { name: name.into(), expected: "table" })),
        }
    }

    /// Get a table by its module-local index.
    ///
    /// This exposes an internal module-owned table directly and bypasses the
    /// normal export boundary. It is mainly intended for tooling and
    /// inspection. Mutating a private table can change module behavior in ways
    /// that are not part of the module's public API.
    #[cfg_attr(docsrs, doc(cfg(feature = "guest-debug")))]
    #[cfg(feature = "guest-debug")]
    pub fn table_by_index(&self, table_index: TableAddr) -> Result<Table> {
        let addr = Self::index_addr(self.0.table_addrs.get(table_index), table_index, "table")?;
        Ok(Table(StoreItem::new(self.0.store_id, addr)))
    }

    /// Get a tag export by name.
    pub fn tag(&self, name: &str) -> Result<Tag> {
        match self.require_export(name)? {
            ExternVal::Tag(tag_addr) => Ok(Tag(StoreItem::new(self.0.store_id, tag_addr))),
            _ => cold!(Err(Error::InvalidExportType { name: name.into(), expected: "tag" })),
        }
    }

    /// Get a tag by its module-local index.
    #[cfg_attr(docsrs, doc(cfg(feature = "guest-debug")))]
    #[cfg(feature = "guest-debug")]
    pub fn tag_by_index(&self, tag_index: TagAddr) -> Result<Tag> {
        let addr = Self::index_addr(self.0.tag_addrs.get(tag_index), tag_index, "tag")?;
        Ok(Tag(StoreItem::new(self.0.store_id, addr)))
    }

    /// Get the value of a global export by name.
    pub fn global_get(&self, store: &mut Store, name: &str) -> Result<WasmValue> {
        self.global(name)?.get(store)
    }

    /// Get a global export by name.
    pub fn global(&self, name: &str) -> Result<Global> {
        match self.require_export(name)? {
            ExternVal::Global(global_addr) => Ok(Global(StoreItem::new(self.0.store_id, global_addr))),
            _ => cold!(Err(Error::InvalidExportType { name: name.into(), expected: "global" })),
        }
    }

    /// Set the value of a mutable global export by name.
    pub fn global_set(&self, store: &mut Store, name: &str, value: WasmValue) -> Result<()> {
        self.global(name)?.set(store, value)
    }

    /// Get a global by its module-local index.
    ///
    /// This exposes an internal module-owned global directly and bypasses the
    /// normal export boundary. It is mainly intended for tooling and
    /// inspection. Mutating a private global can change module behavior in ways
    /// that are not part of the module's public API.
    #[cfg_attr(docsrs, doc(cfg(feature = "guest-debug")))]
    #[cfg(feature = "guest-debug")]
    pub fn global_by_index(&self, global_index: GlobalAddr) -> Result<Global> {
        let addr = Self::index_addr(self.0.global_addrs.get(global_index as usize).copied(), global_index, "global")?;
        Ok(Global(StoreItem::new(self.0.store_id, addr)))
    }

    /// Get the start function of the module
    ///
    /// Returns `None` if the module has no start section. Exported functions named
    /// `_start` are not treated as the module's start function.
    ///
    /// ## Example
    /// ```rust
    /// # fn main() -> tinywasm::Result<()> {
    /// # use tinywasm::{ModuleInstance, Store};
    /// # let wasm = wat::parse_str(r#"
    /// #     (module
    /// #       (func $start)
    /// #       (start $start)
    /// #     )
    /// # "#).expect("valid wat");
    /// # let module = tinywasm::parse_bytes(&wasm)?;
    /// # let mut store = Store::default();
    /// let instance = ModuleInstance::instantiate_no_start(&mut store, &module, None)?;
    /// assert!(instance.start_func(&store)?.is_some());
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// See <https://webassembly.github.io/spec/core/syntax/modules.html#start-function>
    pub fn start_func(&self, store: &Store) -> Result<Option<Function>> {
        self.validate_store(store)?;

        let Some(func_addr) = self.0.func_start else {
            return Ok(None);
        };

        let func_addr = self.resolve_func_addr(func_addr);
        Ok(Some(Function { item: StoreItem::new(self.0.store_id, func_addr), module_id: self.id() }))
    }

    /// Invoke the start function of the module
    ///
    /// Returns `None` if the module has no start function
    ///
    /// ## Example
    /// ```rust
    /// # fn main() -> tinywasm::Result<()> {
    /// # use tinywasm::{ModuleInstance, Store};
    /// # let wasm = wat::parse_str(r#"
    /// #     (module
    /// #       (global $g (mut i32) (i32.const 0))
    /// #       (func $start
    /// #         i32.const 7
    /// #         global.set $g)
    /// #       (start $start)
    /// #       (export "g" (global $g)))
    /// # "#).expect("valid wat");
    /// # let module = tinywasm::parse_bytes(&wasm)?;
    /// let mut store = Store::default();
    /// let instance = ModuleInstance::instantiate_no_start(&mut store, &module, None)?;
    ///
    /// assert_eq!(instance.global_get(&mut store, "g")?, 0.into());
    /// assert_eq!(instance.start(&mut store)?, Some(()));
    /// assert_eq!(instance.global_get(&mut store, "g")?, 7.into());
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// See <https://webassembly.github.io/spec/core/syntax/modules.html#syntax-start>
    pub fn start(&self, store: &mut Store) -> Result<Option<()>> {
        match self.start_func(store)? {
            Some(func) => func.call(store, &[], &mut []).map(|_| Some(())),
            None => Ok(None),
        }
    }
}

#[cfg(all(test, feature = "parser"))]
mod tests {
    use super::{ModuleInstance, Result, Store};

    #[test]
    fn typed_lookup_requires_matching_signature() -> Result<()> {
        let wasm = wat::parse_str(
            r#"(module
                (func (export "add") (param i32 i32) (result i32)
                    (i32.add (local.get 0) (local.get 1)))
                (func (export "pair") (result i32 i32)
                    (i32.const 1) (i32.const 2)))"#,
        )
        .expect("valid WAT");
        let module = crate::parse_bytes(&wasm)?;
        let mut store = Store::default();
        let instance = ModuleInstance::instantiate(&mut store, &module, None)?;

        assert!(instance.func::<(i32, i32), i32>(&store, "add").is_ok());
        assert!(instance.func::<i32, i32>(&store, "add").is_err());
        assert!(instance.func::<(i32, i32), ()>(&store, "add").is_err());
        assert!(instance.func::<(), (i32, i32)>(&store, "pair").is_ok());
        assert!(instance.func::<(), i32>(&store, "pair").is_err());
        Ok(())
    }

    #[test]
    fn exported_wasi_start_is_not_run_during_instantiation() -> Result<()> {
        let wasm = wat::parse_str(
            r#"(module
                (table 1 funcref)
                (func $_start (export "_start") unreachable)
                (elem (i32.const 0) func $_start))"#,
        )
        .expect("valid WAT");
        let module = crate::parse_bytes(&wasm)?;
        let mut store = Store::default();
        let instance = ModuleInstance::instantiate(&mut store, &module, None)?;

        assert!(instance.start_func(&store)?.is_none());
        assert!(instance.func::<(), ()>(&store, "_start")?.call(&mut store, ()).is_err());
        Ok(())
    }
}
