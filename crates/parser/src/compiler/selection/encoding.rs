use crate::{Result, compiler::data::FunctionDataBuilder};
use tinywasm_types::{Instruction, Instruction::*, *};

/// Reads the operation and locals of a 32-bit local/local expression.
pub(super) fn binop_local_local32(instruction: Instruction) -> Option<(BinOp, LocalAddr, LocalAddr)> {
    match instruction {
        I32AddLocalLocal(left, right) => Some((BinOp::IAdd, left, right)),
        BinOpLocalLocal32(op, left, right) => Some((op, left, right)),
        _ => None,
    }
}

/// Reads the operation and locals of a 64-bit local/local expression.
pub(super) fn binop_local_local64(instruction: Instruction) -> Option<(BinOp, LocalAddr, LocalAddr)> {
    match instruction {
        I64AddLocalLocal(left, right) => Some((BinOp::IAdd, left, right)),
        BinOpLocalLocal64(op, left, right) => Some((op, left, right)),
        _ => None,
    }
}

/// Packs the three local indices if they fit in the instruction.
pub(super) fn binop_local_local_arg(op: BinOp, left: u16, right: u16, destination: u16) -> Option<BinOpLocalLocalArg> {
    Some(BinOpLocalLocalArg {
        op,
        left: u8::try_from(left).ok()?,
        right: u8::try_from(right).ok()?,
        destination: u8::try_from(destination).ok()?,
    })
}

/// Returns an inline offset for unshared wasm32 memory zero.
pub(super) fn inline_memory_offset<T: TryFrom<u64>>(data: &FunctionDataBuilder, memory: MemoryArg) -> Option<T> {
    let arg = data.operand128(memory.memory_arg_idx);
    if !data.lowering.mem0_is_unshared_wasm32 || arg.memory() != 0 {
        return None;
    }
    T::try_from(arg.offset()).ok()
}

/// Selects a full-width scalar store that reads both operands directly from locals.
pub(super) fn scalar_store_locals(
    data: &mut FunctionDataBuilder,
    memory: MemoryArg,
    address: u16,
    value: u16,
    lane: ValueLane,
) -> Result<Option<Instruction>> {
    if let Some(offset) = inline_memory_offset(data, memory)
        && let (Ok(address), Ok(value)) = (u8::try_from(address), u8::try_from(value))
    {
        return Ok(Some(match lane {
            ValueLane::S32 => I32StoreLocalLocalMem0(offset, address, value),
            ValueLane::S64 => I64StoreLocalLocalMem0(offset, address, value),
            ValueLane::S128 => unreachable!(),
        }));
    }
    Ok(memory_locals(data, memory, address, value)?.map(|arg| match lane {
        ValueLane::S32 => I32StoreLocalLocal(arg),
        ValueLane::S64 => I64StoreLocalLocal(arg),
        ValueLane::S128 => unreachable!(),
    }))
}

/// Selects a local-address store if its value producer can run before reading the address.
#[inline]
pub(super) fn local_acc_store(
    data: &FunctionDataBuilder,
    memory: MemoryArg,
    address: u16,
    value: Instruction,
    lane: ValueLane,
    inline: impl FnOnce(u16, u16) -> Instruction,
    pooled: impl FnOnce(Operand128Idx<MemoryOperand>, u16) -> Instruction,
) -> Option<Instruction> {
    let address_lane = if memory.address64 { ValueLane::S64 } else { ValueLane::S32 };
    if !value.input_counts().is_some_and(|inputs| inputs.is_empty())
        || !matches!(value.effects(), InstructionEffects::Operands { output: Some(output), .. } if output == lane)
        || data.may_write_local(value, address_lane, address)
    {
        return None;
    }
    Some(match inline_memory_offset(data, memory) {
        Some(offset) => inline(offset, address),
        None => pooled(memory.memory_arg_idx, address),
    })
}

/// Resolves and compacts a memory operand without allocating a pool entry.
pub(super) fn compact_memory(data: &FunctionDataBuilder, memory: MemoryArg) -> Option<Operand64<CompactMemoryOperand>> {
    Operand64::try_from_memory(data.operand128(memory.memory_arg_idx), memory.address64)
}

