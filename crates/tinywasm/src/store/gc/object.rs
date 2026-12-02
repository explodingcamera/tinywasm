use alloc::{boxed::Box, vec::Vec};
use core::mem::size_of;
use core::ops::Range;

use tinywasm_types::{TagAddr, TypeAddr};

use crate::engine::Config;
use crate::interpreter::{RuntimeValue, ValueRef};
use crate::shared::StoreShared;
use crate::{ResourceLimiter, Trap};

use super::{AllocError, Arena, Handle, Trace};

pub(crate) struct GcObject {
    kind: GcObjectKind,
    pub(crate) values: Box<[RuntimeValue]>,
    references: Option<Box<[Option<Handle>]>>,
}

impl GcObject {
    /// Returns the canonical type of a struct or array.
    pub(crate) fn composite_type(&self) -> Result<TypeAddr, Trap> {
        match self.kind {
            GcObjectKind::Composite(ty) => Ok(ty),
            GcObjectKind::Exception(_) => Err(Trap::InvalidReference),
        }
    }

    /// Returns an exception's tag address.
    pub(crate) fn exception_tag(&self) -> Result<TagAddr, Trap> {
        match self.kind {
            GcObjectKind::Exception(tag) => Ok(tag),
            GcObjectKind::Composite(_) => Err(Trap::InvalidReference),
        }
    }

    /// Validates an array range, including zero-length ranges at the end.
    pub(crate) fn array_range(&self, start: usize, len: usize) -> Result<Range<usize>, Trap> {
        let end = start.checked_add(len).filter(|&end| end <= self.values.len()).ok_or(Trap::ArrayOutOfBounds)?;
        Ok(start..end)
    }
}

#[derive(Clone, Copy)]
enum GcObjectKind {
    Composite(TypeAddr),
    Exception(TagAddr),
}

impl Trace for GcObject {
    fn trace(&self, mark: &mut impl FnMut(Handle)) {
        if let Some(references) = &self.references {
            references.iter().flatten().copied().for_each(mark);
        }
    }
}

pub(crate) struct GcHeap {
    objects: Arena<GcObject>,
    directory: Vec<(u32, Handle)>,
    next_key: u32,
    resource_limiter: Option<StoreShared<dyn ResourceLimiter>>,
}

impl Default for GcHeap {
    fn default() -> Self {
        Self::new(&Config::default())
    }
}

impl GcHeap {
    /// Creates a heap with the configured allocation threshold.
    pub(crate) fn new(config: &Config) -> Self {
        Self {
            objects: Arena::new(config.gc_collection_threshold),
            directory: Vec::new(),
            next_key: 0,
            resource_limiter: config.resource_limiter.clone(),
        }
    }

    #[inline]
    /// Resolves a compact reference to its generation-checked arena handle.
    fn handle(&self, value: ValueRef) -> Option<Handle> {
        Self::lookup(&self.directory, value)
    }

    fn lookup(directory: &[(u32, Handle)], value: ValueRef) -> Option<Handle> {
        let key = value.addr()?;
        let index = directory.binary_search_by_key(&key, |entry| entry.0).ok()?;
        Some(directory[index].1)
    }

    fn traced_handle(directory: &[(u32, Handle)], value: RuntimeValue) -> Option<Handle> {
        match value {
            RuntimeValue::ValueRef(value) => Self::lookup(directory, value),
            _ => None,
        }
    }

    #[inline]
    pub(crate) fn get(&self, value: ValueRef) -> Option<&GcObject> {
        self.resolve(value).map(|(_, object)| object)
    }

    /// Looks up a live object and its handle.
    #[inline]
    pub(crate) fn resolve(&self, value: ValueRef) -> Option<(Handle, &GcObject)> {
        let handle = self.handle(value)?;
        Some((handle, self.objects.get(handle)?))
    }

    #[inline]
    pub(crate) fn get_handle(&self, handle: Handle) -> Option<&GcObject> {
        self.objects.get(handle)
    }

    fn value_size(trace_references: bool) -> usize {
        size_of::<RuntimeValue>() + if trace_references { size_of::<Option<Handle>>() } else { 0 }
    }

