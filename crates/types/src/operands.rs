//! Typed operands and their packed layouts.

use core::marker::PhantomData;

/// An index into the operand lane used by `T`.
#[cfg_attr(feature = "archive", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "archive", serde(transparent))]
#[repr(transparent)]
pub struct OperandIdx<T, const WIDTH: usize> {
    index: u32,
    #[cfg_attr(feature = "archive", serde(skip))]
    marker: PhantomData<T>,
}

/// An index into the 64-bit operand lane.
pub type Operand64Idx<T> = OperandIdx<T, 8>;

/// An index into the 128-bit operand lane.
pub type Operand128Idx<T> = OperandIdx<T, 16>;

impl<T, const WIDTH: usize> OperandIdx<T, WIDTH> {
    #[inline]
    #[doc(hidden)]
    pub const fn new(index: u32) -> Self {
        Self { index, marker: PhantomData }
    }

    /// Returns the underlying lane index.
    #[inline]
    pub const fn index(self) -> usize {
        self.index as usize
    }
}

impl<T, const WIDTH: usize> Copy for OperandIdx<T, WIDTH> {}
impl<T, const WIDTH: usize> Clone for OperandIdx<T, WIDTH> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T, const WIDTH: usize> PartialEq for OperandIdx<T, WIDTH> {
    fn eq(&self, other: &Self) -> bool {
        self.index == other.index
    }
}
impl<T, const WIDTH: usize> Eq for OperandIdx<T, WIDTH> {}

#[cfg(feature = "debug")]
impl<T, const WIDTH: usize> core::fmt::Debug for OperandIdx<T, WIDTH> {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        self.index.fmt(formatter)
    }
}

macro_rules! read_field {
    ($self:ident, bool, $offset:expr) => {{ $self.bytes[$offset] != 0 }};
    ($self:ident, u8, $offset:expr) => {{ $self.bytes[$offset] }};
    ($self:ident, idx128, $offset:expr) => {{ Operand128Idx::new(read_field!($self, u32, $offset)) }};
    ($self:ident, $kind:ident, $offset:expr) => {{
        const LEN: usize = core::mem::size_of::<$kind>();
        match <[u8; LEN]>::try_from(&$self.bytes[$offset..$offset + LEN]) {
            Ok(bytes) => $kind::from_le_bytes(bytes),
            Err(_) => {
                core::hint::cold_path();
                unreachable!("invalid operand field read")
            }
        }
    }};
}

macro_rules! write_field {
    ($self:ident, bool, $offset:expr, $value:expr) => {{ write_field!($self, u8, $offset, u8::from($value)) }};
    ($self:ident, idx128, $offset:expr, $value:expr) => {{ write_field!($self, u32, $offset, $value.index) }};
    ($self:ident, $kind:ident, $offset:expr, $value:expr) => {{
        let value: $kind = $value;
        $self.write::<{ $offset }, _>(value.to_le_bytes())
    }};
}

macro_rules! define_operand {
    ($name:ident, $len:literal) => {
        #[doc = concat!("A typed packed ", $len, "-byte operand value.")]
        #[cfg_attr(feature = "archive", derive(serde::Serialize, serde::Deserialize))]
        #[cfg_attr(feature = "archive", serde(transparent, bound = ""))]
        #[repr(C)]
        pub struct $name<T = ()> {
            bytes: [u8; $len],
            #[cfg_attr(feature = "archive", serde(skip))]
            marker: PhantomData<T>,
        }

        impl<T> $name<T> {
            #[inline]
            fn write<const OFFSET: usize, const N: usize>(&mut self, bytes: [u8; N]) {
                const { assert!(OFFSET + N <= $len) };
                self.bytes[OFFSET..OFFSET + N].copy_from_slice(&bytes);
            }

            /// The jump target at the start of a retargetable operand.
            #[inline(always)]
            pub fn target(&self) -> u32 {
                read_field!(self, u32, 0)
            }

            /// Replaces the jump target stored at the start of a retargetable operand.
            #[inline]
            pub fn with_target(mut self, target: u32) -> Self {
                write_field!(self, u32, 0, target);
                self
            }

            /// Changes the layout tag without modifying the packed bytes.
            #[inline(always)]
            #[doc(hidden)]
            pub fn cast<U>(self) -> $name<U> {
                $name { bytes: self.bytes, marker: PhantomData }
            }
        }

        impl<T> Copy for $name<T> {}
        impl<T> Clone for $name<T> {
            fn clone(&self) -> Self {
                *self
            }
        }
        impl<T> PartialEq for $name<T> {
            fn eq(&self, other: &Self) -> bool {
                self.bytes == other.bytes
            }
        }
        impl<T> Eq for $name<T> {}
        impl<T> PartialOrd for $name<T> {
            fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> {
                Some(self.cmp(other))
            }
        }
        impl<T> Ord for $name<T> {
            fn cmp(&self, other: &Self) -> core::cmp::Ordering {
                self.bytes.cmp(&other.bytes)
            }
        }
        impl<T> Default for $name<T> {
            fn default() -> Self {
                Self { bytes: [0; $len], marker: PhantomData }
            }
        }

        #[cfg(feature = "debug")]
        impl<T> core::fmt::Debug for $name<T> {
            fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                self.bytes.fmt(formatter)
            }
        }
    };
}