/// Returns the offset of a pooled load if it targets unshared wasm32 memory zero.
pub(super) fn compact_mem0_offset<T: TryFrom<u32>>(
    data: &FunctionDataBuilder,
    memory: Operand64<CompactMemoryOperand>,
) -> Option<T> {
    if data.lowering.mem0_is_unshared_wasm32 && memory.memory() == 0 {
        return T::try_from(memory.offset()).ok();
    }
    None
}

/// Encodes a fused word update using the memory-zero layout when available.
pub(super) fn update_memory_local32(
    data: &mut FunctionDataBuilder,
    memory: Operand64<CompactMemoryOperand>,
    op: MemoryUpdateOp,
    address: u8,
    value: u16,
    old: u8,
) -> Result<Instruction> {
    if let Some(offset) = compact_mem0_offset(data, memory) {
        let index = data.push64(Operand64::<Mem0UpdateOperand>::new(offset, address, value, old))?;
        return Ok(UpdateMemoryLocal32Mem0(PackedOp::new(op, index)));
    }
    let index = data.push128(Operand128::<MemoryUpdateOperand>::new(memory, address, value, u16::from(old)))?;
    Ok(UpdateMemoryLocal32(PackedOp::new(op, index)))
}

/// Fuses a local load with an operation against a local or the accumulator.
pub(super) fn load_binop32(
    data: &mut FunctionDataBuilder,
    kind: LoadKind32,
    op: BinOp,
    load: MemoryLocalArg,
    right: Option<u16>,
) -> Result<Instruction> {
    let memory = data.operand64(load.memory_arg_idx);
    if data.lowering.mem0_is_unshared_wasm32
        && memory.memory() == 0
        && let (Ok(offset), Ok(local)) = (u16::try_from(memory.offset()), u8::try_from(right.unwrap_or(0)))
    {
        let arg = Mem0LoadBinOpArg { offset, address: load.local1, right: local, kind, op };
        return Ok(if right.is_some() { LoadLocalBinOp32Mem0(arg) } else { BinOpLoadLocalRhs32Mem0(arg) });
    }

    let operand = Operand64::<(u8, u16, u32)>::new(load.local1, right.unwrap_or(0), load.memory_arg_idx.index() as u32);
    let packed = PackedOp::new((kind, op), data.push64(operand)?);
    Ok(if right.is_some() { LoadLocalBinOp32(packed) } else { BinOpLoadLocalRhs32(packed) })
}

/// Encodes a memory operand with two small local indices.
pub(super) fn memory_locals(
    data: &mut FunctionDataBuilder,
    memory: MemoryArg,
    local1: u16,
    local2: u16,
) -> Result<Option<MemoryLocalArg>> {
    memory_locals_from_operand(data, data.operand128(memory.memory_arg_idx), memory.address64, local1, local2)
}

/// Encodes a local memory access before its generic operand has been interned.
pub(super) fn memory_locals_from_operand(
    data: &mut FunctionDataBuilder,
    memory: Operand128<MemoryOperand>,
    address64: bool,
    local1: u16,
    local2: u16,
) -> Result<Option<MemoryLocalArg>> {
    let (Ok(local1), Ok(local2)) = (u8::try_from(local1), u8::try_from(local2)) else { return Ok(None) };
    let Some(arg) = Operand64::try_from_memory(memory, address64) else { return Ok(None) };
    let memory_arg_idx = data.push64(arg)?;
    Ok(Some(MemoryLocalArg { memory_arg_idx, local1, local2 }))
}

/// Uses the saved result and address locals directly for a store.
pub(super) fn stored_local_result(
    data: &mut FunctionDataBuilder,
    value: Instruction,
    address: u16,
    memory: MemoryArg,
    lane: ValueLane,
) -> Result<Option<(Instruction, MemoryLocalArg)>> {
    let Some((set, destination)) = stored_result(data, value, address, memory, lane) else { return Ok(None) };
    Ok(memory_locals(data, memory, address, destination)?.map(|arg| (set, arg)))
}

