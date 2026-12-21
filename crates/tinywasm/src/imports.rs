use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

#[cfg(feature = "std")]
use crate::MemoryShared;
use crate::{Function, Global, HostFunction, LinkingError, Memory, Result, Table, Tag};
use tinywasm_types::*;

#[derive(Clone)]
#[cfg_attr(feature = "debug", derive(core::fmt::Debug))]
#[non_exhaustive]
/// A value that can satisfy a WebAssembly import.
pub enum Extern {
    /// A global instance.
    Global(Global),
    /// A table instance.
    Table(Table),
    /// A memory instance.
    Memory(Memory),
    /// A shared memory, importable into independent stores.
    #[cfg(feature = "std")]
    MemoryShared(MemoryShared),
    /// A function import.
    Function(Function),
    /// A reusable host function definition.
    HostFunction(HostFunction),
    /// A tag instance.
    Tag(Tag),
}

macro_rules! impl_conv {
    ($($ty:ty => $variant:ident),* $(,)?) => {
        $(
            impl From<$ty> for Extern {
                fn from(value: $ty) -> Self {
                    Self::$variant(value)
                }
            }
        )*
    };
}

impl_conv! {
    Global => Global,
    Table => Table,
    Memory => Memory,
    Function => Function,
    HostFunction => HostFunction,
    Tag => Tag,
}

#[cfg(feature = "std")]
impl From<MemoryShared> for Extern {
    fn from(value: MemoryShared) -> Self {
        Self::MemoryShared(value)
    }
}

/// The values to supply when a WebAssembly module is instantiated.
///
/// Each Wasm import names a module and an item, such as `"host"` and `"log"`.
/// Use [`Self::define`] to supply an item by those names, or [`Self::link_module`]
/// to supply all the exports of another instance under one module name. Pass
/// the resulting set to [`crate::ModuleInstance::instantiate`] to resolve the
/// module's imports.
///
/// You can reuse host function definitions across stores, but linked instances
/// and store-owned values must come from the store in which you instantiate
/// the module.
///
/// ## Example
/// ```rust
/// # use log;
/// # fn main() -> tinywasm::Result<()> {
/// use tinywasm::types::{GlobalType, MemoryType, TableType, WasmType, WasmValue};
/// use tinywasm::{Global, HostFunction, Imports, Memory, ModuleInstance, Store, Table};
/// # let wasm = wat::parse_str("(module)").expect("valid wat");
/// # let module = tinywasm::parse_bytes(&wasm)?;
/// # let mut store = Store::default();
/// # let my_other_instance = ModuleInstance::instantiate(&mut store, &module, None)?;
/// let mut imports = Imports::new();
///
/// let print_i32 = HostFunction::from(|_ctx: tinywasm::FuncContext<'_>, arg: i32| {
///     log::debug!("print_i32: {}", arg);
///     Ok(())
/// });
///
/// let table = Table::try_new(
///     &mut store,
///     TableType::new(tinywasm::types::RefType::FUNCREF, 10, Some(20)),
///     tinywasm::types::RefValue::Null.into(),
/// )?;
/// let memory = Memory::try_new(
///     &mut store,
///     MemoryType::default().with_page_count_initial(1).with_page_count_max(Some(2)),
/// )?;
/// let global_i32 = Global::try_new(
///     &mut store,
///     GlobalType::default().with_ty(WasmType::I32),
///     WasmValue::I32(666),
/// )?;
///
/// imports
///     .define("my_module", "print_i32", print_i32)
///     .define("my_module", "table", table)
///     .define("my_module", "memory", memory)
///     .define("my_module", "global_i32", global_i32)
///     .link_module("my_other_module", my_other_instance)?;
/// # Ok(())
/// # }
/// ```
#[derive(Default, Clone)]
#[cfg_attr(feature = "debug", derive(Debug))]
pub struct Imports {
    externs: BTreeMap<String, BTreeMap<String, Extern>>,
    modules: BTreeMap<String, crate::ModuleInstance>,
}

pub(crate) struct ResolvedImports {
    pub(crate) globals: Vec<GlobalAddr>,
    pub(crate) tables: Vec<TableAddr>,
    pub(crate) memories: Vec<MemAddr>,
    pub(crate) funcs: Vec<FuncAddr>,
    pub(crate) tags: Vec<TagAddr>,
}

impl Imports {
    /// Create a new empty import set
    pub const fn new() -> Self {
        Self { externs: BTreeMap::new(), modules: BTreeMap::new() }
    }

    /// Merge two import sets
    pub fn merge(mut self, other: Self) -> Self {
        for (module, externs) in other.externs {
            self.externs.entry(module).or_default().extend(externs);
        }
        self.modules.extend(other.modules);
        self
    }