macro_rules! packed_layout {
    ($(#[$meta:meta])* $operand:ident, $layout:ident { $($fields:tt)* }) => {
        $(#[$meta])*
        pub enum $layout {}
        packed_layout!(@impl $operand, $layout; $($fields)*);
    };
    ($operand:ident { $($field:ident: $kind:ident @ $offset:tt),+ $(,)? }) => {
        packed_layout!(@impl $operand, packed_layout!(@type $($kind),+); $($field: $kind @ $offset),+);
    };
    (@type $kind:ident) => { packed_layout!(@field_type $kind) };
    (@type $($kind:ident),+) => { ($(packed_layout!(@field_type $kind)),+) };
    (@field_type idx128) => { Operand128Idx<[u8; 16]> };
    (@field_type $kind:ident) => { $kind };
    (@impl $operand:ident, $layout:ty; $($field:ident: $kind:ident @ $offset:tt),+ $(,)?) => {
        impl $operand<$layout> {
            /// Packs the fields into a pool operand.
            #[inline]
            pub fn new($($field: packed_layout!(@field_type $kind)),+) -> Self {
                let mut operand = Self::default();
                $(write_field!(operand, $kind, $offset, $field);)+
                operand
            }

            $(packed_layout!(@getter $field: $kind @ $offset);)+
        }
    };
    // The common accessor already reads the first u32 of a branch operand.
    (@getter target: u32 @ 0) => {};
    (@getter $field:ident: $kind:ident @ $offset:literal) => {
        #[doc = concat!("The `", stringify!($field), "` field.")]
        #[inline(always)]
        pub fn $field(&self) -> packed_layout!(@field_type $kind) {
            read_field!(self, $kind, $offset)
        }
    };
}

define_operand!(Operand64, 8);
define_operand!(Operand128, 16);

impl<T> Operand64Idx<T> {
    /// Resolves this index to a copied 64-bit packed operand.
    #[inline(always)]
    pub fn resolve(self, data: &crate::WasmFunctionData) -> Operand64<T> {
        data.operands64[self.index as usize].cast()
    }
}

impl<T> Operand128Idx<T> {
    /// Resolves this index to a copied 128-bit packed operand.
    #[inline(always)]
    pub fn resolve(self, data: &crate::WasmFunctionData) -> Operand128<T> {
        data.operands128[self.index as usize].cast()
    }
}

packed_layout!(Operand64 { value: i64 @ 0 });
packed_layout!(Operand64 { a: u32 @ 0, b: u32 @ 4 });
packed_layout!(Operand64 { a: u16 @ 0, b: u32 @ 2 });
packed_layout!(Operand64 { a: u32 @ 0, b: u16 @ 4 });
packed_layout!(Operand64 { a: u16 @ 0, b: u16 @ 2, c: u16 @ 4 });
packed_layout!(Operand64 { a: u16 @ 0, b: u16 @ 2, c: u32 @ 4 });
packed_layout!(Operand64 { a: u32 @ 0, b: i32 @ 4 });
packed_layout!(Operand64 { a: u32 @ 0, b: u16 @ 4, c: u16 @ 6 });
packed_layout!(Operand64 { a: u16 @ 0, b: idx128 @ 2 });
packed_layout!(Operand64 { a: u32 @ 0, b: idx128 @ 4 });
packed_layout!(Operand64 { a: u16 @ 0, b: u16 @ 2, c: idx128 @ 4 });
packed_layout!(Operand128 { a: u16 @ 0, b: u64 @ 2 });
packed_layout!(Operand128 { a: u32 @ 0, b: u64 @ 4 });
packed_layout!(Operand128 { a: u16 @ 0, b: u16 @ 2, c: u64 @ 4 });
packed_layout!(Operand128 { a: u32 @ 0, b: i64 @ 4 });
packed_layout!(Operand128 { a: u32 @ 0, b: i32 @ 4, c: u16 @ 8 });

packed_layout! {
    /// Identifies the packed full-width memory operand layout.
    Operand128, MemoryOperand { offset: u64 @ 0, memory: u32 @ 8 }
}

packed_layout! {
    /// Identifies a packed branch-table operand.
    Operand128, BranchTableOperand { target: u32 @ 0, start: u32 @ 4, size: u32 @ 8 }
}

packed_layout! {
    /// Identifies a packed constant memory-fill operand.
    Operand128, MemoryFillOperand { memory: u32 @ 0, byte: u8 @ 4, value: i32 @ 5 }
}

packed_layout! {
    /// Identifies a packed local update and branch operand.
    Operand128, LocalUpdateOperand { target: u32 @ 0, value: i32 @ 4, local: u16 @ 8, on_zero: bool @ 10 }
}

packed_layout! {
    /// Identifies a packed global update and branch operand.
    Operand128, GlobalUpdateOperand { target: u32 @ 0, value: i32 @ 4, global: u32 @ 8, on_zero: bool @ 12 }
}

packed_layout! {
    /// Identifies a packed local update, comparison, and branch operand.
    Operand128, LocalUpdateCmpOperand { target: u32 @ 0, value: i32 @ 4, local: u16 @ 8, right: u16 @ 10 }
}

/// Identifies the packed compact memory operand layout.
pub enum CompactMemoryOperand {}

impl Operand64<CompactMemoryOperand> {
    /// Creates a compact memory operand.
    #[inline]
    pub fn new(offset: u32, memory: u16) -> Self {
        let mut operand = Self::default();
        write_field!(operand, u32, 0, offset);
        write_field!(operand, u16, 4, memory);
        operand
    }

    /// Packs a full-width memory operand if its offset and memory index fit.
    #[inline]
    pub fn try_from_memory(memory: Operand128<MemoryOperand>, address64: bool) -> Option<Self> {
        let offset = u32::try_from(memory.offset()).ok()?;
        let index = u16::try_from(memory.memory()).ok()?;
        Some(Self::new(offset, index).with_address64(address64))
    }

    /// Records the statically known address width without growing the compact operand.
    #[inline]
    pub fn with_address64(mut self, address64: bool) -> Self {
        write_field!(self, u8, 6, u8::from(address64));
        self
    }

    /// Whether the address comes from the 64-bit scalar lane.
    #[inline(always)]
    pub fn address64(&self) -> bool {
        read_field!(self, u8, 6) != 0
    }

    /// Returns the static byte offset.
    #[inline(always)]
    pub fn offset(&self) -> u32 {
        read_field!(self, u32, 0)
    }

    /// Returns the module-local memory index.
    #[inline(always)]
    pub fn memory(&self) -> u16 {
        read_field!(self, u16, 4)
    }
}

impl Operand128<[u8; 16]> {
    #[inline]
    pub fn new(value: [u8; 16]) -> Self {
        Self { bytes: value, marker: PhantomData }
    }

    #[inline(always)]
    pub fn value(&self) -> [u8; 16] {
        self.bytes
    }
}

const _: () = {
    assert!(core::mem::size_of::<Operand64Idx<i64>>() == 4);
    assert!(core::mem::size_of::<Operand64>() == 8);
    assert!(core::mem::size_of::<Operand128>() == 16);
};