/// Returns the instruction with its accumulator result dropped, plus the local that still holds it.
pub(super) fn local_result(
    data: &FunctionDataBuilder,
    value: Instruction,
    lane: ValueLane,
) -> Option<(Instruction, u16)> {
    let set = value.without_result()?;
    let (
        InstructionEffects::Operands { inputs: ValueLanes::EMPTY, output: Some(output) },
        InstructionValueEffect::LocalResult(destination),
    ) = value.lowering_effects()
    else {
        return None;
    };
    (output == lane).then(|| (set, data.local_destination(destination)))
}

/// Reuses a saved result for a store if the producer leaves the address local intact.
pub(super) fn stored_result(
    data: &FunctionDataBuilder,
    value: Instruction,
    address: u16,
    memory: MemoryArg,
    lane: ValueLane,
) -> Option<(Instruction, u16)> {
    let (set, destination) = local_result(data, value, lane)?;
    let address_lane = if memory.address64 { ValueLane::S64 } else { ValueLane::S32 };
    // The address was read before the producer, so an overwritten address cannot be reread.
    if lane == address_lane && address == destination {
        return None;
    }
    Some((set, destination))
}

macro_rules! fold_integer {
    ($name:ident, $compare:ident, $unsigned:ty, $signed:ty) => {
        /// Evaluates a nontrapping integer operation on constant operands.
        pub(super) fn $name(op: BinOp, left: $unsigned, right: $unsigned) -> Option<$unsigned> {
            Some(match op {
                BinOp::IAdd => left.wrapping_add(right),
                BinOp::ISub => left.wrapping_sub(right),
                BinOp::IMul => left.wrapping_mul(right),
                BinOp::IAnd => left & right,
                BinOp::IOr => left | right,
                BinOp::IXor => left ^ right,
                BinOp::IShl => left.wrapping_shl(right as u32),
                BinOp::IShrU => left.wrapping_shr(right as u32),
                BinOp::IShrS => (left as $signed).wrapping_shr(right as u32) as $unsigned,
                BinOp::IRotl => left.rotate_left(right as u32),
                BinOp::IRotr => left.rotate_right(right as u32),
                _ => return None,
            })
        }

        /// Evaluates an integer comparison on constant operands.
        pub(super) fn $compare(op: CmpOp, left: $unsigned, right: $unsigned) -> bool {
            match op {
                CmpOp::Eq => left == right,
                CmpOp::Ne => left != right,
                CmpOp::LtS => (left as $signed) < (right as $signed),
                CmpOp::LtU => left < right,
                CmpOp::GtS => (left as $signed) > (right as $signed),
                CmpOp::GtU => left > right,
                CmpOp::LeS => (left as $signed) <= (right as $signed),
                CmpOp::LeU => left <= right,
                CmpOp::GeS => (left as $signed) >= (right as $signed),
                CmpOp::GeU => left >= right,
            }
        }
    };
}

fold_integer!(fold32, compare32, u32, i32);
fold_integer!(fold64, compare64, u64, i64);

/// Reads a 64-bit literal without requiring a pool entry for immediate values.
pub(super) fn const64(data: &FunctionDataBuilder, instruction: Instruction) -> Option<i64> {
    match instruction {
        Const64(index) => Some(data.operand64(index).value()),
        Const64Imm(value) => Some(i64::from(value)),
        _ => None,
    }
}

/// Adds a literal to the pool if it doesn't already have an index.
pub(super) fn pool64(data: &mut FunctionDataBuilder, instruction: Instruction) -> Result<Operand64Idx<i64>> {
    match instruction {
        Const64(index) => Ok(index),
        Const64Imm(value) => data.push64(Operand64::<i64>::new(i64::from(value))),
        _ => unreachable!("expected a 64-bit constant"),
    }
}

/// Adds a vector literal to the pool if it doesn't already have an index.
pub(super) fn pool128(data: &mut FunctionDataBuilder, instruction: Instruction) -> Result<Operand128Idx<[u8; 16]>> {
    match instruction {
        Const128(index) => Ok(index),
        Const128Imm(value) => data.push128(Operand128::<[u8; 16]>::new(u128::from(value).to_le_bytes())),
        _ => unreachable!("expected a vector constant"),
    }
}

