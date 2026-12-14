macro_rules! simd_impl {
    ($(wasm => $wasm:block)? $(x86 => $x86:block)? $(neon => $neon:block)? generic => $generic:block) => {
        cfg_select! {
            $(tw_simd_backend = "wasm" => { $wasm })?
            $(tw_simd_backend = "x86" => { $x86 })?
            $(tw_simd_backend = "neon" => { $neon })?
            _ => { $generic }
        }
    };
}

macro_rules! simd_binop {
    ($lhs:expr, $rhs:expr, $wasm_op:ident, $as_lanes:ident, $from_lanes:ident, $op:ident $(, $x86_op:ident, $neon_op:ident $(: $lanes:ident)?)?) => {{
        simd_impl! {
            wasm => { Self::from_wasm_v128(wasm::$wasm_op($lhs.to_wasm_v128(), $rhs.to_wasm_v128())) }
            $(x86 => { native_binop!(x86::$x86_op, $lhs, $rhs) })?
            $(neon => { native_binop!(neon::$neon_op, $lhs, $rhs $(, neon::$lanes)?) })?
            generic => {
                let a = $lhs.$as_lanes();
                let b = $rhs.$as_lanes();
                Self::$from_lanes(core::array::from_fn(|i| a[i].$op(b[i])))
            }
        }
    }};
}

macro_rules! simd_shift {
    ($value:expr, $shift:expr, $as_lanes:ident, $from_lanes:ident, $mask:expr, shl) => {{
        let lanes = $value.$as_lanes();
        let s = $shift & $mask;
        Self::$from_lanes(core::array::from_fn(|i| lanes[i].wrapping_shl(s)))
    }};
    ($value:expr, $shift:expr, $as_lanes:ident, $from_lanes:ident, $mask:expr, shr) => {{
        let lanes = $value.$as_lanes();
        let s = $shift & $mask;
        Self::$from_lanes(core::array::from_fn(|i| lanes[i] >> s))
    }};
}

macro_rules! simd_avgr_u {
    ($lhs:expr, $rhs:expr, $wasm_op:ident, $lane_ty:ty, $wide_ty:ty, $as_lanes:ident, $from_lanes:ident) => {{
        simd_impl! {
            wasm => { Self::from_wasm_v128(wasm::$wasm_op($lhs.to_wasm_v128(), $rhs.to_wasm_v128())) }
            generic => {
                let a = $lhs.$as_lanes();
                let b = $rhs.$as_lanes();
                Self::$from_lanes(core::array::from_fn(|i| ((a[i] as $wide_ty + b[i] as $wide_ty + 1) >> 1) as $lane_ty))
            }
        }
    }};
}

macro_rules! simd_extend_cast {
    ($value:expr, $src_as:ident, $dst_from:ident, $dst_ty:ty, $offset:expr) => {{
        let lanes = $value.$src_as();
        Self::$dst_from(core::array::from_fn(|i| lanes[$offset + i] as $dst_ty))
    }};
}

macro_rules! simd_extmul {
    ($lhs:expr, $rhs:expr, $src_as:ident, $dst_from:ident, $dst_ty:ty, $offset:expr) => {{
        let a = $lhs.$src_as();
        let b = $rhs.$src_as();
        Self::$dst_from(core::array::from_fn(|i| (a[$offset + i] as $dst_ty).wrapping_mul(b[$offset + i] as $dst_ty)))
    }};
}

macro_rules! simd_cmp_mask {
    (generic $lhs:expr, $rhs:expr, $as_lanes:ident, $from_lanes:ident, $cmp:tt) => {{
        let a = $lhs.$as_lanes();
        let b = $rhs.$as_lanes();
        Self::$from_lanes(core::array::from_fn(|i| if a[i] $cmp b[i] { -1 } else { 0 }))
    }};
    ($lhs:expr, $rhs:expr, $wasm_op:ident, $as_lanes:ident, $from_lanes:ident, $cmp:tt) => {{
        simd_impl! {
            wasm => { Self::from_wasm_v128(wasm::$wasm_op($lhs.to_wasm_v128(), $rhs.to_wasm_v128())) }
            generic => { simd_cmp_mask!(generic $lhs, $rhs, $as_lanes, $from_lanes, $cmp) }
        }
    }};
}

macro_rules! simd_abs_const {
    ($value:expr, $as_lanes:ident, $from_lanes:ident) => {{
        let a = $value.$as_lanes();
        Self::$from_lanes(core::array::from_fn(|i| a[i].wrapping_abs()))
    }};
}

macro_rules! simd_neg {
    ($value:expr, $wasm_op:ident, $as_lanes:ident, $from_lanes:ident) => {{
        simd_impl! {
            wasm => { Self::from_wasm_v128(wasm::$wasm_op($value.to_wasm_v128())) }
            generic => {
                let a = $value.$as_lanes();
                Self::$from_lanes(core::array::from_fn(|i| a[i].wrapping_neg()))
            }
        }
    }};
}

macro_rules! simd_minmax {
    ($lhs:expr, $rhs:expr, $wasm_op:ident, $as_lanes:ident, $from_lanes:ident, $cmp:tt) => {{
        simd_impl! {
            wasm => { Self::from_wasm_v128(wasm::$wasm_op($lhs.to_wasm_v128(), $rhs.to_wasm_v128())) }
            generic => {
                let a = $lhs.$as_lanes();
                let b = $rhs.$as_lanes();
                Self::$from_lanes(core::array::from_fn(|i| if a[i] $cmp b[i] { a[i] } else { b[i] }))
            }
        }
    }};
}

/// Emits the named SIMD operations without adding another dispatch or helper call.
macro_rules! impl_simd_methods {
    ($($alias:literal => $name:ident($($signature:tt)*) $(-> $return:ty)? => $body:expr;)*) => {
        $(
            #[doc(alias = $alias)]
            pub(crate) fn $name($($signature)*) -> impl_simd_methods!(@return $($return)?) {
                $body
            }
        )*
    };
    (@return) => { Self };
    (@return $return:ty) => { $return };
}

macro_rules! impl_lane_accessors {
    ($($as_name:ident => $from_name:ident: $lane_ty:tt, $lane_count:expr, $lane_bytes:expr;)*) => {
        $(
            #[inline]
            pub(crate) const fn $as_name(self) -> [$lane_ty; $lane_count] {
                const { assert!($lane_count * $lane_bytes == 16); };
                let (chunks, _) = self.0.as_chunks::<$lane_bytes>();
                let mut out = [0 as $lane_ty; $lane_count];
                let mut i = 0;
                while i < $lane_count {
                    out[i] = <$lane_ty>::from_le_bytes(chunks[i]);
                    i += 1;
                }
                out
            }

            #[inline]
            pub(crate) const fn $from_name(lanes: [$lane_ty; $lane_count]) -> Self {
                const { assert!($lane_count * $lane_bytes == 16); };

                let mut bytes = [0u8; 16];
                let (chunks, _) = bytes.as_chunks_mut::<$lane_bytes>();
                let mut i = 0;
                while i < $lane_count {
                    chunks[i] = lanes[i].to_le_bytes();
                    i += 1;
                }
                Self(bytes)
            }
        )*
    };
}

pub(super) use {
    impl_lane_accessors, impl_simd_methods, simd_abs_const, simd_avgr_u, simd_binop, simd_cmp_mask, simd_extend_cast,
    simd_extmul, simd_impl, simd_minmax, simd_neg, simd_shift,
};
