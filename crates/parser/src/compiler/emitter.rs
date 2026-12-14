use super::{
    FunctionContext, data::FunctionDataBuilder, metadata::LoweringContext, selection::rules,
    value_tracker::ValueTracker,
};
use crate::{ParseError, ParserOptions, Result};
use alloc::vec::Vec;
use tinywasm_types::{
    BranchTableOperand, ExceptionCatch, ExceptionHandler, Instruction, InstructionEffects, InstructionValueEffect,
    Operand128, ValueCounts, ValueLane, ValueLanes, ValueSource,
};

// The longest rule recognizes the seven-instruction SIMD rotate idiom.
const LOOKBEHIND: usize = 6;

/// Recent instructions that can still be rewritten.
pub(crate) struct PendingTail {
    instructions: [Instruction; LOOKBEHIND + 1],
    /// Original Wasm offsets of the pending instructions.
    #[cfg(feature = "diagnostics")]
    source_offsets: [u32; LOOKBEHIND + 1],
    len: usize,
}

/// How to rewrite the instruction before a self-contained value expression.
pub(crate) enum ValuePrefixRewrite {
    Remove,
    Replace(Instruction),
    MoveAfterValue,
}

impl PendingTail {
    fn new() -> Self {
        Self {
            instructions: [Instruction::Unreachable; LOOKBEHIND + 1],
            #[cfg(feature = "diagnostics")]
            source_offsets: [0; LOOKBEHIND + 1],
            len: 0,
        }
    }

    /// Copies at most seven pending instructions, including the incoming instruction.
    #[inline(always)]
    pub(crate) fn suffix<const N: usize>(&self) -> Option<[Instruction; N]> {
        const { assert!(N > 0 && N <= LOOKBEHIND + 1) };
        let pending = &self.instructions[..self.len];
        let start = pending.len().checked_sub(N)?;
        Some(pending[start..].try_into().unwrap())
    }

    /// Replaces the last instructions without growing the buffer.
    pub(crate) fn replace<const N: usize, const M: usize>(&mut self, replacements: [Instruction; M]) {
        const {
            assert!(N > 0 && N <= LOOKBEHIND + 1);
            assert!(M <= N);
        }
        let pending = &mut self.instructions[..self.len];
        let start = pending.len().checked_sub(N).expect("replacement exceeds pending tail");
        pending[start..start + M].copy_from_slice(&replacements);
        #[cfg(feature = "diagnostics")]
        {
            // A fused instruction is attributed to the final operation (e.g. load),
            // not an earlier operand producer. Call boundaries are never fused.
            let offset = self.source_offsets[self.len - 1];
            self.source_offsets[start..start + M].fill(offset);
        }
        self.len = start + M;
    }

    // Finds a self-contained value immediately before the incoming instruction.
    fn value_start(&self, lane: ValueLane) -> Option<usize> {
        let end = self.len.checked_sub(1)?;
        let mut needed = [0u16; 3];
        needed[lane as usize] = 1;
        for start in (0..end).rev() {
            let instruction = self.instructions[start];
            let inputs = instruction.input_counts()?;
            let InstructionEffects::Operands { output, .. } = instruction.effects() else { return None };
            if let Some(output) = output {
                let count = &mut needed[output as usize];
                *count = count.checked_sub(1)?;
            }
            for (count, inputs) in needed.iter_mut().zip([inputs.c32, inputs.c64, inputs.c128]) {
                *count += inputs;
            }
            if needed == [0; 3] {
                return Some(start);
            }
        }
        None
    }

    /// Rewrites the instruction before a value expression and returns data for its consumer.
    pub(crate) fn rewrite_before_value<T>(
        &mut self,
        lane: ValueLane,
        rewrite: impl FnOnce(Instruction, &[Instruction]) -> Option<(ValuePrefixRewrite, T)>,
    ) -> Option<T> {
        let before = self.value_start(lane)?.checked_sub(1)?;
        let end = self.len - 1;
        let values = &self.instructions[before + 1..end];
        let (action, operand) = rewrite(self.instructions[before], values)?;
        match action {
            ValuePrefixRewrite::Remove => {
                self.instructions.copy_within(before + 1..self.len, before);
                #[cfg(feature = "diagnostics")]
                self.source_offsets.copy_within(before + 1..self.len, before);
                self.len -= 1;
            }
            ValuePrefixRewrite::Replace(instruction) => self.instructions[before] = instruction,
            ValuePrefixRewrite::MoveAfterValue => {
                self.instructions[before..end].rotate_left(1);
                #[cfg(feature = "diagnostics")]
                self.source_offsets[before..end].rotate_left(1);
            }
        }
        Some(operand)
    }

