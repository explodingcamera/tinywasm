//! Runs generated modules once uninterrupted and once in small fuel slices. Both must agree.
#![no_main]

use libfuzzer_sys::arbitrary::{Arbitrary, Result, Unstructured};
use libfuzzer_sys::fuzz_target;

use tinywasm::engine::Config as EngineConfig;
use tinywasm::{
    Engine, Error, ExecProgress, ExternItem, Function, ModuleInstance, RefValue, ResourceLimiter, Store, Trap,
    WasmValue,
};
use wasm_smith::Config;

/// Loop iterations and calls a module may make before it traps.
const GUEST_FUEL: u32 = 2_000;

/// Keeps a guest from allocating more than the fuzzer may use.
struct HeapLimit(usize);

impl ResourceLimiter for HeapLimit {
    fn gc_growing(&self, _current: usize, desired: usize, _maximum: Option<usize>) -> std::result::Result<bool, Trap> {
        Ok(desired <= self.0)
    }
}

#[derive(Debug)]
struct Input {
    wasm: Vec<u8>,
    slice: u32,
}

impl<'a> Arbitrary<'a> for Input {
    fn arbitrary(u: &mut Unstructured<'a>) -> Result<Self> {
        let slice = u.int_in_range(1..=64)?;
        let config = Config {
            export_everything: true,
            max_imports: 0,
            max_instructions: 400,
            max_memories: 2,
            max_memory32_bytes: 4 * 65_536,
            max_memory64_bytes: 4 * 65_536,
            max_table_elements: 1_000,
            max_funcs: 20,
            max_tables: 3,
            max_types: 40,
            memory_max_size_required: true,
            min_funcs: 1,
            min_types: 1,
            table_max_size_required: true,
            // Waiting blocks the host thread.
            threads_enabled: false,
            wide_arithmetic_enabled: false,
            ..Config::arbitrary(u)?
        };
        let mut module = wasm_smith::Module::new(config, u)?;
        module.ensure_termination(GUEST_FUEL).expect("generated functions are valid");
        Ok(Self { wasm: module.to_bytes(), slice })
    }
}

#[derive(Debug, PartialEq)]
enum Outcome {
    Values(Vec<String>),
    Error(String),
}

fn outcome(result: Result<(), Error>, values: &[WasmValue]) -> Outcome {
    match result {
        Ok(()) => Outcome::Values(values.iter().map(describe).collect()),
        Err(error) => Outcome::Error(format!("{error:?}")),
    }
}

/// References are only comparable within one store, so describe their nullness.
fn describe(value: &WasmValue) -> String {
    match value {
        WasmValue::I32(value) => format!("i32:{value}"),
        WasmValue::I64(value) => format!("i64:{value}"),
        WasmValue::F32(value) => format!("f32:{:x}", value.to_bits()),
        WasmValue::F64(value) => format!("f64:{:x}", value.to_bits()),
        WasmValue::V128(value) => format!("v128:{value:?}"),
        WasmValue::Ref(value) => format!("ref null:{}", matches!(value, RefValue::Null)),
    }
}

fn call(function: &Function, store: &mut Store, slice: Option<u32>) -> Option<Outcome> {
    let ty = function.ty(store).expect("function type").clone();
    let params = ty.params().iter().map(|ty| WasmValue::default_for(*ty)).collect::<Option<Vec<_>>>()?;
    let mut results = vec![WasmValue::I32(0); ty.results().len()];
    let result = match slice {
        None => function.call(store, &params, &mut results),
        Some(fuel) => (|| {
            let mut execution = function.call_resumable(store, &params, &mut results)?;
            while execution.resume_with_fuel(fuel)? == ExecProgress::Suspended {}
            Ok(())
        })(),
    };
    Some(outcome(result, &results))
}

fn run(module: &tinywasm::Module, slice: Option<u32>) -> Vec<Option<Outcome>> {
    let config = EngineConfig::new().with_resource_limiter(HeapLimit(64 << 20));
    let mut store = Store::new(Engine::new(config));
    let instance = match ModuleInstance::instantiate(&mut store, module, None) {
        Ok(instance) => instance,
        Err(error) => return vec![Some(Outcome::Error(format!("{error:?}")))],
    };
    let functions = instance.exports().filter_map(|(_, item)| match item {
        ExternItem::Func(function) => Some(function),
        _ => None,
    });
    let functions = functions.collect::<Vec<_>>();
    functions.iter().map(|function| call(function, &mut store, slice)).collect()
}

fuzz_target!(|input: Input| {
    let Ok(module) = tinywasm::parse_bytes(&input.wasm) else { return };
    assert_eq!(run(&module, None), run(&module, Some(input.slice)));
});