    /// Make an instance's exports available under a module name.
    ///
    /// When you instantiate the importing module, TinyWasm looks for matching
    /// exports in `instance`. An item registered with [`Self::define`] takes
    /// precedence over an export with the same module and item names.
    pub fn link_module(&mut self, name: &str, instance: crate::ModuleInstance) -> Result<&mut Self> {
        self.modules.insert(name.to_string(), instance);
        Ok(self)
    }

    /// Define an import value.
    ///
    /// A [`Function`], [`Global`], [`Table`], [`Memory`], or [`Tag`] handle belongs to
    /// one store and can only be imported into that store. A [`HostFunction`]
    /// is a reusable definition and can be imported into multiple stores.
    ///
    /// ## Example
    ///
    /// ```rust
    /// # fn main() -> tinywasm::Result<()> {
    /// use tinywasm::{HostFunction, Imports, ModuleInstance, Store};
    ///
    /// let wasm = wat::parse_str(
    ///     r#"
    ///     (module
    ///       (import "host" "answer" (func $answer (result i32)))
    ///       (export "answer" (func $answer)))
    /// "#,
    /// )
    /// .expect("valid wat");
    /// let module = tinywasm::parse_bytes(&wasm)?;
    /// let mut imports = Imports::new();
    /// imports.define("host", "answer", HostFunction::from(|_ctx, ()| Ok(42_i32)));
    ///
    /// let mut first_store = Store::default();
    /// let first = ModuleInstance::instantiate(&mut first_store, &module, Some(&imports))?;
    /// assert_eq!(first.func::<(), i32>(&first_store, "answer")?.call(&mut first_store, ())?, 42);
    ///
    /// let mut second_store = Store::default();
    /// let second = ModuleInstance::instantiate(&mut second_store, &module, Some(&imports))?;
    /// assert_eq!(second.func::<(), i32>(&second_store, "answer")?.call(&mut second_store, ())?, 42);
    /// # Ok(())
    /// # }
    /// ```
    pub fn define(&mut self, module: &str, name: &str, value: impl Into<Extern>) -> &mut Self {
        self.externs.entry(module.to_string()).or_default().insert(name.to_string(), value.into());
        self
    }

    /// Resolves names in module import order, with explicit definitions taking precedence.
    pub(crate) fn resolve(&self, module: &Module) -> Result<Vec<Extern>> {
        module
            .imports
            .iter()
            .map(|import| {
                if let Some(value) =
                    self.externs.get(import.module.as_ref()).and_then(|items| items.get(import.name.as_ref()))
                {
                    return Ok(value.clone());
                }
                let instance =
                    self.modules.get(import.module.as_ref()).ok_or_else(|| LinkingError::unknown_import(import))?;
                let item = instance.extern_item(&import.name).map_err(|_| LinkingError::unknown_import(import))?;
                Ok(match item {
                    crate::ExternItem::Func(value) => Extern::Function(value),
                    crate::ExternItem::Global(value) => Extern::Global(value),
                    crate::ExternItem::Memory(value) => Extern::Memory(value),
                    #[cfg(feature = "std")]
                    crate::ExternItem::MemoryShared(value) => Extern::MemoryShared(value),
                    crate::ExternItem::Table(value) => Extern::Table(value),
                    crate::ExternItem::Tag(value) => Extern::Tag(value),
                })
            })
            .collect()
    }
}

impl ResolvedImports {
    fn require_compatible(import: &Import, compatible: bool) -> Result<()> {
        if !compatible {
            return cold!(Err(LinkingError::incompatible_import_type(import).into()));
        }
        Ok(())
    }

    fn limits_match(size: u64, max: Option<u64>, required_min: u64, allowed_max: Option<u64>) -> bool {
        size >= required_min && allowed_max.is_none_or(|upper| max.is_some_and(|max| max <= upper))
    }