    /// Moves an unchanged local or constant read after the right-hand expression.
    pub(crate) fn move_read_to_rhs(&mut self, lane: ValueLane, data: &FunctionDataBuilder) -> bool {
        let Some(rhs) = self.value_start(lane) else { return false };
        let end = self.len - 1;
        for start in (0..rhs).rev() {
            let instruction = self.instructions[start];
            let Some(inputs) = instruction.input_counts() else { return false };
            let InstructionEffects::Operands { output, .. } = instruction.effects() else { return false };
            if inputs.is_empty()
                && output == Some(lane)
                && let InstructionValueEffect::Read(source) = instruction.value_effect()
            {
                if let ValueSource::Local(local) = source
                    && self.instructions[start + 1..end].iter().any(|&next| data.may_write_local(next, lane, local))
                {
                    return false;
                }
                self.instructions[start..end].rotate_left(1);
                #[cfg(feature = "diagnostics")]
                self.source_offsets[start..end].rotate_left(1);
                return true;
            }
            if output.is_some() || !inputs.is_empty() {
                return false;
            }
        }
        false
    }
}

/// Identifies a bytecode position that can be bound later.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LabelId(usize);

enum PatchSite {
    Instruction(usize, [Option<u16>; 3]),
    TableEntry(usize),
    ExceptionStart(usize),
    ExceptionEnd(usize),
    Catch(usize, usize),
}

/// Labels and patch sites reused between functions.
#[derive(Default)]
pub(crate) struct RelocationScratch {
    labels: Vec<Option<u32>>,
    uses: Vec<(PatchSite, LabelId)>,
}

impl RelocationScratch {
    fn reset(&mut self) {
        const MAX_RETAINED_BYTES: usize = 128 * 1024;
        if self.labels.capacity() > MAX_RETAINED_BYTES / core::mem::size_of::<Option<u32>>() {
            self.labels = Vec::new();
        } else {
            self.labels.clear();
        }
        if self.uses.capacity() > MAX_RETAINED_BYTES / core::mem::size_of::<(PatchSite, LabelId)>() {
            self.uses = Vec::new();
        }
    }
}

/// Builds bytecode and keeps recent instructions available for rewriting.
pub(crate) struct Emitter<'a> {
    instructions: Vec<Instruction>,
    /// Original Wasm offset of the operator being lowered.
    #[cfg(feature = "diagnostics")]
    source_offset: u32,
    /// Original Wasm offset of each committed instruction.
    #[cfg(feature = "diagnostics")]
    source_offsets: Vec<u32>,
    pub(crate) data: FunctionDataBuilder,
    pending: PendingTail,
    checkpoint_start: usize,
    checkpoint_interval: usize,
    select: bool,
    values: ValueTracker,
    self_func_addr: u32,
    imported_func_count: u32,
    return_instruction: Instruction,
    results: ValueCounts,
    pending_jump: Option<LabelId>,
    relocation: &'a mut RelocationScratch,
}

impl<'a> Emitter<'a> {
    /// Creates an emitter with a bounded initial allocation.
    pub(crate) fn new(
        body_size: usize,
        context: FunctionContext,
        options: &ParserOptions,
        lowering: LoweringContext,
        relocation: &'a mut RelocationScratch,
    ) -> Self {
        use Instruction::*;
        let return_instruction = match (options.optimize(), context.function_results) {
            (true, ValueCounts { c32: 0, c64: 0, c128: 0 }) => ReturnVoid,
            (true, ValueCounts { c32: 1, c64: 0, c128: 0 }) => Return32,
            (true, ValueCounts { c32: 0, c64: 1, c128: 0 }) => Return64,
            (true, ValueCounts { c32: 0, c64: 0, c128: 1 }) => Return128,
            _ => Return,
        };
        Self {
            instructions: Vec::with_capacity(body_size.min(1024)),
            #[cfg(feature = "diagnostics")]
            source_offset: 0,
            #[cfg(feature = "diagnostics")]
            source_offsets: Vec::new(),
            data: FunctionDataBuilder::new(options.deduplicate_operands(), lowering),
            pending: PendingTail::new(),
            checkpoint_start: 0,
            checkpoint_interval: options.checkpoint_interval(),
            select: options.optimize(),
            values: ValueTracker::default(),
            self_func_addr: context.self_func_addr,
            imported_func_count: context.imported_func_count,
            return_instruction,
            results: context.function_results,
            pending_jump: None,
            relocation,
        }
    }

