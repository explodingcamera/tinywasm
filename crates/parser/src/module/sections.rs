use crate::{
    IndexKind, ParseError, Result,
    log::debug,
    types::{convert_heap_type, convert_value_type},
};
use alloc::{boxed::Box, vec::Vec};
use tinywasm_types::*;

/// Converts an element segment and lowers its constant expressions
pub(super) fn convert_element(element: wasmparser::Element<'_>, global_types: &[WasmType]) -> Result<Element> {
    let kind = match element.kind {
        wasmparser::ElementKind::Active { table_index, offset_expr } => ElementKind::Active {
            table: table_index.unwrap_or(0),
            offset: lower_const_expr(offset_expr, global_types)?,
        },
        wasmparser::ElementKind::Passive => ElementKind::Passive,
        wasmparser::ElementKind::Declared => ElementKind::Declared,
    };

    match element.items {
        wasmparser::ElementItems::Functions(funcs) => {
            let items = funcs
                .into_iter()
                .map(|func| Ok(ElementItem::Func(func?)))
                .collect::<Result<Vec<_>>>()?
                .into_boxed_slice();

            Ok(Element { kind, items, ty: RefType::FUNCREF, range: element.range })
        }

        wasmparser::ElementItems::Expressions(ty, exprs) => {
            let items = exprs
                .into_iter()
                .map(|expr| Ok(ElementItem::Expr(lower_const_expr(expr?, global_types)?)))
                .collect::<Result<Vec<_>>>()?
                .into_boxed_slice();

            Ok(Element {
                kind,
                items,
                ty: convert_heap_type(ty.heap_type(), ty.is_nullable(), None)?,
                range: element.range,
            })
        }
    }
}

/// Converts a data segment and lowers its offset expression if it has one
pub(super) fn convert_data(data: wasmparser::Data<'_>, global_types: &[WasmType]) -> Result<Data> {
    Ok(Data {
        data: data.data.into(),
        range: data.range,
        kind: match data.kind {
            wasmparser::DataKind::Active { memory_index, offset_expr } => {
                DataKind::Active { mem: memory_index, offset: lower_const_expr(offset_expr, global_types)? }
            }
            wasmparser::DataKind::Passive => DataKind::Passive,
        },
    })
}

/// Converts an import name and type
pub(super) fn convert_import(import: wasmparser::Import<'_>) -> Result<Import> {
    let kind = match import.ty {
        wasmparser::TypeRef::Func(ty) => ImportKind::Function(ty),
        wasmparser::TypeRef::Table(ty) => {
            let element_type = convert_heap_type(ty.element_type.heap_type(), ty.element_type.is_nullable(), None)?;
            ImportKind::Table(if ty.table64 {
                TableType::new64(element_type, ty.initial, ty.maximum)
            } else {
                TableType::new(element_type, ty.initial, ty.maximum)
            })
        }
        wasmparser::TypeRef::Memory(ty) => ImportKind::Memory(convert_memory_type(ty)),
        wasmparser::TypeRef::Global(ty) => {
            ImportKind::Global(GlobalType::new(convert_value_type(&ty.content_type, None)?, ty.mutable))
        }
        wasmparser::TypeRef::Tag(ty) => ImportKind::Tag(convert_tag_type(ty)),
        wasmparser::TypeRef::FuncExact(_) => {
            debug!("unsupported import kind: {:?}", import.ty);
            return Err(ParseError::UnsupportedOperator("Unsupported exact function import"));
        }
    };

    Ok(Import { module: import.module.into(), name: import.name.into(), kind })
}

/// Converts memory limits, page size, and address width
pub(super) fn convert_memory_type(memory: wasmparser::MemoryType) -> MemoryType {
    MemoryType::new(
        if memory.memory64 { MemoryArch::I64 } else { MemoryArch::I32 },
        memory.initial,
        memory.maximum,
        memory.page_size_log2.map(|x| 1 << x),
    )
    .with_shared(memory.shared)
}

/// Lowers global initializers and records each global's type for later expressions
pub(super) fn convert_globals(
    globals: wasmparser::SectionLimited<'_, wasmparser::Global<'_>>,
    global_types: &mut Vec<WasmType>,
) -> Result<Box<[Global]>> {
    let mut out = Vec::with_capacity(globals.count() as usize);
    for global in globals {
        let global = global?;
        let ty = convert_value_type(&global.ty.content_type, None)?;
        let init = lower_const_expr(global.init_expr, global_types)?;
        global_types.push(ty);
        out.push(Global { init, ty: GlobalType::new(ty, global.ty.mutable) });
    }
    Ok(out.into_boxed_slice())
}

