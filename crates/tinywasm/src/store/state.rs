use alloc::vec::Vec;

use super::*;
use crate::UnwrapExt;
use crate::engine::Config;
use crate::interpreter::{InternalValue, Value32, Value64, Value128};

/// Global state that can be manipulated by WebAssembly programs
///
/// Data should only be addressable by the module that owns it
/// See <https://webassembly.github.io/spec/core/exec/runtime.html#store>
pub(crate) struct State {
    // Concrete type indexes in store instances address this canonical type space.
    pub(crate) canonical_types: Vec<SubType>,
    pub(crate) canonical_rec_group_lengths: Vec<u32>,
    pub(crate) tables: Vec<TableInstance>,
    pub(crate) memories: Vec<MemoryInstance>,
    #[cfg(feature = "std")]
    pub(crate) shared_memories: Vec<MemoryShared>,
    pub(crate) globals: Globals,
    pub(crate) tags: Vec<TagInstance>,
    pub(crate) elements: Vec<ElementInstance>,
    pub(crate) data: Vec<DataInstance>,
    pub(crate) gc: gc::GcHeap,
    pub(crate) roots: gc::Roots,
}

impl State {
    /// Allocates a memory and returns its store address.
    pub(crate) fn new_memory(&mut self, ty: MemoryType, limiter: Option<&dyn ResourceLimiter>) -> Result<MemAddr> {
        let instance = cold_err!(MemoryInstance::new(ty, limiter))?;
        #[cfg(feature = "std")]
        if ty.shared() {
            return self.add_shared_memory(MemoryShared::from_instance(instance));
        }
        let addr =
            MemAddr::try_from(self.memories.len()).map_err(|_| Error::UnsupportedFeature("too many memories"))?;
        if addr >= SHARED_MEM_BIT {
            return Err(Error::UnsupportedFeature("too many memories"));
        }
        self.memories.push(instance);
        Ok(addr)
    }

    /// Adds a store slot for a shared memory. Slots may share a backing.
    #[cfg(feature = "std")]
    pub(crate) fn add_shared_memory(&mut self, memory: MemoryShared) -> Result<MemAddr> {
        let addr = MemAddr::try_from(self.shared_memories.len())
            .map_err(|_| Error::UnsupportedFeature("too many shared memories"))?;
        if addr >= SHARED_MEM_BIT - 1 {
            return Err(Error::UnsupportedFeature("too many shared memories"));
        }
        self.shared_memories.push(memory);
        Ok(addr | SHARED_MEM_BIT)
    }

    /// Gets the shared backing for a tagged store address.
    #[cfg(feature = "std")]
    #[inline]
    pub(crate) fn get_shared_mem(&self, addr: MemAddr) -> &MemoryShared {
        debug_assert_ne!(addr & SHARED_MEM_BIT, 0);
        &self.shared_memories[(addr & !SHARED_MEM_BIT) as usize]
    }

    /// Accesses memory bytes. Shared memories take the lock in an out-of-line call.
    #[inline(always)]
    pub(crate) fn with_memory<R>(
        &mut self,
        addr: MemAddr,
        body: impl FnOnce(&mut MemoryStorage, MemoryType) -> R,
    ) -> R {
        #[cfg(feature = "std")]
        if addr & SHARED_MEM_BIT != 0 {
            return self.with_shared_memory(addr, body);
        }
        let memory = self.get_mem_mut(addr);
        body(&mut memory.inner, memory.kind)
    }

    #[cfg(feature = "std")]
    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn with_shared_memory<R>(&self, addr: MemAddr, body: impl FnOnce(&mut MemoryStorage, MemoryType) -> R) -> R {
        let mut guard = self.get_shared_mem(addr).lock();
        let kind = guard.kind;
        body(&mut guard.inner, kind)
    }

