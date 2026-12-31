use super::metadata::LoweringContext;
use crate::Result;
use alloc::{
    collections::{BTreeMap, btree_map::Entry},
    vec::Vec,
};
use tinywasm_types::*;

/// Builds a function's operand pools, branch tables, and exception handlers.
pub(super) struct FunctionDataBuilder {
    pub(super) lowering: LoweringContext,
    /// Original Wasm offset of each instruction.
    #[cfg(feature = "diagnostics")]
    pub(super) source_offsets: Vec<u32>,
    pub(super) operands64: Vec<Operand64>,
    pub(super) operands128: Vec<Operand128>,
    pub(super) branch_table_targets: Vec<u32>,
    pub(super) exception_handlers: Vec<ExceptionHandler>,
    deduplicate64: Option<BTreeMap<Operand64, u32>>,
    deduplicate128: Option<BTreeMap<Operand128, u32>>,
}

impl FunctionDataBuilder {
    /// Creates empty operand pools with optional deduplication.
    pub(super) fn new(deduplicate_operands: bool, lowering: LoweringContext) -> Self {
        Self {
            lowering,
            #[cfg(feature = "diagnostics")]
            source_offsets: Vec::new(),
            operands64: Vec::new(),
            operands128: Vec::new(),
            branch_table_targets: Vec::new(),
            exception_handlers: Vec::new(),
            deduplicate64: deduplicate_operands.then(BTreeMap::new),
            deduplicate128: deduplicate_operands.then(BTreeMap::new),
        }
    }

    /// Allocates an immutable 64-bit operand, reusing it when deduplication is enabled.
    pub(super) fn push64<T>(&mut self, operand: Operand64<T>) -> Result<Operand64Idx<T>> {
        push_operand(&mut self.operands64, self.deduplicate64.as_mut(), operand.cast()).map(Operand64Idx::new)
    }

    /// Allocates an immutable 128-bit operand, reusing it when deduplication is enabled.
    pub(super) fn push128<T>(&mut self, operand: Operand128<T>) -> Result<Operand128Idx<T>> {
        push_operand(&mut self.operands128, self.deduplicate128.as_mut(), operand.cast()).map(Operand128Idx::new)
    }

    /// Adds a 64-bit target operand that belongs to one instruction.
    pub(super) fn push_target64<T>(&mut self, operand: Operand64<T>) -> Result<Operand64Idx<T>> {
        push_operand(&mut self.operands64, None, operand.cast()).map(Operand64Idx::new)
    }

    /// Adds a 128-bit target operand that belongs to one instruction.
    pub(super) fn push_target128<T>(&mut self, operand: Operand128<T>) -> Result<Operand128Idx<T>> {
        push_operand(&mut self.operands128, None, operand.cast()).map(Operand128Idx::new)
    }

    /// Reads a packed operand from the 64-bit pool.
    pub(super) fn operand64<T>(&self, index: Operand64Idx<T>) -> Operand64<T> {
        self.operands64[index.index()].cast()
    }

    /// Reads a packed operand from the 128-bit pool.
    pub(super) fn operand128<T>(&self, index: Operand128Idx<T>) -> Operand128<T> {
        self.operands128[index.index()].cast()
    }

    /// Returns the destination local from the instruction or its operand pool.
    pub(super) fn local_destination(&self, destination: LocalDestination) -> u16 {
        match destination {
            LocalDestination::Inline(local) => local,
            LocalDestination::Second64(index) => self.operand64(index).b(),
            LocalDestination::Second128(index) => self.operand128(index).b(),
            LocalDestination::Third128(index) => self.operand128(index).c(),
            LocalDestination::Third128Wide(index) => self.operand128(index).c(),
        }
    }

    /// Checks whether an instruction might overwrite a local.
    pub(super) fn may_write_local(&self, instruction: Instruction, lane: ValueLane, local: u16) -> bool {
        match instruction.value_effect() {
            InstructionValueEffect::Unknown => true,
            InstructionValueEffect::LocalStore(written_lane, written_local) => {
                lane == written_lane && local == written_local
            }
            InstructionValueEffect::LocalWrite(written_lane, destination) => {
                lane == written_lane && local == self.local_destination(destination)
            }
            InstructionValueEffect::LocalResult(destination) => {
                matches!(instruction.effects(), InstructionEffects::Operands { output: Some(output), .. } if output == lane)
                    && local == self.local_destination(destination)
            }
            _ => false,
        }
    }

    /// Finalizes the operand pools, branch tables, and exception handlers.
    pub(super) fn finish(self) -> WasmFunctionData {
        WasmFunctionData {
            #[cfg(feature = "diagnostics")]
            source_offsets: self.source_offsets.into_boxed_slice(),
            operands64: self.operands64.into_boxed_slice(),
            operands128: self.operands128.into_boxed_slice(),
            branch_table_targets: self.branch_table_targets.into_boxed_slice(),
            exception_handlers: self.exception_handlers.into_boxed_slice(),
        }
    }
}

// Drop the layout tag so all operands of the same width share this code.
#[inline(never)]
fn push_operand<T: Copy + Ord>(
    operands: &mut Vec<T>,
    deduplicate: Option<&mut BTreeMap<T, u32>>,
    operand: T,
) -> Result<u32> {
    let entry = match deduplicate.map(|map| map.entry(operand)) {
        Some(Entry::Occupied(entry)) => return Ok(*entry.get()),
        Some(Entry::Vacant(entry)) => Some(entry),
        None => None,
    };
    let index = u32::try_from(operands.len()).map_err(|_| crate::ParseError::Other("operand pool is too large"))?;
    operands.push(operand);
    if let Some(entry) = entry {
        entry.insert(index);
    }
    Ok(index)
}
