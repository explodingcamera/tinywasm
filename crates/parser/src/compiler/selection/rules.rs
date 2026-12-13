use super::encoding::*;
use crate::{
    Result,
    compiler::{
        data::FunctionDataBuilder,
        emitter::{PendingTail, ValuePrefixRewrite},
    },
};
use tinywasm_types::{Instruction, Instruction::*, *};

/// Applies binary rules, then tries an earlier local or constant.
pub(crate) fn binary32(tail: &mut PendingTail, data: &mut FunctionDataBuilder, op: BinOp) -> Result<()> {
    let original = tail.suffix::<1>();
    binary32_rules(tail, data, op)?;
    if matches!(op, BinOp::IAdd | BinOp::IMul | BinOp::IAnd | BinOp::IOr | BinOp::IXor)
        && tail.suffix::<1>() == original
        && tail.move_read_to_rhs(ValueLane::S32, data)
    {
        binary32_rules(tail, data, op)?;
    }
    Ok(())
}

/// Applies binary rules, then tries an earlier local or constant.
pub(crate) fn binary64(tail: &mut PendingTail, data: &mut FunctionDataBuilder, op: BinOp) -> Result<()> {
    let original = tail.suffix::<1>();
    binary64_rules(tail, data, op)?;
    if matches!(op, BinOp::IAdd | BinOp::IMul | BinOp::IAnd | BinOp::IOr | BinOp::IXor)
        && tail.suffix::<1>() == original
        && tail.move_read_to_rhs(ValueLane::S64, data)
    {
        binary64_rules(tail, data, op)?;
    }
    Ok(())
}

/// Folds boolean negation into the branch condition before selecting an instruction
pub(crate) fn conditional(
    tail: &mut PendingTail,
    data: &mut FunctionDataBuilder,
    mut on_zero: bool,
    target: u32,
) -> Result<()> {
    while let Some([I32Eqz, _]) = tail.suffix::<2>() {
        on_zero = !on_zero;
        tail.replace::<2, 1>([if on_zero { JumpIfZero32(target) } else { JumpIfNonZero32(target) }]);
    }
    // Give explicit comparisons with zero the same branch rules as eqz.
    if let Some([constant, value, cmp, jump]) = tail.suffix::<4>()
        && let Some(lane) = zero_comparison(data, constant, cmp)
        && value.effects() == (InstructionEffects::Operands { inputs: ValueLanes::EMPTY, output: Some(lane) })
    {
        tail.replace::<4, 4>([value, constant, cmp, jump]);
    }
    if let Some([constant, cmp, _]) = tail.suffix::<3>()
        && let Some(lane) = zero_comparison(data, constant, cmp)
    {
        let branch_on_equal = branch_cmp(cmp, on_zero) == Some(CmpOp::Eq);
        match lane {
            ValueLane::S32 => {
                on_zero = branch_on_equal;
                let jump = if on_zero { JumpIfZero32(target) } else { JumpIfNonZero32(target) };
                tail.replace::<3, 1>([jump]);
            }
            ValueLane::S64 => {
                on_zero = !branch_on_equal;
                let jump = if on_zero { JumpIfZero32(target) } else { JumpIfNonZero32(target) };
                tail.replace::<3, 2>([I64Eqz, jump]);
            }
            ValueLane::S128 => unreachable!(),
        }
    }
    conditional_rules(tail, data, on_zero, target)
}

fn zero_comparison(data: &FunctionDataBuilder, constant: Instruction, cmp: Instruction) -> Option<ValueLane> {
    match cmp {
        I32Eq | I32Ne if matches!(constant, Const32(0)) => Some(ValueLane::S32),
        I64Eq | I64Ne if const64(data, constant) == Some(0) => Some(ValueLane::S64),
        _ => None,
    }
}

fn reuse_store_address(tail: &mut PendingTail, data: &FunctionDataBuilder, lane: ValueLane) -> Option<LocalAddr> {
    tail.rewrite_before_value(lane, |address, values| {
        let (InstructionEffects::Operands { output: Some(ValueLane::S32), .. }, effect) = address.lowering_effects()
        else {
            return None;
        };
        let (local, action, saved) = match effect {
            InstructionValueEffect::Read(ValueSource::Local(local)) => (local, ValuePrefixRewrite::Remove, true),
            InstructionValueEffect::LocalStore(ValueLane::S32, local) => {
                (local, ValuePrefixRewrite::Replace(address.without_result()?), true)
            }
            InstructionValueEffect::LocalResult(destination) => {
                (data.local_destination(destination), ValuePrefixRewrite::Replace(address.without_result()?), true)
            }
            _ if lane == ValueLane::S64 => {
                // The value and address fit in separate lanes after delaying this pure calculation.
                let (BinOp::IAdd | BinOp::ISub, local, _) = local_const32(data, address)? else { return None };
                (local, ValuePrefixRewrite::MoveAfterValue, false)
            }
            _ => return None,
        };
        (!values.iter().any(|&value| data.may_write_local(value, ValueLane::S32, local)))
            .then_some((action, saved.then_some(local)))
    })
    .flatten()
}

// Patterns include the incoming instruction. The first match wins.
macro_rules! selection_rules {
    ($($name:ident($tail:ident, $data:ident $(, $arg:ident: $ty:ty)*) {
        $([$($pattern:pat),+ $(,)?] $(if ($($guard:tt)+))? => $replacement:expr),+ $(,)?
    })*) => {$(
        #[doc = concat!("Applies the ordered `", stringify!($name), "` rules to the pending suffix.")]
        #[inline]
        pub(crate) fn $name($tail: &mut PendingTail, $data: &mut FunctionDataBuilder $(, $arg: $ty)*) -> Result<()> {
            let _ = &$data;
            $(
                if let Some([$($pattern),+]) = $tail.suffix::<{ [$(stringify!($pattern)),+].len() }>()
                    $( && $($guard)+ )?
                {
                    let replacement = $replacement;
                    $tail.replace::<{ [$(stringify!($pattern)),+].len() }, _>(replacement);
                    return Ok(());
                }
            )+
            Ok(())
        }
    )*};
}