    /// Loads a fixed-width value at a guest base plus offset.
    #[inline(always)]
    pub(crate) fn load_memory<T: MemValue<N>, const N: usize>(
        &mut self,
        addr: MemAddr,
        base: usize,
        offset: u64,
    ) -> Result<T, Trap> {
        self.with_memory_at(addr, base, offset, |bytes| T::from_mem_bytes(*bytes))
    }

    /// Stores a fixed-width value at a guest base plus offset.
    #[inline(always)]
    pub(crate) fn store_memory<T: MemValue<N>, const N: usize>(
        &mut self,
        addr: MemAddr,
        base: usize,
        offset: u64,
        value: T,
    ) -> Result<(), Trap> {
        self.with_memory_at(addr, base, offset, move |bytes| *bytes = value.to_mem_bytes())
    }

    /// Accesses a fixed-width memory operand without capturing its address in the callback.
    #[inline(always)]
    pub(crate) fn with_memory_at<const N: usize, R>(
        &mut self,
        addr: MemAddr,
        base: usize,
        offset: u64,
        access: impl FnOnce(&mut [u8; N]) -> R,
    ) -> Result<R, Trap> {
        #[cfg(feature = "std")]
        if addr & SHARED_MEM_BIT != 0 {
            return self.with_shared_memory_at(addr, base, offset, access);
        }
        let bytes = self.get_mem_mut(addr).inner.read_fixed_at_offset_mut::<N>(base, offset)?;
        Ok(access(bytes))
    }

    #[cfg(feature = "std")]
    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn with_shared_memory_at<const N: usize, R>(
        &self,
        addr: MemAddr,
        base: usize,
        offset: u64,
        access: impl FnOnce(&mut [u8; N]) -> R,
    ) -> Result<R, Trap> {
        let mut guard = self.get_shared_mem(addr).lock();
        let bytes = guard.inner.read_fixed_at_offset_mut::<N>(base, offset)?;
        Ok(access(bytes))
    }

    /// Accesses memory for an atomic instruction with the shared lock inlined.
    #[inline(always)]
    pub(crate) fn with_atomic_memory<R>(
        &mut self,
        addr: MemAddr,
        body: impl FnOnce(&mut MemoryStorage, MemoryType) -> R,
    ) -> R {
        #[cfg(feature = "std")]
        if addr & SHARED_MEM_BIT != 0 {
            let mut guard = self.get_shared_mem(addr).lock();
            let kind = guard.kind;
            return body(&mut guard.inner, kind);
        }
        let memory = self.get_mem_mut(addr);
        body(&mut memory.inner, memory.kind)
    }

    /// Returns the immutable memory type without taking a shared-memory lock.
    pub(crate) fn memory_type(&self, addr: MemAddr) -> MemoryType {
        #[cfg(feature = "std")]
        if addr & SHARED_MEM_BIT != 0 {
            return self.shared_memories[(addr & !SHARED_MEM_BIT) as usize].ty();
        }
        self.get_mem(addr).kind
    }

    /// Returns the memory architecture and published page count without locking.
    pub(crate) fn memory_size(&self, addr: MemAddr) -> (MemoryArch, usize) {
        #[cfg(feature = "std")]
        if addr & SHARED_MEM_BIT != 0 {
            let memory = &self.shared_memories[(addr & !SHARED_MEM_BIT) as usize];
            return (memory.ty().arch(), memory.page_count());
        }
        let memory = self.get_mem(addr);
        (memory.kind.arch(), memory.page_count)
    }

    /// Grows ordinary or shared memory without holding a shared lock during limiter callbacks.
    pub(crate) fn grow_mem(
        &mut self,
        addr: MemAddr,
        pages: i64,
        limiter: Option<&dyn ResourceLimiter>,
    ) -> Result<Option<i64>, Trap> {
        #[cfg(feature = "std")]
        if addr & SHARED_MEM_BIT != 0 {
            return self.shared_memories[(addr & !SHARED_MEM_BIT) as usize].grow_with_limiter(pages, limiter);
        }
        self.get_mem_mut(addr).grow(pages, limiter)
    }

