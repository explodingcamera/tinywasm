use alloc::vec::Vec;

use interpreter::stack::{CallFrame, CallStack, StackBase, ValueStack};
use tinywasm_types::*;

use super::num;
use super::values::*;
use crate::engine::{Config, FuelPolicy};
use crate::interpreter::Value128;
#[cfg(feature = "std")]
use crate::store::SHARED_MEM_BIT;
use crate::store::{Code, MemoryStorage, State, WasmFunctionInstance};
use crate::*;

mod budget;
mod instructions;

pub(crate) use budget::Budget;

#[cfg(not(tw_tail_calls))]
mod dispatch;
#[cfg(tw_tail_calls)]
mod dispatch_become;

const FUEL_COST_CALL_TOTAL: u32 = 5;

type ExecResult<T> = core::result::Result<T, Trap>;

#[derive(Clone, Copy)]
enum ExecFlow {
    // Sequential or strictly forward execution without a suspension boundary.
    Continue(usize),
    Branch(usize),
    // Calls, returns, and exception unwinding may replace the instruction stream.
    Jump(usize),
    Checkpoint(usize),
    Stop,
}

/// Owned outcome data read by the driver after the executor restores the store.
#[derive(Clone, Copy)]
pub(crate) enum ExecOutcome {
    /// The root frame returned successfully.
    Complete,
    /// The saved frame points to its next unexecuted instruction.
    Suspended(CallFrame),
    /// Invoke this callback after stack ownership is restored.
    Host(HostCall),
    /// The driver must root this reference before any operation that could collect.
    Exception(ValueRef),
}

/// A resolved host call, with no borrowed registry entries or callback allocation.
#[derive(Clone, Copy)]
pub(crate) struct HostCall {
    /// Resolved host function address.
    pub(crate) func: FuncAddr,
    /// Calling module, used to construct the callback's context.
    pub(crate) module: ModuleInstanceId,
    /// Caller frame to resume or return from after the callback.
    pub(crate) caller: CallFrame,
    /// Return from the caller after the callback instead of continuing at its next instruction.
    pub(crate) tail: bool,
    /// Scalar argument tops, decoded into rooted host values before any callback.
    pub(crate) arguments: ScalarValues,
}

/// Active Wasm execution, borrowing code and mutable state while owning its value stack.
pub(crate) struct Executor<'store> {
    cf: CallFrame,
    func: &'store WasmFunction,
    module: &'store ModuleInstance,
    code: &'store Code,
    state: &'store mut State,
    config: &'store Config,
    execution_fuel: &'store mut u32,
    call_stack: &'store mut CallStack,
    value_stack: ValueStack,
    stack_slot: &'store mut ValueStack,
    call_stack_base: u32,
    mem0: MemAddr,
    budget: Budget,
    segment_start: usize,
    outcome: ExecOutcome,
}

impl<'store> Executor<'store> {
    /// Borrows disjoint store fields and takes its stack, leaving an allocation-free placeholder.
    pub(crate) fn new(store: &'store mut Store, cf: CallFrame, call_stack_base: u32, budget: Budget) -> Self {
        let wasm_func = store.code.funcs.wasm(cf.func_addr);
        let module = &store.code.instances[wasm_func.owner as usize];
        let mem0 = module.mem0_addr();
        Self {
            module,
            cf,
            func: &wasm_func.func,
            code: &store.code,
            state: &mut store.state,
            config: store.engine.config(),
            execution_fuel: &mut store.execution_fuel,
            call_stack: &mut store.call_stack,
            value_stack: core::mem::take(&mut store.value_stack),
            stack_slot: &mut store.value_stack,
            call_stack_base,
            mem0,
            budget,
            segment_start: cf.instr_ptr,
            outcome: ExecOutcome::Complete,
        }
    }

    /// Resolves a module-local memory index to its store address, caching the common memory-0 case.
    #[inline(always)]
    fn mem_addr(&self, idx: MemAddr) -> MemAddr {
        if idx == 0 { self.mem0 } else { self.module.resolve_mem_addr(idx) }
    }

    #[inline(always)]
    fn local_memory_base(&self, address64: bool, local: impl Into<u16>) -> ExecResult<usize> {
        let local = local.into();
        if address64 {
            let base = u64::local_get(&self.value_stack, &self.cf, local);
            cold_err!(usize::try_from(base).map_err(|_| Trap::MemoryOutOfBounds))
        } else {
            Ok(u32::local_get(&self.value_stack, &self.cf, local) as usize)
        }
    }

    #[inline(always)]
    fn operand64<T>(&self, index: Operand64Idx<T>) -> Operand64<T> {
        self.func.data.operands64.get(index.index()).copied().unwrap_invariant().cast()
    }

    #[inline(always)]
    fn operand128<T>(&self, index: Operand128Idx<T>) -> Operand128<T> {
        self.func.data.operands128.get(index.index()).copied().unwrap_invariant().cast()
    }