    /// Validates and binds imports in module import order.
    pub(crate) fn new(
        store: &mut crate::Store,
        module: &Module,
        type_addrs: &[TypeAddr],
        externs: &[Extern],
    ) -> Result<ResolvedImports> {
        if externs.len() != module.imports.len() {
            return Err(crate::Error::other("ordered import count does not match module"));
        }
        let (global_count, table_count, mem_count, func_count, tag_count) =
            module.imports.iter().fold((0, 0, 0, 0, 0), |(g, t, m, f, e), import| match import.kind {
                ImportKind::Global(_) => (g + 1, t, m, f, e),
                ImportKind::Table(_) => (g, t + 1, m, f, e),
                ImportKind::Memory(_) => (g, t, m + 1, f, e),
                ImportKind::Function(_) => (g, t, m, f + 1, e),
                ImportKind::Tag(_) => (g, t, m, f, e + 1),
            });

        let mut imports = ResolvedImports {
            globals: Vec::with_capacity(global_count + module.globals.len()),
            tables: Vec::with_capacity(table_count),
            memories: Vec::with_capacity(mem_count + module.memory_types.len()),
            funcs: Vec::with_capacity(func_count),
            tags: Vec::with_capacity(tag_count),
        };

        for (import, defined) in module.imports.iter().zip(externs) {
            let val = match defined {
                Extern::Global(global) => {
                    global.0.validate_store(store)?;
                    ExternVal::Global(global.0.addr)
                }
                Extern::Table(table) => {
                    table.0.validate_store(store)?;
                    ExternVal::Table(table.0.addr)
                }
                Extern::Memory(memory) => {
                    memory.0.validate_store(store)?;
                    ExternVal::Memory(memory.0.addr)
                }
                #[cfg(feature = "std")]
                Extern::MemoryShared(memory) => ExternVal::Memory(store.state.add_shared_memory(memory.clone())?),
                Extern::Function(func) => {
                    func.item.validate_store(store)?;
                    ExternVal::Func(func.addr())
                }
                Extern::HostFunction(func) => {
                    let ImportKind::Function(type_idx) = import.kind else {
                        return cold!(Err(LinkingError::incompatible_import_type(import).into()));
                    };
                    let expected_type_addr = type_addrs
                        .get(type_idx as usize)
                        .ok_or_else(|| LinkingError::incompatible_import_type(import))?;
                    let actual_ty = func.resolve_import_type(type_addrs)?;
                    let actual_type_addr = store.register_host_type(&actual_ty);
                    Self::require_compatible(
                        import,
                        store.state.type_addr_is_subtype(actual_type_addr, *expected_type_addr),
                    )?;
                    ExternVal::Func(func.instantiate_registered(store, actual_type_addr).addr())
                }
                Extern::Tag(tag) => {
                    tag.0.validate_store(store)?;
                    ExternVal::Tag(tag.0.addr)
                }
            };

            match (val, &import.kind) {
                (ExternVal::Global(global_addr), ImportKind::Global(ty)) => {
                    let global_ty = store.state.globals.ty(global_addr);
                    let expected = ty.with_ty(crate::store::canonicalize_value_type(ty.ty, type_addrs));
                    let compatible = global_ty.mutable == ty.mutable
                        && store.state.value_type_is_subtype(global_ty.ty, expected.ty)
                        && (!ty.mutable || store.state.value_type_is_subtype(expected.ty, global_ty.ty));
                    Self::require_compatible(import, compatible)?;
                    imports.globals.push(global_addr);
                }
                (ExternVal::Table(table_addr), ImportKind::Table(ty)) => {
                    let table = store.state.get_table(table_addr);
                    let element_type = crate::store::canonicalize_ref_type(ty.element_type, type_addrs);
                    Self::require_compatible(
                        import,
                        table.kind.arch() == ty.arch()
                            && table.kind.element_type == element_type
                            && Self::limits_match(
                                table.size() as u64,
                                table.kind.size_max,
                                ty.size_initial,
                                ty.size_max,
                            ),
                    )?;
                    imports.tables.push(table_addr);
                }
                (ExternVal::Memory(memory_addr), ImportKind::Memory(ty)) => {
                    let kind = store.state.memory_type(memory_addr);
                    let (_, pages) = store.state.memory_size(memory_addr);
                    Self::require_compatible(
                        import,
                        kind.arch() == ty.arch()
                            && kind.shared() == ty.shared()
                            && kind.page_size() == ty.page_size()
                            && Self::limits_match(
                                pages as u64,
                                kind.page_count_max_declared(),
                                ty.page_count_initial(),
                                ty.page_count_max_declared(),
                            ),
                    )?;
                    imports.memories.push(memory_addr);
                }
                (ExternVal::Func(func_addr), ImportKind::Function(ty)) => {
                    let expected_type_addr =
                        type_addrs.get(*ty as usize).ok_or_else(|| LinkingError::incompatible_import_type(import))?;
                    Self::require_compatible(
                        import,
                        store.state.type_addr_is_subtype(store.code.funcs.type_addr(func_addr), *expected_type_addr),
                    )?;
                    imports.funcs.push(func_addr);
                }
                (ExternVal::Tag(tag_addr), ImportKind::Tag(ty)) => {
                    let expected_type_addr = type_addrs
                        .get(ty.type_idx as usize)
                        .ok_or_else(|| LinkingError::incompatible_import_type(import))?;
                    Self::require_compatible(import, store.state.get_tag(tag_addr).type_addr == *expected_type_addr)?;
                    imports.tags.push(tag_addr);
                }
                _ => return cold!(Err(LinkingError::incompatible_import_type(import).into())),
            }
        }

        Ok(imports)
    }
}