    /// Copies between memories, locking at most one shared backing at a time.
    pub(crate) fn copy_memories(
        &mut self,
        dst_addr: MemAddr,
        dst: usize,
        src_addr: MemAddr,
        src: usize,
        size: usize,
    ) -> Result<(), Trap> {
        if dst_addr != src_addr && (dst_addr | src_addr) & SHARED_MEM_BIT == 0 {
            let (destination, source) = self.get_mems_mut(dst_addr, src_addr);
            return destination.copy_from_memory(dst, source, src, size);
        }

        let same_memory = dst_addr == src_addr;
        #[cfg(feature = "std")]
        let same_memory = same_memory
            || (dst_addr & src_addr & SHARED_MEM_BIT != 0
                && self.shared_memories[(dst_addr & !SHARED_MEM_BIT) as usize]
                    .same_instance(&self.shared_memories[(src_addr & !SHARED_MEM_BIT) as usize]));

        if same_memory {
            return self.with_memory(dst_addr, |memory, _| memory.copy_within(dst, src, size));
        }

        // Never hold two backing locks, since another store may copy in the opposite direction.
        // Growth cannot invalidate these ranges. Check both before changing the destination.
        self.with_memory(src_addr, |source, _| {
            source.checked_range(src, size).ok_or_else(|| memory_oob(src, size, source.len()))
        })?;
        self.with_memory(dst_addr, |destination, _| {
            destination.checked_range(dst, size).ok_or_else(|| memory_oob(dst, size, destination.len()))
        })?;
        let mut bytes = [0u8; 4096];
        for offset in (0..size).step_by(bytes.len()) {
            let chunk = bytes.len().min(size - offset);
            let buffer = &mut bytes[..chunk];
            self.with_memory(src_addr, |source, _| {
                source.read_exact(src + offset, buffer).expect_unreachable("source range checked before copy");
            });
            self.with_memory(dst_addr, |destination, _| {
                destination
                    .write_all(dst + offset, &bytes[..chunk])
                    .expect_unreachable("destination range checked before copy");
            });
        }
        Ok(())
    }

    pub(crate) fn new(config: &Config) -> Self {
        Self {
            canonical_types: Vec::new(),
            canonical_rec_group_lengths: Vec::new(),
            tables: Vec::new(),
            memories: Vec::new(),
            #[cfg(feature = "std")]
            shared_memories: Vec::new(),
            globals: Globals::default(),
            tags: Vec::new(),
            elements: Vec::new(),
            data: Vec::new(),
            gc: gc::GcHeap::new(config),
            roots: gc::Roots::new(),
        }
    }

    pub(crate) fn collect_gc(&mut self, additional: impl IntoIterator<Item = ValueRef>) -> Result<(), gc::AllocError> {
        let canonical_types = &self.canonical_types;
        let store_roots = self
            .globals
            .globals_32()
            .filter(|(_, ty)| Self::type_may_contain_gc_in(canonical_types, &ty.ty))
            .map(|(value, _)| ValueRef::from_raw(*value))
            .chain(
                self.tables
                    .iter()
                    .filter(|table| {
                        Self::type_may_contain_gc_in(canonical_types, &WasmType::Ref(table.kind.element_type))
                    })
                    .flat_map(|table| table.elements.iter().copied()),
            )
            .chain(
                self.elements
                    .iter()
                    .filter(|element| Self::type_may_contain_gc_in(canonical_types, &WasmType::Ref(element.ty)))
                    .flat_map(|element| element.items.iter().flatten().copied()),
            )
            .chain(additional);
        let roots = self.roots.values().chain(store_roots);
        self.gc.collect(roots)
    }

    fn type_may_contain_gc_in(types: &[SubType], ty: &WasmType) -> bool {
        let WasmType::Ref(ty) = ty else { return false };
        if let Some(type_addr) = ty.type_index() {
            return matches!(types[type_addr as usize].composite, CompositeType::Struct(_) | CompositeType::Array(_));
        }
        ty.abstract_heap_type().is_some_and(AbstractHeapType::may_reference_gc_object)
    }