    /// Records the original Wasm offset of the operator that is lowered next.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn set_source_offset(&mut self, position: u64) -> Result<()> {
        self.source_offset = u32::try_from(position).map_err(|_| ParseError::Other("source offset exceeds u32"))?;
        Ok(())
    }

    /// Attributes instructions committed since the last call to `offset`.
    #[cfg(feature = "diagnostics")]
    fn attribute(&mut self, offset: u32) {
        self.source_offsets.resize(self.instructions.len(), offset);
    }

    /// Whether lowering may select optimized instruction and target forms.
    pub(crate) fn optimizations_enabled(&self) -> bool {
        self.select
    }

    /// Creates a label with no bytecode position yet.
    pub(crate) fn new_label(&mut self) -> LabelId {
        let label = LabelId(self.relocation.labels.len());
        self.relocation.labels.push(None);
        label
    }

    /// Commits pending instructions and binds the label to the current position.
    pub(crate) fn bind(&mut self, label: LabelId) -> Result<()> {
        // A jump to the next instruction can be dropped before a label records its position.
        if self.pending_jump == Some(label) {
            debug_assert_eq!(self.pending.len, 1);
            debug_assert!(matches!(self.pending.instructions[0], Instruction::Jump(_)));
            self.pending_jump = None;
            self.pending.len = 0;
        }
        self.seal_jump()?;
        self.commit(self.pending.len)?;
        self.values.spill_all(&mut self.instructions);
        #[cfg(feature = "diagnostics")]
        self.attribute(self.source_offset);
        let offset =
            u32::try_from(self.instructions.len()).map_err(|_| ParseError::Other("function body is too large"))?;
        let binding = self.relocation.labels.get_mut(label.0).ok_or(ParseError::Other("unknown label"))?;
        if binding.is_some() {
            return Err(ParseError::Other("label bound more than once"));
        }
        *binding = Some(offset);
        Ok(())
    }

    /// Appends an instruction without applying logical stack effects.
    #[inline]
    pub(crate) fn emit(&mut self, instruction: Instruction) -> Result<()> {
        self.push(instruction)?;
        self.commit(self.pending.len.saturating_sub(LOOKBEHIND))?;
        Ok(())
    }

    /// Emits an instruction and commits the tail so later rules cannot rewrite it.
    pub(crate) fn emit_boundary(&mut self, instruction: Instruction) -> Result<()> {
        use Instruction::*;
        let instruction = match instruction {
            Return => self.return_instruction,
            _ => instruction,
        };
        self.push(instruction)?;
        self.commit(self.pending.len)?;
        Ok(())
    }

    /// Emits a call using accumulators for the last argument and result in each scalar lane.
    pub(crate) fn emit_call(
        &mut self,
        instruction: Instruction,
        inputs: &[ValueLane],
        selector: Option<ValueLane>,
        outputs: &[ValueLane],
    ) -> Result<()> {
        self.seal_jump()?;
        let instruction = match instruction {
            Instruction::Call(address) if self.select && address == self.self_func_addr => Instruction::CallSelf,
            Instruction::Call(address) if self.select && address >= self.imported_func_count => {
                Instruction::CallLocal(address - self.imported_func_count)
            }
            Instruction::ReturnCall(address) if self.select && address == self.self_func_addr => {
                Instruction::ReturnCallSelf
            }
            Instruction::ReturnCall(address) if self.select && address >= self.imported_func_count => {
                Instruction::ReturnCallLocal(address - self.imported_func_count)
            }
            _ => instruction,
        };
        let instruction = match instruction {
            Instruction::CallSelf | Instruction::CallLocal(_) if inputs == [ValueLane::S32] => {
                if let Some([Instruction::LocalGet32(local)]) = self.pending.suffix() {
                    self.pending.replace::<1, 0>([]);
                    if let Instruction::CallLocal(ordinal) = instruction {
                        Instruction::CallLocalWithLocal32(local, ordinal)
                    } else {
                        Instruction::CallSelfWithLocal32(local)
                    }
                } else {
                    instruction
                }
            }
            Instruction::ReturnCallSelf if inputs == [ValueLane::S32, ValueLane::S32] => {
                if let Some([Instruction::LocalGet32(first), Instruction::LocalGet32(second)]) = self.pending.suffix() {
                    self.pending.replace::<2, 0>([]);
                    Instruction::ReturnCallSelfWithLocalPair32(first, second)
                } else {
                    instruction
                }
            }
            _ => instruction,
        };
        self.commit(self.pending.len)?;
        self.checkpoint();
        match instruction {
            Instruction::ReturnCallSelfWithLocalPair32(..) => {
                // Any earlier operand values are discarded when the frame restarts.
                self.values = ValueTracker::default();
            }
            Instruction::CallSelfWithLocal32(_) | Instruction::CallLocalWithLocal32(..) => {
                self.values.spill_all(&mut self.instructions);
            }
            _ => {
                let mut lanes = ValueLanes::EMPTY;
                for lane in inputs.iter().copied().chain(selector) {
                    lanes = lanes.with(lane);
                }
                self.values.prepare_call(lanes, &mut self.instructions);
            }
        }
        self.instructions.push(instruction);
        if self.instructions.len() > u32::MAX as usize {
            return Err(ParseError::Other("function body is too large"));
        }
        self.values.call_results(outputs);
        #[cfg(feature = "diagnostics")]
        self.attribute(self.source_offset);
        Ok(())
    }

    fn checkpoint(&mut self) {
        if self.instructions.len() - self.checkpoint_start >= self.checkpoint_interval {
            self.values.spill_all(&mut self.instructions);
            self.instructions.push(Instruction::Checkpoint);
            self.checkpoint_start = self.instructions.len();
        }
    }

    fn push(&mut self, instruction: Instruction) -> Result<()> {
        self.seal_jump()?;
        if self.instructions.len().checked_add(self.pending.len + 1).is_none_or(|len| len > u32::MAX as usize) {
            return Err(ParseError::Other("function body is too large"));
        }
        self.pending.instructions[self.pending.len] = instruction;
        #[cfg(feature = "diagnostics")]
        {
            self.pending.source_offsets[self.pending.len] = self.source_offset;
        }
        self.pending.len += 1;
        Ok(())
    }

    fn seal_jump(&mut self) -> Result<()> {
        if let Some(label) = self.pending_jump.take() {
            self.commit_branch(label)?;
        }
        Ok(())
    }

    /// Appends an instruction and runs the given rules once.
    #[inline]
    pub(crate) fn emit_with(
        &mut self,
        instruction: Instruction,
        rules: impl FnOnce(&mut PendingTail, &mut FunctionDataBuilder) -> Result<()>,
    ) -> Result<()> {
        self.push(instruction)?;
        if self.select {
            rules(&mut self.pending, &mut self.data)?;
        }
        self.commit(self.pending.len.saturating_sub(LOOKBEHIND))?;
        Ok(())
    }

    /// Selects a conditional branch and records where to patch its target.
    pub(crate) fn branch_if(&mut self, on_zero: bool, label: LabelId) -> Result<()> {
        if self.select
            && let Some(&Instruction::Const32(value)) = self.pending.instructions[..self.pending.len].last()
        {
            self.pending.len -= 1;
            if (value == 0) == on_zero {
                self.branch(Instruction::Jump(0), label)?;
            }
            return Ok(());
        }
        let instruction = if on_zero { Instruction::JumpIfZero32(0) } else { Instruction::JumpIfNonZero32(0) };
        self.emit_with(instruction, |tail, data| rules::conditional(tail, data, on_zero, 0))?;
        // For a nonconstant condition, the last instruction still has a branch target.
        assert!(self.pending.len > 0, "conditional rule removed its branch");
        self.commit_branch(label)
    }

    /// Emits a branch and records its target label.
    /// A pooled target must belong to this instruction because it will be patched in place.
    pub(crate) fn branch(&mut self, instruction: Instruction, label: LabelId) -> Result<()> {
        if self.select && matches!(instruction, Instruction::Jump(_)) {
            // Record any earlier jump before committing the tail for this one.
            self.seal_jump()?;
            self.commit(self.pending.len)?;
            self.push(instruction)?;
            self.pending_jump = Some(label);
            return Ok(());
        }
        self.emit(instruction)?;
        self.commit_branch(label)
    }

    /// Commits table storage and records case and default destinations.
    pub(crate) fn branch_table(&mut self, targets: &[LabelId], default: LabelId) -> Result<()> {
        let start = u32::try_from(self.data.branch_table_targets.len())
            .map_err(|_| ParseError::Other("branch table pool is too large"))?;
        let count = u32::try_from(targets.len()).map_err(|_| ParseError::Other("branch table is too large"))?;
        start.checked_add(count).ok_or(ParseError::Other("branch table range overflow"))?;
        let operand = self.data.push_target128(Operand128::<BranchTableOperand>::new(0, start, count))?;
        self.branch(Instruction::BranchTable(operand), default)?;
        for &label in targets {
            self.relocation.uses.push((PatchSite::TableEntry(self.data.branch_table_targets.len()), label));
            self.data.branch_table_targets.push(0);
        }
        Ok(())
    }

    /// Records exception boundaries and landing pads alongside their metadata.
    pub(crate) fn exception_handler(&mut self, start: LabelId, end: LabelId, catches: Vec<(ExceptionCatch, LabelId)>) {
        let index = self.data.exception_handlers.len();
        self.relocation.uses.push((PatchSite::ExceptionStart(index), start));
        self.relocation.uses.push((PatchSite::ExceptionEnd(index), end));
        let catches = catches
            .into_iter()
            .enumerate()
            .map(|(catch_index, (catch, label))| {
                self.relocation.uses.push((PatchSite::Catch(index, catch_index), label));
                catch
            })
            .collect();
        self.data.exception_handlers.push(ExceptionHandler { start_ip: 0, end_ip: 0, catches });
    }

    fn commit(&mut self, count: usize) -> Result<()> {
        self.commit_tail::<false>(count).map(|_| ())
    }

    fn commit_branch(&mut self, label: LabelId) -> Result<()> {
        debug_assert!(self.pending.len > 0);
        let copies = self.commit_tail::<true>(self.pending.len)?;
        self.relocation.uses.push((PatchSite::Instruction(self.instructions.len() - 1, copies), label));
        Ok(())
    }

    fn commit_tail<const BRANCH: bool>(&mut self, count: usize) -> Result<[Option<u16>; 3]> {
        debug_assert!(count <= self.pending.len);
        let mut copies = [None; 3];
        if count == 0 {
            return Ok(copies);
        }
        for index in 0..count {
            let instruction = self.pending.instructions[index];
            #[cfg(feature = "diagnostics")]
            self.attribute(self.source_offset);
            self.checkpoint();
            if BRANCH && self.select && index + 1 == count {
                copies = self.values.branch_copies(instruction, &self.data);
            }
            if matches!(
                instruction,
                Instruction::Return
                    | Instruction::ReturnVoid
                    | Instruction::Return32
                    | Instruction::Return64
                    | Instruction::Return128
            ) {
                self.values.emit_return(instruction, self.results, &mut self.instructions);
            } else {
                self.values.emit(instruction, &mut self.instructions, self.select, &self.data);
            }
            #[cfg(feature = "diagnostics")]
            self.attribute(self.pending.source_offsets[index]);
        }
        // If only the oldest instruction was committed, shift the rest down.
        if count != self.pending.len {
            debug_assert_eq!(count, 1);
            debug_assert_eq!(self.pending.len, LOOKBEHIND + 1);
            self.pending.instructions.copy_within(1..=LOOKBEHIND, 0);
            #[cfg(feature = "diagnostics")]
            self.pending.source_offsets.copy_within(1..=LOOKBEHIND, 0);
        }
        self.pending.len -= count;
        if self.instructions.len().checked_add(self.pending.len).is_none_or(|len| len > u32::MAX as usize) {
            return Err(ParseError::Other("function body is too large"));
        }
        Ok(copies)
    }

    /// Flushes the tail and resolves recorded targets without moving instructions.
    pub(crate) fn finish(mut self) -> Result<(Vec<Instruction>, FunctionDataBuilder)> {
        self.seal_jump()?;
        self.commit(self.pending.len)?;
        let invalid_site = || ParseError::Other("invalid label patch site");
        for (site, label) in self.relocation.uses.drain(..) {
            let mut target = self
                .relocation
                .labels
                .get(label.0)
                .copied()
                .flatten()
                .ok_or(ParseError::Other("referenced label is not bound"))?;
            let boundary = matches!(site, PatchSite::ExceptionEnd(_));
            if target as usize > self.instructions.len() || (!boundary && target as usize == self.instructions.len()) {
                return Err(ParseError::Other("label target out of bounds"));
            }
            match site {
                PatchSite::Instruction(index, copies) => {
                    if self.select
                        && let Some(instruction) = self.instructions.get(target as usize)
                        && let (
                            InstructionEffects::Operands { inputs, output: Some(lane) },
                            InstructionValueEffect::Read(ValueSource::Local(local)),
                        ) = instruction.lowering_effects()
                        && inputs == ValueLanes::EMPTY
                        && copies[lane as usize] == Some(local)
                    {
                        target += 1;
                    }
                    if target as usize > index {
                        use Instruction::*;
                        match (self.instructions.get(index), self.instructions.get(target as usize)) {
                            (Some(JumpSpill32(_)), Some(Reload32)) => self.instructions[index] = JumpKeep32(target),
                            (Some(JumpSpill64(_)), Some(Reload64)) => self.instructions[index] = JumpKeep64(target),
                            (Some(JumpSpill128(_)), Some(Reload128)) => self.instructions[index] = JumpKeep128(target),
                            _ => {}
                        }
                    }
                    let instruction = self.instructions.get_mut(index).ok_or_else(invalid_site)?;
                    // Target operands are private allocations, never shared immutable entries.
                    if !instruction.retarget(target, &mut self.data.operands64, &mut self.data.operands128) {
                        return Err(invalid_site());
                    }
                    if let Instruction::BranchTable(index) = instruction {
                        let operand = self.data.operand128(*index);
                        let end = operand.start().checked_add(operand.size()).ok_or_else(invalid_site)?;
                        self.data
                            .branch_table_targets
                            .get(operand.start() as usize..end as usize)
                            .ok_or_else(invalid_site)?;
                    }
                    if self.select
                        && target as usize == index
                        && let Some(looping) = instruction.self_loop_form()
                    {
                        *instruction = looping;
                    }
                }
                PatchSite::TableEntry(index) => {
                    *self.data.branch_table_targets.get_mut(index).ok_or_else(invalid_site)? = target
                }
                PatchSite::ExceptionStart(index) => {
                    self.data.exception_handlers.get_mut(index).ok_or_else(invalid_site)?.start_ip = target
                }
                PatchSite::ExceptionEnd(index) => {
                    self.data.exception_handlers.get_mut(index).ok_or_else(invalid_site)?.end_ip = target
                }
                PatchSite::Catch(handler, catch) => {
                    let catch = self
                        .data
                        .exception_handlers
                        .get_mut(handler)
                        .and_then(|handler| handler.catches.get_mut(catch))
                        .ok_or_else(invalid_site)?;
                    match catch {
                        ExceptionCatch::Tag { landing_pad, .. } | ExceptionCatch::All { landing_pad, .. } => {
                            *landing_pad = target
                        }
                    }
                }
            }
        }
        if self.select {
            for &target in self.relocation.labels.iter().flatten() {
                let Some(previous) = target.checked_sub(1) else { continue };
                // Binding places this spill before the label, not on an incoming edge.
                use Instruction::*;
                match (self.instructions.get(previous as usize), self.instructions.get(target as usize)) {
                    (Some(Spill32), Some(Reload32)) => self.instructions[previous as usize] = JumpKeep32(target),
                    (Some(Spill64), Some(Reload64)) => self.instructions[previous as usize] = JumpKeep64(target),
                    (Some(Spill128), Some(Reload128)) => self.instructions[previous as usize] = JumpKeep128(target),
                    _ => {}
                }
            }
        }
        for handler in &self.data.exception_handlers {
            if handler.start_ip > handler.end_ip || handler.end_ip as usize > self.instructions.len() {
                return Err(ParseError::Other("exception handler range out of bounds"));
            }
        }
        self.relocation.reset();
        #[cfg(feature = "diagnostics")]
        {
            self.attribute(self.source_offset);
            self.data.source_offsets = self.source_offsets;
        }
        Ok((self.instructions, self.data))
    }
}
