use crate::{Result, Trap, UnwrapExt};
use alloc::vec::Vec;
use core::ops::Range;

use super::memory_oob;

/// A contiguous `Vec<u8>`-backed linear memory storage.
///
/// This is the default internal storage for [`super::MemoryInstance`].
pub(crate) struct VecMemory(Vec<u8>);

impl VecMemory {
    /// Returns a raw mutable pointer to the memory's backing allocation.
    /// Growth may invalidate the pointer. The caller must keep the store alive
    /// and uphold Rust's aliasing rules when dereferencing it.
    pub(crate) fn data_ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr()
    }

    /// Borrows the backing bytes.
    pub(crate) fn data(&self) -> &[u8] {
        &self.0
    }

    /// Borrows the backing bytes exclusively.
    pub(crate) fn data_mut(&mut self) -> &mut [u8] {
        &mut self.0
    }

    /// Tries to create a new memory with `len` zero-initialized bytes.
    pub(crate) fn try_new(len: usize) -> Result<Self, Trap> {
        let mut data = Vec::new();
        cold_err!(data.try_reserve(len)).map_err(|_| crate::Trap::OutOfMemory)?;
        data.resize(len, 0);
        Ok(Self(data))
    }

    #[inline(always)]
    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }

    /// Resolves the memory offset while retaining the byte length for bounds errors.
    #[inline(always)]
    pub(crate) fn effective_addr<const N: usize>(&self, base: usize, offset: u64) -> Result<usize, crate::Trap> {
        #[cfg(target_pointer_width = "64")]
        let address = base.checked_add(offset as usize);
        #[cfg(not(target_pointer_width = "64"))]
        let address = usize::try_from(offset).ok().and_then(|offset| base.checked_add(offset));
        address.ok_or_else(|| memory_oob(base, N, self.len()))
    }

    #[inline(always)]
    pub(crate) fn checked_range(&self, addr: usize, len: usize) -> Option<Range<usize>> {
        let end = addr.checked_add(len)?;
        (end <= self.0.len()).then_some(addr..end)
    }

    #[inline(always)]
    fn range(&self, addr: usize, len: usize) -> Result<Range<usize>, Trap> {
        self.checked_range(addr, len).ok_or_else(|| memory_oob(addr, len, self.len()))
    }

    /// Grows the backing allocation to `new_len`. Only called after the Wasm limits and any user
    /// limiter have accepted the grow.
    #[inline(always)]
    pub(crate) fn grow_to(&mut self, new_len: usize) -> Result<(), crate::Trap> {
        debug_assert!(new_len >= self.0.len(), "memory only grows");
        cold_err!(self.0.try_reserve(new_len - self.0.len())).map_err(|_| crate::Trap::OutOfMemory)?;
        self.0.resize(new_len, 0);
        Ok(())
    }

    /// Borrows exactly `N` bytes after checking the guest range.
    #[inline(always)]
    pub(crate) fn read_fixed<const N: usize>(&self, addr: usize) -> Result<&[u8; N], crate::Trap> {
        let range = self.range(addr, N)?;
        Ok(self.0[range].first_chunk().unwrap_invariant())
    }

    /// Borrows exactly `N` writable bytes after checking the guest range once.
    #[inline(always)]
    pub(crate) fn read_fixed_mut<const N: usize>(&mut self, addr: usize) -> Result<&mut [u8; N], crate::Trap> {
        let range = self.range(addr, N)?;
        Ok(self.0[range].first_chunk_mut().unwrap_invariant())
    }

    /// Borrows a fixed-width operand at a guest base plus offset.
    #[inline(always)]
    pub(crate) fn read_fixed_at_offset_mut<const N: usize>(
        &mut self,
        base: usize,
        offset: u64,
    ) -> Result<&mut [u8; N], Trap> {
        let address = cold_err!(self.effective_addr::<N>(base, offset))?;
        cold_err!(self.read_fixed_mut::<N>(address))
    }

    /// Writes exactly `N` bytes from `bytes` at `addr`.
    #[inline(always)]
    pub(crate) fn write_fixed<const N: usize>(&mut self, addr: usize, bytes: &[u8; N]) -> Result<(), crate::Trap> {
        self.read_fixed_mut::<N>(addr)?.copy_from_slice(bytes);
        Ok(())
    }

    /// Reads up to `dst.len()` bytes starting at `addr` and returns the number of bytes read.
    #[inline(always)]
    pub(crate) fn read(&self, addr: usize, dst: &mut [u8]) -> usize {
        if addr >= self.0.len() {
            return 0;
        }
        let read_len = dst.len().min(self.0.len() - addr);
        dst[..read_len].copy_from_slice(&self.0[addr..addr + read_len]);
        read_len
    }

    /// Writes up to `src.len()` bytes starting at `addr` and returns the number of bytes written.
    #[inline(always)]
    pub(crate) fn write(&mut self, addr: usize, src: &[u8]) -> usize {
        if addr >= self.0.len() {
            return 0;
        }
        let write_len = src.len().min(self.0.len() - addr);
        self.0[addr..addr + write_len].copy_from_slice(&src[..write_len]);
        write_len
    }

    /// Reads exactly `dst.len()` bytes starting at `addr`.
    #[inline(always)]
    pub(crate) fn read_exact(&self, addr: usize, dst: &mut [u8]) -> Result<(), Trap> {
        dst.copy_from_slice(&self.0[self.range(addr, dst.len())?]);
        Ok(())
    }

    /// Reads `len` bytes starting at `addr` into a newly allocated buffer.
    #[inline(always)]
    pub(crate) fn read_vec(&self, addr: usize, len: usize) -> Result<Vec<u8>, Trap> {
        Ok(self.0[self.range(addr, len)?].to_vec())
    }

    /// Writes all of `src` at `addr`.
    #[inline(always)]
    pub(crate) fn write_all(&mut self, addr: usize, src: &[u8]) -> Result<(), Trap> {
        let range = self.range(addr, src.len())?;
        self.0[range].copy_from_slice(src);
        Ok(())
    }

    /// Fills the range `[addr, addr + len)` with `val`.
    #[inline(always)]
    pub(crate) fn fill(&mut self, addr: usize, len: usize, val: u8) -> Result<(), Trap> {
        let range = self.range(addr, len)?;
        self.0[range].fill(val);
        Ok(())
    }

    /// Copies `len` bytes from `src` to `dst` within the memory.
    #[inline(always)]
    pub(crate) fn copy_within(&mut self, dst: usize, src: usize, len: usize) -> Result<(), Trap> {
        let src = self.range(src, len)?;
        self.range(dst, len)?;
        self.0.copy_within(src, dst);
        Ok(())
    }

    /// Copies from another memory, checking both ranges before mutation and reporting source errors first.
    #[inline(always)]
    pub(super) fn copy_from(
        &mut self,
        dst: usize,
        src_memory: &Self,
        src: usize,
        len: usize,
    ) -> Result<(), crate::Trap> {
        let src_range = cold_err!(src_memory.range(src, len))?;
        let dst_range = cold_err!(self.range(dst, len))?;
        self.0[dst_range].copy_from_slice(&src_memory.0[src_range]);
        Ok(())
    }
}