    /// Allocates an object, collecting from all runtime roots when needed.
    pub(crate) fn alloc_gc_object(
        &mut self,
        type_addr: TypeAddr,
        values: Vec<RuntimeValue>,
        additional_roots: impl IntoIterator<Item = ValueRef>,
    ) -> Result<ValueRef, Trap> {
        let trace_references = self.get_type(type_addr).composite.has_reference_fields();
        self.collect_for_allocation(&values, trace_references, additional_roots)?;
        self.gc.alloc(type_addr, values, trace_references)
    }

    /// Allocates a traced exception object, collecting with its payload as temporary roots.
    pub(crate) fn alloc_exception(
        &mut self,
        tag_addr: TagAddr,
        payload: Vec<RuntimeValue>,
        additional_roots: impl IntoIterator<Item = ValueRef>,
    ) -> Result<ValueRef, Trap> {
        self.collect_for_allocation(&payload, true, additional_roots)?;
        let params = self.canonical_types[self.tags[tag_addr as usize].type_addr as usize]
            .as_func()
            .expect("validated tag signature")
            .params();
        self.gc.alloc_exception(tag_addr, payload, |index| {
            Self::type_may_contain_gc_in(&self.canonical_types, &params[index])
        })
    }

    fn collect_for_allocation(
        &mut self,
        values: &[RuntimeValue],
        trace_references: bool,
        additional_roots: impl IntoIterator<Item = ValueRef>,
    ) -> Result<(), Trap> {
        if self.gc.should_collect(values.len(), trace_references) {
            let roots = additional_roots.into_iter().chain(values.iter().filter_map(RuntimeValue::as_reference));
            cold_err!(self.collect_gc(roots)).map_err(|_| Trap::OutOfMemory)?;
        }
        Ok(())
    }

    /// Resolves a non-null object of the expected canonical type.
    pub(crate) fn gc_object(
        &self,
        reference: ValueRef,
        expected_type: TypeAddr,
    ) -> Result<(gc::Handle, &gc::GcObject), Trap> {
        if reference.is_null() {
            return Err(if self.get_type(expected_type).as_array().is_some() {
                Trap::NullArrayReference
            } else {
                Trap::NullStructReference
            });
        }
        let (handle, object) = self.gc.resolve(reference).ok_or(Trap::InvalidReference)?;
        if !self.type_addr_is_subtype(object.composite_type()?, expected_type) {
            return Err(Trap::InvalidReference);
        }
        Ok((handle, object))
    }

    /// Returns whether one canonical type is a subtype of another.
    pub(crate) fn type_addr_is_subtype(&self, mut actual: TypeAddr, expected: TypeAddr) -> bool {
        loop {
            if actual == expected {
                return true;
            }
            let Some(supertype) = self.get_type(actual).supertype else { return false };
            actual = supertype;
        }
    }

    /// Returns whether one reference type is a subtype of another.
    pub(crate) fn ref_type_is_subtype(&self, actual: RefType, expected: RefType) -> bool {
        if actual.is_nullable() && !expected.is_nullable() {
            return false;
        }
        self.heap_type_is_subtype(actual, expected)
    }

    /// Returns whether one value type is a subtype of another.
    pub(crate) fn value_type_is_subtype(&self, actual: WasmType, expected: WasmType) -> bool {
        match (actual, expected) {
            (WasmType::Ref(actual), WasmType::Ref(expected)) => self.ref_type_is_subtype(actual, expected),
            _ => actual == expected,
        }
    }

