use crate::{Result, Trap};

use alloc::vec::Vec;
use tinywasm_types::{FuncAddr, ValueCounts};

#[cfg_attr(feature = "debug", derive(Debug))]
pub(crate) struct CallStack {
    stack: Vec<CallFrame>,
    max_size: usize,
    dynamic: bool,
}

impl CallStack {
    #[cfg(feature = "diagnostics")]
    pub(crate) fn debug_frames(&self) -> impl Iterator<Item = &CallFrame> {
        self.stack.iter().rev()
    }

    pub(crate) fn new(config: &crate::engine::Config) -> Self {
        let stack = config.call_stack;
        Self { stack: Vec::with_capacity(stack.initial_size), max_size: stack.max_size, dynamic: stack.dynamic }
    }

    pub(crate) fn clear(&mut self) {
        self.stack.clear();
    }

    #[inline(always)]
    pub(crate) fn len(&self) -> u32 {
        self.stack.len() as u32
    }

    pub(crate) fn truncate_to(&mut self, len: u32) {
        debug_assert!(len as usize <= self.stack.len());
        self.stack.truncate(len as usize);
    }

    #[inline(always)]
    pub(crate) fn pop_frame(&mut self, base: u32) -> Option<CallFrame> {
        if self.stack.len() <= base as usize { None } else { self.stack.pop() }
    }

    /// Reserves a frame before value-stack preparation changes any live values.
    #[inline]
    pub(crate) fn reserve_frame(&mut self) -> Result<(), Trap> {
        let Some(required) = self.stack.len().checked_add(1) else {
            return Err(Trap::CallStackOverflow);
        };
        if required > self.max_size || u32::try_from(required).is_err() {
            return cold!(Err(Trap::CallStackOverflow));
        }
        if required > self.stack.capacity() {
            core::hint::cold_path();
            if !self.dynamic {
                return Err(Trap::CallStackOverflow);
            }
            self.stack.try_reserve(1).map_err(|_| Trap::OutOfMemory)?;
        }
        Ok(())
    }

    /// Publishes a frame after its call-stack and value-stack reservations succeeded.
    #[inline(always)]
    pub(crate) fn push(&mut self, mut call_frame: CallFrame, instr_ptr: usize) {
        if self.stack.len() == self.stack.capacity() {
            crate::invariant_violated();
        }
        debug_assert!(self.stack.len() < self.max_size);
        call_frame.instr_ptr = instr_ptr;
        self.stack.push(call_frame);
    }
}

#[derive(Clone, Copy)]
#[cfg_attr(feature = "debug", derive(Debug))]
pub(crate) struct CallFrame {
    pub(crate) instr_ptr: usize,
    pub(crate) func_addr: FuncAddr,
    pub(crate) locals_base: StackBase,
}

#[derive(Clone, Copy, Default)]
#[cfg_attr(feature = "debug", derive(Debug))]
pub(crate) struct StackBase {
    pub(crate) s32: u32,
    pub(crate) s64: u32,
    pub(crate) s128: u32,
}

impl StackBase {
    /// Returns the operand base of an already reserved frame.
    #[inline]
    pub(crate) fn with_locals(self, locals: ValueCounts) -> Self {
        Self {
            s32: self.s32 + u32::from(locals.c32),
            s64: self.s64 + u32::from(locals.c64),
            s128: self.s128 + u32::from(locals.c128),
        }
    }
}

impl CallFrame {
    /// Starts a function at instruction zero with its locals already installed.
    pub(crate) fn new(func_addr: FuncAddr, locals_base: StackBase) -> Self {
        Self { instr_ptr: 0, func_addr, locals_base }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{Config, StackConfig};

    #[test]
    fn spare_capacity_does_not_raise_the_limit() {
        let mut stack = CallStack::new(&Config::new().with_call_stack(StackConfig::dynamic(0, 1)));
        stack.stack.reserve(16);
        stack.reserve_frame().unwrap();
        stack.push(CallFrame::new(0, StackBase::default()), 7);
        assert!(matches!(stack.reserve_frame(), Err(Trap::CallStackOverflow)));
        assert_eq!(stack.len(), 1);
        assert_eq!(stack.stack[0].instr_ptr, 7);
    }
}
