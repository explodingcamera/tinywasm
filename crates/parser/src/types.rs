use crate::{IndexKind, ParseError, Result, log::debug};
use alloc::vec::Vec;
use tinywasm_types::*;
use wasmparser::{CompositeInnerType, UnpackedIndex};

/// Converts a recursive type group and appends its types to the module
pub(super) fn convert_rec_group(ty: wasmparser::RecGroup, group_start: u32, types: &mut Vec<SubType>) -> Result<u32> {
    let group_len =
        u32::try_from(ty.types().len()).map_err(|_| ParseError::Other("recursive type group is too large"))?;
    types.reserve(group_len as usize);
    for ty in ty.into_types() {
        let composite = &ty.composite_type;
        if composite.shared {
            return Err(ParseError::UnsupportedOperator("shared composite types are unsupported"));
        }
        if composite.descriptor_idx.is_some() || composite.describes_idx.is_some() {
            return Err(ParseError::UnsupportedOperator("descriptor types are unsupported"));
        }

        if ty.supertype_idxs.len() > 1 {
            return Err(ParseError::UnsupportedOperator("multiple supertypes are unsupported"));
        }
        let supertype = ty
            .supertype_idxs
            .first()
            .map(|idx| convert_type_index(idx.unpack(), group_start, group_len))
            .transpose()?;
        let composite = match &composite.inner {
            CompositeInnerType::Func(ty) => {
                let params = ty
                    .params()
                    .iter()
                    .map(|ty| convert_value_type(ty, Some((group_start, group_len))))
                    .collect::<Result<Vec<_>>>()?;
                let results = ty
                    .results()
                    .iter()
                    .map(|ty| convert_value_type(ty, Some((group_start, group_len))))
                    .collect::<Result<Vec<_>>>()?;
                CompositeType::Func(FuncType::new(&params, &results))
            }
            CompositeInnerType::Struct(ty) => CompositeType::Struct(StructType {
                fields: ty
                    .fields
                    .iter()
                    .map(|field| convert_field_type(field, group_start, group_len))
                    .collect::<Result<_>>()?,
            }),
            CompositeInnerType::Array(ty) => {
                CompositeType::Array(ArrayType { field: convert_field_type(&ty.0, group_start, group_len)? })
            }
            CompositeInnerType::Cont(_) => {
                return Err(ParseError::UnsupportedOperator("continuation types are unsupported"));
            }
        };
        types.push(SubType { is_final: ty.is_final, supertype, composite });
    }
    Ok(group_len)
}

fn convert_type_index(index: UnpackedIndex, group_start: u32, group_len: u32) -> Result<TypeAddr> {
    match index {
        UnpackedIndex::Module(index) => Ok(index),
        UnpackedIndex::RecGroup(index) if index < group_len => {
            group_start.checked_add(index).ok_or(ParseError::Other("type index is too large"))
        }
        UnpackedIndex::RecGroup(index) => {
            Err(ParseError::IndexOutOfBounds { kind: IndexKind::RecursiveGroupType, index })
        }
        #[cfg(feature = "validate")]
        UnpackedIndex::Id(_) => {
            debug!("unsupported canonical type index: {index}");
            Err(ParseError::UnsupportedOperator("unsupported canonical type index"))
        }
    }
}

fn convert_field_type(field: &wasmparser::FieldType, group_start: u32, group_len: u32) -> Result<FieldType> {
    let storage = match &field.element_type {
        wasmparser::StorageType::I8 => StorageType::I8,
        wasmparser::StorageType::I16 => StorageType::I16,
        wasmparser::StorageType::Val(ty) => StorageType::Value(convert_value_type(ty, Some((group_start, group_len)))?),
    };
    Ok(FieldType { storage, mutable: field.mutable })
}

/// Converts a Wasm value type, including references into the current type group
pub(super) fn convert_value_type(valtype: &wasmparser::ValType, group: Option<(u32, u32)>) -> Result<WasmType> {
    match valtype {
        wasmparser::ValType::I32 => Ok(WasmType::I32),
        wasmparser::ValType::I64 => Ok(WasmType::I64),
        wasmparser::ValType::F32 => Ok(WasmType::F32),
        wasmparser::ValType::F64 => Ok(WasmType::F64),
        wasmparser::ValType::V128 => Ok(WasmType::V128),
        wasmparser::ValType::Ref(r) => Ok(WasmType::Ref(convert_heap_type(r.heap_type(), r.is_nullable(), group)?)),
    }
}

/// Converts a heap type and its nullability to a reference type
pub(super) fn convert_heap_type(
    heap: wasmparser::HeapType,
    nullable: bool,
    group: Option<(u32, u32)>,
) -> Result<RefType> {
    match heap {
        wasmparser::HeapType::Abstract { shared: false, ty } => Ok(RefType::new_abstract(
            nullable,
            match ty {
                wasmparser::AbstractHeapType::Any => AbstractHeapType::Any,
                wasmparser::AbstractHeapType::Eq => AbstractHeapType::Eq,
                wasmparser::AbstractHeapType::I31 => AbstractHeapType::I31,
                wasmparser::AbstractHeapType::Struct => AbstractHeapType::Struct,
                wasmparser::AbstractHeapType::Array => AbstractHeapType::Array,
                wasmparser::AbstractHeapType::None => AbstractHeapType::None,
                wasmparser::AbstractHeapType::Func => AbstractHeapType::Func,
                wasmparser::AbstractHeapType::NoFunc => AbstractHeapType::NoFunc,
                wasmparser::AbstractHeapType::Exn => AbstractHeapType::Exn,
                wasmparser::AbstractHeapType::NoExn => AbstractHeapType::NoExn,
                wasmparser::AbstractHeapType::Extern => AbstractHeapType::Extern,
                wasmparser::AbstractHeapType::NoExtern => AbstractHeapType::NoExtern,
                wasmparser::AbstractHeapType::Cont | wasmparser::AbstractHeapType::NoCont => {
                    debug!("unsupported heap type: {heap:?}");
                    return Err(ParseError::UnsupportedOperator("Unsupported heap type"));
                }
            },
        )),
        wasmparser::HeapType::Concrete(index) => {
            let index = match index {
                UnpackedIndex::Module(index) => index,
                index @ UnpackedIndex::RecGroup(_) => {
                    let (group_start, group_len) = group.ok_or_else(|| {
                        debug!("recursive-group heap type outside a type group: {index}");
                        ParseError::UnsupportedOperator("recursive-group heap type outside a type group")
                    })?;
                    convert_type_index(index, group_start, group_len)?
                }
                #[cfg(feature = "validate")]
                _index @ UnpackedIndex::Id(_) => {
                    debug!("unsupported canonical heap type index: {_index}");
                    return Err(ParseError::UnsupportedOperator("unsupported canonical heap type index"));
                }
            };
            Ok(RefType::new_concrete(nullable, index))
        }
        wasmparser::HeapType::Abstract { shared: true, .. } | wasmparser::HeapType::Exact(_) => {
            debug!("unsupported heap type: {heap:?}");
            Err(ParseError::UnsupportedOperator("Unsupported heap type"))
        }
    }
}