    fn heap_type_is_subtype(&self, actual: RefType, expected: RefType) -> bool {
        if let Some(expected_addr) = expected.type_index() {
            let Some(actual_addr) = actual.type_index() else {
                return matches!(
                    (actual.abstract_heap_type(), &self.get_type(expected_addr).composite),
                    (Some(AbstractHeapType::NoFunc), CompositeType::Func(_))
                        | (Some(AbstractHeapType::None), CompositeType::Struct(_) | CompositeType::Array(_))
                );
            };
            return self.type_addr_is_subtype(actual_addr, expected_addr);
        }

        let expected = expected.abstract_heap_type().expect("abstract reference type");
        if let Some(actual_addr) = actual.type_index() {
            return match &self.get_type(actual_addr).composite {
                CompositeType::Func(_) => expected == AbstractHeapType::Func,
                CompositeType::Struct(_) => {
                    matches!(expected, AbstractHeapType::Struct | AbstractHeapType::Eq | AbstractHeapType::Any)
                }
                CompositeType::Array(_) => {
                    matches!(expected, AbstractHeapType::Array | AbstractHeapType::Eq | AbstractHeapType::Any)
                }
            };
        }

        let actual = actual.abstract_heap_type().expect("abstract reference type");
        actual == expected
            || match actual {
                AbstractHeapType::None => matches!(
                    expected,
                    AbstractHeapType::I31
                        | AbstractHeapType::Struct
                        | AbstractHeapType::Array
                        | AbstractHeapType::Eq
                        | AbstractHeapType::Any
                ),
                AbstractHeapType::I31 | AbstractHeapType::Struct | AbstractHeapType::Array => {
                    matches!(expected, AbstractHeapType::Eq | AbstractHeapType::Any)
                }
                AbstractHeapType::Eq => expected == AbstractHeapType::Any,
                AbstractHeapType::NoFunc => expected == AbstractHeapType::Func,
                AbstractHeapType::NoExtern => expected == AbstractHeapType::Extern,
                AbstractHeapType::NoExn => expected == AbstractHeapType::Exn,
                _ => false,
            }
    }

    /// Returns whether a runtime reference has the expected type.
    pub(crate) fn value_ref_matches(&self, funcs: &Functions, value: ValueRef, expected: RefType) -> bool {
        if value.is_null() {
            return expected.is_nullable();
        }
        if expected.abstract_heap_type() == Some(AbstractHeapType::Extern) {
            return true;
        }
        let expected_func = expected.type_index().is_some_and(|addr| self.get_type(addr).as_func().is_some())
            || expected.abstract_heap_type() == Some(AbstractHeapType::Func);
        if expected_func {
            let Some(func_addr) = value.addr() else { return false };
            if !funcs.contains(func_addr) {
                return false;
            }
            let type_addr = funcs.type_addr(func_addr);
            return self.ref_type_is_subtype(RefType::new_concrete(false, type_addr), expected);
        }
        if expected.abstract_heap_type() == Some(AbstractHeapType::Exn) {
            return self.gc.get(value).is_some_and(|object| object.exception_tag().is_ok());
        }
        if value.is_i31() {
            return self.ref_type_is_subtype(RefType::new_abstract(false, AbstractHeapType::I31), expected);
        }
        if value.is_host_any() {
            return self.ref_type_is_subtype(RefType::new_abstract(false, AbstractHeapType::Any), expected);
        }

        let Some(object) = self.gc.get(value) else { return false };
        let Ok(type_addr) = object.composite_type() else { return false };
        let actual = RefType::new_concrete(false, type_addr);
        self.ref_type_is_subtype(actual, expected)
    }

    #[inline]
    pub(crate) fn get_type(&self, addr: TypeAddr) -> &SubType {
        &self.canonical_types[addr as usize]
    }

    #[inline]
    pub(crate) fn get_canonical_func_type(&self, addr: TypeAddr) -> &FuncType {
        self.get_type(addr).as_func().expect("validated function address references a function type")
    }

    #[inline]
    fn get_disjoint_mut<T>(items: &mut [T], addr: Addr, addr2: Addr) -> (&mut T, &mut T) {
        let [item_a, item_b] = items.get_disjoint_mut([addr as usize, addr2 as usize]).unwrap_invariant();
        (item_a, item_b)
    }