/// Decodes inline and pooled local/constant operands.
pub(super) fn local_const32(data: &FunctionDataBuilder, instruction: Instruction) -> Option<(BinOp, LocalAddr, u32)> {
    match instruction {
        I32AddLocalConst(arg) => Some((BinOp::IAdd, arg.local, arg.value as u32)),
        BinOpLocalConstInline32(arg) => Some((arg.op, u16::from(arg.local), arg.value)),
        BinOpLocalConst32(packed) => {
            let arg = data.operand64(packed.index);
            Some((packed.op, arg.a(), arg.b()))
        }
        _ => None,
    }
}

/// Encodes a local/constant binop and write, inlining small operands.
pub(super) fn binop_local_const_write32(
    data: &mut FunctionDataBuilder,
    op: BinOp,
    local: LocalAddr,
    destination: LocalAddr,
    value: u32,
    tee: bool,
) -> Result<Instruction> {
    if let (Ok(local), Ok(destination), Ok(value)) =
        (u8::try_from(local), u8::try_from(destination), i16::try_from(value as i32))
    {
        let arg = BinOpLocalConstWrite32 { op, local, destination, value };
        return Ok(if tee { BinOpLocalConstTeeInline32(arg) } else { BinOpLocalConstSetInline32(arg) });
    }
    let arg = PackedOp::new(op, data.push64(Operand64::<(u16, u16, u32)>::new(local, destination, value))?);
    Ok(if tee { BinOpLocalConstTee32(arg) } else { BinOpLocalConstSet32(arg) })
}

/// Decodes the source, destination, and immediate of a local/constant tee.
pub(super) fn local_const_tee32(
    data: &FunctionDataBuilder,
    instruction: Instruction,
) -> (BinOp, LocalAddr, LocalAddr, i32) {
    match instruction {
        BinOpLocalConstTeeInline32(arg) => {
            (arg.op, u16::from(arg.local), u16::from(arg.destination), i32::from(arg.value))
        }
        BinOpLocalConstTee32(packed) => {
            let arg = data.operand64(packed.index);
            (packed.op, arg.a(), arg.b(), arg.c() as i32)
        }
        _ => unreachable!("expected a local/constant tee"),
    }
}

/// Reads a scalar load with a local address and pools any inline operand for reuse.
pub(super) fn local_load32(
    data: &mut FunctionDataBuilder,
    instruction: Instruction,
) -> Result<Option<(LoadKind32, MemoryLocalArg)>> {
    Ok(Some(match instruction {
        I32LoadLocal(arg) => (LoadKind32::U32, arg),
        I32LoadLocalMem0(arg) => {
            let Ok(local) = u8::try_from(arg.local) else { return Ok(None) };
            (
                LoadKind32::U32,
                MemoryLocalArg {
                    memory_arg_idx: data.push64(Operand64::<CompactMemoryOperand>::new(
                        u32::from(arg.offset),
                        0,
                        false,
                    ))?,
                    local1: local,
                    local2: 0,
                },
            )
        }
        I32Load8SLocal(arg) => (LoadKind32::I8, arg),
        I32Load8ULocal(arg) => (LoadKind32::U8, arg),
        I32Load16SLocal(arg) => (LoadKind32::I16, arg),
        I32Load16ULocal(arg) => (LoadKind32::U16, arg),
        _ => return Ok(None),
    }))
}

/// Decodes a preceding integer comparison, not the incoming instruction.
pub(super) fn cmp_op(instruction: Instruction) -> Option<CmpOp> {
    Some(match instruction {
        I32Eq | I64Eq => CmpOp::Eq,
        I32Ne | I64Ne => CmpOp::Ne,
        I32LtS | I64LtS => CmpOp::LtS,
        I32LtU | I64LtU => CmpOp::LtU,
        I32GtS | I64GtS => CmpOp::GtS,
        I32GtU | I64GtU => CmpOp::GtU,
        I32LeS | I64LeS => CmpOp::LeS,
        I32LeU | I64LeU => CmpOp::LeU,
        I32GeS | I64GeS => CmpOp::GeS,
        I32GeU | I64GeU => CmpOp::GeU,
        _ => return None,
    })
}

