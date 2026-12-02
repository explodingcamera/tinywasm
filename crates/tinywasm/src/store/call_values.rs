use super::*;
use crate::interpreter::ScalarValues;

/// The part of the function signature used to read call values.
#[derive(Clone, Copy)]
pub(crate) enum FuncValueTypes {
    Params,
    Results,
}

impl FuncValueTypes {
    fn select(self, ty: &FuncType) -> &[WasmType] {
        match self {
            Self::Params => ty.params(),
            Self::Results => ty.results(),
        }
    }
}

/// Reads typed call values from the stack and optional scalar lane tops.
pub(crate) struct CallValueIter<'a> {
    store: &'a mut Store,
    type_addr: TypeAddr,
    types: FuncValueTypes,
    index: StackBase,
    position: usize,
    len: usize,
    scalars: Option<(StackBase, ScalarValues)>,
}

impl Iterator for CallValueIter<'_> {
    type Item = WasmValue;

    fn next(&mut self) -> Option<Self::Item> {
        if self.position == self.len {
            return None;
        }
        let ty = self.types.select(self.store.state.get_canonical_func_type(self.type_addr))[self.position];
        let value = self.store.stack_value(ty, &mut self.index, self.scalars);
        self.position += 1;
        Some(value.expect_unreachable("invalid typed host value"))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let remaining = self.len - self.position;
        (remaining, Some(remaining))
    }
}

impl ExactSizeIterator for CallValueIter<'_> {}

impl Store {
    /// Finds a call's argument base excluding the two accumulator-held scalar tops.
    pub(crate) fn call_parameter_base(&self, type_addr: TypeAddr) -> StackBase {
        let mut counts: ValueCounts = self.state.get_canonical_func_type(type_addr).params().iter().collect();
        counts.c32 = counts.c32.saturating_sub(1);
        counts.c64 = counts.c64.saturating_sub(1);
        self.value_stack.base_before(counts)
    }

    /// Reserves roots before reading call values from the stack and optional scalar lane tops.
    /// The materialized values end at the current top of each stack lane.
    pub(crate) fn call_value_iter(
        &mut self,
        type_addr: TypeAddr,
        types: FuncValueTypes,
        index: StackBase,
        scalars: Option<ScalarValues>,
    ) -> Result<CallValueIter<'_>, Trap> {
        let value_types = types.select(self.state.get_canonical_func_type(type_addr));
        let len = value_types.len();
        let references = value_types.iter().filter(|ty| matches!(ty, WasmType::Ref(_))).count();
        if references != 0 {
            self.state.roots.reserve(references)?;
        }
        let scalars = scalars.map(|scalars| (self.value_stack.base(), scalars));
        Ok(CallValueIter { store: self, type_addr, types, index, position: 0, len, scalars })
    }

    /// Validates call values, optionally retaining the last scalar in each lane outside the stack.
    pub(crate) fn push_call_values<const RESULTS: bool, const CACHE_SCALARS: bool>(
        &mut self,
        type_addr: TypeAddr,
        mut values: impl Iterator<Item = WasmValue>,
        base: StackBase,
    ) -> Result<ScalarValues> {
        let result = (|| {
            let ty = self.state.get_canonical_func_type(type_addr);
            let expected = if RESULTS { ty.results() } else { ty.params() };
            let (last32, last64) = if CACHE_SCALARS {
                (
                    expected.iter().rposition(|ty| ValueLane::from(ty) == ValueLane::S32),
                    expected.iter().rposition(|ty| ValueLane::from(ty) == ValueLane::S64),
                )
            } else {
                (None, None)
            };
            let mut scalars = ScalarValues::default();
            for (position, &ty) in expected.iter().enumerate() {
                let value = values.next().ok_or_else(|| Error::other("not enough typed function values"))?;
                let internal = value.to_runtime(self)?;
                if !self.value_matches_type(&value, ty) {
                    return Err(Error::other("typed function value does not match its signature"));
                }
                if Some(position) == last32 {
                    scalars.acc32 = match internal {
                        RuntimeValue::Value32(value) => value,
                        RuntimeValue::ValueRef(value) => value.raw(),
                        _ => unreachable!("invalid 32-bit call value"),
                    };
                } else if Some(position) == last64 {
                    let RuntimeValue::Value64(value) = internal else { unreachable!("invalid 64-bit call value") };
                    scalars.acc64 = value;
                } else {
                    self.value_stack.push_dyn(internal)?;
                }
            }
            if values.next().is_some() {
                return Err(Error::other("too many typed function values"));
            }
            Ok(scalars)
        })();
        if result.is_err() {
            self.value_stack.truncate_to_base(base);
        }
        result
    }
}