    #[inline]
    pub(crate) fn get_tag(&self, addr: TagAddr) -> &TagInstance {
        &self.tags[addr as usize]
    }

    /// Get the memory at the actual index in the store
    #[inline]
    pub(crate) fn get_mem(&self, addr: MemAddr) -> &MemoryInstance {
        debug_assert_eq!(addr & SHARED_MEM_BIT, 0);
        &self.memories[addr as usize]
    }

    /// Get the memory at the actual index in the store
    #[inline]
    pub(crate) fn get_mem_mut(&mut self, addr: MemAddr) -> &mut MemoryInstance {
        debug_assert_eq!(addr & SHARED_MEM_BIT, 0);
        self.memories.get_mut(addr as usize).unwrap_invariant()
    }

    /// Get the memory at the actual index in the store
    #[inline]
    pub(crate) fn get_mems_mut(&mut self, addr: MemAddr, addr2: MemAddr) -> (&mut MemoryInstance, &mut MemoryInstance) {
        debug_assert_eq!((addr | addr2) & SHARED_MEM_BIT, 0);
        Self::get_disjoint_mut(&mut self.memories, addr, addr2)
    }

    /// Get the table at the actual index in the store
    #[inline]
    pub(crate) fn get_table(&self, addr: TableAddr) -> &TableInstance {
        &self.tables[addr as usize]
    }

    /// Get the table at the actual index in the store
    #[inline]
    pub(crate) fn get_table_mut(&mut self, addr: TableAddr) -> &mut TableInstance {
        &mut self.tables[addr as usize]
    }

    /// Get two mutable tables at the actual index in the store
    pub(crate) fn get_tables_mut(
        &mut self,
        addr: TableAddr,
        addr2: TableAddr,
    ) -> (&mut TableInstance, &mut TableInstance) {
        Self::get_disjoint_mut(&mut self.tables, addr, addr2)
    }

    /// Get the data at the actual index in the store
    #[inline]
    pub(crate) fn get_data_mut(&mut self, addr: DataAddr) -> &mut DataInstance {
        &mut self.data[addr as usize]
    }

    /// Get the element at the actual index in the store
    #[inline]
    pub(crate) fn get_elem_mut(&mut self, addr: ElemAddr) -> &mut ElementInstance {
        &mut self.elements[addr as usize]
    }

    /// Returns a global in its internal value representation.
    pub(crate) fn global_value(&self, addr: GlobalAddr) -> RuntimeValue {
        let ty = self.globals.ty(addr).ty;
        match ty {
            WasmType::I32 | WasmType::F32 => RuntimeValue::Value32(Value32::global_get(&self.globals, addr)),
            WasmType::I64 | WasmType::F64 => RuntimeValue::Value64(Value64::global_get(&self.globals, addr)),
            WasmType::Ref(_) => RuntimeValue::ValueRef(ValueRef::global_get(&self.globals, addr)),
            WasmType::V128 => RuntimeValue::Value128(Value128::global_get(&self.globals, addr)),
        }
    }

    /// Sets a global from its internal value representation.
    pub(crate) fn set_global_value(&mut self, addr: GlobalAddr, value: RuntimeValue) -> Result<()> {
        let ty = self.globals.ty(addr);
        if !ty.mutable {
            cold_path();
            return Err(Error::other("global is immutable"));
        }
        match value {
            RuntimeValue::Value32(value) => Value32::global_set(&mut self.globals, addr, value),
            RuntimeValue::Value64(value) => Value64::global_set(&mut self.globals, addr, value),
            RuntimeValue::ValueRef(value) => ValueRef::global_set(&mut self.globals, addr, value),
            RuntimeValue::Value128(value) => Value128::global_set(&mut self.globals, addr, value),
        }
        Ok(())
    }
}

impl Default for State {
    fn default() -> Self {
        Self::new(&Config::default())
    }
}
