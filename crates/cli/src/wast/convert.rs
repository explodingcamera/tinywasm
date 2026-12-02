use tinywasm::types::{RefValue, WasmValue};
use tinywasm::{ModuleInstance, Store};
use wast::core::{AbstractHeapType, NanPattern};

use crate::error::Result;

macro_rules! float_pattern {
    ($pattern:expr, $float:ty) => {
        match $pattern {
            NanPattern::CanonicalNan | NanPattern::ArithmeticNan => <$float>::NAN,
            NanPattern::Value(value) => <$float>::from_bits(value.bits),
        }
    };
}

/// Convert script arguments into values for the active store.
pub(super) fn convert_arguments(store: &mut Store, args: Vec<wast::WastArg>) -> Result<Vec<WasmValue>> {
    args.into_iter().map(|arg| convert_argument(store, arg)).collect()
}

fn convert_argument(store: &mut Store, arg: wast::WastArg) -> Result<WasmValue> {
    let wast::WastArg::Core(arg) = arg else {
        return Err("unsupported arg type: Component".into());
    };
    use wast::core::WastArgCore::*;
    Ok(match arg {
        F32(f) => WasmValue::F32(f32::from_bits(f.bits)),
        F64(f) => WasmValue::F64(f64::from_bits(f.bits)),
        I32(i) => WasmValue::I32(i),
        I64(i) => WasmValue::I64(i),
        V128(i) => WasmValue::V128(i.to_le_bytes()),
        RefExtern(v) => tinywasm::ExternRef::try_new(store, v)?.into(),
        RefNull(t) => match t {
            wast::core::HeapType::Abstract {
                shared: false,
                ty: AbstractHeapType::Func | AbstractHeapType::Extern | AbstractHeapType::Any,
            } => RefValue::Null.into(),
            _ => return Err(format!("unsupported arg type: refnull: {t:?}").into()),
        },
        RefHost(value) => RefValue::Any(tinywasm::ExternRef::try_new(store, value)?.to_any()).into(),
    })
}

fn vector_bytes(pattern: wast::core::V128Pattern) -> [u8; 16] {
    use wast::core::V128Pattern::*;

    match pattern {
        F32x4(lanes) => lanes.map(|lane| float_pattern!(lane, f32).to_le_bytes()).as_flattened().try_into().unwrap(),
        F64x2(lanes) => lanes.map(|lane| float_pattern!(lane, f64).to_le_bytes()).as_flattened().try_into().unwrap(),
        I8x16(lanes) => lanes.map(|lane| lane as u8),
        I16x8(lanes) => lanes.map(i16::to_le_bytes).as_flattened().try_into().unwrap(),
        I32x4(lanes) => lanes.map(i32::to_le_bytes).as_flattened().try_into().unwrap(),
        I64x2(lanes) => lanes.map(i64::to_le_bytes).as_flattened().try_into().unwrap(),
    }
}

/// An expected script result, including reference patterns.
pub(super) enum ExpectedValue {
    Exact(WasmValue),
    RefNull,
    RefFunc,
    RefExtern,
    RefAny,
    RefEq,
    RefI31,
    RefStruct,
    RefArray,
    RefExternExact(u32),
    RefFuncExact(u32),
    RefHostExact(u32),
}

impl ExpectedValue {
    /// Check whether an actual result matches the expected pattern.
    pub(super) fn matches(&self, value: &WasmValue, store: &Store, module: &ModuleInstance) -> bool {
        match self {
            Self::Exact(expected) => value.eq_loose(expected),
            Self::RefNull => matches!(value, WasmValue::Ref(RefValue::Null)),
            Self::RefFunc => matches!(value, WasmValue::Ref(RefValue::Func(_))),
            Self::RefExtern => matches!(value, WasmValue::Ref(RefValue::Extern(_))),
            Self::RefAny => matches!(value, WasmValue::Ref(RefValue::Any(_))),
            Self::RefEq => matches!(value, WasmValue::Ref(RefValue::Any(value)) if value.as_eq().is_some()),
            Self::RefI31 => matches!(value, WasmValue::Ref(RefValue::Any(value)) if value.as_i31().is_some()),
            Self::RefStruct => matches!(value, WasmValue::Ref(RefValue::Any(value)) if value.as_struct().is_some()),
            Self::RefArray => matches!(value, WasmValue::Ref(RefValue::Any(value)) if value.as_array().is_some()),
            Self::RefExternExact(expected) => match value {
                WasmValue::Ref(RefValue::Extern(value)) => value.key(store) == Ok(*expected),
                _ => false,
            },
            Self::RefHostExact(expected) => match value {
                WasmValue::Ref(RefValue::Any(value)) => value.to_extern().key(store) == Ok(*expected),
                _ => false,
            },
            Self::RefFuncExact(expected) => module
                .func_by_index(store, *expected)
                .and_then(|function| function.as_func_ref(store))
                .is_ok_and(|expected| matches!(value, WasmValue::Ref(RefValue::Func(value)) if *value == expected)),
        }
    }

    /// Convert one result slot into its acceptable values.
    pub(super) fn alternatives(ret: wast::WastRet) -> Result<Vec<Self>> {
        let wast::WastRet::Core(ret) = ret else {
            return Err("unsupported arg type".into());
        };
        match ret {
            wast::core::WastRetCore::Either(options) => {
                options.into_iter().map(Self::from_core).collect::<Result<Vec<_>>>()
            }
            ret => Ok(vec![Self::from_core(ret)?]),
        }
    }

    fn from_core(ret: wast::core::WastRetCore) -> Result<Self> {
        use wast::core::WastRetCore::{
            F32, F64, I32, I64, RefAny, RefArray, RefEq, RefExtern, RefFunc, RefHost, RefI31, RefI31Shared, RefNull,
            RefStruct, V128,
        };
        Ok(match ret {
            F32(f) => Self::Exact(WasmValue::F32(float_pattern!(f, f32))),
            F64(f) => Self::Exact(WasmValue::F64(float_pattern!(f, f64))),
            I32(i) => Self::Exact(WasmValue::I32(i)),
            I64(i) => Self::Exact(WasmValue::I64(i)),
            V128(i) => Self::Exact(WasmValue::V128(vector_bytes(i))),
            RefNull(_) => Self::RefNull,
            RefExtern(Some(v)) => Self::RefExternExact(v),
            RefExtern(None) => Self::RefExtern,
            RefFunc(Some(wast::token::Index::Num(n, _))) => Self::RefFuncExact(n),
            RefFunc(None) => Self::RefFunc,
            RefFunc(v) => return Err(format!("unsupported arg type: reffunc: {v:?}").into()),
            RefAny => Self::RefAny,
            RefEq => Self::RefEq,
            RefI31 | RefI31Shared => Self::RefI31,
            RefStruct => Self::RefStruct,
            RefArray => Self::RefArray,
            RefHost(value) => Self::RefHostExact(value),
            a => return Err(format!("unsupported arg type {a:?}").into()),
        })
    }
}