/// Changes a comparison to read its operands in reverse order.
pub(super) fn swap_cmp(op: CmpOp) -> CmpOp {
    match op {
        CmpOp::Eq | CmpOp::Ne => op,
        CmpOp::LtS => CmpOp::GtS,
        CmpOp::LtU => CmpOp::GtU,
        CmpOp::GtS => CmpOp::LtS,
        CmpOp::GtU => CmpOp::LtU,
        CmpOp::LeS => CmpOp::GeS,
        CmpOp::LeU => CmpOp::GeU,
        CmpOp::GeS => CmpOp::LeS,
        CmpOp::GeU => CmpOp::LeU,
    }
}

/// Applies branch polarity to a preceding integer comparison.
pub(super) fn branch_cmp(instruction: Instruction, on_zero: bool) -> Option<CmpOp> {
    cmp_op(instruction).map(|op| if on_zero { op.inverse() } else { op })
}

/// Encodes a float comparison with a constant. Keep the branch sense separate to handle NaNs.
pub(super) fn float_const_jump(
    data: &mut FunctionDataBuilder,
    target: u32,
    constant: Instruction,
    comparison: Instruction,
    on_zero: bool,
) -> Result<Option<Instruction>> {
    let op = match comparison {
        F32Eq | F64Eq => FloatCmpOp::Eq,
        F32Ne | F64Ne => FloatCmpOp::Ne,
        F32Lt | F64Lt => FloatCmpOp::Lt,
        F32Gt | F64Gt => FloatCmpOp::Gt,
        F32Le | F64Le => FloatCmpOp::Le,
        F32Ge | F64Ge => FloatCmpOp::Ge,
        _ => return Ok(None),
    };
    Ok(Some(match comparison {
        F32Eq | F32Ne | F32Lt | F32Gt | F32Le | F32Ge => {
            let Const32(value) = constant else { return Ok(None) };
            JumpFCmpAccConst32(PackedOp::new(
                (op, on_zero),
                data.push_target64(Operand64::<(u32, i32)>::new(target, value))?,
            ))
        }
        _ => {
            let Some(value) = const64(data, constant) else { return Ok(None) };
            JumpFCmpAccConst64(PackedOp::new(
                (op, on_zero),
                data.push_target128(Operand128::<(u32, i64)>::new(target, value))?,
            ))
        }
    }))
}

/// Encodes a local zero test of the requested width and polarity.
pub(super) fn local_jump(target: u32, local: u16, on_zero: bool, width64: bool) -> Instruction {
    let arg = TargetLocalArg { target_ip: target, local };
    match (on_zero, width64) {
        (true, false) => JumpIfLocalZero32(arg),
        (false, false) => JumpIfLocalNonZero32(arg),
        (true, true) => JumpIfLocalZero64(arg),
        (false, true) => JumpIfLocalNonZero64(arg),
    }
}

/// Selects a local/local comparison branch with a relocatable target.
pub(super) fn jump_cmp_local_local(
    data: &mut FunctionDataBuilder,
    target: u32,
    left: u16,
    right: u16,
    op: CmpOp,
    width64: bool,
) -> Result<Instruction> {
    if !width64
        && op == CmpOp::Eq
        && let (Ok(left), Ok(right)) = (u8::try_from(left), u8::try_from(right))
    {
        return Ok(JumpIfLocalEqLocal32(TargetLocalPairArg { target_ip: target, left, right }));
    }
    let index = data.push_target64(Operand64::<(u32, u16, u16)>::new(target, left, right))?;
    Ok(if width64 {
        JumpCmpLocalLocal64(PackedOp::new(op, index))
    } else {
        JumpCmpLocalLocal32(PackedOp::new(op, index))
    })
}

/// Selects an accumulator/local comparison branch with a relocatable target.
pub(super) fn jump_cmp_acc_local(
    data: &mut FunctionDataBuilder,
    target: u32,
    local: u16,
    op: CmpOp,
    width64: bool,
) -> Result<Instruction> {
    if !width64 {
        let arg = TargetLocalArg { target_ip: target, local };
        match op {
            CmpOp::GeU => return Ok(JumpIfAccGeULocal32(arg)),
            CmpOp::GtU => return Ok(JumpIfAccGtULocal32(arg)),
            _ => {}
        }
    }
    let index = data.push_target64(Operand64::<(u32, u16)>::new(target, local))?;
    Ok(if width64 { JumpCmpAccLocal64(PackedOp::new(op, index)) } else { JumpCmpAccLocal32(PackedOp::new(op, index)) })
}