    pub(crate) fn check_allocation(&self, value_count: usize, trace_references: bool) -> Result<(), Trap> {
        let out_of_line_bytes = value_count.checked_mul(Self::value_size(trace_references)).ok_or(Trap::OutOfMemory)?;
        let allocation_size = Arena::<GcObject>::allocation_size(out_of_line_bytes).ok_or(Trap::OutOfMemory)?;
        let desired = self.objects.allocated_bytes.checked_add(allocation_size).ok_or(Trap::OutOfMemory)?;
        if let Some(limiter) = &self.resource_limiter
            && !limiter.gc_growing(self.objects.allocated_bytes, desired, None)?
        {
            return Err(Trap::OutOfMemory);
        }
        Ok(())
    }

    /// Checks the GC limit and reserves space for `len` values.
    pub(crate) fn reserve_values(&self, len: usize, trace_references: bool) -> Result<Vec<RuntimeValue>, Trap> {
        self.check_allocation(len, trace_references)?;
        let mut values = Vec::new();
        cold_err!(values.try_reserve_exact(len)).map_err(|_| Trap::OutOfMemory)?;
        Ok(values)
    }

    /// Allocates an object and returns its compact runtime reference.
    pub(crate) fn alloc(
        &mut self,
        type_addr: TypeAddr,
        values: Vec<RuntimeValue>,
        trace_references: bool,
    ) -> Result<ValueRef, Trap> {
        self.alloc_kind(GcObjectKind::Composite(type_addr), values, trace_references, |_| true)
    }

    /// Allocates an exception and traces references in its payload.
    pub(crate) fn alloc_exception(
        &mut self,
        tag_addr: TagAddr,
        payload: Vec<RuntimeValue>,
        trace_field: impl Fn(usize) -> bool,
    ) -> Result<ValueRef, Trap> {
        self.alloc_kind(GcObjectKind::Exception(tag_addr), payload, true, trace_field)
    }

    fn alloc_kind(
        &mut self,
        kind: GcObjectKind,
        values: Vec<RuntimeValue>,
        trace_references: bool,
        trace_field: impl Fn(usize) -> bool,
    ) -> Result<ValueRef, Trap> {
        let out_of_line_bytes =
            values.len().checked_mul(Self::value_size(trace_references)).ok_or(Trap::OutOfMemory)?;
        if self.next_key >= 1 << 30 {
            return Err(Trap::OutOfMemory);
        }
        let key = self.next_key;
        self.next_key += 1;
        let references = if trace_references {
            let mut references = Vec::new();
            references.try_reserve_exact(values.len()).map_err(|_| Trap::OutOfMemory)?;
            references.extend(values.iter().enumerate().map(|(index, value)| match value {
                RuntimeValue::ValueRef(value) if trace_field(index) => self.handle(*value),
                _ => None,
            }));
            Some(references.into_boxed_slice())
        } else {
            None
        };
        let object = GcObject { kind, values: values.into_boxed_slice(), references };
        self.directory.try_reserve(1).map_err(|_| Trap::OutOfMemory)?;
        let handle = self.objects.alloc(object, out_of_line_bytes).map_err(|_| Trap::OutOfMemory)?;
        self.directory.push((key, handle));
        Ok(ValueRef::from_category_addr(key))
    }

    pub(crate) fn set(&mut self, object: Handle, index: usize, value: RuntimeValue) -> Option<()> {
        let reference = Self::traced_handle(&self.directory, value);
        let object = self.objects.get_mut(object)?;
        *object.values.get_mut(index)? = value;
        if let Some(references) = &mut object.references {
            references[index] = reference;
        }
        Some(())
    }

    /// Replaces a contiguous range and updates its traced references.
    pub(crate) fn write_values(
        &mut self,
        object: Handle,
        index: usize,
        values: impl ExactSizeIterator<Item = RuntimeValue>,
    ) -> Option<()> {
        let end = index.checked_add(values.len())?;
        let object = self.objects.get_mut(object)?;
        let slots = object.values.get_mut(index..end)?;
        if let Some(references) = &mut object.references {
            for ((slot, reference), value) in slots.iter_mut().zip(&mut references[index..end]).zip(values) {
                *slot = value;
                *reference = Self::traced_handle(&self.directory, value);
            }
        } else {
            for (slot, value) in slots.iter_mut().zip(values) {
                *slot = value;
            }
        }
        Some(())
    }

