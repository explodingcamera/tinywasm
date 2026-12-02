use crate::{Result, Trap, interpreter::Value128};

mod instance;
#[cfg(feature = "std")]
mod shared;
mod vec;

pub(crate) use instance::MemoryInstance;
#[cfg(feature = "std")]
pub use shared::{MemoryShared, MemorySharedGuard};
pub(crate) use vec::VecMemory;

/// Internal storage for a linear memory.
pub(crate) type MemoryStorage = VecMemory;

/// A trait for types that can be converted to and from static byte arrays.
pub(crate) trait MemValue<const N: usize>: Copy + Default {
    /// Store a value in memory.
    fn to_mem_bytes(self) -> [u8; N];
    fn from_mem_bytes(bytes: [u8; N]) -> Self;

    #[inline(always)]
    fn load_at(mem: &MemoryStorage, addr: usize) -> Result<Self, Trap> {
        Ok(Self::from_mem_bytes(*cold_err!(mem.read_fixed::<N>(addr))?))
    }

    #[inline(always)]
    fn store_at(self, mem: &mut MemoryStorage, addr: usize) -> Result<(), Trap> {
        mem.write_fixed::<N>(addr, &self.to_mem_bytes())
    }

    #[inline(always)]
    fn store_at_offset(self, mem: &mut MemoryStorage, base: usize, offset: u64) -> Result<(), Trap> {
        let address = cold_err!(mem.effective_addr::<N>(base, offset))?;
        cold_err!(self.store_at(mem, address))
    }
}

macro_rules! impl_mem_traits {
    ($($ty:ty, $size:expr),* $(,)?) => {
        $(
            impl MemValue<$size> for $ty {
                #[inline(always)]
                fn to_mem_bytes(self) -> [u8; $size] {
                    self.to_le_bytes()
                }

                #[inline(always)]
                fn from_mem_bytes(bytes: [u8; $size]) -> Self {
                    Self::from_le_bytes(bytes)
                }

            }
        )*
    };
}

impl_mem_traits!(u8, 1, i8, 1, u16, 2, i16, 2, u32, 4, i32, 4, f32, 4, u64, 8, i64, 8, f64, 8);

impl MemValue<16> for Value128 {
    #[inline(always)]
    fn to_mem_bytes(self) -> [u8; 16] {
        self.0
    }

    #[inline(always)]
    fn from_mem_bytes(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }
}

#[cold]
pub(crate) fn memory_oob(_offset: usize, _len: usize, _max: usize) -> crate::Trap {
    crate::log::debug!("out of bounds memory access: offset={}, len={}, max={}", _offset, _len, _max);
    crate::Trap::MemoryOutOfBounds
}