/// Encodes a local/immediate comparison, specializing zero equality tests.
pub(super) fn jump_cmp_local_const32(
    data: &mut FunctionDataBuilder,
    target: u32,
    local: u16,
    value: i32,
    op: CmpOp,
) -> Result<Instruction> {
    if value == 0 && matches!(op, CmpOp::Eq | CmpOp::Ne) {
        return Ok(local_jump(target, local, op == CmpOp::Eq, false));
    }
    Ok(JumpCmpLocalConst32(PackedOp::new(
        op,
        data.push_target128(Operand128::<(u32, i32, u16)>::new(target, value, local))?,
    )))
}

/// Encodes a 64-bit local comparison with a full-width immediate.
pub(super) fn jump_cmp_local_const64(
    data: &mut FunctionDataBuilder,
    target: u32,
    local: u16,
    value: i64,
    op: CmpOp,
) -> Result<Instruction> {
    if value == 0 && matches!(op, CmpOp::Eq | CmpOp::Ne) {
        return Ok(local_jump(target, local, op == CmpOp::Eq, true));
    }
    Ok(JumpCmpLocalConst64(PackedOp::new(
        op,
        data.push_target128(Operand128::<(u32, i64, u16)>::new(target, value, local))?,
    )))
}

/// Encodes a 32-bit accumulator/immediate comparison.
pub(super) fn jump_cmp_acc_const32(
    data: &mut FunctionDataBuilder,
    target: u32,
    value: i32,
    op: CmpOp,
) -> Result<Instruction> {
    if value == 0 {
        match op {
            CmpOp::Eq => return Ok(JumpIfZero32(target)),
            CmpOp::Ne => return Ok(JumpIfNonZero32(target)),
            _ => {}
        }
    }
    if op == CmpOp::Ne
        && let Ok(value) = i16::try_from(value)
    {
        return Ok(JumpIfAccNeConst32(TargetI16Arg { target_ip: target, value }));
    }
    Ok(JumpCmpAccConst32(PackedOp::new(op, data.push_target64(Operand64::<(u32, i32)>::new(target, value))?)))
}

/// Encodes a 64-bit accumulator/immediate comparison.
pub(super) fn jump_cmp_acc_const64(
    data: &mut FunctionDataBuilder,
    target: u32,
    value: i64,
    op: CmpOp,
) -> Result<Instruction> {
    if value == 0 {
        match op {
            CmpOp::Eq => return Ok(JumpIfZero64(target)),
            CmpOp::Ne => return Ok(JumpIfNonZero64(target)),
            _ => {}
        }
    }
    Ok(JumpCmpAccConst64(PackedOp::new(op, data.push_target128(Operand128::<(u32, i64)>::new(target, value))?)))
}

/// Encodes a stack update, tee, and branch using a private target operand.
pub(super) fn stack_update_jump(
    data: &mut FunctionDataBuilder,
    target: u32,
    value: i32,
    local: u16,
    op: BinOp,
    on_zero: bool,
) -> Result<Instruction> {
    Ok(BinOpStackConstTeeLocalJump32(PackedOp::new(
        op,
        data.push_target128(Operand128::<LocalUpdateOperand>::new(target, value, local, on_zero))?,
    )))
}

/// Encodes local/global updates, specializing increments when possible.
pub(super) fn update_jump(
    data: &mut FunctionDataBuilder,
    target: u32,
    immediate: i32,
    address: u32,
    op: BinOp,
    on_zero: bool,
    global: bool,
) -> Result<Instruction> {
    let delta = op.inc_delta(immediate);
    let value = delta.unwrap_or(immediate);
    Ok(if global {
        let index = data.push_target128(Operand128::<GlobalUpdateOperand>::new(target, value, address, on_zero))?;
        if delta.is_some() {
            I32AddGlobalConstSetJump(index)
        } else {
            BinOpGlobalConstSetJump32(PackedOp::new(op, index))
        }
    } else {
        let index =
            data.push_target128(Operand128::<LocalUpdateOperand>::new(target, value, address as u16, on_zero))?;
        if delta.is_some() {
            I32AddLocalConstSetJump(index)
        } else {
            BinOpLocalConstSetJump32(PackedOp::new(op, index))
        }
    })
}