#[rustfmt::skip]
selection_rules! {
    binary32_rules(tail, data, op: BinOp) {
        [Const32(left), Const32(right), _]
            if (let Some(value) = fold32(op, left as u32, right as u32)) => [Const32(value as i32)],
        [I32Add, _] if (op == BinOp::IAdd) => [I32Add3],
        [I32Xor, Const32(value), _] if (matches!(op, BinOp::IRotl | BinOp::IRotr)) =>
            [I32XorRotlConst((if op == BinOp::IRotr { value.wrapping_neg() } else { value }) as u8 & 31)],
        [BinOpLocal32(BinOp::IXor, local), Const32(value), _] if (matches!(op, BinOp::IRotl | BinOp::IRotr)) =>
            [I32XorLocalRotlConst(local, (if op == BinOp::IRotr { value.wrapping_neg() } else { value }) as u8 & 31)],
        [BinOpLocalLocal32(BinOp::IXor, left, right), Const32(value), _] if (matches!(op, BinOp::IRotl | BinOp::IRotr)) =>
            [I32XorLocalLocalRotlConst(left, right, (if op == BinOp::IRotr { value.wrapping_neg() } else { value }) as u8 & 31)],
        [expr @ (BinOpLocalConstInline32(_) | BinOpLocalConst32(_)), I32ShlConst(shift), _]
            if (op == BinOp::IAdd && let Some((BinOp::IAnd, local, mask)) = local_const32(data, expr)) =>
            [I32AddLocalAndShl(PackedOp::new((shift & 31) as u8,
                data.push64(Operand64::<(u16, u32)>::new(local, mask))?))],
        [load @ (I32LoadLocal(_) | I32LoadLocalMem0(_) | I32Load8SLocal(_) | I32Load8ULocal(_) | I32Load16SLocal(_) | I32Load16ULocal(_)), LocalGet32(right), _]
            if (let Some((kind, arg)) = local_load32(data, load)?) =>
            [load_binop32(data, kind, op, arg, Some(right))?],
        [load @ (I32LoadLocal(_) | I32LoadLocalMem0(_) | I32Load8SLocal(_) | I32Load8ULocal(_) | I32Load16SLocal(_) | I32Load16ULocal(_)), _]
            if (let Some((kind, arg)) = local_load32(data, load)?) =>
            [load_binop32(data, kind, op, arg, None)?],
        [expr @ (BinOpLocalConstInline32(_) | BinOpLocalConst32(_)), _]
            if (op == BinOp::IAdd && let Some((BinOp::IShl, local, shift)) = local_const32(data, expr)) =>
            [I32AddLocalShl(local, (shift & 31) as u8)],
        [I32AddLocalConst(arg), _] => [BinOpLocalConstRhs32(PackedOp::new((op, BinOp::IAdd),
            data.push64(Operand64::<(u16, u32)>::new(arg.local, arg.value as u32))?))],
        [BinOpLocalConstInline32(arg), _] => [BinOpLocalConstRhs32(PackedOp::new((op, arg.op),
            data.push64(Operand64::<(u16, u32)>::new(u16::from(arg.local), arg.value))?))],
        [BinOpLocalConst32(arg), _] => [BinOpLocalConstRhs32(PackedOp::new((op, arg.op), arg.index))],
        [expr, _] if (let Some((inner, left, right)) = binop_local_local32(expr)) =>
            [BinOpLocalLocalRhs32(op, inner, left, right)],
        [LocalGet32(left), LocalGet32(right), _] if (op == BinOp::IAdd) => [I32AddLocalLocal(left, right)],
        [LocalGet32(left), LocalGet32(right), _] => [BinOpLocalLocal32(op, left, right)],
        [LocalGet32(local), Const32(value), _] if (op == BinOp::IAdd) =>
            [I32AddLocalConst(I32LocalArg { local, value })],
        [Const32(value), LocalGet32(local), _] if (op == BinOp::IAdd) =>
            [I32AddLocalConst(I32LocalArg { local, value })],
        [LocalGet32(local), Const32(value), _] if (let Ok(local) = u8::try_from(local)) =>
            [BinOpLocalConstInline32(BinOpLocalCompact32 { op, local, value: value as u32 })],
        [Const32(value), LocalGet32(local), _] if (matches!(op, BinOp::IAdd | BinOp::IMul | BinOp::IAnd | BinOp::IOr | BinOp::IXor)
            && let Ok(local) = u8::try_from(local)) =>
            [BinOpLocalConstInline32(BinOpLocalCompact32 { op, local, value: value as u32 })],
        [LocalGet32(local), Const32(value), _] => [BinOpLocalConst32(PackedOp::new(op,
            data.push64(Operand64::<(u16, u32)>::new(local, value as u32))?))],
        [Const32(value), LocalGet32(local), _] if (matches!(op, BinOp::IAdd | BinOp::IMul | BinOp::IAnd | BinOp::IOr | BinOp::IXor)) =>
            [BinOpLocalConst32(PackedOp::new(op, data.push64(Operand64::<(u16, u32)>::new(local, value as u32))?))],
        [LocalGet32(local), _] if (op == BinOp::IAdd) => [I32AddLocal(local)],
        [LocalGet32(local), _] => [BinOpLocal32(op, local)],
        [Const32(value), _] if (op == BinOp::IAdd) => [I32AddConst(value)],
        [Const32(value), _] if (op == BinOp::ISub) => [I32AddConst(value.wrapping_neg())],
        [Const32(value), _] if (op == BinOp::IAnd) => [I32AndConst(value)],
        [Const32(value), _] if (op == BinOp::IXor) => [I32XorConst(value)],
        [Const32(value), _] if (op == BinOp::IShl) => [I32ShlConst(value)],
        [Const32(value), _] if (op == BinOp::IShrU) => [I32ShrUConst(value)],
        [Const32(value), _] => [BinOpConst32(op, value)],
    }
    binary64_rules(tail, data, op: BinOp) {
        [left @ (Const64(_) | Const64Imm(_)), right @ (Const64(_) | Const64Imm(_)), _]
            if (let (Some(left), Some(right)) = (const64(data, left), const64(data, right))
                && let Some(value) = fold64(op, left as u64, right as u64)) => [{
                let value = value as i64;
                match i32::try_from(value) {
                    Ok(value) => Const64Imm(value),
                    Err(_) => Const64(data.push64(Operand64::<i64>::new(value))?),
                }
            }],
        [I64Add, _] if (op == BinOp::IAdd) => [I64Add3],
        [I64LoadLocal(arg), _] if (op == BinOp::FAdd) => [F64AddLoadLocal(arg)],
        [I64LoadLocal(arg), _] if (op == BinOp::FSub) => [F64SubLoadLocal(arg)],
        [I64Xor, constant, _] if (matches!(op, BinOp::IRotl | BinOp::IRotr) && let Some(value) = const64(data, constant)) =>
            [I64XorRotlConst((if op == BinOp::IRotr { value.wrapping_neg() } else { value }) as u8 & 63)],
        [BinOpLocal64(BinOp::IXor, local), constant, _] if (matches!(op, BinOp::IRotl | BinOp::IRotr) && let Some(value) = const64(data, constant)) =>
            [I64XorLocalRotlConst(local, (if op == BinOp::IRotr { value.wrapping_neg() } else { value }) as u8 & 63)],
        [BinOpLocalLocal64(BinOp::IXor, left, right), constant, _] if (matches!(op, BinOp::IRotl | BinOp::IRotr) && let Some(value) = const64(data, constant)) =>
            [I64XorLocalLocalRotlConst(left, right, (if op == BinOp::IRotr { value.wrapping_neg() } else { value }) as u8 & 63)],
        [BinOpLocalConst64(mask), BinOpConst64(shift), _]
            if (op == BinOp::IAdd && mask.op == BinOp::IAnd && shift.op == BinOp::IShl) =>
            [I64AddLocalAndShl(PackedOp::new((data.operand64(shift.index).value() & 63) as u8, mask.index))],
        [BinOpLocalConst64(arg), _] => [BinOpLocalConstRhs64(PackedOp::new((op, arg.op), arg.index))],
        [expr, _] if (let Some((inner, left, right)) = binop_local_local64(expr)) =>
            [BinOpLocalLocalRhs64(op, inner, left, right)],
        [LocalGet64(left), LocalGet64(right), _] if (op == BinOp::IAdd) => [I64AddLocalLocal(left, right)],
        [LocalGet64(left), LocalGet64(right), _] => [BinOpLocalLocal64(op, left, right)],
        [LocalGet64(local), constant, _] if (let Some(value) = const64(data, constant)) =>
            [BinOpLocalConst64(PackedOp::new(op, data.push128(Operand128::<(u16, u64)>::new(local, value as u64))?))],
        [constant, LocalGet64(local), _] if (matches!(op, BinOp::IAdd | BinOp::IMul | BinOp::IAnd | BinOp::IOr | BinOp::IXor)
            && let Some(value) = const64(data, constant)) =>
            [BinOpLocalConst64(PackedOp::new(op, data.push128(Operand128::<(u16, u64)>::new(local, value as u64))?))],
        [LocalGet64(local), _] => [BinOpLocal64(op, local)],
        [constant @ (Const64(_) | Const64Imm(_)), _] if (op == BinOp::IAdd) => [I64AddConst(pool64(data, constant)?)],
        [constant @ (Const64(_) | Const64Imm(_)), _]
            if (op == BinOp::ISub && let Some(value) = const64(data, constant)) =>
            [I64AddConst(data.push64(Operand64::<i64>::new(value.wrapping_neg()))?)],
        [constant @ (Const64(_) | Const64Imm(_)), _] => [BinOpConst64(PackedOp::new(op, pool64(data, constant)?))],
    }
    binary128(tail, data, op: VectorBinOp) {
        [LocalTee128(saved), Const32(left), I64x2Shl, LocalGet128(local), Const32(right), I64x2ShrU, V128Or]
            if (saved == local && (left.wrapping_add(right) & 63) == 0) =>
            [LocalTee128(saved), I64x2RotlConst((left & 63) as u8)],
        [LocalGet128(left), LocalGet128(right), _] => [BinOpLocalLocal128(op, left, right)],
        [LocalGet128(local), constant @ (Const128(_) | Const128Imm(_)), _] if (let Ok(local) = u8::try_from(local)) =>
            [BinOpLocalConstCompact128(local, PackedOp::new(op, pool128(data, constant)?))],
        [LocalGet128(local), _] => [BinOpLocal128(op, local)],
        [constant @ (Const128(_) | Const128Imm(_)), _] =>
            [BinOpConst128(PackedOp::new(op, pool128(data, constant)?))],
    }
    compare(tail, data, op: CmpOp) {
        [Const32(left), Const32(right), _] =>
            [Const32(i32::from(compare32(op, left as u32, right as u32)))],
        [left @ (Const64(_) | Const64Imm(_)), right @ (Const64(_) | Const64Imm(_)), _]
            if (let (Some(left), Some(right)) = (const64(data, left), const64(data, right))) =>
            [Const32(i32::from(compare64(op, left as u64, right as u64)))],
        [LocalGet32(a), LocalGet32(b), _] => [match op {
            CmpOp::LtU => I32LtULocalLocal(a, b),
            CmpOp::GtU => I32LtULocalLocal(b, a),
            _ => CmpLocalLocal32(op, a, b),
        }],
        [LocalGet64(a), LocalGet64(b), _] => [match op {
            CmpOp::LtU => I64LtULocalLocal(a, b),
            CmpOp::GtU => I64LtULocalLocal(b, a),
            _ => CmpLocalLocal64(op, a, b),
        }],
    }
    eqz32(tail, data) {
        [Const32(value), _] => [Const32(i32::from(value == 0))],
    }
    eqz64(tail, data) {
        [constant @ (Const64(_) | Const64Imm(_)), _] if (let Some(value) = const64(data, constant)) =>
            [Const32(i32::from(value == 0))],
    }
    extend_i32(tail, data, signed: bool) {
        [Const32(value), _] => [{
            let value = if signed { i64::from(value) } else { i64::from(value as u32) };
            match i32::try_from(value) {
                Ok(value) => Const64Imm(value),
                Err(_) => Const64(data.push64(Operand64::<i64>::new(value))?),
            }
        }],
    }
    store32(tail, data, memory: MemoryArg) {
        [F32Mul, F32Add, _] => [inline_memory_offset(data, memory).map_or(F32MulAddStore(memory), F32MulAddStoreMem0)],
        [I32LoadLocalSetMem0(offset, address, old), LocalGet32(dst), LocalGet32(value), _]
            if (address == dst && address != old && let Ok(address) = u8::try_from(address)
                && let Ok(old) = u8::try_from(old) && inline_memory_offset(data, memory) == Some(offset)) =>
            [UpdateMemoryLocal32Mem0(PackedOp::new(MemoryUpdateOp::Replace,
                data.push64(Operand64::<Mem0UpdateOperand>::new(u32::from(offset), address, value, old))?))],
        [I32LoadLocalSet(old), LocalGet32(address) | LocalGet64(address), LocalGet32(value), _]
            if (address == u16::from(old.local1) && (memory.address64 || old.local2 != old.local1)
                && compact_memory(data, memory) == Some(data.operand64(old.memory_arg_idx))) =>
            [update_memory_local32(data, data.operand64(old.memory_arg_idx), MemoryUpdateOp::Replace,
                old.local1, value, old.local2)?],
        [LocalGet32(address) | LocalGet64(address), LoadLocalBinOp32(packed), _]
            if (packed.op.0 == LoadKind32::U32 && let arg = data.operand64(packed.index)
                && address == u16::from(arg.a()) && let index = Operand64Idx::<CompactMemoryOperand>::new(arg.c())
                && compact_memory(data, memory) == Some(data.operand64(index))) =>
            [update_memory_local32(data, data.operand64(index), MemoryUpdateOp::BinOp(packed.op.1), arg.a(), arg.b(), 0)?],
        [LocalGet32(address), LoadLocalBinOp32Mem0(arg), _]
            if (arg.kind == LoadKind32::U32 && address == u16::from(arg.address)
                && inline_memory_offset(data, memory) == Some(arg.offset)) =>
            [update_memory_local32(data, Operand64::<CompactMemoryOperand>::new(u32::from(arg.offset), 0, false),
                MemoryUpdateOp::BinOp(arg.op), arg.address, u16::from(arg.right), 0)?],
        [Select32, _] => [SelectStore32(memory)],
        [LocalGet32(addr) | LocalGet64(addr), I32LoadLocal(arg), I32AddConst(1), _]
            if (addr == u16::from(arg.local1)
                && compact_memory(data, memory) == Some(data.operand64(arg.memory_arg_idx))) => [IncMemoryLocal32(arg)],
        [LocalGet32(addr), I32LoadLocalMem0(load), I32AddConst(1), _]
            if (addr == load.local && inline_memory_offset(data, memory) == Some(load.offset)) =>
            [IncMemoryLocal32Mem0(load.offset, addr)],
        [LocalGet32(addr) | LocalGet64(addr), LocalGet32(value), _]
            if (let Some(store) = scalar_store_locals(data, memory, addr, value, ValueLane::S32)?) => [store],
        [LocalGet32(address) | LocalGet64(address), value, _]
            if (let Some((set, result)) = stored_result(data, value, address, memory, ValueLane::S32)
                && let Some(store) = scalar_store_locals(data, memory, address, result, ValueLane::S32)?) =>
            [set, store],
        [LocalGet32(address) | LocalGet64(address), value, _]
            if (let Some(store) = local_acc_store(data, memory, address, value, ValueLane::S32,
                I32StoreLocalAccMem0, I32StoreLocalAcc)) => [value, store],
        [_] if (let Some(offset) = inline_memory_offset(data, memory)) =>
            [reuse_store_address(tail, data, ValueLane::S32)
                .map_or(I32StoreMem0(offset), |local| I32StoreLocalAccMem0(offset, local))],
    }
    store64(tail, data, memory: MemoryArg) {
        // The load and tee touch only the value lane after consuming the source address.
        // Delay rereading the store address so it survives in the other accumulator.
        [address @ LocalGet32(_), source @ I32AddLocalConst(_), load, tee @ LocalTee64(_), store]
            if (!memory.address64 && (matches!(load, I64LoadMem0(_))
                || matches!(load, I64Load(arg) | F64Load(arg) if !arg.address64))) =>
            [source, load, tee, address, inline_memory_offset(data, memory).map_or(store, I64StoreMem0)],
        [F64Mul, F64Add, _] => [inline_memory_offset(data, memory).map_or(F64MulAddStore(memory), F64MulAddStoreMem0)],
        [I64LoadLocalSetMem0(offset, address, old), LocalGet32(dst), LocalGet64(value), _]
            if (address == dst && let Ok(address) = u8::try_from(address)
                && let Ok(old) = u8::try_from(old) && inline_memory_offset(data, memory) == Some(offset)) =>
            [UpdateMemoryLocal64Mem0(PackedOp::new(MemoryUpdateOp::Replace,
                data.push64(Operand64::<Mem0UpdateOperand>::new(u32::from(offset), address, value, old))?))],
        [LocalGet32(address), I64LoadLocal(load), BinOpLocal64(op, right), _]
            if (address == u16::from(load.local1) && let Some(offset) = inline_memory_offset::<u32>(data, memory)
                && compact_mem0_offset(data, data.operand64(load.memory_arg_idx)) == Some(offset)) =>
            [UpdateMemoryLocal64Mem0(PackedOp::new(MemoryUpdateOp::BinOp(op),
                data.push64(Operand64::<Mem0UpdateOperand>::new(offset, load.local1, right, 0))?))],
        [LocalGet32(addr), I64LoadLocal(arg), I64AddConst(one), _]
            if (addr == u16::from(arg.local1) && let Some(offset) = inline_memory_offset::<u16>(data, memory)
                && compact_mem0_offset(data, data.operand64(arg.memory_arg_idx)) == Some(offset)
                && data.operand64(one).value() == 1) => [IncMemoryLocal64Mem0(offset, addr)],
        [Select64, _] => [SelectStore64(memory.memory_arg_idx)],
        [LocalGet32(addr) | LocalGet64(addr), I64LoadLocal(arg), I64AddConst(one), _]
            if (compact_memory(data, memory) == Some(data.operand64(arg.memory_arg_idx))
                && addr == u16::from(arg.local1)
                && data.operand64(one).value() == 1) => [IncMemoryLocal64(arg)],
        [LocalGet32(addr) | LocalGet64(addr), LocalGet64(value), _]
            if (let Some(store) = scalar_store_locals(data, memory, addr, value, ValueLane::S64)?) => [store],
        [LocalGet32(address) | LocalGet64(address), value, _]
            if (let Some((set, result)) = stored_result(data, value, address, memory, ValueLane::S64)
                && let Some(store) = scalar_store_locals(data, memory, address, result, ValueLane::S64)?) =>
            [set, store],
        [LocalGet32(address) | LocalGet64(address), value, _]
            if (let Some(store) = local_acc_store(data, memory, address, value, ValueLane::S64,
                I64StoreLocalAccMem0, I64StoreLocalAcc)) => [value, store],
        [_] if (let Some(offset) = inline_memory_offset(data, memory)) =>
            [reuse_store_address(tail, data, ValueLane::S64)
                .map_or(I64StoreMem0(offset), |local| I64StoreLocalAccMem0(offset, local))],
    }
    store_local(tail, data, make: fn(MemoryLocalArg) -> Instruction, width64: bool, memory: MemoryArg) {
        [I32AddLocalLocal(dst, index), I32Load8ULocalAddMem0(0, src, src_index), I32Store8(_)]
            if (index == u16::from(src_index) && let Ok(dst) = u8::try_from(dst)
                && inline_memory_offset(data, memory) == Some(0u16)) =>
            [CopyByteLocalAddMem0(dst, src, src_index)],
        [LocalGet32(addr) | LocalGet64(addr), value @ (LocalGet32(_) | LocalGet64(_)), _]
            if (let local = match value { LocalGet32(local) if !width64 => Some(local), LocalGet64(local) if width64 => Some(local), _ => None }
                && let Some(value) = local
                && let Some(arg) = memory_locals(data, memory, addr, value)?) => [make(arg)],
        [LocalGet32(address) | LocalGet64(address), value, _]
            if (let Some((set, arg)) = stored_local_result(data, value, address, memory,
                if width64 { ValueLane::S64 } else { ValueLane::S32 })?) => [set, make(arg)],
        [LocalGet32(address) | LocalGet64(address), value, I32Store8(_)]
            if (let Some(store) = local_acc_store(data, memory, address, value, ValueLane::S32,
                I32Store8LocalAccMem0, I32Store8LocalAcc)) => [value, store],
        [LocalGet32(address) | LocalGet64(address), value, I32Store16(_)]
            if (let Some(store) = local_acc_store(data, memory, address, value, ValueLane::S32,
                I32Store16LocalAccMem0, I32Store16LocalAcc)) => [value, store],
        [I32Store8(_)] if (let Some(offset) = inline_memory_offset(data, memory)) => [I32Store8Mem0(offset)],
        [I32Store16(_)] if (let Some(offset) = inline_memory_offset(data, memory)) => [I32Store16Mem0(offset)],
    }
    memory_fill(tail, data, memory: u32) {
        [Const32(value), Const32(size), _] => [MemoryFillConst(data.push128(Operand128::<MemoryFillOperand>::new(memory, value as u8, size))?)],
    }
    global_get32(tail, data, dst: u32) { [GlobalSet32(src), _] if (src == dst) => [GlobalTee32(src)] }
    global_get64(tail, data, dst: u32) { [GlobalSet64(src), _] if (src == dst) => [GlobalTee64(src)] }
    global_get128(tail, data, dst: u32) { [GlobalSet128(src), _] if (src == dst) => [GlobalTee128(src)] }
    local_get32(tail, data, dst: u16) {
        [BinOpLocalSet32(op, local, target), _] if (target == dst) => [BinOpLocalTee32(op, local, dst)],
        [BinOpLocalLocalSet32(arg), _] if (u16::from(arg.destination) == dst) => [BinOpLocalLocalTee32(arg)],
        [BinOpLocalConstSetInline32(arg), _] if (u16::from(arg.destination) == dst) => [BinOpLocalConstTeeInline32(arg)],
        [BinOpLocalConstSet32(packed), _] if (data.operand64(packed.index).b() == dst) => [BinOpLocalConstTee32(packed)],
        [I32LoadLocalSet(arg), _] if (u16::from(arg.local2) == dst) => [I32LoadLocalTee(arg)],
        [I32Load8SLocalSet(arg), _] if (u16::from(arg.local2) == dst) => [I32Load8SLocalTee(arg)],
        [I32Load8ULocalSet(arg), _] if (u16::from(arg.local2) == dst) => [I32Load8ULocalTee(arg)],
        [I32Load16SLocalSet(arg), _] if (u16::from(arg.local2) == dst) => [I32Load16SLocalTee(arg)],
        [I32Load16ULocalSet(arg), _] if (u16::from(arg.local2) == dst) => [I32Load16ULocalTee(arg)],
        [I32LoadLocalSetMem0(offset, address, local), _] if (local == dst) => [I32LoadLocalTeeMem0(offset, address, dst)],
        [I32Load8ULocalSetMem0(offset, address, local), _] if (local == dst) => [I32Load8ULocalTeeMem0(offset, address, dst)],
        [LocalSet32(src), _] if (src == dst) => [LocalTee32(src)],
    }
    local_get64(tail, data, dst: u16) {
        [BinOpLocalSet64(op, local, target), _] if (target == dst) => [BinOpLocalTee64(op, local, dst)],
        [BinOpLocalLocalSet64(arg), _] if (u16::from(arg.destination) == dst) => [BinOpLocalLocalTee64(arg)],
        [BinOpLocalConstSet64(packed), _] if (data.operand128(packed.index).b() == dst) => [BinOpLocalConstTee64(packed)],
        [I64LoadLocalSet(arg), _] if (u16::from(arg.local2) == dst) => [I64LoadLocalTee(arg)],
        [I64LoadLocalSetMem0(offset, address, local), _] if (local == dst) => [I64LoadLocalTeeMem0(offset, address, dst)],
        [LocalSet64(src), _] if (src == dst) => [LocalTee64(src)],
    }
    local_get128(tail, data, dst: u16) {
        [V128LoadLocalSet(arg), _] if (u16::from(arg.local2) == dst) => [V128LoadLocalTee(arg)],
        [LocalSet128(src), _] if (src == dst) => [LocalTee128(src)],
    }
    local_set32(tail, data, dst: u16) {
        [I32Mul, I32AddLocal(acc), _] if (acc == dst) => [I32MulAddLocal(dst)],
        [F32Mul, BinOpLocal32(BinOp::FAdd, acc), _] if (acc == dst) => [F32MulAddLocal(dst)],
        [I32AddLocalConst(arg), _] if (arg.local == dst) => [I32AddLocalConstSet(arg)],
        [LocalCopy32(first, target), LocalGet32(second), _]
            if (second != dst && let (Ok(first), Ok(target), Ok(second), Ok(dst)) =
                (u8::try_from(first), u8::try_from(target), u8::try_from(second), u8::try_from(dst))) =>
            [LocalCopyPair32(first, target, second, dst)],
        [BinOpLocalConstInline32(arg), _] if (u16::from(arg.local) == dst && let Some(value) = arg.op.inc_delta(arg.value as i32)) =>
            [I32AddLocalConstSet(I32LocalArg { value, local: dst })],
        [expr, _] if (let Some((op, left, right)) = binop_local_local32(expr)
            && let Some(arg) = binop_local_local_arg(op, left, right, dst)) =>
            [BinOpLocalLocalSet32(arg)],
        [BinOpLocalConst32(packed), _] if (let arg = data.operand64(packed.index)
            && arg.a() == dst && let Some(value) = packed.op.inc_delta(arg.b() as i32)) => [I32AddLocalConstSet(I32LocalArg { value, local: dst })],
        [expr, _] if (let Some((op, local, value)) = local_const32(data, expr)) =>
            [binop_local_const_write32(data, op, local, dst, value, false)?],
        [BinOpLocal32(op, local), _] => [BinOpLocalSet32(op, local, dst)],
        [I32AddLocal(local), _] => [BinOpLocalSet32(BinOp::IAdd, local, dst)],
        [LocalGet32(src), I32AddConst(value), _] if (src == dst) => [I32AddLocalConstSet(I32LocalArg { value, local: dst })],
        [LocalGet32(src), _] if (src == dst) => [],
        [LocalGet32(src), _] => [LocalCopy32(src, dst)],
        [Const32(value), _] => [LocalSetConst32(I32LocalArg { value, local: dst })],
        [I32LoadLocalMem0(arg), _] => [I32LoadLocalSetMem0(arg.offset, arg.local, dst)],
        [I32LoadLocal(arg), _]
            if (let Ok(dst) = u8::try_from(dst)) => [I32LoadLocalSet(MemoryLocalArg { local2: dst, ..arg })],
        [I32Load8SLocal(arg), _] if (let Ok(dst) = u8::try_from(dst)) => [I32Load8SLocalSet(MemoryLocalArg { local2: dst, ..arg })],
        [LocalGet32(address), I32Load8UMem0(offset), _] if (let Ok(offset) = u16::try_from(offset)) =>
            [I32Load8ULocalSetMem0(offset, address, dst)],
        [I32Load8ULocal(arg), _] if (let Some(offset) = compact_mem0_offset(data, data.operand64(arg.memory_arg_idx))) =>
            [I32Load8ULocalSetMem0(offset, u16::from(arg.local1), dst)],
        [I32Load8ULocal(arg), _] if (let Ok(dst) = u8::try_from(dst)) => [I32Load8ULocalSet(MemoryLocalArg { local2: dst, ..arg })],
        [I32Load16SLocal(arg), _] if (let Ok(dst) = u8::try_from(dst)) => [I32Load16SLocalSet(MemoryLocalArg { local2: dst, ..arg })],
        [I32Load16ULocal(arg), _] if (let Ok(dst) = u8::try_from(dst)) => [I32Load16ULocalSet(MemoryLocalArg { local2: dst, ..arg })],
    }
    local_set64(tail, data, dst: u16) {
        [LocalGet32(address), I64LoadMem0(offset), _] if (let Ok(offset) = u16::try_from(offset)) =>
            [I64LoadLocalSetMem0(offset, address, dst)],
        [I64LoadLocal(arg), _] if (let Some(offset) = compact_mem0_offset(data, data.operand64(arg.memory_arg_idx))) =>
            [I64LoadLocalSetMem0(offset, u16::from(arg.local1), dst)],
        [I64LoadLocal(arg), _] if (let Ok(dst) = u8::try_from(dst)) =>
            [I64LoadLocalSet(MemoryLocalArg { local2: dst, ..arg })],
        [I64Mul, BinOpLocal64(BinOp::IAdd, acc), _] if (acc == dst) => [I64MulAddLocal(dst)],
        [F64Mul, BinOpLocal64(BinOp::FAdd, acc), _] if (acc == dst) => [F64MulAddLocal(dst)],
        [LocalCopy64(first, target), LocalGet64(second), _]
            if (second != dst && let (Ok(first), Ok(target), Ok(second), Ok(dst)) =
                (u8::try_from(first), u8::try_from(target), u8::try_from(second), u8::try_from(dst))) =>
            [LocalCopyPair64(first, target, second, dst)],
        [expr, _] if (let Some((op, left, right)) = binop_local_local64(expr)
            && let Some(arg) = binop_local_local_arg(op, left, right, dst)) =>
            [BinOpLocalLocalSet64(arg)],
        [BinOpLocalConst64(packed), _] if (let arg = data.operand128(packed.index)
            && arg.a() == dst && matches!(packed.op, BinOp::IAdd | BinOp::ISub)) => [{
                let value = if packed.op == BinOp::IAdd { arg.b() as i64 } else { (arg.b() as i64).wrapping_neg() };
                I64AddLocalConstSet(PackedOp::new(dst, data.push64(Operand64::<i64>::new(value))?))
            }],
        [BinOpLocalConst64(packed), _] => [{ let arg = data.operand128(packed.index);
            BinOpLocalConstSet64(PackedOp::new(packed.op, data.push128(Operand128::<(u16, u16, u64)>::new(arg.a(), dst, arg.b()))?)) }],
        [BinOpLocal64(op, local), _] => [BinOpLocalSet64(op, local, dst)],
        [LocalGet64(src), I64AddConst(value), _] if (src == dst) => [I64AddLocalConstSet(PackedOp::new(dst, value))],
        [LocalGet64(src), _] if (src == dst) => [],
        [LocalGet64(src), _] => [LocalCopy64(src, dst)],
        [constant @ (Const64(_) | Const64Imm(_)), _] => [LocalSetConst64(PackedOp::new(dst, pool64(data, constant)?))],
    }
    local_set128(tail, data, dst: u16) {
        [LocalGet32(local), V128Load(memory), _]
            if (!memory.address64 && let Some(arg) = memory_locals(data, memory, local, dst)?) => [V128LoadLocalSet(arg)],
        [LocalGet128(src), _] if (src == dst) => [],
        [LocalGet128(src), _] => [LocalCopy128(src, dst)],
        [constant @ (Const128(_) | Const128Imm(_)), _] => [LocalSetConst128(PackedOp::new(dst, pool128(data, constant)?))],
    }
    local_tee32(tail, data, dst: u16) {
        [I32AddConst(value), _] => [I32AddConstTee(I32LocalArg { value, local: dst })],
        [expr, _] if (let Some((op, local, value)) = local_const32(data, expr)) =>
            [binop_local_const_write32(data, op, local, dst, value, true)?],
        [expr, _] if (let Some((op, left, right)) = binop_local_local32(expr)
            && let Some(arg) = binop_local_local_arg(op, left, right, dst)) =>
            [BinOpLocalLocalTee32(arg)],
        [BinOpLocal32(op, local), _] => [BinOpLocalTee32(op, local, dst)],
        [I32AddLocal(local), _] => [BinOpLocalTee32(BinOp::IAdd, local, dst)],
        [BinOpConst32(BinOp::ISub, value), _] => [I32AddConstTee(I32LocalArg { value: value.wrapping_neg(), local: dst })],
        [Const32(value), I32And, _] => [I32AndConstTee(I32LocalArg { value, local: dst })],
        [Const32(value), I32Sub, _] => [I32AddConstTee(I32LocalArg { value: value.wrapping_neg(), local: dst })],
        [I32AndConst(value), _] => [I32AndConstTee(I32LocalArg { value, local: dst })],
        [LocalGet32(src), _] if (src == dst) => [LocalGet32(src)],
        [LocalGet32(src), _] => [LocalCopy32(src, dst), LocalGet32(dst)],
        [I32LoadLocalMem0(arg), _] => [I32LoadLocalTeeMem0(arg.offset, arg.local, dst)],
        [I32LoadLocal(arg), _]
            if (let Ok(dst) = u8::try_from(dst)) => [I32LoadLocalTee(MemoryLocalArg { local2: dst, ..arg })],
        [I32Load8SLocal(arg), _] if (let Ok(dst) = u8::try_from(dst)) => [I32Load8SLocalTee(MemoryLocalArg { local2: dst, ..arg })],
        [LocalGet32(address), I32Load8UMem0(offset), _] if (let Ok(offset) = u16::try_from(offset)) =>
            [I32Load8ULocalTeeMem0(offset, address, dst)],
        [I32Load8ULocal(arg), _] if (let Some(offset) = compact_mem0_offset(data, data.operand64(arg.memory_arg_idx))) =>
            [I32Load8ULocalTeeMem0(offset, u16::from(arg.local1), dst)],
        [I32Load8ULocal(arg), _] if (let Ok(dst) = u8::try_from(dst)) => [I32Load8ULocalTee(MemoryLocalArg { local2: dst, ..arg })],
        [I32Load16SLocal(arg), _] if (let Ok(dst) = u8::try_from(dst)) => [I32Load16SLocalTee(MemoryLocalArg { local2: dst, ..arg })],
        [I32Load16ULocal(arg), _] if (let Ok(dst) = u8::try_from(dst)) => [I32Load16ULocalTee(MemoryLocalArg { local2: dst, ..arg })],
    }
    local_tee64(tail, data, dst: u16) {
        [LocalGet32(address), I64LoadMem0(offset), _] if (let Ok(offset) = u16::try_from(offset)) =>
            [I64LoadLocalTeeMem0(offset, address, dst)],
        [I64LoadLocal(arg), _] if (let Some(offset) = compact_mem0_offset(data, data.operand64(arg.memory_arg_idx))) =>
            [I64LoadLocalTeeMem0(offset, u16::from(arg.local1), dst)],
        [I64LoadLocal(arg), _] if (let Ok(dst) = u8::try_from(dst)) =>
            [I64LoadLocalTee(MemoryLocalArg { local2: dst, ..arg })],
        [I64AddConst(index), _] => [I64AddConstTee(PackedOp::new(dst, index))],
        [expr, _] if (let Some((op, left, right)) = binop_local_local64(expr)
            && let Some(arg) = binop_local_local_arg(op, left, right, dst)) =>
            [BinOpLocalLocalTee64(arg)],
        [BinOpLocalConst64(packed), _] => [{ let arg = data.operand128(packed.index);
            BinOpLocalConstTee64(PackedOp::new(packed.op, data.push128(Operand128::<(u16, u16, u64)>::new(arg.a(), dst, arg.b()))?)) }],
        [BinOpLocal64(op, local), _] => [BinOpLocalTee64(op, local, dst)],
        [BinOpConst64(packed), _] if (packed.op == BinOp::IAnd) => [I64AndConstTee(PackedOp::new(dst, packed.index))],
        [BinOpConst64(packed), _] if (packed.op == BinOp::ISub) => [I64AddConstTee(PackedOp::new(dst,
            data.push64(Operand64::<i64>::new(data.operand64(packed.index).value().wrapping_neg()))?))],
        [constant @ (Const64(_) | Const64Imm(_)), I64And, _] => [I64AndConstTee(PackedOp::new(dst, pool64(data, constant)?))],
        [constant @ (Const64(_) | Const64Imm(_)), I64Sub, _] if (let Some(value) = const64(data, constant)) =>
            [I64AddConstTee(PackedOp::new(dst, data.push64(Operand64::<i64>::new(value.wrapping_neg()))?))],
        [LocalGet64(src), _] if (src == dst) => [LocalGet64(src)],
        [LocalGet64(src), _] => [LocalCopy64(src, dst), LocalGet64(dst)],
    }
    local_tee128(tail, data, dst: u16) {
        [LocalGet32(local), V128Load(memory), _]
            if (!memory.address64 && let Some(arg) = memory_locals(data, memory, local, dst)?) => [V128LoadLocalTee(arg)],
        [LocalGet128(src), _] if (src == dst) => [LocalGet128(src)],
        [LocalGet128(src), _] => [LocalCopy128(src, dst), LocalGet128(dst)],
    }
    drop32(tail, data) {
        [value, _] if (matches!(value.value_effect(), InstructionValueEffect::Read(_))
            && matches!(value.effects(), InstructionEffects::Operands { output: Some(ValueLane::S32), .. })) => [],
        [value, _] if (matches!(value.effects(), InstructionEffects::Operands { output: Some(ValueLane::S32), .. })
            && let Some(set) = value.without_result()) => [set],
    }
    drop64(tail, data) {
        [value, _] if (matches!(value.value_effect(), InstructionValueEffect::Read(_))
            && matches!(value.effects(), InstructionEffects::Operands { output: Some(ValueLane::S64), .. })) => [],
        [value, _] if (matches!(value.effects(), InstructionEffects::Operands { output: Some(ValueLane::S64), .. })
            && let Some(set) = value.without_result()) => [set],
    }
    drop128(tail, data) {
        [value, _] if (matches!(value.value_effect(), InstructionValueEffect::Read(_))
            && matches!(value.effects(), InstructionEffects::Operands { output: Some(ValueLane::S128), .. })) => [],
        [value, _] if (matches!(value.effects(), InstructionEffects::Operands { output: Some(ValueLane::S128), .. })
            && let Some(set) = value.without_result()) => [set],
    }
    load(tail, data, instruction: impl FnOnce(MemoryLocalArg) -> Instruction,
        add_instruction: impl FnOnce(MemoryLocalArg) -> Instruction, memory: Operand128<MemoryOperand>, lane: ValueLane) {
        [LocalGet32(base), I32AddLocalShl(index, shift), I32LoadMem0(offset)]
            if (let (Ok(base), Ok(index), Ok(offset)) =
                (u8::try_from(base), u8::try_from(index), u16::try_from(offset))) =>
            [I32LoadLocalScaledMem0(offset, base, index, shift)],
        [I32AddLocalLocal(left, right), I32Load8UMem0(offset)]
            if (let (Ok(left), Ok(right), Ok(offset)) =
                (u8::try_from(left), u8::try_from(right), u16::try_from(offset))) =>
            [I32Load8ULocalAddMem0(offset, left, right)],
        [address @ (I32AddLocalLocal(left, right) | I64AddLocalLocal(left, right)), _]
            if (matches!(address.effects(), InstructionEffects::Operands { output: Some(output), .. } if output == lane)
                && let Some(arg) = memory_locals_from_operand(data, memory, lane == ValueLane::S64, left, right)?) =>
            [add_instruction(arg)],
        [LocalGet32(local), I32LoadMem0(offset)]
            if (let Ok(offset) = u16::try_from(offset)) =>
            [I32LoadLocalMem0(MemoryLocalCompactArg { local, offset })],
        [LocalGet32(local) | LocalGet64(local), _]
            if (let Some(arg) = memory_locals_from_operand(data, memory, lane == ValueLane::S64, local, 0)?) =>
            [instruction(arg)],
    }
    store128(tail, data, memory: MemoryArg) {
        [LocalGet32(addr) | LocalGet64(addr), LocalGet128(value), _]
            if (let Some(arg) = memory_locals(data, memory, addr, value)?) => [V128StoreLocalLocal(arg)],
        [LocalGet32(address) | LocalGet64(address), value, _]
            if (let Some((set, arg)) = stored_local_result(data, value, address, memory, ValueLane::S128)?) =>
            [set, V128StoreLocalLocal(arg)],
    }
    conditional_rules(tail, data, on_zero: bool, target: u32) {
        [I32AddLocalConstSet(arg), LocalGet32(local), _] if (arg.local == local) =>
            [update_jump(data, target, arg.value, u32::from(local), BinOp::IAdd, on_zero, false)?],
        [I64AddLocalConstSet(arg), LocalGet64(local), I64Eqz, _] if (arg.op == local) =>
            [I64AddLocalConstSetJump(data.push_target128(Operand128::<LocalUpdateOperand64>::new(
                target, data.operand64(arg.index).value(), local, !on_zero))?)],
        [BinOpLocalConstTee64(packed), I64Eqz, _]
            if (matches!(packed.op, BinOp::IAdd | BinOp::ISub)
                && let arg = data.operand128(packed.index) && arg.a() == arg.b()) => [{
                let value = arg.c() as i64;
                let delta = if packed.op == BinOp::ISub { value.wrapping_neg() } else { value };
                I64AddLocalConstSetJump(data.push_target128(Operand128::<LocalUpdateOperand64>::new(
                    target, delta, arg.b(), !on_zero))?)
            }],
        [BinOpLocal32(BinOp::IShrU, local), I32AndConst(1), _] => [{
            let arg = TargetLocalArg { target_ip: target, local };
            if on_zero { JumpIfBitClear32(arg) } else { JumpIfBitSet32(arg) }
        }],
        [BinOpLocal64(BinOp::IShrU, local), BinOpConst64(mask), I64Eqz, _]
            if (mask.op == BinOp::IAnd && data.operand64(mask.index).value() == 1) => [{
                let arg = TargetLocalArg { target_ip: target, local };
                // The Wasm branch tests the boolean from i64.eqz.
                if on_zero { JumpIfBitSet64(arg) } else { JumpIfBitClear64(arg) }
            }],
        [constant, raw_cmp, _]
            if (let Some(jump) = float_const_jump(data, target, constant, raw_cmp, on_zero)?) => [jump],
        [I32AddConst(value), _] =>
            [jump_cmp_acc_const32(data, target, value.wrapping_neg(), if on_zero { CmpOp::Eq } else { CmpOp::Ne })?],
        [I32XorConst(value), _] =>
            [jump_cmp_acc_const32(data, target, value, if on_zero { CmpOp::Eq } else { CmpOp::Ne })?],
        [I64AddConst(index), I64Eqz, _] =>
            [jump_cmp_acc_const64(data, target, data.operand64(index).value().wrapping_neg(),
                if on_zero { CmpOp::Ne } else { CmpOp::Eq })?],
        [BinOpConst64(packed), I64Eqz, _] if (packed.op == BinOp::IXor) =>
            [jump_cmp_acc_const64(data, target, data.operand64(packed.index).value(),
                if on_zero { CmpOp::Ne } else { CmpOp::Eq })?],
        [expr @ (I32AddLocalConst(_) | BinOpLocalConstInline32(_) | BinOpLocalConst32(_)), Const32(right), raw_cmp, _]
            if (let Some(cmp) = branch_cmp(raw_cmp, on_zero)
                && let Some((op, local, value)) = local_const32(data, expr)) =>
            [BinOpLocalConstJumpCmpConst32(PackedOp::new((op, cmp), data.push_target128(
                Operand128::<LocalExprCmpOperand>::new(target, local, value, right))?))],
        [expr @ (I32AddLocalConst(_) | BinOpLocalConstInline32(_) | BinOpLocalConst32(_)), _]
            if (let Some((op, local, value)) = local_const32(data, expr)) =>
            [BinOpLocalConstTestJump32(PackedOp::new(op, data.push_target128(
                Operand128::<LocalUpdateOperand>::new(target, value as i32, local, on_zero))?))],
        [expr, _] if (let Some((op, left, right)) = binop_local_local32(expr)) =>
            [BinOpLocalLocalTestJump32(PackedOp::new((op, on_zero), data.push_target64(
                Operand64::<(u32, u16, u16)>::new(target, left, right))?))],
        [LocalGet32(right), tee @ (BinOpLocalConstTee32(_) | BinOpLocalConstTeeInline32(_)), raw_cmp @ (I32Eq | I32Ne), _]
            if (let (binop, local, dst, value) = local_const_tee32(data, tee) && local == dst && right != dst
                && let Some(value) = binop.inc_delta(value) && let Some(op) = branch_cmp(raw_cmp, on_zero)) =>
            [I32AddLocalConstSetJumpCmpLocal(PackedOp::new(op,
                data.push_target128(Operand128::<LocalUpdateCmpOperand>::new(target, value, dst, right))?))],
        [tee @ (BinOpLocalConstTee32(_) | BinOpLocalConstTeeInline32(_)), _]
            if (let (op, local, dst, value) = local_const_tee32(data, tee) && local == dst) =>
            [update_jump(data, target, value, u32::from(dst), op, on_zero, false)?],
        [I32LoadLocalTeeMem0(offset, address, dst), _]
            if (let (Ok(address), Ok(dst)) = (u8::try_from(address), u8::try_from(dst))) =>
            [I32LoadLocalTeeJumpMem0(PackedOp::new(on_zero,
                data.push_target64(Operand64::<Mem0LoadLocalJumpOperand>::new(target, offset, address, dst))?))],
        [I32LoadLocalTee(arg), _] => [
            if let Some(offset) = compact_mem0_offset(data, data.operand64(arg.memory_arg_idx)) {
                let index = data.push_target64(Operand64::<Mem0LoadLocalJumpOperand>::new(target, offset, arg.local1, arg.local2))?;
                I32LoadLocalTeeJumpMem0(PackedOp::new(on_zero, index))
            } else {
                I32LoadLocalTeeJump(PackedOp::new(on_zero, data.push_target128(Operand128::<MemoryLocalJumpOperand>::new(target, arg))?))
            }],
        [LocalGet32(right), LocalGet32(src), I32AddConst(value), LocalTee32(dst), raw_cmp @ (I32Eq | I32Ne), _]
            if (src == dst && right != dst && let Some(op) = branch_cmp(raw_cmp, on_zero)) =>
            [I32AddLocalConstSetJumpCmpLocal(PackedOp::new(op,
                data.push_target128(Operand128::<LocalUpdateCmpOperand>::new(target, value, dst, right))?))],
        [LocalGet32(src), I32AddConst(value), LocalTee32(dst), _] if (src == dst) =>
            [update_jump(data, target, value, u32::from(dst), BinOp::IAdd, on_zero, false)?],
        [GlobalGet32(src), I32AddConst(value), GlobalTee32(dst), _] if (src == dst) =>
            [update_jump(data, target, value, dst, BinOp::IAdd, on_zero, true)?],
        [I32AddConst(value), LocalTee32(local), LocalGet32(cond), _] if (local == cond) => [I32AddStackConstTeeLocalJump(data.push_target128(Operand128::<LocalUpdateOperand>::new(target, value, local, on_zero))?)],
        [I32XorConst(value), LocalTee32(local), LocalGet32(cond), _] if (local == cond) => [stack_update_jump(data, target, value, local, BinOp::IXor, on_zero)?],
        [I32ShrUConst(value), LocalTee32(local), LocalGet32(cond), _] if (local == cond) => [stack_update_jump(data, target, value, local, BinOp::IShrU, on_zero)?],
        [I32AndConstTee(arg), LocalGet32(cond), _] if (arg.local == cond) => [stack_update_jump(data, target, arg.value, arg.local, BinOp::IAnd, on_zero)?],
        [I32AddConstTee(arg), LocalGet32(cond), _] if (arg.local == cond) =>
            [I32AddStackConstTeeLocalJump(data.push_target128(Operand128::<LocalUpdateOperand>::new(
                target, arg.value, arg.local, on_zero))?)],
        [tee @ (BinOpLocalConstTee32(_) | BinOpLocalConstTeeInline32(_)), LocalGet32(right), raw_cmp, _]
            if (let (op, local, dst, value) = local_const_tee32(data, tee) && local == dst
                && let Some(cmp) = branch_cmp(raw_cmp, on_zero)) =>
            [BinOpLocalConstSetJumpCmpLocal32(PackedOp::new((op, cmp),
                data.push_target128(Operand128::<LocalUpdateCmpOperand>::new(target, value, dst, right))?))],
        [BinOpLocalConstTee64(packed), LocalGet64(right), raw_cmp, _]
            if (let arg = data.operand128(packed.index) && arg.a() == arg.b()
                && let Some(cmp) = branch_cmp(raw_cmp, on_zero)) =>
            [{
                let index = data.push_target128(Operand128::<LocalUpdateCmpOperand64>::new(target, arg.c() as i64, arg.b(), right))?;
                if packed.op == BinOp::IAdd {
                    I64AddLocalConstSetJumpCmpLocal(PackedOp::new(cmp, index))
                } else {
                    BinOpLocalConstSetJumpCmpLocal64(PackedOp::new((packed.op, cmp), index))
                }
            }],
        [BinOpLocalLocalTee32(arg), LocalGet32(right), raw_cmp, _]
            if (let Some(cmp) = branch_cmp(raw_cmp, on_zero)) =>
            [BinOpLocalLocalSetJumpCmpLocal32(PackedOp::new((arg.op, cmp),
                data.push_target128(Operand128::<LocalBinOpCmpOperand>::new(
                    target, u16::from(arg.left), u16::from(arg.right), u16::from(arg.destination), right))?))],
        [BinOpLocalLocalTee64(arg), LocalGet64(right), raw_cmp, _]
            if (let Some(cmp) = branch_cmp(raw_cmp, on_zero)) =>
            [{
                let index = data.push_target128(Operand128::<LocalBinOpCmpOperand>::new(
                    target, u16::from(arg.left), u16::from(arg.right), u16::from(arg.destination), right))?;
                if arg.op == BinOp::IAdd {
                    I64AddLocalLocalSetJumpCmpLocal(PackedOp::new(cmp, index))
                } else {
                    BinOpLocalLocalSetJumpCmpLocal64(PackedOp::new((arg.op, cmp), index))
                }
            }],
        [LocalGet64(local), I64Eqz, _] => [local_jump(target, local, !on_zero, true)],
        [I64Eqz, _] => [if on_zero { JumpIfNonZero64(target) } else { JumpIfZero64(target) }],
        [CmpLocalLocal32(op, left, right), _] => [jump_cmp_local_local(data, target, left, right, if on_zero { op.inverse() } else { op }, false)?],
        [CmpLocalLocal64(op, left, right), _] => [jump_cmp_local_local(data, target, left, right, if on_zero { op.inverse() } else { op }, true)?],
        [I32LtULocalLocal(left, right), _] => [jump_cmp_local_local(data, target, left, right, if on_zero { CmpOp::GeU } else { CmpOp::LtU }, false)?],
        [I64LtULocalLocal(left, right), _] => [jump_cmp_local_local(data, target, left, right, if on_zero { CmpOp::GeU } else { CmpOp::LtU }, true)?],
        [LocalGet32(local), _] => [local_jump(target, local, on_zero, false)],
        [LocalGet64(local), _] => [local_jump(target, local, on_zero, true)],
        [LocalGet32(local), Const32(value), raw_cmp, _] if (let Some(op) = branch_cmp(raw_cmp, on_zero)) => [jump_cmp_local_const32(data, target, local, value, op)?],
        [LocalGet64(local), constant, raw_cmp, _] if (let Some(op) = branch_cmp(raw_cmp, on_zero)
            && let Some(value) = const64(data, constant)) =>
            [jump_cmp_local_const64(data, target, local, value, op)?],
        [LocalGet32(left), LocalGet32(right), raw_cmp, _] if (let Some(op) = branch_cmp(raw_cmp, on_zero)) => [jump_cmp_local_local(data, target, left, right, op, false)?],
        [LocalGet64(left), LocalGet64(right), raw_cmp, _] if (let Some(op) = branch_cmp(raw_cmp, on_zero)) => [jump_cmp_local_local(data, target, left, right, op, true)?],
        [LocalGet32(local), raw_cmp, _] if (let Some(op) = branch_cmp(raw_cmp, on_zero)) => [jump_cmp_acc_local(data, target, local, op, false)?],
        [LocalGet64(local), raw_cmp, _] if (let Some(op) = branch_cmp(raw_cmp, on_zero)) => [jump_cmp_acc_local(data, target, local, op, true)?],
        [Const32(value), raw_cmp, _] if (let Some(op) = branch_cmp(raw_cmp, on_zero)) => [jump_cmp_acc_const32(data, target, value, op)?],
        [constant, raw_cmp, _] if (let Some(op) = branch_cmp(raw_cmp, on_zero) && let Some(value) = const64(data, constant)) => [jump_cmp_acc_const64(data, target, value, op)?],
        // Keep only the right result in the accumulator. The right producer must not overwrite the saved left value.
        [left, right, raw_cmp, _]
            if (let Some(op) = branch_cmp(raw_cmp, on_zero)
                && let InstructionEffects::Operands { inputs, .. } = raw_cmp.effects()
                && let lane = if inputs.contains(ValueLane::S64) { ValueLane::S64 } else { ValueLane::S32 }
                && let Some((set_left, left)) = local_result(data, left, lane)
                && let Some((_, saved_right)) = local_result(data, right, lane)
                && left != saved_right) =>
            [set_left, right, jump_cmp_acc_local(data, target, left, swap_cmp(op), lane == ValueLane::S64)?],
    }
}