    /// Returns the borrowed instruction stream independently of the executor's mutable fields.
    #[inline(always)]
    fn instructions(&self) -> &'store [Instruction] {
        &self.func.instructions
    }

    #[inline(always)]
    fn exec_test_local_bit32(&self, value: u32, local: u16) -> bool {
        let bit = Value32::local_get(&self.value_stack, &self.cf, local);
        value.wrapping_shr(bit) & 1 != 0
    }

    #[inline(always)]
    fn exec_test_local_bit64(&self, value: u64, local: u16) -> bool {
        let bit = Value64::local_get(&self.value_stack, &self.cf, local);
        value.wrapping_shr(bit as u32) & 1 != 0
    }

    #[inline(always)]
    fn charge_call_fuel(&mut self, total_fuel_cost: u32) {
        if matches!(self.budget, Budget::Fuel) {
            let extra = match self.config.fuel_policy {
                FuelPolicy::PerInstruction => 0,
                FuelPolicy::Weighted => total_fuel_cost.saturating_sub(1),
            };

            *self.execution_fuel = self.execution_fuel.saturating_sub(extra);
        }
    }

    #[inline(always)]
    fn exec_jump_if_ref<const ON_NULL: bool>(&mut self) -> bool {
        let is_null = ValueRef::stack_peek(&self.value_stack).is_null();
        if is_null {
            ValueRef::stack_pop(&mut self.value_stack);
        }
        is_null == ON_NULL
    }

    #[inline(always)]
    fn exec_br_on_cast<const ON_MATCH: bool>(&self, index: Operand64Idx<(u32, u32)>) -> Option<usize> {
        let operand = index.resolve(&self.func.data);
        let ty = RefType::from_bits(operand.b()).expect("invalid ref type");
        (self.exec_ref_matches(ty) == ON_MATCH).then_some(operand.target() as usize)
    }

    #[inline(always)]
    fn exec_jump_if_local<T: InternalValue + Default + PartialEq, const ON_ZERO: bool>(
        &self,
        local: LocalAddr,
    ) -> bool {
        (T::local_get(&self.value_stack, &self.cf, local) == T::default()) == ON_ZERO
    }

    #[inline(always)]
    fn exec_jump_cmp_acc_const32(&self, packed: PackedOp64<CmpOp, (u32, i32)>, lhs: i32) -> Option<usize> {
        let operand = self.operand64(packed.index);
        packed.op.cmp(lhs, operand.b()).then_some(operand.target() as usize)
    }

    #[inline(always)]
    fn exec_jump_cmp_acc_const64(&self, packed: PackedOp128<CmpOp, (u32, i64)>, lhs: i64) -> Option<usize> {
        let operand = self.operand128(packed.index);
        packed.op.cmp(lhs, operand.b()).then_some(operand.target() as usize)
    }

    #[inline(always)]
    fn exec_jump_fcmp_acc_const32(
        &self,
        packed: PackedOp64<(FloatCmpOp, bool), (u32, i32)>,
        lhs: f32,
    ) -> Option<usize> {
        let operand = self.operand64(packed.index);
        (packed.op.0.cmp(lhs, f32::from_bits(operand.b() as u32)) != packed.op.1).then_some(operand.target() as usize)
    }

    #[inline(always)]
    fn exec_jump_fcmp_acc_const64(
        &self,
        packed: PackedOp128<(FloatCmpOp, bool), (u32, i64)>,
        lhs: f64,
    ) -> Option<usize> {
        let operand = self.operand128(packed.index);
        (packed.op.0.cmp(lhs, f64::from_bits(operand.b() as u64)) != packed.op.1).then_some(operand.target() as usize)
    }

    #[inline(always)]
    fn exec_jump_cmp_acc_local<T: InternalValue>(&self, packed: PackedOp64<CmpOp, (u32, u16)>, lhs: T) -> Option<usize>
    where
        CmpOp: CmpOpExt<T>,
    {
        let operand = self.operand64(packed.index);
        let rhs = T::local_get(&self.value_stack, &self.cf, operand.b());
        packed.op.cmp(lhs, rhs).then_some(operand.target() as usize)
    }

    #[inline(always)]
    fn exec_binop_local_const_set_jump(
        &mut self,
        index: Operand128Idx<LocalUpdateOperand>,
        op: BinOp,
    ) -> Option<usize> {
        let operand = self.operand128(index);
        let value = u32::local_update(&mut self.value_stack, &self.cf, operand.local(), |value| {
            op.exec(value, operand.value() as u32)
        });
        ((value == 0) == operand.on_zero()).then_some(operand.target() as usize)
    }

    #[inline(always)]
    fn exec_i64_add_local_const_set_jump(&mut self, index: Operand128Idx<LocalUpdateOperand64>) -> Option<usize> {
        let operand = self.operand128(index);
        let value = i64::local_update(&mut self.value_stack, &self.cf, operand.local(), |value| {
            value.wrapping_add(operand.value())
        });
        ((value == 0) == operand.on_zero()).then_some(operand.target() as usize)
    }

    #[inline(always)]
    fn exec_binop_local_const_set_jump_cmp_local(
        &mut self,
        packed: PackedOp128<(BinOp, CmpOp), LocalUpdateCmpOperand>,
    ) -> Option<usize> {
        let operand = self.operand128(packed.index);
        let lhs = i32::local_update(&mut self.value_stack, &self.cf, operand.local(), |value| {
            packed.op.0.exec(value as u32, operand.value() as u32) as i32
        });
        let rhs = i32::local_get(&self.value_stack, &self.cf, operand.right());
        packed.op.1.cmp(lhs, rhs).then_some(operand.target() as usize)
    }

    #[inline(always)]
    fn exec_binop_stack_const_tee_local_jump(
        &mut self,
        index: Operand128Idx<LocalUpdateOperand>,
        op: BinOp,
    ) -> Option<usize> {
        let operand = self.operand128(index);
        let value = u32::stack_update(&mut self.value_stack, |lhs| op.exec(lhs, operand.value() as u32));
        u32::local_set(&mut self.value_stack, &self.cf, operand.local(), value);
        ((value == 0) == operand.on_zero()).then_some(operand.target() as usize)
    }

    #[inline(always)]
    fn exec_binop_local_const_set_jump_cmp_local64(
        &mut self,
        index: Operand128Idx<LocalUpdateCmpOperand64>,
        (binop, cmp): (BinOp, CmpOp),
    ) -> Option<usize> {
        let operand = self.operand128(index);
        let lhs = i64::local_update(&mut self.value_stack, &self.cf, operand.local(), |value| {
            binop.exec(value as u64, operand.value() as u64) as i64
        });
        let rhs = i64::local_get(&self.value_stack, &self.cf, operand.right());
        cmp.cmp(lhs, rhs).then_some(operand.target() as usize)
    }

    #[inline(always)]
    fn exec_binop_local_local_set_jump_cmp_local32(
        &mut self,
        packed: PackedOp128<(BinOp, CmpOp), LocalBinOpCmpOperand>,
    ) -> Option<usize> {
        let operand = self.operand128(packed.index);
        let left = u32::local_get(&self.value_stack, &self.cf, operand.left());
        let right = u32::local_get(&self.value_stack, &self.cf, operand.right());
        let value = packed.op.0.exec(left, right) as i32;
        i32::local_set(&mut self.value_stack, &self.cf, operand.destination(), value);
        let compared = i32::local_get(&self.value_stack, &self.cf, operand.compared());
        packed.op.1.cmp(value, compared).then_some(operand.target() as usize)
    }

    #[inline(always)]
    fn exec_binop_local_local_set_jump_cmp_local64(
        &mut self,
        index: Operand128Idx<LocalBinOpCmpOperand>,
        (binop, cmp): (BinOp, CmpOp),
    ) -> Option<usize> {
        let operand = self.operand128(index);
        let left = u64::local_get(&self.value_stack, &self.cf, operand.left());
        let right = u64::local_get(&self.value_stack, &self.cf, operand.right());
        let value = binop.exec(left, right) as i64;
        i64::local_set(&mut self.value_stack, &self.cf, operand.destination(), value);
        let compared = i64::local_get(&self.value_stack, &self.cf, operand.compared());
        cmp.cmp(value, compared).then_some(operand.target() as usize)
    }

    #[inline(always)]
    fn exec_binop_global_const_set_jump(
        &mut self,
        index: Operand128Idx<GlobalUpdateOperand>,
        op: BinOp,
    ) -> Option<usize> {
        let operand = self.operand128(index);
        let global = self.module.resolve_global_addr(operand.global());
        let value = op.exec(u32::global_get(&self.state.globals, global), operand.value() as u32);
        u32::global_set(&mut self.state.globals, global, value);
        ((value == 0) == operand.on_zero()).then_some(operand.target() as usize)
    }

    #[inline(always)]
    fn exec_i32_add_stack_const_tee_local_loop(
        &mut self,
        index: Operand128Idx<LocalUpdateOperand>,
        instr_ptr: usize,
    ) -> ExecFlow {
        let operand = self.operand128(index);
        let value = u32::stack_peek(&self.value_stack);
        let (value, flow) = self.exec_add_self_loop(value, operand.value() as u32, operand.on_zero(), instr_ptr);
        u32::stack_update(&mut self.value_stack, |_| value);
        u32::local_set(&mut self.value_stack, &self.cf, operand.local(), value);
        flow
    }

    #[inline(always)]
    fn exec_i32_add_local_const_set_loop(
        &mut self,
        index: Operand128Idx<LocalUpdateOperand>,
        instr_ptr: usize,
    ) -> ExecFlow {
        let operand = self.operand128(index);
        let value = u32::local_get(&self.value_stack, &self.cf, operand.local());
        let (value, flow) = self.exec_add_self_loop(value, operand.value() as u32, operand.on_zero(), instr_ptr);
        u32::local_set(&mut self.value_stack, &self.cf, operand.local(), value);
        flow
    }

    #[inline(always)]
    fn exec_i64_add_local_const_set_loop(
        &mut self,
        index: Operand128Idx<LocalUpdateOperand64>,
        instr_ptr: usize,
    ) -> ExecFlow {
        let operand = self.operand128(index);
        let value = u64::local_get(&self.value_stack, &self.cf, operand.local());
        let (value, flow) = self.exec_add_self_loop(value, operand.value() as u64, operand.on_zero(), instr_ptr);
        u64::local_set(&mut self.value_stack, &self.cf, operand.local(), value);
        flow
    }

    #[inline(always)]
    fn exec_i32_add_global_const_set_loop(
        &mut self,
        index: Operand128Idx<GlobalUpdateOperand>,
        instr_ptr: usize,
    ) -> ExecFlow {
        let operand = self.operand128(index);
        let global = self.module.resolve_global_addr(operand.global());
        let value = u32::global_get(&self.state.globals, global);
        let (value, flow) = self.exec_add_self_loop(value, operand.value() as u32, operand.on_zero(), instr_ptr);
        u32::global_set(&mut self.state.globals, global, value);
        flow
    }

    #[inline(always)]
    fn exec_add_self_loop<T: Copy + Default + PartialEq>(
        &mut self,
        mut value: T,
        delta: T,
        on_zero: bool,
        instr_ptr: usize,
    ) -> (T, ExecFlow)
    where
        BinOp: BinOpExt<T>,
    {
        // No other instruction observes this self-loop's writes before exit or suspension.
        let flow = loop {
            value = BinOp::IAdd.exec(value, delta);
            if (value == T::default()) != on_zero {
                break ExecFlow::Continue(instr_ptr + 1);
            }
            if self.transition(ExecFlow::Branch(instr_ptr), instr_ptr).is_none() {
                break ExecFlow::Stop;
            }
        };
        (value, flow)
    }

    #[inline(always)]
    fn exec_i32_add_local_const_set_jump_cmp_local(
        &mut self,
        packed: PackedOp128<CmpOp, LocalUpdateCmpOperand>,
    ) -> Option<usize> {
        let operand = self.operand128(packed.index);
        let lhs = i32::local_update(&mut self.value_stack, &self.cf, operand.local(), |value| {
            value.wrapping_add(operand.value())
        });
        let rhs = i32::local_get(&self.value_stack, &self.cf, operand.right());
        let take = if matches!(packed.op, CmpOp::Eq | CmpOp::Ne) {
            (lhs == rhs) == (packed.op == CmpOp::Eq)
        } else {
            cold!(packed.op.cmp(lhs, rhs))
        };
        take.then_some(operand.target() as usize)
    }

    #[inline(always)]
    fn exec_jump_cmp_local_const32(&self, packed: PackedOp128<CmpOp, (u32, i32, u16)>) -> Option<usize> {
        let operand = self.operand128(packed.index);
        let lhs = i32::local_get(&self.value_stack, &self.cf, operand.c());
        packed.op.cmp(lhs, operand.b()).then_some(operand.target() as usize)
    }

    #[inline(always)]
    fn exec_jump_cmp_local_const64(&self, packed: PackedOp128<CmpOp, (u32, i64, u16)>) -> Option<usize> {
        let operand = self.operand128(packed.index);
        let lhs = i64::local_get(&self.value_stack, &self.cf, operand.c());
        packed.op.cmp(lhs, operand.b()).then_some(operand.target() as usize)
    }

    #[inline(always)]
    fn exec_jump_cmp_local_local<T: InternalValue>(&self, packed: PackedOp64<CmpOp, (u32, u16, u16)>) -> Option<usize>
    where
        CmpOp: CmpOpExt<T>,
    {
        let operand = self.operand64(packed.index);
        self.exec_cmp_local_local::<T>(operand.b(), operand.c(), packed.op).then_some(operand.target() as usize)
    }

    // Wrapping u128 arithmetic lets LLVM emit i64.add128 and i64.sub128 with Wasm +wide-arithmetic.
    fn exec_i64_add128(&mut self, b_hi: i64) -> i64 {
        let b_lo = i64::stack_pop(&mut self.value_stack);
        let a_hi = i64::stack_pop(&mut self.value_stack);
        let a_lo = i64::stack_pop(&mut self.value_stack);
        let a = (u128::from(a_hi as u64) << 64) | u128::from(a_lo as u64);
        let b = (u128::from(b_hi as u64) << 64) | u128::from(b_lo as u64);
        let sum = a.wrapping_add(b);
        i64::stack_push(&mut self.value_stack, sum as i64);
        (sum >> 64) as i64
    }

    fn exec_i64_sub128(&mut self, b_hi: i64) -> i64 {
        let b_lo = i64::stack_pop(&mut self.value_stack);
        let a_hi = i64::stack_pop(&mut self.value_stack);
        let a_lo = i64::stack_pop(&mut self.value_stack);
        let a = (u128::from(a_hi as u64) << 64) | u128::from(a_lo as u64);
        let b = (u128::from(b_hi as u64) << 64) | u128::from(b_lo as u64);
        let difference = a.wrapping_sub(b);
        i64::stack_push(&mut self.value_stack, difference as i64);
        (difference >> 64) as i64
    }

    fn exec_i64_mul_wide_s(&mut self, rhs: i64) -> i64 {
        let lhs = i64::stack_pop(&mut self.value_stack);
        let product = (lhs as i128).wrapping_mul(rhs as i128);
        i64::stack_push(&mut self.value_stack, product as i64);
        (product >> 64) as i64
    }

    fn exec_i64_mul_wide_u(&mut self, rhs: i64) -> i64 {
        let lhs = i64::stack_pop(&mut self.value_stack);
        let product = (lhs as u64 as u128).wrapping_mul(rhs as u64 as u128);
        i64::stack_push(&mut self.value_stack, product as u64 as i64);
        (product >> 64) as u64 as i64
    }

    fn exec_simd_shuffle(&mut self, rhs: Value128, lanes: Value128) -> Value128 {
        let lhs = Value128::stack_pop(&mut self.value_stack);
        Value128::i8x16_shuffle(lhs, rhs, lanes)
    }

    #[inline(always)]
    fn exec_global_get<T: InternalValue>(&mut self, global: GlobalAddr) {
        let addr = self.module.resolve_global_addr(global);
        let value = T::global_get(&self.state.globals, addr);
        T::stack_push(&mut self.value_stack, value);
    }

    #[inline(always)]
    fn exec_global_set<T: InternalValue>(&mut self, global: GlobalAddr) {
        let addr = self.module.resolve_global_addr(global);
        let value = T::stack_pop(&mut self.value_stack);
        T::global_set(&mut self.state.globals, addr, value);
    }

    #[inline(always)]
    fn exec_global_tee<T: InternalValue>(&mut self, global: GlobalAddr) {
        let addr = self.module.resolve_global_addr(global);
        let value = T::stack_peek(&self.value_stack);
        T::global_set(&mut self.state.globals, addr, value);
    }

    #[inline(always)]
    fn exec_cmp_local_local<T>(&self, lhs: LocalAddr, rhs: LocalAddr, op: CmpOp) -> bool
    where
        T: InternalValue,
        CmpOp: CmpOpExt<T>,
    {
        let lhs = T::local_get(&self.value_stack, &self.cf, lhs);
        let rhs = T::local_get(&self.value_stack, &self.cf, rhs);
        if matches!(op, CmpOp::Eq | CmpOp::Ne) {
            CmpOp::Eq.cmp(lhs, rhs) == (op == CmpOp::Eq)
        } else if matches!(op, CmpOp::LtU | CmpOp::GeU) {
            CmpOp::LtU.cmp(lhs, rhs) == (op == CmpOp::LtU)
        } else {
            cold!(op.cmp(lhs, rhs))
        }
    }

    #[inline(always)]
    fn exec_mul_add_local<T: InternalValue>(
        &mut self,
        local: LocalAddr,
        right: T,
        multiply: impl FnOnce(T, T) -> T,
        add: impl FnOnce(T, T) -> T,
    ) {
        let left = T::stack_pop(&mut self.value_stack);
        let product = multiply(left, right);
        T::local_update(&mut self.value_stack, &self.cf, local, |value| add(product, value));
    }

    fn exec_branch_table(&self, index: Operand128Idx<BranchTableOperand>, selector: u32) -> usize {
        let v = self.operand128(index);
        let target_ip = if selector < v.size() {
            self.func.data.branch_table_targets.get((v.start() + selector) as usize).copied().unwrap_or(v.target())
        } else {
            v.target()
        };

        target_ip as usize
    }

    fn create_exception(&mut self, tag_index: TagAddr) -> Result<ValueRef, Trap> {
        let tag_addr = self.module.resolve_tag_addr(tag_index);
        let type_addr = self.state.get_tag(tag_addr).type_addr;
        let params = self.state.get_canonical_func_type(type_addr).params();
        let mut payload = self.state.gc.reserve_values(params.len(), true)?;
        for &ty in params.iter().rev() {
            payload.push(pop_value(&mut self.value_stack, StorageType::Value(ty)));
        }
        payload.reverse();
        let roots = self.value_stack.stack_32.as_slice().iter().copied().map(ValueRef::from_raw);
        self.state.alloc_exception(tag_addr, payload, roots)
    }

    fn exec_throw(&mut self, tag_index: TagAddr, instr_ptr: usize) -> ExecResult<ExecFlow> {
        let exception = self.create_exception(tag_index)?;
        self.throw_exception(exception, instr_ptr)
    }

    fn exec_throw_ref(&mut self, instr_ptr: usize) -> ExecResult<ExecFlow> {
        let exception = ValueRef::stack_pop(&mut self.value_stack);
        if exception.is_null() {
            return Err(Trap::NullReference);
        }
        self.throw_exception(exception, instr_ptr)
    }

    fn throw_exception(&mut self, exception: ValueRef, protected_ip: usize) -> ExecResult<ExecFlow> {
        match self.dispatch_exception(exception, protected_ip)? {
            Some(flow) => Ok(flow),
            None => {
                self.outcome = ExecOutcome::Exception(exception);
                Ok(ExecFlow::Stop)
            }
        }
    }

    fn matching_catch(&self, protected_ip: usize, tag_addr: TagAddr) -> Option<ExceptionCatch> {
        let handlers = &self.func.data.exception_handlers;
        let end = handlers.partition_point(|handler| handler.start_ip as usize <= protected_ip);
        handlers[..end]
            .iter()
            .rev()
            .filter(|handler| protected_ip < handler.end_ip as usize)
            .flat_map(|handler| handler.catches.iter().copied())
            .find(|catch| match catch {
                ExceptionCatch::Tag { tag, .. } => self.module.resolve_tag_addr(*tag) == tag_addr,
                ExceptionCatch::All { .. } => true,
            })
    }

    #[inline(always)]
    fn switch_to_frame(&mut self, frame: CallFrame) {
        let same_func = self.cf.func_addr == frame.func_addr;
        self.cf = frame;
        if same_func {
            return;
        }

        self.switch_to_function(self.code.funcs.wasm(self.cf.func_addr));
    }

    #[inline(always)]
    fn switch_to_function(&mut self, function: &'store WasmFunctionInstance) {
        self.func = &function.func;
        if function.owner != self.module.id() {
            self.module = &self.code.instances[function.owner as usize];
            self.mem0 = self.module.mem0_addr();
        }
    }

    #[inline(always)]
    fn stack_base(&self) -> StackBase {
        self.cf.locals_base.with_locals(self.func.locals)
    }

    fn dispatch_exception(&mut self, exception: ValueRef, mut protected_ip: usize) -> Result<Option<ExecFlow>, Trap> {
        let object = self.state.gc.get(exception).ok_or(Trap::InvalidReference)?;
        let tag_addr = object.exception_tag()?;
        loop {
            if let Some(catch) = self.matching_catch(protected_ip, tag_addr) {
                let (landing_pad, base, with_ref, include_payload) = match catch {
                    ExceptionCatch::Tag { landing_pad, base, with_ref, .. } => (landing_pad, base, with_ref, true),
                    ExceptionCatch::All { landing_pad, base, with_ref } => (landing_pad, base, with_ref, false),
                };
                let stack_base = self.stack_base();
                let target = StackBase {
                    s32: stack_base.s32 + base.c32 as u32,
                    s64: stack_base.s64 + base.c64 as u32,
                    s128: stack_base.s128 + base.c128 as u32,
                };
                self.value_stack.truncate_to_base(target);
                if include_payload {
                    let object = self.state.gc.get(exception).ok_or(Trap::InvalidReference)?;
                    for value in object.values.iter().copied() {
                        self.value_stack.push_reserved(value);
                    }
                }
                if with_ref {
                    ValueRef::stack_push(&mut self.value_stack, exception);
                }
                return Ok(Some(ExecFlow::Jump(landing_pad as usize)));
            }

            self.value_stack.truncate_to_base(self.cf.locals_base);
            let Some(caller) = self.call_stack.pop_frame(self.call_stack_base) else {
                return Ok(None);
            };
            self.switch_to_frame(caller);
            protected_ip = self.cf.instr_ptr.checked_sub(1).expect("invalid caller IP");
        }
    }

    #[inline(always)]
    fn exec_call_resolved<const TAIL: bool>(
        &mut self,
        func_addr: FuncAddr,
        return_instr_ptr: usize,
        arguments: ScalarValues,
    ) -> ExecResult<ExecFlow> {
        if let Some(function) = self.code.funcs.get_wasm(func_addr) {
            return self.exec_call_wasm::<TAIL, false>(func_addr, function, return_instr_ptr, arguments);
        }
        self.exec_call_host::<TAIL>(func_addr, return_instr_ptr, arguments)
    }

    #[inline]
    fn exec_call_host<const TAIL: bool>(
        &mut self,
        func_addr: FuncAddr,
        return_instr_ptr: usize,
        arguments: ScalarValues,
    ) -> ExecResult<ExecFlow> {
        let mut caller = self.cf;
        caller.instr_ptr = return_instr_ptr;
        self.outcome =
            ExecOutcome::Host(HostCall { func: func_addr, module: self.module.id(), caller, tail: TAIL, arguments });
        Ok(ExecFlow::Stop)
    }

    fn exec_call_direct<const TAIL: bool>(
        &mut self,
        index: FuncAddr,
        return_instr_ptr: usize,
        arguments: ScalarValues,
    ) -> ExecResult<ExecFlow> {
        self.charge_call_fuel(FUEL_COST_CALL_TOTAL);
        let addr = self.module.resolve_func_addr(index);
        self.exec_call_resolved::<TAIL>(addr, return_instr_ptr, arguments)
    }

    fn exec_call_local<const TAIL: bool>(
        &mut self,
        ordinal: FuncAddr,
        return_instr_ptr: usize,
        arguments: ScalarValues,
    ) -> ExecResult<ExecFlow> {
        self.charge_call_fuel(FUEL_COST_CALL_TOTAL);
        let addr = self.module.resolve_local_func_addr(ordinal);
        self.exec_call_wasm::<TAIL, true>(addr, self.code.funcs.wasm(addr), return_instr_ptr, arguments)
    }

    fn exec_call_self(&mut self, return_instr_ptr: usize, arguments: ScalarValues) -> ExecResult<()> {
        self.charge_call_fuel(FUEL_COST_CALL_TOTAL);
        self.call_stack.reserve_frame()?;
        self.materialize_arguments(self.func.params, arguments);
        let locals_base = self.value_stack.enter_locals(&self.func.params, &self.func.locals, &self.func.max_stack)?;
        let new = CallFrame::new(self.cf.func_addr, locals_base);
        self.call_stack.push(self.cf, return_instr_ptr);
        self.cf = new;
        Ok(())
    }

    fn exec_call_with_local32<const SELF: bool>(
        &mut self,
        local: u16,
        ordinal: FuncAddr,
        return_instr_ptr: usize,
    ) -> ExecResult<ExecFlow> {
        self.charge_call_fuel(FUEL_COST_CALL_TOTAL);
        self.call_stack.reserve_frame()?;
        let (address, function) = if SELF {
            (self.cf.func_addr, self.func)
        } else {
            let address = self.module.resolve_local_func_addr(ordinal);
            (address, self.code.funcs.wasm(address).func.as_ref())
        };
        let argument = Value32::local_get(&self.value_stack, &self.cf, local);
        let base = self.value_stack.enter_locals_with_arg32(&function.locals, &function.max_stack, argument)?;
        self.call_stack.push(self.cf, return_instr_ptr);
        self.cf = CallFrame::new(address, base);
        self.func = function;
        Ok(ExecFlow::Jump(0))
    }

    fn exec_return_call_self(&mut self, arguments: ScalarValues) {
        self.charge_call_fuel(FUEL_COST_CALL_TOTAL);
        self.value_stack.restart_locals(self.cf.locals_base, self.func.params, self.func.locals, arguments);
        self.cf.instr_ptr = 0;
    }

    fn exec_return_call_self_with_local_pair32(&mut self, first: u16, second: u16) {
        self.charge_call_fuel(FUEL_COST_CALL_TOTAL);
        self.value_stack.restart_locals_from_pair32(self.cf.locals_base, self.func.locals, first, second);
        self.cf.instr_ptr = 0;
    }

    #[inline(always)]
    fn exec_call_indirect<const TAIL: bool>(
        &mut self,
        type_index: TypeAddr,
        table_index: TableAddr,
        flags: IndirectCallFlags,
        return_instr_ptr: usize,
        arguments: ScalarValues,
    ) -> ExecResult<ExecFlow> {
        self.charge_call_fuel(FUEL_COST_CALL_TOTAL);

        let table_addr = self.module.resolve_table_addr(table_index);
        let index = if flags.index64() { arguments.acc64 } else { u64::from(arguments.acc32) };
        let table_idx = cold_err!(usize::try_from(index).map_err(|_| Trap::TableOutOfBounds))?;
        let table = self.state.get_table(table_addr);

        let Ok(table) = table.get(table_idx) else {
            crate::log::debug!("undefined element: index={table_idx}");
            return cold!(Err(Trap::UndefinedElement));
        };

        let Some(func_ref) = table.addr() else {
            crate::log::debug!("uninitialized element: index={table_idx}");
            return cold!(Err(Trap::UninitializedElement));
        };

        self.exec_typed_call::<TAIL>(
            func_ref,
            self.module.resolve_type_addr(type_index),
            return_instr_ptr,
            arguments,
            flags.reload_argument().then_some(if flags.index64() { ValueLane::S64 } else { ValueLane::S32 }),
        )
    }

    #[inline(always)]
    fn exec_typed_call<const TAIL: bool>(
        &mut self,
        func_addr: FuncAddr,
        expected_type_addr: TypeAddr,
        return_instr_ptr: usize,
        mut arguments: ScalarValues,
        reload_argument: Option<ValueLane>,
    ) -> ExecResult<ExecFlow> {
        let function = self.code.funcs.get_wasm(func_addr);
        let type_addr = match function {
            Some(function) => function.type_addr,
            None => self.code.funcs.host(func_addr).type_addr,
        };
        // Callees almost always have the exact type. Keep the supertype walk off that path.
        if type_addr != expected_type_addr && cold!(!self.state.type_addr_is_subtype(type_addr, expected_type_addr)) {
            #[cfg(feature = "debug")]
            crate::log::debug!(
                "indirect call type mismatch: expected={:?}, actual={:?}",
                self.state.get_canonical_func_type(expected_type_addr),
                self.state.get_canonical_func_type(type_addr)
            );
            return cold!(Err(Trap::IndirectCallTypeMismatch));
        }
        // The selector occupies its lane's accumulator. The parameter below it
        // is already on that lane's stack, unlike the other scalar parameter top.
        match reload_argument {
            Some(ValueLane::S32) => arguments.acc32 = Value32::stack_pop(&mut self.value_stack),
            Some(ValueLane::S64) => arguments.acc64 = Value64::stack_pop(&mut self.value_stack),
            None => {}
            Some(ValueLane::S128) => unreachable!("vector call selector"),
        }
        match function {
            Some(function) => self.exec_call_wasm::<TAIL, false>(func_addr, function, return_instr_ptr, arguments),
            None => self.exec_call_host::<TAIL>(func_addr, return_instr_ptr, arguments),
        }
    }

    #[inline(always)]
    fn exec_call_wasm<const TAIL: bool, const LOCAL: bool>(
        &mut self,
        func_addr: FuncAddr,
        function: &'store WasmFunctionInstance,
        return_instr_ptr: usize,
        arguments: ScalarValues,
    ) -> ExecResult<ExecFlow> {
        let func = &function.func;
        let (params, locals, max_stack) = (func.params, func.locals, func.max_stack);
        self.materialize_arguments(params, arguments);
        let locals_base = if TAIL {
            self.value_stack.enter_tail_locals(self.cf.locals_base, &params, &locals, &max_stack)?
        } else {
            self.call_stack.reserve_frame()?;
            let locals_base = self.value_stack.enter_locals(&params, &locals, &max_stack)?;
            self.call_stack.push(self.cf, return_instr_ptr);
            locals_base
        };
        self.cf = CallFrame::new(func_addr, locals_base);
        if LOCAL {
            self.func = func;
        } else {
            self.switch_to_function(function);
        }
        Ok(ExecFlow::Jump(0))
    }

    fn exec_call_ref<const TAIL: bool>(
        &mut self,
        arg: CallRefArg,
        return_instr_ptr: usize,
        arguments: ScalarValues,
    ) -> ExecResult<ExecFlow> {
        self.charge_call_fuel(FUEL_COST_CALL_TOTAL);
        let func_ref = ValueRef::from_raw(arguments.acc32);
        let Some(func_addr) = func_ref.addr() else {
            return cold!(Err(Trap::NullFunctionReference));
        };

        self.exec_typed_call::<TAIL>(
            func_addr,
            self.module.resolve_type_addr(arg.type_index),
            return_instr_ptr,
            arguments,
            arg.reload_argument.then_some(ValueLane::S32),
        )
    }

    #[inline(always)]
    fn materialize_arguments(&mut self, params: ValueCounts, arguments: ScalarValues) {
        let lanes = u8::from(params.c32 != 0) | (u8::from(params.c64 != 0) << 1);
        self.materialize_scalars(lanes, arguments.acc32, arguments.acc64);
    }

    fn exec_return(&mut self, acc32: u32, acc64: u64) -> ExecFlow {
        // Vector results are already materialized, only scalar tops are forwarded here.
        let mut keep = self.func.results;
        let lanes = u8::from(keep.c32 != 0) | (u8::from(keep.c64 != 0) << 1);
        keep.c32 = keep.c32.saturating_sub(1);
        keep.c64 = keep.c64.saturating_sub(1);
        self.value_stack.truncate_keep_counts(self.cf.locals_base, keep);
        self.finish_return(lanes, acc32, acc64)
    }

    #[inline(always)]
    fn finish_return(&mut self, lanes: u8, acc32: u32, acc64: u64) -> ExecFlow {
        let Some(caller) = self.call_stack.pop_frame(self.call_stack_base) else {
            self.materialize_scalars(lanes, acc32, acc64);
            self.outcome = ExecOutcome::Complete;
            return ExecFlow::Stop;
        };
        if self.budget.exhausted(*self.execution_fuel) {
            self.materialize_scalars(lanes, acc32, acc64);
        }
        let instr_ptr = caller.instr_ptr;
        self.switch_to_frame(caller);
        ExecFlow::Jump(instr_ptr)
    }

    #[inline]
    fn exec_return_void(&mut self) -> ExecFlow {
        self.value_stack.truncate_to_base(self.cf.locals_base);
        self.finish_return(0, 0, 0)
    }

    #[inline]
    fn exec_return_32(&mut self, value: u32) -> ExecFlow {
        self.value_stack.truncate_to_base(self.cf.locals_base);
        self.finish_return(1, value, 0)
    }

    #[inline]
    fn exec_return_64(&mut self, value: u64) -> ExecFlow {
        self.value_stack.truncate_to_base(self.cf.locals_base);
        self.finish_return(2, 0, value)
    }

    fn exec_return_128(&mut self) -> ExecFlow {
        self.value_stack.stack_32.truncate_to(self.cf.locals_base.s32 as usize);
        self.value_stack.stack_64.truncate_to(self.cf.locals_base.s64 as usize);
        self.value_stack.stack_128.truncate_to_one_tail(self.cf.locals_base.s128 as usize);
        self.finish_return(0, 0, 0)
    }

    #[inline(always)]
    fn materialize_scalars(&mut self, lanes: u8, acc32: u32, acc64: u64) {
        if lanes & 1 != 0 {
            Value32::stack_push(&mut self.value_stack, acc32);
        }
        if lanes & 2 != 0 {
            Value64::stack_push(&mut self.value_stack, acc64);
        }
    }

    /// Identifies result lanes at an immediate call continuation.
    fn continuation_result_lanes(&self, previous: &Instruction) -> u8 {
        // Calls seal the emitter window. Binding a label or adding a checkpoint
        // materializes results before its destination, or separates it from a call whose
        // results were dropped, so no other entry edge can target the immediate
        // continuation of a call with scalar results.
        let type_addr = match previous {
            Instruction::Call(index) => self.code.funcs.type_addr(self.module.resolve_func_addr(*index)),
            Instruction::CallLocal(index) | Instruction::CallLocalWithLocal32(_, index) => {
                self.code.funcs.type_addr(self.module.resolve_local_func_addr(*index))
            }
            Instruction::CallSelf | Instruction::CallSelfWithLocal32(_) => self.code.funcs.type_addr(self.cf.func_addr),
            Instruction::CallIndirect(arg) => self.module.resolve_type_addr(arg.indices.resolve(&self.func.data).a()),
            Instruction::CallIndirectInline(arg) => self.module.resolve_type_addr(arg.type_index),
            Instruction::CallRef(arg) => self.module.resolve_type_addr(arg.type_index),
            _ => return 0,
        };
        let results = self.state.get_canonical_func_type(type_addr).results();
        let has32 = results.iter().any(|ty| ValueLane::from(ty) == ValueLane::S32);
        let has64 = results.iter().any(|ty| ValueLane::from(ty) == ValueLane::S64);
        u8::from(has32) | (u8::from(has64) << 1)
    }

    /// Restores call results or forwarded local copies at a suspended continuation.
    fn resume_accumulators(&mut self) -> (u32, u64, Value128) {
        // Only local-copy branch forwarding can suspend immediately after a local read.
        // Ordinary bindings materialize its result before recording their destination.
        let Some(previous) = self.cf.instr_ptr.checked_sub(1).and_then(|ip| self.instructions().get(ip)) else {
            return (0, 0, Value128::default());
        };
        match previous {
            Instruction::LocalGet32(local) => {
                return (Value32::local_get(&self.value_stack, &self.cf, *local), 0, Value128::default());
            }
            Instruction::LocalGet64(local) => {
                return (0, Value64::local_get(&self.value_stack, &self.cf, *local), Value128::default());
            }
            Instruction::LocalGet128(local) => {
                return (0, 0, Value128::local_get(&self.value_stack, &self.cf, *local));
            }
            _ => {}
        }
        let lanes = self.continuation_result_lanes(previous);
        let acc32 = if lanes & 1 != 0 { Value32::stack_pop(&mut self.value_stack) } else { 0 };
        let acc64 = if lanes & 2 != 0 { Value64::stack_pop(&mut self.value_stack) } else { 0 };
        (acc32, acc64, Value128::default())
    }

    #[inline(always)]
    fn exec_binop_local_local<T: InternalValue>(&self, op: impl BinOpExt<T>, left: u16, right: u16) -> T {
        op.exec(T::local_get(&self.value_stack, &self.cf, left), T::local_get(&self.value_stack, &self.cf, right))
    }

    #[inline(always)]
    fn exec_binop_local_const<T: InternalValue>(&self, op: impl BinOpExt<T>, local: u16, value: T) -> T {
        op.exec(T::local_get(&self.value_stack, &self.cf, local), value)
    }

    /// Stores a local in wasm32 memory zero using an inline offset.
    // The parser emits compact memory-zero accesses only for unshared memory.
    #[inline(always)]
    fn load_mem0<T: MemValue<N>, const N: usize>(&mut self, base: usize, offset: u64) -> ExecResult<T> {
        let bytes = self.state.get_mem_mut(self.mem0).inner.read_fixed_at_offset_mut::<N>(base, offset)?;
        Ok(T::from_mem_bytes(*bytes))
    }

    #[inline(always)]
    fn store_mem0<T: MemValue<N>, const N: usize>(&mut self, base: usize, offset: u64, value: T) -> ExecResult<()> {
        let bytes = self.state.get_mem_mut(self.mem0).inner.read_fixed_at_offset_mut::<N>(base, offset)?;
        *bytes = value.to_mem_bytes();
        Ok(())
    }

    #[inline(always)]
    fn exec_store_mem0_locals<T: MemValue<N> + InternalValue, const N: usize>(
        &mut self,
        offset: u16,
        address: u8,
        value: u8,
    ) -> ExecResult<()> {
        let value = T::local_get(&self.value_stack, &self.cf, u16::from(value));
        self.exec_store_mem0_local_address(offset, u16::from(address), value)
    }

    #[inline(always)]
    fn exec_store_mem0_local_address<T: MemValue<N>, const N: usize>(
        &mut self,
        offset: u16,
        address: u16,
        value: T,
    ) -> ExecResult<()> {
        let base = Value32::local_get(&self.value_stack, &self.cf, address);
        self.store_mem0(base as usize, u64::from(offset), value)
    }

    #[inline(always)]
    fn exec_store_local_address<T: MemValue<N>, const N: usize>(
        &mut self,
        index: Operand128Idx<MemoryOperand>,
        address: u16,
        value: T,
    ) -> ExecResult<()> {
        let operand = self.operand128(index);
        let memory = self.mem_addr(MemAddr::from(operand.memory()));
        let base = self.local_memory_base(operand.address64(), address)?;
        self.state.store_memory(memory, base, operand.offset(), value)
    }

    /// Loads from two local addresses, wrapping their sum at the memory's address width.
    #[inline(always)]
    fn exec_load_local_add<T: MemValue<N>, const N: usize>(&mut self, arg: MemoryLocalArg) -> ExecResult<T> {
        let memory = self.operand64(arg.memory_arg_idx);
        let base = if memory.address64() {
            let left = u64::local_get(&self.value_stack, &self.cf, u16::from(arg.local1));
            let right = u64::local_get(&self.value_stack, &self.cf, u16::from(arg.local2));
            cold_err!(usize::try_from(left.wrapping_add(right)).map_err(|_| Trap::MemoryOutOfBounds))?
        } else {
            let left = u32::local_get(&self.value_stack, &self.cf, u16::from(arg.local1));
            let right = u32::local_get(&self.value_stack, &self.cf, u16::from(arg.local2));
            left.wrapping_add(right) as usize
        };
        self.state.load_memory(self.mem_addr(u32::from(memory.memory())), base, u64::from(memory.offset()))
    }

    #[inline(always)]
    fn exec_tee_binop64(&self, op: BinOp, lhs: u64, rhs: u64) -> u64 {
        if op == BinOp::FMul { (f64::from_bits(lhs) * f64::from_bits(rhs)).to_bits() } else { op.exec(lhs, rhs) }
    }

    /// Loads a wasm32 memory-zero value without resolving an operand pool entry.
    #[inline(always)]
    fn exec_load_mem0_local<T: MemValue<N>, const N: usize>(&mut self, local: u16, offset: u16) -> ExecResult<T> {
        let base = Value32::local_get(&self.value_stack, &self.cf, local);
        self.load_mem0(base as usize, u64::from(offset))
    }

    /// Loads from a scaled local index in wasm32 memory zero.
    #[inline(always)]
    fn exec_load_local_scaled32(&mut self, offset: u16, base: u8, index: u8, shift: u8) -> ExecResult<u32> {
        let base = Value32::local_get(&self.value_stack, &self.cf, u16::from(base));
        let index = Value32::local_get(&self.value_stack, &self.cf, u16::from(index));
        let address = base.wrapping_add(index.wrapping_shl(u32::from(shift)));
        self.load_mem0(address as usize, u64::from(offset))
    }

    /// Stores a multiply-add with the same two rounding steps as its guest operations.
    #[inline(always)]
    fn exec_mul_add_store<
        T: InternalValue + MemValue<N> + core::ops::Add<Output = T> + core::ops::Mul<Output = T>,
        const N: usize,
    >(
        &mut self,
        memory: MemoryArg,
        right: T,
        acc32: u32,
        acc64: u64,
    ) -> ExecResult<()> {
        let value = self.pop_mul_add(right);
        self.exec_store(memory, value, if N == 8 { ValueLane::S64 } else { ValueLane::S32 }, acc32, acc64)
    }

    #[inline(always)]
    fn pop_mul_add<T: InternalValue + core::ops::Add<Output = T> + core::ops::Mul<Output = T>>(
        &mut self,
        right: T,
    ) -> T {
        let left = T::stack_pop(&mut self.value_stack);
        let addend = T::stack_pop(&mut self.value_stack);
        addend + left * right
    }

    /// Loads and extends a local-address operand for a generic scalar expression.
    #[inline(always)]
    fn exec_load_local_kind32(
        &mut self,
        kind: LoadKind32,
        memory: Operand64Idx<CompactMemoryOperand>,
        address: u8,
    ) -> ExecResult<u32> {
        let memory = self.operand64(memory);
        let memory_addr = self.mem_addr(u32::from(memory.memory()));
        let base = self.local_memory_base(memory.address64(), address)?;
        self.state.with_memory(memory_addr, |mem, _| Self::load_kind32(mem, kind, base, memory.offset()))
    }

    #[inline(always)]
    fn load_kind32(mem: &MemoryStorage, kind: LoadKind32, base: usize, offset: u32) -> ExecResult<u32> {
        let address =
            cold_err!(usize::try_from(offset).ok().and_then(|offset| base.checked_add(offset)).ok_or_else(|| {
                crate::store::memory_oob(
                    base,
                    match kind {
                        LoadKind32::U32 => 4,
                        LoadKind32::I8 | LoadKind32::U8 => 1,
                        LoadKind32::I16 | LoadKind32::U16 => 2,
                    },
                    mem.len(),
                )
            }))?;
        Ok(match kind {
            LoadKind32::U32 => cold_err!(u32::load_at(mem, address))?,
            LoadKind32::I8 => cold_err!(i8::load_at(mem, address))? as i32 as u32,
            LoadKind32::U8 => u32::from(cold_err!(u8::load_at(mem, address))?),
            LoadKind32::I16 => cold_err!(i16::load_at(mem, address))? as i32 as u32,
            LoadKind32::U16 => u32::from(cold_err!(u16::load_at(mem, address))?),
        })
    }

    /// Executes a fused load/update/store while preserving replacement-local assignment order.
    #[inline(always)]
    fn exec_update_memory_local32(
        &mut self,
        packed: PackedOp128<MemoryUpdateOp, MemoryUpdateOperand>,
    ) -> ExecResult<()> {
        let arg = self.operand128(packed.index);
        let memory = arg.memory();
        let address = self.mem_addr(u32::from(memory.memory()));
        let base = self.local_memory_base(memory.address64(), arg.address())?;
        #[cfg(feature = "std")]
        if address & SHARED_MEM_BIT != 0 {
            return self.exec_update_shared_memory_local32(address, base, packed);
        }
        let mem = &mut self.state.get_mem_mut(address).inner;
        let bytes = mem.read_fixed_at_offset_mut::<4>(base, u64::from(memory.offset()))?;
        Self::update_memory_local::<u32, 4>(
            bytes,
            &mut self.value_stack,
            &self.cf,
            arg.value_local(),
            arg.old_local(),
            packed.op,
        );
        Ok(())
    }

    #[inline(always)]
    fn exec_update_memory_local_mem0<T: InternalValue + MemValue<N>, const N: usize>(
        &mut self,
        packed: PackedOp64<MemoryUpdateOp, Mem0UpdateOperand>,
    ) -> ExecResult<()>
    where
        BinOp: BinOpExt<T>,
    {
        let arg = self.operand64(packed.index);
        let base = Value32::local_get(&self.value_stack, &self.cf, u16::from(arg.address()));
        let mem = &mut self.state.get_mem_mut(self.mem0).inner;
        let bytes = mem.read_fixed_at_offset_mut::<N>(base as usize, u64::from(arg.offset()))?;
        Self::update_memory_local::<T, N>(
            bytes,
            &mut self.value_stack,
            &self.cf,
            arg.value_local(),
            u16::from(arg.old_local()),
            packed.op,
        );
        Ok(())
    }

    #[cfg(feature = "std")]
    #[cold]
    #[inline(never)]
    fn exec_update_shared_memory_local32(
        &mut self,
        address: MemAddr,
        base: usize,
        packed: PackedOp128<MemoryUpdateOp, MemoryUpdateOperand>,
    ) -> ExecResult<()> {
        let arg = self.operand128(packed.index);
        let mut guard = self.state.get_shared_mem(address).lock();
        let bytes = guard.inner.read_fixed_at_offset_mut::<4>(base, u64::from(arg.memory().offset()))?;
        Self::update_memory_local::<u32, 4>(
            bytes,
            &mut self.value_stack,
            &self.cf,
            arg.value_local(),
            arg.old_local(),
            packed.op,
        );
        Ok(())
    }

    #[inline(always)]
    fn update_memory_local<T: InternalValue + MemValue<N>, const N: usize>(
        bytes: &mut [u8; N],
        stack: &mut ValueStack,
        frame: &CallFrame,
        value_local: LocalAddr,
        old_local: LocalAddr,
        op: MemoryUpdateOp,
    ) where
        BinOp: BinOpExt<T>,
    {
        let old = T::from_mem_bytes(*bytes);
        let value = match op {
            MemoryUpdateOp::Replace => {
                T::local_set(stack, frame, old_local, old);
                T::local_get(stack, frame, value_local)
            }
            MemoryUpdateOp::BinOp(op) => op.exec(old, T::local_get(stack, frame, value_local)),
        };
        *bytes = value.to_mem_bytes();
    }

    #[inline(always)]
    fn exec_store_local<T: MemValue<N>, const N: usize>(
        &mut self,
        index: Operand64Idx<CompactMemoryOperand>,
        addr_local: u8,
        value: T,
    ) -> ExecResult<()> {
        let memarg = self.operand64(index);
        let mem_addr = self.mem_addr(MemAddr::from(memarg.memory()));
        let base = self.local_memory_base(memarg.address64(), addr_local)?;
        self.state.store_memory(mem_addr, base, u64::from(memarg.offset()), value)
    }

    #[inline(always)]
    fn exec_inc_memory_local<T: MemValue<N>, const N: usize>(
        &mut self,
        index: Operand64Idx<CompactMemoryOperand>,
        addr_local: u8,
        increment: impl FnOnce(T) -> T,
    ) -> ExecResult<()> {
        let memarg = self.operand64(index);
        let mem_addr = self.mem_addr(MemAddr::from(memarg.memory()));
        let base = self.local_memory_base(memarg.address64(), addr_local)?;
        self.state.with_memory_at(mem_addr, base, u64::from(memarg.offset()), move |bytes| {
            *bytes = increment(T::from_mem_bytes(*bytes)).to_mem_bytes();
        })
    }

    #[inline(always)]
    fn exec_inc_memory_local_mem0<T: MemValue<N>, const N: usize>(
        &mut self,
        offset: u16,
        address: LocalAddr,
        increment: impl FnOnce(T) -> T,
    ) -> ExecResult<()> {
        let base = Value32::local_get(&self.value_stack, &self.cf, address) as usize;
        let memory = &mut self.state.get_mem_mut(self.mem0).inner;
        let bytes = memory.read_fixed_at_offset_mut::<N>(base, u64::from(offset))?;
        *bytes = increment(T::from_mem_bytes(*bytes)).to_mem_bytes();
        Ok(())
    }

    #[inline(always)]
    fn exec_load_local<T: MemValue<N>, const N: usize>(
        &mut self,
        index: Operand64Idx<CompactMemoryOperand>,
        addr_local: u8,
    ) -> ExecResult<T> {
        let memarg = self.operand64(index);
        let mem_addr = self.mem_addr(MemAddr::from(memarg.memory()));
        let base = self.local_memory_base(memarg.address64(), addr_local)?;
        self.state.load_memory(mem_addr, base, u64::from(memarg.offset()))
    }

    fn canonical_ref_type(&self, ty: RefType) -> RefType {
        let Some(type_index) = ty.type_index() else { return ty };
        RefType::new_concrete(ty.is_nullable(), self.module.resolve_type_addr(type_index))
    }

    fn exec_ref_matches(&self, ty: RefType) -> bool {
        let value = ValueRef::stack_peek(&self.value_stack);
        self.state.value_ref_matches(&self.code.funcs, value, self.canonical_ref_type(ty))
    }

    fn exec_ref_test(&mut self, ty: RefType) {
        let value = ValueRef::stack_pop(&mut self.value_stack);
        let matches = self.state.value_ref_matches(&self.code.funcs, value, self.canonical_ref_type(ty));
        i32::stack_push(&mut self.value_stack, i32::from(matches));
    }

    fn exec_ref_cast(&self, ty: RefType) -> Result<(), Trap> {
        if !self.exec_ref_matches(ty) {
            return cold!(Err(Trap::CastFailure));
        }
        Ok(())
    }

    fn push_gc_object(&mut self, type_addr: TypeAddr, values: Vec<RuntimeValue>) -> Result<(), Trap> {
        let roots = self.value_stack.stack_32.as_slice().iter().copied().map(ValueRef::from_raw);
        let reference = self.state.alloc_gc_object(type_addr, values, roots)?;
        ValueRef::stack_push(&mut self.value_stack, reference);
        Ok(())
    }

    fn exec_struct_new(&mut self, type_index: TypeAddr, default: bool) -> Result<(), Trap> {
        let type_addr = self.module.resolve_type_addr(type_index);
        let ty = self.state.get_type(type_addr);
        let fields = &ty.as_struct().expect("validated struct.new type").fields;
        let mut values = self.state.gc.reserve_values(fields.len(), ty.composite.has_reference_fields())?;
        if default {
            values.extend(fields.iter().map(|field| default_value(field.storage)));
        } else {
            for field in fields.iter().rev() {
                values.push(pop_value(&mut self.value_stack, field.storage));
            }
            values.reverse();
        }
        self.push_gc_object(type_addr, values)
    }

    fn exec_struct_get(&mut self, index: Operand64Idx<(u32, u32)>, signed: Option<bool>) -> Result<(), Trap> {
        let operand = index.resolve(&self.func.data);
        let type_index = operand.a();
        let field_index = operand.b();
        let reference = ValueRef::stack_pop(&mut self.value_stack);
        let type_addr = self.module.resolve_type_addr(type_index);
        let storage = self.state.get_type(type_addr).as_struct().expect("validated struct.get type").fields
            [field_index as usize]
            .storage;
        let (_, object) = self.state.gc_object(reference, type_addr)?;
        let value = *object.values.get(field_index as usize).expect("validated struct field index");
        push_value(&mut self.value_stack, value, storage, signed);
        Ok(())
    }

    fn exec_struct_set(&mut self, index: Operand64Idx<(u32, u32)>) -> Result<(), Trap> {
        let operand = index.resolve(&self.func.data);
        let type_index = operand.a();
        let field_index = operand.b();
        let type_addr = self.module.resolve_type_addr(type_index);
        let storage = self.state.get_type(type_addr).as_struct().expect("validated struct.set type").fields
            [field_index as usize]
            .storage;
        let value = pop_value(&mut self.value_stack, storage);
        let reference = ValueRef::stack_pop(&mut self.value_stack);
        let (object, _) = self.state.gc_object(reference, type_addr)?;
        self.state.gc.set(object, field_index as usize, value).expect("live struct field");
        Ok(())
    }

    fn exec_array_new(&mut self, type_index: TypeAddr, default: bool) -> Result<(), Trap> {
        let type_addr = self.module.resolve_type_addr(type_index);
        let storage = self.state.get_type(type_addr).as_array().expect("validated array.new type").field.storage;
        let len = u32::stack_pop(&mut self.value_stack) as usize;
        self.state.gc.check_allocation(len, storage.is_reference())?;
        let value = if default { default_value(storage) } else { pop_value(&mut self.value_stack, storage) };
        let mut values = Vec::new();
        cold_err!(values.try_reserve_exact(len)).map_err(|_| Trap::OutOfMemory)?;
        values.resize(len, value);
        self.push_gc_object(type_addr, values)
    }

    fn exec_array_new_fixed(&mut self, index: Operand64Idx<(u32, u32)>) -> Result<(), Trap> {
        let operand = index.resolve(&self.func.data);
        let type_index = operand.a();
        let len = operand.b();
        let type_addr = self.module.resolve_type_addr(type_index);
        let storage = self.state.get_type(type_addr).as_array().expect("validated array.new_fixed type").field.storage;
        let len = len as usize;
        let mut values = self.state.gc.reserve_values(len, storage.is_reference())?;
        for _ in 0..len {
            values.push(pop_value(&mut self.value_stack, storage));
        }
        values.reverse();
        self.push_gc_object(type_addr, values)
    }

    fn exec_array_get(&mut self, type_index: TypeAddr, signed: Option<bool>) -> Result<(), Trap> {
        let index = u32::stack_pop(&mut self.value_stack) as usize;
        let reference = ValueRef::stack_pop(&mut self.value_stack);
        let type_addr = self.module.resolve_type_addr(type_index);
        let storage = self.state.get_type(type_addr).as_array().expect("validated array.get type").field.storage;
        let (_, object) = self.state.gc_object(reference, type_addr)?;
        let value = *object.values.get(index).ok_or(Trap::ArrayOutOfBounds)?;
        push_value(&mut self.value_stack, value, storage, signed);
        Ok(())
    }

    fn exec_array_set(&mut self, type_index: TypeAddr) -> Result<(), Trap> {
        let type_addr = self.module.resolve_type_addr(type_index);
        let storage = self.state.get_type(type_addr).as_array().expect("validated array.set type").field.storage;
        let value = pop_value(&mut self.value_stack, storage);
        let index = u32::stack_pop(&mut self.value_stack) as usize;
        let reference = ValueRef::stack_pop(&mut self.value_stack);
        let (object, _) = self.state.gc_object(reference, type_addr)?;
        self.state.gc.set(object, index, value).ok_or(Trap::ArrayOutOfBounds)
    }

    fn exec_array_len(&mut self) -> Result<(), Trap> {
        let reference = ValueRef::stack_pop(&mut self.value_stack);
        if reference.is_null() {
            return Err(Trap::NullArrayReference);
        }
        let object = self.state.gc.get(reference).ok_or(Trap::InvalidReference)?;
        if self.state.get_type(object.composite_type()?).as_array().is_none() {
            return Err(Trap::InvalidReference);
        }
        i32::stack_push(&mut self.value_stack, object.values.len() as i32);
        Ok(())
    }

    fn exec_array_fill(&mut self, type_index: TypeAddr) -> Result<(), Trap> {
        let type_addr = self.module.resolve_type_addr(type_index);
        let storage = self.state.get_type(type_addr).as_array().expect("validated array.fill type").field.storage;
        let len = u32::stack_pop(&mut self.value_stack) as usize;
        let value = pop_value(&mut self.value_stack, storage);
        let index = u32::stack_pop(&mut self.value_stack) as usize;
        let reference = ValueRef::stack_pop(&mut self.value_stack);
        let (handle, object) = self.state.gc_object(reference, type_addr)?;
        let range = object.array_range(index, len)?;
        self.state.gc.fill(handle, range, value).expect("live array range");
        Ok(())
    }

    fn exec_array_copy(&mut self, index: Operand64Idx<(u32, u32)>) -> Result<(), Trap> {
        let operand = index.resolve(&self.func.data);
        let len = u32::stack_pop(&mut self.value_stack) as usize;
        let src_index = u32::stack_pop(&mut self.value_stack) as usize;
        let src = ValueRef::stack_pop(&mut self.value_stack);
        let dst_index = u32::stack_pop(&mut self.value_stack) as usize;
        let dst = ValueRef::stack_pop(&mut self.value_stack);
        let dst_type = self.module.resolve_type_addr(operand.a());
        let src_type = self.module.resolve_type_addr(operand.b());
        let (dst_handle, dst) = self.state.gc_object(dst, dst_type)?;
        let (src_handle, src) = self.state.gc_object(src, src_type)?;
        let src_range = src.array_range(src_index, len)?;
        dst.array_range(dst_index, len)?;
        self.state.gc.copy(src_handle, src_range, dst_handle, dst_index).expect("live array ranges");
        Ok(())
    }

    fn exec_array_from_data<const INIT: bool>(&mut self, index: Operand64Idx<(u32, u32)>) -> Result<(), Trap> {
        let operand = index.resolve(&self.func.data);
        let len = u32::stack_pop(&mut self.value_stack) as usize;
        let src = u32::stack_pop(&mut self.value_stack) as usize;
        let type_addr = self.module.resolve_type_addr(operand.a());
        // Check the destination before reading the segment for array.init_data.
        let target = if INIT { Some(self.pop_array_init_target(type_addr, len)?) } else { None };
        let storage = self.state.get_type(type_addr).as_array().expect("validated array type").field.storage;
        let data_addr = self.module.resolve_data_addr(operand.b());
        let data = self.state.data[data_addr as usize].data.as_deref().unwrap_or(&[]);
        let elements = data_values(storage, data, src, len)?;
        if let Some((handle, dst)) = target {
            self.state.gc.write_values(handle, dst, elements).expect("live array range");
            return Ok(());
        }
        let mut values = self.state.gc.reserve_values(len, false)?;
        values.extend(elements);
        self.push_gc_object(type_addr, values)
    }

    fn exec_array_from_elem<const INIT: bool>(&mut self, index: Operand64Idx<(u32, u32)>) -> Result<(), Trap> {
        let operand = index.resolve(&self.func.data);
        let len = u32::stack_pop(&mut self.value_stack) as usize;
        let src = u32::stack_pop(&mut self.value_stack) as usize;
        let type_addr = self.module.resolve_type_addr(operand.a());
        let target = if INIT { Some(self.pop_array_init_target(type_addr, len)?) } else { None };
        let elem_addr = self.module.resolve_elem_addr(operand.b());
        let items = self.state.elements[elem_addr as usize].items_range(src, len)?;
        let elements = items.iter().copied().map(RuntimeValue::ValueRef);
        if let Some((handle, dst)) = target {
            self.state.gc.write_values(handle, dst, elements).expect("live array range");
            return Ok(());
        }
        let mut values = self.state.gc.reserve_values(len, true)?;
        values.extend(elements);
        self.push_gc_object(type_addr, values)
    }

    fn pop_array_init_target(
        &mut self,
        type_addr: TypeAddr,
        len: usize,
    ) -> Result<(crate::store::GcHandle, usize), Trap> {
        let dst = u32::stack_pop(&mut self.value_stack) as usize;
        let reference = ValueRef::stack_pop(&mut self.value_stack);
        let (handle, object) = self.state.gc_object(reference, type_addr)?;
        object.array_range(dst, len)?;
        Ok((handle, dst))
    }

    fn exec_memory_size(&mut self, addr: u32) {
        match self.state.memory_size(self.mem_addr(addr)) {
            (MemoryArch::I64, pages) => i64::stack_push(&mut self.value_stack, pages as i64),
            (MemoryArch::I32, pages) => i32::stack_push(&mut self.value_stack, pages as i32),
        }
    }

    fn exec_memory_grow(&mut self, addr: u32) -> Result<(), Trap> {
        let mem_addr = self.mem_addr(addr);
        let limiter = self.config.resource_limiter.as_deref();
        let is_64bit = self.state.memory_type(mem_addr).arch() == MemoryArch::I64;
        let pages_delta = match is_64bit {
            true => i64::stack_pop(&mut self.value_stack),
            false => i64::from(i32::stack_pop(&mut self.value_stack)),
        };

        let size = self.state.grow_mem(mem_addr, pages_delta, limiter)?.unwrap_or(-1);
        match is_64bit {
            true => i64::stack_push(&mut self.value_stack, size),
            false => i32::stack_push(&mut self.value_stack, size as i32),
        };

        Ok(())
    }

    fn exec_memory_copy(&mut self, index: Operand64Idx<(u32, u32)>) -> Result<(), Trap> {
        let operand = index.resolve(&self.func.data);
        let dst_mem = operand.a();
        let src_mem = operand.b();
        let dst_mem_addr = self.mem_addr(dst_mem);
        let src_mem_addr = self.mem_addr(src_mem);
        let dst_arch = self.state.memory_type(dst_mem_addr).arch();
        let src_arch = self.state.memory_type(src_mem_addr).arch();
        let len_arch =
            if dst_arch == MemoryArch::I32 || src_arch == MemoryArch::I32 { MemoryArch::I32 } else { MemoryArch::I64 };
        let size = self.value_stack.pop_memory_operand(len_arch)?;
        let src = self.value_stack.pop_memory_operand(src_arch)?;
        let dst = self.value_stack.pop_memory_operand(dst_arch)?;

        self.state.copy_memories(dst_mem_addr, dst, src_mem_addr, src, size)
    }

    fn exec_memory_fill(&mut self, addr: u32) -> Result<(), Trap> {
        let mem_addr = self.mem_addr(addr);
        let arch = self.state.memory_type(mem_addr).arch();
        let size = self.value_stack.pop_memory_operand(arch)?;
        let val = i32::stack_pop(&mut self.value_stack);
        let dst = self.value_stack.pop_memory_operand(arch)?;
        self.exec_memory_fill_impl(mem_addr, dst, val as u8, size)
    }

    fn exec_memory_fill_const(&mut self, index: Operand128Idx<MemoryFillOperand>) -> Result<(), Trap> {
        let operand = index.resolve(&self.func.data);
        let mem_addr = self.mem_addr(operand.memory());
        let arch = self.state.memory_type(mem_addr).arch();
        let dst = self.value_stack.pop_memory_operand(arch)?;
        self.exec_memory_fill_impl(mem_addr, dst, operand.byte(), operand.value() as u32 as usize)
    }

    fn exec_memory_fill_impl(&mut self, mem_addr: MemAddr, dst: usize, val: u8, size: usize) -> Result<(), Trap> {
        self.state.with_memory(mem_addr, move |mem, _| cold_err!(mem.fill(dst, size, val)))
    }

    fn exec_memory_init(&mut self, index: Operand64Idx<(u32, u32)>) -> Result<(), Trap> {
        let operand = index.resolve(&self.func.data);
        let data_index = operand.a();
        let mem_index = operand.b();
        let size = u32::stack_pop(&mut self.value_stack) as usize;
        let offset = u32::stack_pop(&mut self.value_stack) as usize;
        let mem_addr = self.mem_addr(mem_index);
        let arch = self.state.memory_type(mem_addr).arch();
        let dst = self.value_stack.pop_memory_operand(arch)?;

        let data = self.state.data[self.module.resolve_data_addr(data_index) as usize].data.clone();
        // Dropped segments behave like empty segments, including valid zero-length copies.
        let data = data.as_deref().unwrap_or_default();
        let end = offset
            .checked_add(size)
            .filter(|&end| end <= data.len())
            .ok_or_else(|| crate::store::memory_oob(offset, size, data.len()))?;
        self.state.with_memory(mem_addr, move |mem, _| cold_err!(mem.write_all(dst, &data[offset..end])))
    }

    fn exec_table_copy(&mut self, index: Operand64Idx<(u32, u32)>) -> Result<(), Trap> {
        let operand = index.resolve(&self.func.data);
        let dst_table = operand.a();
        let src_table = operand.b();
        let dst_table_addr = self.module.resolve_table_addr(dst_table);
        let src_table_addr = self.module.resolve_table_addr(src_table);
        let dst_arch = self.state.get_table(dst_table_addr).kind.arch();
        let src_arch = self.state.get_table(src_table_addr).kind.arch();
        let len_arch =
            if dst_arch == MemoryArch::I32 || src_arch == MemoryArch::I32 { MemoryArch::I32 } else { MemoryArch::I64 };
        let size = self.pop_table_operand(len_arch)?;
        let src = self.pop_table_operand(src_arch)?;
        let dst = self.pop_table_operand(dst_arch)?;

        if dst_table_addr == src_table_addr {
            // copy within the same table
            self.state.get_table_mut(dst_table_addr).copy_within(dst, src, size)
        } else {
            // copy between two tables
            let (dst_table_ref, src_table_ref) = self.state.get_tables_mut(dst_table_addr, src_table_addr);
            dst_table_ref.copy_from_slice(dst, src_table_ref.load(src, size)?)
        }
    }

    #[inline(always)]
    fn exec_load_lane<T: MemValue<N>, const N: usize>(&mut self, arg: MemoryLaneArg) -> Result<(), Trap> {
        let m = arg.memory_arg_idx.resolve(&self.func.data);
        let mem_addr = self.mem_addr(m.memory());
        let stack = &mut self.value_stack;
        self.state.with_memory(mem_addr, move |mem, kind| {
            let base = stack.pop_memory_operand(kind.arch())?;
            let addr = cold_err!(mem.effective_addr::<N>(base, m.offset()))?;
            let val = cold_err!(T::load_at(mem, addr))?;
            let offset = arg.lane as usize * N;
            Value128::stack_update(stack, |value| {
                let mut bytes = value.to_mem_bytes();
                bytes[offset..offset + N].copy_from_slice(&val.to_mem_bytes());
                Value128(bytes)
            });
            Ok(())
        })
    }

    #[inline(always)]
    fn exec_load<T: MemValue<N>, const N: usize>(&mut self, arg: MemoryArg, acc32: u32, acc64: u64) -> ExecResult<T> {
        let memory = self.operand128(arg.memory_arg_idx);
        let base = if arg.address64 { acc64 } else { u64::from(acc32) };
        let base = cold_err!(usize::try_from(base).map_err(|_| Trap::MemoryOutOfBounds))?;
        let memory_addr = self.mem_addr(memory.memory());
        self.state.load_memory(memory_addr, base, memory.offset())
    }

    fn exec_atomic(&mut self, arg: AtomicArg) -> Result<(), Trap> {
        match arg.width() {
            AtomicWidth::Bytes1 => self.exec_atomic_width::<1>(arg),
            AtomicWidth::Bytes2 => self.exec_atomic_width::<2>(arg),
            AtomicWidth::Bytes4 => self.exec_atomic_width::<4>(arg),
            AtomicWidth::Bytes8 => self.exec_atomic_width::<8>(arg),
        }
    }

    fn exec_atomic_wait(&mut self, arg: Operand128Idx<MemoryOperand>, op: AtomicWaitOp) -> Result<(), Trap> {
        let timeout = if op == AtomicWaitOp::Notify { 0 } else { i64::stack_pop(&mut self.value_stack) };
        let value = match op {
            AtomicWaitOp::Wait64 => u64::stack_pop(&mut self.value_stack),
            _ => u32::stack_pop(&mut self.value_stack) as u64,
        };
        let memory = arg.resolve(&self.func.data);
        let mem_addr = self.mem_addr(memory.memory());
        let is_64 = op == AtomicWaitOp::Wait64;
        let width = if is_64 { 8 } else { 4 };
        let addr = self.state.with_atomic_memory(mem_addr, |mem, kind| {
            let base = self.value_stack.pop_memory_operand(kind.arch())?;
            let addr = cold_err!(mem.effective_addr::<1>(base, memory.offset()))?;
            if addr % width != 0 {
                return cold!(Err(Trap::UnalignedAtomic));
            }

            if op != AtomicWaitOp::Notify && !kind.shared() {
                return cold!(Err(Trap::AtomicWaitNonSharedMemory));
            }

            // Check the entire access even for notify and even when no waiter exists.
            if mem.checked_range(addr, width).is_none() {
                return cold!(Err(crate::store::memory_oob(addr, width, mem.len())));
            }

            Ok(addr)
        })?;

        #[cfg(not(feature = "std"))]
        let _ = (timeout, value, addr);

        #[cfg(feature = "std")]
        if mem_addr & crate::store::SHARED_MEM_BIT != 0 {
            let shared = &self.state.shared_memories[(mem_addr & !crate::store::SHARED_MEM_BIT) as usize];
            let result = match op {
                AtomicWaitOp::Notify => shared.notify(addr, value as u32),
                AtomicWaitOp::Wait32 | AtomicWaitOp::Wait64 => shared.wait(addr, value, timeout, is_64)?,
            };
            u32::stack_push(&mut self.value_stack, result);
            return Ok(());
        }

        u32::stack_push(&mut self.value_stack, 0);
        Ok(())
    }

    fn exec_atomic_width<const N: usize>(&mut self, arg: AtomicArg) -> Result<(), Trap> {
        let op = arg.op();
        let value = match op {
            AtomicOp::Load => 0,
            _ if arg.is_64() => u64::stack_pop(&mut self.value_stack),
            _ => u32::stack_pop(&mut self.value_stack) as u64,
        };

        let expected = match op {
            AtomicOp::Cmpxchg if arg.is_64() => u64::stack_pop(&mut self.value_stack),
            AtomicOp::Cmpxchg => u32::stack_pop(&mut self.value_stack) as u64,
            _ => 0,
        };

        let memory = arg.memory.resolve(&self.func.data);
        let mem_addr = self.mem_addr(memory.memory());
        self.state.with_atomic_memory(mem_addr, |mem, kind| {
            let base = self.value_stack.pop_memory_operand(kind.arch())?;
            let addr = cold_err!(mem.effective_addr::<N>(base, memory.offset()))?;
            if addr % N != 0 {
                return cold!(Err(Trap::UnalignedAtomic));
            }
            if op == AtomicOp::Store {
                let mut bytes = [0u8; N];
                bytes.copy_from_slice(&value.to_le_bytes()[..N]);
                return cold_err!(mem.write_fixed::<N>(addr, &bytes));
            }
            let bytes = cold_err!(mem.read_fixed::<N>(addr))?;
            let mut padded = [0u8; 8];
            padded[..N].copy_from_slice(bytes);
            let old = u64::from_le_bytes(padded);
            let mask = if N == 8 { u64::MAX } else { (1u64 << (N * 8)) - 1 };
            let next = match op {
                AtomicOp::Load => None,
                AtomicOp::Store => unreachable!("atomic store handled before read-modify-write"),
                AtomicOp::Xchg => Some(value),
                AtomicOp::Add => Some(old.wrapping_add(value)),
                AtomicOp::Sub => Some(old.wrapping_sub(value)),
                AtomicOp::And => Some(old & value),
                AtomicOp::Or => Some(old | value),
                AtomicOp::Xor => Some(old ^ value),
                AtomicOp::Cmpxchg => (old == (expected & mask)).then_some(value),
            };
            if let Some(next) = next {
                let mut bytes = [0u8; N];
                bytes.copy_from_slice(&next.to_le_bytes()[..N]);
                cold_err!(mem.write_fixed::<N>(addr, &bytes))?;
            }

            match arg.is_64() {
                true => u64::stack_push(&mut self.value_stack, old),
                false => u32::stack_push(&mut self.value_stack, old as u32),
            }
            Ok(())
        })
    }

    #[inline(always)]
    fn exec_store_lane<T: MemValue<N>, const N: usize>(&mut self, arg: MemoryLaneArg) -> Result<(), Trap> {
        let bytes = Value128::stack_pop(&mut self.value_stack).to_mem_bytes();
        let lane_offset = arg.lane as usize * N;
        let mut val_bytes = [0u8; N];
        val_bytes.copy_from_slice(&bytes[lane_offset..lane_offset + N]);
        let val = T::from_mem_bytes(val_bytes);
        let m = arg.memory_arg_idx.resolve(&self.func.data);
        let mem_addr = self.mem_addr(m.memory());
        let stack = &mut self.value_stack;
        self.state.with_memory(mem_addr, move |mem, kind| {
            let base = stack.pop_memory_operand(kind.arch())?;
            let addr = cold_err!(mem.effective_addr::<N>(base, m.offset()))?;
            cold_err!(val.store_at(&mut *mem, addr))
        })
    }

    #[inline(always)]
    fn exec_store<T: MemValue<N>, const N: usize>(
        &mut self,
        arg: MemoryArg,
        value: T,
        value_lane: ValueLane,
        acc32: u32,
        acc64: u64,
    ) -> ExecResult<()> {
        let base = match (arg.address64, value_lane) {
            (false, ValueLane::S32) => u64::from(u32::stack_pop(&mut self.value_stack)),
            (true, ValueLane::S64) => u64::stack_pop(&mut self.value_stack),
            (false, _) => u64::from(acc32),
            (true, _) => acc64,
        };
        let base = cold_err!(usize::try_from(base).map_err(|_| Trap::MemoryOutOfBounds))?;
        let memory = self.operand128(arg.memory_arg_idx);
        let memory_addr = self.mem_addr(memory.memory());
        self.state.store_memory(memory_addr, base, memory.offset(), value)
    }

    #[inline(always)]
    fn exec_store_at_stack_address<T: MemValue<N>, const N: usize>(
        &mut self,
        memory_addr: MemAddr,
        offset: u64,
        value: T,
    ) -> Result<(), Trap> {
        let stack = &mut self.value_stack;
        self.state.with_memory(memory_addr, move |mem, kind| {
            let base = stack.pop_memory_operand(kind.arch())?;
            let addr = cold_err!(mem.effective_addr::<N>(base, offset))?;
            cold_err!(value.store_at(mem, addr))
        })
    }

    fn exec_table_get(&mut self, table_index: u32) -> Result<(), Trap> {
        let table_addr = self.module.resolve_table_addr(table_index);
        let idx = self.pop_table_operand(self.state.get_table(table_addr).kind.arch())?;
        let value = *self.state.get_table(table_addr).get(idx)?;
        ValueRef::stack_push(&mut self.value_stack, value);
        Ok(())
    }

    fn exec_table_set(&mut self, table_index: u32) -> Result<(), Trap> {
        let val = ValueRef::stack_pop(&mut self.value_stack);
        let table_addr = self.module.resolve_table_addr(table_index);
        let idx = self.pop_table_operand(self.state.get_table(table_addr).kind.arch())?;
        let table = self.state.get_table_mut(table_addr);
        table.set(idx, val)
    }

    fn exec_table_size(&mut self, table_index: u32) {
        let table = self.state.get_table(self.module.resolve_table_addr(table_index));
        match table.kind.arch() {
            MemoryArch::I32 => i32::stack_push(&mut self.value_stack, table.size() as i32),
            MemoryArch::I64 => i64::stack_push(&mut self.value_stack, table.size() as i64),
        }
    }

    fn exec_table_init(&mut self, index: Operand64Idx<(u32, u32)>) -> Result<(), Trap> {
        let operand = index.resolve(&self.func.data);
        let size = self.pop_table_operand(MemoryArch::I32)?; // n
        let offset = self.pop_table_operand(MemoryArch::I32)?; // s
        let table_addr = self.module.resolve_table_addr(operand.b());
        let dst = self.pop_table_operand(self.state.get_table(table_addr).kind.arch())?; // d
        let elem_addr = self.module.resolve_elem_addr(operand.a()) as usize;
        let elem = self.state.elements.get(elem_addr).ok_or(Trap::TableOutOfBounds)?;
        let items = elem.items_range(offset, size)?;

        let table = self.state.tables.get_mut(table_addr as usize);
        table.ok_or(Trap::TableOutOfBounds)?.init(dst, items)
    }

    fn exec_table_grow(&mut self, table_index: u32) -> Result<(), Trap> {
        let table_addr = self.module.resolve_table_addr(table_index);
        let arch = self.state.get_table(table_addr).kind.arch();
        let n = self.pop_table_operand(arch)?;
        let val = ValueRef::stack_pop(&mut self.value_stack);
        let limiter = self.config.resource_limiter.as_deref();
        let table = self.state.get_table_mut(table_addr);
        let sz = table.size();
        let grew = table.grow(n, val, limiter)?;
        match (arch, grew) {
            (MemoryArch::I32, true) => i32::stack_push(&mut self.value_stack, sz as i32),
            (MemoryArch::I32, false) => i32::stack_push(&mut self.value_stack, -1),
            (MemoryArch::I64, true) => i64::stack_push(&mut self.value_stack, sz as i64),
            (MemoryArch::I64, false) => i64::stack_push(&mut self.value_stack, -1),
        }
        Ok(())
    }

    fn exec_table_fill(&mut self, table_index: u32) -> Result<(), Trap> {
        let table_addr = self.module.resolve_table_addr(table_index);
        let arch = self.state.get_table(table_addr).kind.arch();
        let n = self.pop_table_operand(arch)?;
        let val = ValueRef::stack_pop(&mut self.value_stack);
        let i = self.pop_table_operand(arch)?;
        self.state.get_table_mut(table_addr).fill(i, n, val)
    }

    fn pop_table_operand(&mut self, arch: MemoryArch) -> Result<usize, Trap> {
        let value = match arch {
            MemoryArch::I32 => i32::stack_pop(&mut self.value_stack) as u32 as u64,
            MemoryArch::I64 => i64::stack_pop(&mut self.value_stack) as u64,
        };
        cold_err!(usize::try_from(value).map_err(|_| Trap::TableOutOfBounds))
    }
}

impl Drop for Executor<'_> {
    fn drop(&mut self) {
        core::mem::swap(&mut self.value_stack, self.stack_slot);
    }
}