    /// Fills a contiguous range and updates its traced references.
    pub(crate) fn fill(&mut self, object: Handle, range: Range<usize>, value: RuntimeValue) -> Option<()> {
        let reference = Self::traced_handle(&self.directory, value);
        let object = self.objects.get_mut(object)?;
        object.values.get_mut(range.clone())?.fill(value);
        if let Some(references) = &mut object.references {
            references[range].fill(reference);
        }
        Some(())
    }

    pub(crate) fn should_collect(&self, value_count: usize, trace_references: bool) -> bool {
        self.objects.should_collect(value_count.saturating_mul(Self::value_size(trace_references)))
    }

    /// Reclaims objects unreachable from runtime roots.
    pub(crate) fn collect(&mut self, roots: impl IntoIterator<Item = ValueRef>) -> Result<(), AllocError> {
        let directory = &self.directory;
        let root_handles = roots.into_iter().filter_map(|value| Self::lookup(directory, value));
        self.objects.collect(root_handles)?;
        self.directory.retain(|(_, handle)| self.objects.get(*handle).is_some());
        Ok(())
    }

    /// Copies a checked array range, allowing overlapping ranges in the same object.
    pub(crate) fn copy(&mut self, src: Handle, src_range: Range<usize>, dst: Handle, dst_index: usize) -> Option<()> {
        if src == dst {
            let object = self.objects.get_mut(src)?;
            object.values.copy_within(src_range.clone(), dst_index);
            if let Some(references) = &mut object.references {
                references.copy_within(src_range, dst_index);
            }
            return Some(());
        }
        let (src, dst) = self.objects.get_disjoint_mut(src, dst)?;
        let src_values = src.values.get(src_range.clone())?;
        let dst_end = dst_index.checked_add(src_values.len())?;
        dst.values.get_mut(dst_index..dst_end)?.copy_from_slice(src_values);
        if let Some(dst_refs) = &mut dst.references {
            if let Some(src_refs) = &src.references {
                dst_refs[dst_index..dst_end].copy_from_slice(&src_refs[src_range]);
            } else {
                dst_refs[dst_index..dst_end].fill(None);
            }
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_keys_are_not_reused_after_collection() {
        let mut heap = GcHeap::default();
        let stale = heap.alloc(0, Vec::new(), false).unwrap();
        heap.collect([]).unwrap();
        let current = heap.alloc(0, Vec::new(), false).unwrap();

        assert_ne!(stale, current);
        assert!(heap.get(stale).is_none());
        assert!(heap.get(current).is_some());
    }

    #[test]
    fn compact_keys_do_not_resolve_in_another_heap() {
        let mut first = GcHeap::default();
        let second = GcHeap::default();
        let value = first.alloc(0, Vec::new(), false).unwrap();

        assert!(second.get(value).is_none());
    }

    #[test]
    fn collection_reclaims_object_cycles() {
        let mut heap = GcHeap::default();
        let first = heap.alloc(0, alloc::vec![RuntimeValue::ValueRef(ValueRef::NULL)], true).unwrap();
        let second = heap.alloc(0, alloc::vec![RuntimeValue::ValueRef(first)], true).unwrap();
        heap.set(heap.handle(first).unwrap(), 0, RuntimeValue::ValueRef(second)).unwrap();

        heap.collect([]).unwrap();

        assert!(heap.get(first).is_none());
        assert!(heap.get(second).is_none());
    }

    #[test]
    fn exception_payload_traces_only_managed_fields() {
        let mut heap = GcHeap::default();
        let payload = heap.alloc(0, Vec::new(), false).unwrap();
        let colliding_key = heap.alloc(0, Vec::new(), false).unwrap();
        // The funcref in slot 0 has the same bits as `colliding_key`.
        let fields = alloc::vec![RuntimeValue::ValueRef(colliding_key), RuntimeValue::ValueRef(payload)];
        let exception = heap.alloc_exception(0, fields, |index| index == 1).unwrap();

        heap.collect([exception]).unwrap();
        assert!(heap.get(payload).is_some());
        assert!(heap.get(colliding_key).is_none());

        heap.collect([]).unwrap();
        assert!(heap.get(exception).is_none());
        assert!(heap.get(payload).is_none());
    }
}
