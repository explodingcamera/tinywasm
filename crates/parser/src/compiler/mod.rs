mod builder;
mod data;
mod emitter;
mod macros;
mod metadata;
mod selection;
mod value_tracker;

#[cfg(parallel_parser)]
pub(super) mod parallel;

pub(super) use self::metadata::ModuleMetadata;
use self::{builder::FunctionBuilder, emitter::RelocationScratch};
use crate::{ParseError, ParseLimitKind, ParserOptions, Result};
use alloc::vec::Vec;
use tinywasm_types::{Instruction, ValueCounts, ValueLane, WasmFunctionData};
use wasmparser::{OperatorsReader, OperatorsReaderAllocations};

#[cfg(feature = "validate")]
pub(super) type FunctionValidation = wasmparser::FuncToValidate<wasmparser::ValidatorResources>;
#[cfg(not(feature = "validate"))]
pub(super) type FunctionValidation = ();

/// The function's indices and result counts.
#[derive(Clone, Copy)]
pub(super) struct FunctionContext {
    /// Module type index of the function signature.
    pub(super) ty_idx: u32,
    /// Module function index, including imported functions.
    pub(super) self_func_addr: u32,
    /// Number of imports at the start of the function index space.
    pub(super) imported_func_count: u32,
    /// Result counts in each physical value lane.
    pub(super) function_results: ValueCounts,
}

/// Final bytecode and metadata produced by function compilation.
pub(super) struct FunctionCode {
    pub(super) instructions: Vec<Instruction>,
    pub(super) data: WasmFunctionData,
    pub(super) locals: ValueCounts,
    pub(super) max_stack: ValueCounts,
    pub(super) uses_local_memory: bool,
}

/// Compiles functions and reuses buffers between them.
#[derive(Default)]
pub(super) struct FunctionCompiler {
    #[cfg(feature = "validate")]
    validator_allocations: wasmparser::FuncValidatorAllocations,
    reader_allocations: OperatorsReaderAllocations,
    relocation: RelocationScratch,
}

impl FunctionCompiler {
    /// Validates and lowers one body to its final bytecode.
    pub(super) fn compile(
        &mut self,
        func: wasmparser::FunctionBody<'_>,
        validation: Option<FunctionValidation>,
        metadata: &ModuleMetadata,
        context: FunctionContext,
        options: &ParserOptions,
    ) -> Result<FunctionCode> {
        #[cfg(feature = "validate")]
        let mut validator =
            validation.map(|func| func.into_validator(core::mem::take(&mut self.validator_allocations)));
        #[cfg(not(feature = "validate"))]
        let _ = validation;

        let mut locals_reader = func.get_locals_reader()?;
        let signature = metadata.signature(context.ty_idx)?;
        let params = &signature.params;
        options.limits.check(ParseLimitKind::FunctionLocals, params.len())?;
        let mut locals = Vec::with_capacity(params.len());
        let mut local_counts = ValueCounts::default();
        for &lane in params {
            extend_locals(&mut locals, &mut local_counts, 1, lane)?;
        }

        for _ in 0..locals_reader.get_count() {
            #[cfg(feature = "validate")]
            let position = locals_reader.original_position();
            let local = locals_reader.read()?;
            let expanded =
                locals.len().checked_add(local.0 as usize).ok_or(ParseError::Other("function local count overflow"))?;
            options.limits.check(ParseLimitKind::FunctionLocals, expanded)?;
            #[cfg(feature = "validate")]
            if let Some(validator) = validator.as_mut() {
                validator.define_locals(position, local.0, local.1)?;
            }
            extend_locals(&mut locals, &mut local_counts, local.0, convert_value_lane(local.1))?;
        }

        let mut reader = OperatorsReader::new_with_allocs(
            locals_reader.get_binary_reader(),
            core::mem::take(&mut self.reader_allocations),
        );
        let mut builder = FunctionBuilder::new(
            metadata,
            signature,
            locals,
            func.as_bytes().len(),
            context,
            options,
            &mut self.relocation,
        );

        #[cfg(feature = "validate")]
        if let Some(mut validator) = validator {
            builder.validate_and_lower_operators(&mut reader, &mut validator, options)?;
            self.validator_allocations = validator.into_allocations();
        } else {
            builder.lower_operators(&mut reader, options)?;
        }
        #[cfg(not(feature = "validate"))]
        builder.lower_operators(&mut reader, options)?;

        reader.finish()?;
        let code = builder.finish(local_counts)?;
        self.reader_allocations = reader.into_allocations();
        Ok(code)
    }
}

fn convert_value_lane(ty: wasmparser::ValType) -> ValueLane {
    match ty {
        wasmparser::ValType::I32 | wasmparser::ValType::F32 | wasmparser::ValType::Ref(_) => ValueLane::S32,
        wasmparser::ValType::I64 | wasmparser::ValType::F64 => ValueLane::S64,
        wasmparser::ValType::V128 => ValueLane::S128,
    }
}

fn extend_locals(
    locals: &mut Vec<(ValueLane, u16)>,
    counts: &mut ValueCounts,
    count: u32,
    lane: ValueLane,
) -> Result<()> {
    let (next, error) = match lane {
        ValueLane::S32 => (&mut counts.c32, "too many 32-bit locals"),
        ValueLane::S64 => (&mut counts.c64, "too many 64-bit locals"),
        ValueLane::S128 => (&mut counts.c128, "too many 128-bit locals"),
    };
    let end = u16::try_from(count).ok().and_then(|count| next.checked_add(count)).ok_or(ParseError::Other(error))?;
    locals.extend((*next..end).map(|address| (lane, address)));
    *next = end;
    Ok(())
}