/// Converts an export name, kind, and index
pub(super) fn convert_export(export: wasmparser::Export<'_>) -> Result<Export> {
    let kind = match export.kind {
        wasmparser::ExternalKind::Func => ExternalKind::Func,
        wasmparser::ExternalKind::Table => ExternalKind::Table,
        wasmparser::ExternalKind::Memory => ExternalKind::Memory,
        wasmparser::ExternalKind::Global => ExternalKind::Global,
        wasmparser::ExternalKind::Tag => ExternalKind::Tag,
        wasmparser::ExternalKind::FuncExact => {
            return Err(ParseError::UnsupportedOperator("Unsupported exact function export"));
        }
    };

    Ok(Export { index: export.index, name: Box::from(export.name), kind })
}

/// Converts the signature index of a tag
pub(super) const fn convert_tag_type(ty: wasmparser::TagType) -> TagType {
    TagType::new(ty.func_type_idx)
}

/// Lowers a constant expression used by a module section
pub(super) fn lower_const_expr(
    expr: wasmparser::ConstExpr<'_>,
    global_types: &[WasmType],
) -> Result<Box<[ConstInstruction]>> {
    let mut out = Vec::new();
    let mut operator_count = 0;
    let mut end_reached = false;

    for op in expr.get_operators_reader().into_iter_with_offsets() {
        let (op, _offset) = op?;
        operator_count += 1;
        if matches!(op, wasmparser::Operator::End) {
            end_reached = true;
            break;
        }

        let instr = match op {
            wasmparser::Operator::RefNull { hty } => ConstInstruction::RefNull(convert_heap_type(hty, true, None)?),
            wasmparser::Operator::RefFunc { function_index } => {
                ConstInstruction::RefFunc(ModuleFuncIdx::new(function_index))
            }
            wasmparser::Operator::RefI31 => ConstInstruction::RefI31,
            wasmparser::Operator::AnyConvertExtern => ConstInstruction::AnyConvertExtern,
            wasmparser::Operator::ExternConvertAny => ConstInstruction::ExternConvertAny,
            wasmparser::Operator::StructNew { struct_type_index } => ConstInstruction::StructNew(struct_type_index),
            wasmparser::Operator::StructNewDefault { struct_type_index } => {
                ConstInstruction::StructNewDefault(struct_type_index)
            }
            wasmparser::Operator::ArrayNew { array_type_index } => ConstInstruction::ArrayNew(array_type_index),
            wasmparser::Operator::ArrayNewDefault { array_type_index } => {
                ConstInstruction::ArrayNewDefault(array_type_index)
            }
            wasmparser::Operator::ArrayNewFixed { array_type_index, array_size } => {
                ConstInstruction::ArrayNewFixed(array_type_index, array_size)
            }
            wasmparser::Operator::I32Const { value } => ConstInstruction::I32Const(value),
            wasmparser::Operator::I64Const { value } => ConstInstruction::I64Const(value),
            wasmparser::Operator::F32Const { value } => ConstInstruction::F32Const(f32::from_bits(value.bits())),
            wasmparser::Operator::F64Const { value } => ConstInstruction::F64Const(f64::from_bits(value.bits())),
            wasmparser::Operator::V128Const { value } => ConstInstruction::V128Const(*value.bytes()),
            wasmparser::Operator::GlobalGet { global_index } => match global_types.get(global_index as usize) {
                Some(WasmType::I32 | WasmType::F32) => ConstInstruction::GlobalGet32(global_index),
                Some(WasmType::I64 | WasmType::F64) => ConstInstruction::GlobalGet64(global_index),
                Some(WasmType::V128) => ConstInstruction::GlobalGet128(global_index),
                Some(WasmType::Ref(_)) => ConstInstruction::GlobalGetRef(global_index),
                None => return Err(ParseError::IndexOutOfBounds { kind: IndexKind::Global, index: global_index }),
            },
            wasmparser::Operator::I32Add => ConstInstruction::I32Add,
            wasmparser::Operator::I32Sub => ConstInstruction::I32Sub,
            wasmparser::Operator::I32Mul => ConstInstruction::I32Mul,
            wasmparser::Operator::I64Add => ConstInstruction::I64Add,
            wasmparser::Operator::I64Sub => ConstInstruction::I64Sub,
            wasmparser::Operator::I64Mul => ConstInstruction::I64Mul,
            _other => {
                debug!("unsupported const instruction at offset {_offset}: {_other:?}");
                return Err(ParseError::UnsupportedOperator("Unsupported const instruction"));
            }
        };
        out.push(instr);
    }

    if operator_count < 2 || !end_reached {
        return Err(ParseError::Other("constant expression did not end correctly"));
    }

    Ok(out.into_boxed_slice())
}
