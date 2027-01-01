//! Calls functions through tables and references with generated type hierarchies, and checks every
//! result and trap against a model that shares no code with the interpreter.
#![no_main]

use std::collections::HashMap;
use std::fmt::Write;

use arbitrary::Arbitrary;
use libfuzzer_sys::fuzz_target;
use tinywasm::types::{FuncType, WasmType};
use tinywasm::{Error, ExecProgress, FuncContext, HostFunction, Imports, ModuleInstance, Store, Trap, WasmValue};

const MAX_TYPES: usize = 72;
const MAX_FUNCTIONS: usize = 24;
const MAX_CALLS: usize = 32;
/// The validator's limit on the length of a supertype chain.
const MAX_DEPTH: u32 = 62;

const SIGNATURES: [&[WasmType]; 7] = [
    &[],
    &[WasmType::I32],
    &[WasmType::I64],
    &[WasmType::F32, WasmType::F64],
    &[WasmType::V128],
    &[WasmType::I32, WasmType::I64, WasmType::V128],
    &[WasmType::I32, WasmType::I32, WasmType::I64, WasmType::I32, WasmType::F64, WasmType::I32, WasmType::I32],
];

#[derive(Arbitrary, Debug)]
struct Input {
    types: Vec<TypeInput>,
    functions: Vec<FunctionInput>,
    calls: Vec<CallInput>,
    fuel: u8,
}

#[derive(Arbitrary, Debug)]
struct TypeInput {
    joins_previous_group: bool,
    is_final: bool,
    /// Distance to where the search for an open supertype starts.
    supertype: Option<u8>,
    signature: u8,
    /// Adds a parameter that refers to an earlier type.
    reference: Option<u8>,
}

#[derive(Arbitrary, Debug)]
struct FunctionInput {
    home: Home,
    ty: u8,
    locals: [u8; 3],
    /// Calls an earlier table element after computing this function's own result.
    next: Option<CallInput>,
    in_table: bool,
}

#[derive(Arbitrary, Clone, Copy, Debug, PartialEq)]
enum Home {
    Library,
    Main,
    Host,
}

#[derive(Arbitrary, Clone, Copy, Debug)]
struct CallInput {
    kind: CallKind,
    tail: bool,
    constant_index: bool,
    ty: CallType,
    index: u8,
    argument: u8,
    /// First makes the call in a block that drops the result. The block is entered or skipped.
    dropped: Option<bool>,
}

#[derive(Arbitrary, Clone, Copy, Debug)]
enum CallType {
    Any(u8),
    /// A supertype of the called function, this many steps up.
    Ancestor(u8),
}

#[derive(Arbitrary, Clone, Copy, Debug, PartialEq)]
enum CallKind {
    Indirect,
    Indirect64,
    Reference,
    Test,
}

struct Type {
    group: usize,
    is_final: bool,
    supertype: Option<usize>,
    depth: u32,
    signature: &'static [WasmType],
    reference: Option<usize>,
    /// Equal for types that WebAssembly treats as the same type.
    canonical: (usize, usize),
}

struct Function {
    home: Home,
    ty: usize,
    locals: [u8; 3],
    next: Option<Call>,
}

#[derive(Clone, Copy)]
struct Call {
    kind: CallKind,
    tail: bool,
    constant_index: bool,
    ty: usize,
    index: usize,
    argument: i32,
    dropped: Option<bool>,
}

struct Program {
    types: Vec<Type>,
    functions: Vec<Function>,
    /// The function in each table element.
    table: Vec<Option<usize>>,
    calls: Vec<Call>,
}

impl Program {
    fn new(input: &Input) -> Option<Self> {
        let types = build_types(&input.types)?;
        let mut functions = Vec::new();
        let mut table = Vec::new();
        for function in input.functions.iter().take(MAX_FUNCTIONS) {
            let ty = function.ty as usize % types.len();
            // Host functions have a final type in a group of its own.
            let plain = types[ty].is_final
                && types[ty].supertype.is_none()
                && types[ty].reference.is_none()
                && types.iter().filter(|other| other.group == types[ty].group).count() == 1;
            let home = if function.home == Home::Host && !plain { Home::Main } else { function.home };
            // An element that is not filled yet would allow recursion.
            let next = function.next.filter(|_| home != Home::Host && !table.is_empty());
            // Repeating calls in every function of a chain would take exponential time.
            let next = next.map(|call| CallInput { dropped: None, ..call });
            let next = next.map(|call| Call::new(&call, &types, &functions, &table, table.len()));
            functions.push(Function { home, ty, locals: function.locals.map(|count| count % 7), next });
            table.push(function.in_table.then_some(functions.len() - 1));
        }
        let calls = input.calls.iter().take(MAX_CALLS);
        // One index past the end is out of bounds.
        let calls = calls.map(|call| Call::new(call, &types, &functions, &table, table.len() + 1)).collect();
        Some(Self { types, functions, table, calls })
    }

    fn is_subtype(&self, mut actual: usize, expected: usize) -> bool {
        loop {
            if self.types[actual].canonical == self.types[expected].canonical {
                return true;
            }
            let Some(supertype) = self.types[actual].supertype else { return false };
            actual = supertype;
        }
    }

    /// The result that WebAssembly requires for `call`.
    fn expect_call(&self, call: &Call) -> Result<i32, Trap> {
        let element = self.table.get(call.index);
        let matches = |function: usize| self.is_subtype(self.functions[function].ty, call.ty);
        let function = match (call.kind, element) {
            (CallKind::Indirect | CallKind::Indirect64, None) => return Err(Trap::UndefinedElement),
            (CallKind::Indirect | CallKind::Indirect64, Some(None)) => return Err(Trap::UninitializedElement),
            (CallKind::Reference | CallKind::Test, None) => return Err(Trap::TableOutOfBounds),
            (CallKind::Reference, Some(None)) => return Err(Trap::NullFunctionReference),
            (CallKind::Test, Some(function)) => return Ok(function.is_some_and(matches) as i32),
            (_, Some(Some(function))) => *function,
        };
        if !matches(function) {
            let is_cast = call.kind == CallKind::Reference;
            return Err(if is_cast { Trap::CastFailure } else { Trap::IndirectCallTypeMismatch });
        }

        let own = self.expect_function(function, call.argument);
        match &self.functions[function].next {
            None => Ok(own),
            Some(next) => {
                let result = self.expect_call(next)?;
                Ok(if next.tail && next.kind != CallKind::Test { result } else { own.wrapping_add(result) })
            }
        }
    }

    /// The result of a function's own body: every parameter, a tag and values of its instance.
    fn expect_function(&self, function: usize, argument: i32) -> i32 {
        let Function { home, ty, .. } = self.functions[function];
        let parameters = self.types[ty].signature.len() as i32;
        let sum = argument * parameters + parameters * (parameters - 1) / 2;
        sum + self.types[ty].reference.is_some() as i32 + tag(function) + instance_value(home)
    }

    fn type_section(&self) -> String {
        let mut wat = String::new();
        for (index, ty) in self.types.iter().enumerate() {
            if index == 0 || self.types[index - 1].group != ty.group {
                wat.push_str("(rec\n");
            }
            write!(wat, "(type $t{index} (sub ").unwrap();
            if ty.is_final {
                wat.push_str("final ");
            }
            if let Some(supertype) = ty.supertype {
                write!(wat, "$t{supertype} ").unwrap();
            }
            writeln!(wat, "(func {} (result i32))))", self.parameters(index)).unwrap();
            if self.types.get(index + 1).is_none_or(|next| next.group != ty.group) {
                wat.push_str(")\n");
            }
        }
        wat
    }

    fn parameters(&self, ty: usize) -> String {
        let mut wat = String::from("(param");
        for ty in self.types[ty].signature {
            write!(wat, " {}", value_type(*ty)).unwrap();
        }
        if let Some(reference) = self.types[ty].reference {
            write!(wat, " (ref null $t{reference})").unwrap();
        }
        wat + ")"
    }

    fn write_function(&self, wat: &mut String, index: usize) {
        let function = &self.functions[index];
        let ty = &self.types[function.ty];
        let first_local = ty.signature.len() + ty.reference.is_some() as usize;
        write!(wat, "(func $f{index} (export \"f{index}\") (type $t{})", function.ty).unwrap();
        let locals = function.locals.iter().zip(["i32", "i64", "v128"]);
        let locals = locals.flat_map(|(count, ty)| std::iter::repeat_n(ty, *count as usize)).collect::<Vec<_>>();
        writeln!(wat, "(local {})", locals.join(" ")).unwrap();

        write!(wat, "(i32.const {}) (global.get $value) i32.add (i32.load (i32.const 0)) i32.add\n", tag(index))
            .unwrap();
        for (index, ty) in ty.signature.iter().enumerate() {
            writeln!(wat, "(local.get {index}) {} i32.add", to_i32(value_type(*ty))).unwrap();
        }
        if ty.reference.is_some() {
            writeln!(wat, "(ref.is_null (local.get {})) i32.add", ty.signature.len()).unwrap();
        }
        // Locals start at zero. Leave other values behind for the next frame.
        for (index, ty) in locals.iter().enumerate() {
            writeln!(wat, "(local.get {}) {} i32.add", first_local + index, to_i32(ty)).unwrap();
        }
        for (index, ty) in locals.iter().enumerate() {
            let value = if *ty == "v128" { "v128.const i64x2 -1 -1" } else { &format!("{ty}.const -1") };
            writeln!(wat, "(local.set {} ({value}))", first_local + index).unwrap();
        }
        if let Some(next) = &function.next {
            self.write_call(wat, next, "");
            if !next.tail || next.kind == CallKind::Test {
                wat.push_str("i32.add\n");
            }
        }
        wat.push_str(")\n");
    }

    fn write_call(&self, wat: &mut String, call: &Call, index: &str) {
        if let Some(entered) = call.dropped {
            // The first word of the memory is set, the second is zero.
            writeln!(wat, "(if (i32.load (i32.const {})) (then", if entered { 0 } else { 4 }).unwrap();
            self.write_call(wat, &Call { tail: false, dropped: None, ..*call }, index);
            wat.push_str("drop))\n");
        }
        let index =
            if call.constant_index || index.is_empty() { format!("(i32.const {})", call.index) } else { index.into() };
        if call.kind != CallKind::Test {
            for (index, ty) in self.types[call.ty].signature.iter().enumerate() {
                writeln!(wat, "{}", constant(value_type(*ty), call.argument + index as i32)).unwrap();
            }
            if let Some(reference) = self.types[call.ty].reference {
                writeln!(wat, "(ref.null $t{reference})").unwrap();
            }
        }
        let tail = if call.tail { "return_" } else { "" };
        let ty = call.ty;
        match call.kind {
            CallKind::Indirect => writeln!(wat, "{index} ({tail}call_indirect $table (type $t{ty}))"),
            CallKind::Indirect64 => {
                writeln!(wat, "(i64.extend_i32_u {index}) ({tail}call_indirect $table64 (type $t{ty}))")
            }
            CallKind::Reference => {
                writeln!(wat, "(ref.cast (ref null $t{ty}) (table.get $table {index})) {tail}call_ref $t{ty}")
            }
            CallKind::Test => writeln!(wat, "(ref.test (ref $t{ty}) (table.get $table {index}))"),
        }
        .unwrap();
    }

    fn library(&self) -> String {
        let size = self.table.len();
        let mut wat = String::from("(module\n(type (func (param f64) (result f64)))\n");
        wat += &self.type_section();
        writeln!(wat, "(table $table (export \"table\") {size} funcref)").unwrap();
        writeln!(wat, "(table $table64 (export \"table64\") i64 {size} funcref)").unwrap();
        self.write_instance(&mut wat, Home::Library);
        wat + ")"
    }

    fn main(&self) -> String {
        let size = self.table.len();
        let mut wat = String::from("(module\n");
        wat += &self.type_section();
        writeln!(wat, "(import \"library\" \"table\" (table $table {size} funcref))").unwrap();
        writeln!(wat, "(import \"library\" \"table64\" (table $table64 i64 {size} funcref))").unwrap();
        for (index, function) in self.functions.iter().enumerate() {
            let module = match function.home {
                Home::Library => "library",
                Home::Host => "host",
                Home::Main => continue,
            };
            writeln!(wat, "(import \"{module}\" \"f{index}\" (func $f{index} (type $t{})))", function.ty).unwrap();
        }
        self.write_instance(&mut wat, Home::Main);

        let mut elements = String::from("funcref");
        for element in &self.table {
            match element {
                Some(function) => write!(elements, " (ref.func $f{function})").unwrap(),
                None => elements.push_str(" (ref.null func)"),
            }
        }
        writeln!(wat, "(elem (table $table) (i32.const 0) {elements})").unwrap();
        writeln!(wat, "(elem (table $table64) (i64.const 0) {elements})").unwrap();

        for (index, call) in self.calls.iter().enumerate() {
            writeln!(wat, "(func (export \"call{index}\") (param $index i32) (result i32)").unwrap();
            self.write_call(&mut wat, call, "(local.get $index)");
            // The caller must see its own instance again.
            wat.push_str("(global.get $value) i32.add (i32.load (i32.const 0)) i32.add)\n");
        }
        wat + ")"
    }

    fn write_instance(&self, wat: &mut String, home: Home) {
        let value = instance_value(home) / 2;
        writeln!(wat, "(global $value i32 (i32.const {value}))").unwrap();
        writeln!(wat, "(memory 1) (data (i32.const 0) \"\\{value:02x}\")").unwrap();
        for index in (0..self.functions.len()).filter(|index| self.functions[*index].home == home) {
            self.write_function(wat, index);
        }
    }

    fn instantiate(&self, store: &mut Store) -> Result<ModuleInstance, Error> {
        let parse = |wat: String| {
            let wasm = wat::parse_str(&wat).unwrap_or_else(|error| panic!("{error}\n{wat}"));
            tinywasm::parse_bytes(&wasm).unwrap_or_else(|error| panic!("{error:?}\n{wat}"))
        };
        let library = ModuleInstance::instantiate(store, &parse(self.library()), None)?;
        let mut imports = Imports::new();
        imports.link_module("library", library)?;
        for (index, function) in self.functions.iter().enumerate().filter(|(_, function)| function.home == Home::Host) {
            let ty = FuncType::new(self.types[function.ty].signature, &[WasmType::I32]);
            let base = tag(index) + instance_value(Home::Host);
            let callback = move |_: FuncContext<'_>, arguments: &[WasmValue], results: &mut [WasmValue]| {
                results[0] = WasmValue::I32(base + arguments.iter().map(host_to_i32).sum::<i32>());
                Ok(())
            };
            imports.define("host", &format!("f{index}"), HostFunction::from_untyped(&ty, callback));
        }
        ModuleInstance::instantiate(store, &parse(self.main()), Some(&imports))
    }
}

impl Call {
    fn new(input: &CallInput, types: &[Type], functions: &[Function], table: &[Option<usize>], indices: usize) -> Self {
        let index = input.index as usize % indices;
        let ty = match (input.ty, table.get(index).copied().flatten()) {
            (CallType::Ancestor(steps), Some(function)) => {
                let ancestors = std::iter::successors(Some(functions[function].ty), |ty| types[*ty].supertype);
                ancestors.take(steps as usize + 1).last().unwrap()
            }
            (CallType::Any(ty) | CallType::Ancestor(ty), _) => ty as usize % types.len(),
        };
        Self {
            kind: input.kind,
            tail: input.tail,
            constant_index: input.constant_index,
            ty,
            index,
            argument: input.argument as i32,
            dropped: input.dropped,
        }
    }
}

fn build_types(input: &[TypeInput]) -> Option<Vec<Type>> {
    let input = &input[..input.len().min(MAX_TYPES)];
    let mut types: Vec<Type> = Vec::new();
    for (index, ty) in input.iter().enumerate() {
        let group = match types.last() {
            None => 0,
            Some(previous) => previous.group + !ty.joins_previous_group as usize,
        };
        let supertype = ty.supertype.and_then(|distance| {
            let end = index.saturating_sub(distance as usize % 8);
            types[..end].iter().rposition(|ty| !ty.is_final && ty.depth < MAX_DEPTH)
        });
        let (depth, signature, reference) = match supertype.map(|supertype| &types[supertype]) {
            Some(supertype) => (supertype.depth + 1, supertype.signature, supertype.reference),
            None => {
                let reference = ty.reference.filter(|_| index > 0).map(|target| target as usize % index);
                (0, SIGNATURES[ty.signature as usize % SIGNATURES.len()], reference)
            }
        };
        types.push(Type { group, is_final: ty.is_final, supertype, depth, signature, reference, canonical: (0, 0) });
    }

    // Groups are the same if their types are, with references inside the group taken by position.
    let mut groups = HashMap::new();
    let mut start = 0;
    while start < types.len() {
        let len = types[start..].iter().take_while(|ty| ty.group == types[start].group).count();
        let resolve = |target: Option<usize>| match target {
            Some(target) if target >= start => format!("rec {}", target - start),
            Some(target) => format!("{:?}", types[target].canonical),
            None => String::new(),
        };
        let key = types[start..start + len].iter().map(|ty| {
            format!("{} {:?} {} {}", ty.is_final, ty.signature, resolve(ty.supertype), resolve(ty.reference))
        });
        let key = key.collect::<Vec<_>>();
        let next = groups.len();
        let group = *groups.entry(key).or_insert(next);
        for (position, ty) in types[start..start + len].iter_mut().enumerate() {
            ty.canonical = (group, position);
        }
        start += len;
    }
    (!types.is_empty()).then_some(types)
}

fn tag(function: usize) -> i32 {
    (function as i32 + 1) * 10_000
}

/// The sum of the global and the memory cell that identify an instance.
fn instance_value(home: Home) -> i32 {
    match home {
        Home::Library => 22,
        Home::Main => 44,
        Home::Host => 66,
    }
}

fn value_type(ty: WasmType) -> &'static str {
    match ty {
        WasmType::I32 => "i32",
        WasmType::I64 => "i64",
        WasmType::F32 => "f32",
        WasmType::F64 => "f64",
        WasmType::V128 => "v128",
        WasmType::Ref(_) => unreachable!("references are separate"),
    }
}

fn to_i32(ty: &str) -> &'static str {
    match ty {
        "i64" => "i32.wrap_i64",
        "f32" => "i32.trunc_f32_s",
        "f64" => "i32.trunc_f64_s",
        "v128" => "i32x4.extract_lane 3",
        _ => "",
    }
}

fn constant(ty: &str, value: i32) -> String {
    match ty {
        "v128" => format!("(v128.const i32x4 0 0 0 {value})"),
        ty => format!("({ty}.const {value})"),
    }
}

fn host_to_i32(value: &WasmValue) -> i32 {
    match value {
        WasmValue::I32(value) => *value,
        WasmValue::I64(value) => *value as i32,
        WasmValue::F32(value) => *value as i32,
        WasmValue::F64(value) => *value as i32,
        WasmValue::V128(value) => i32::from_le_bytes(value[12..].try_into().unwrap()),
        WasmValue::Ref(_) => unreachable!("host functions take no references"),
    }
}

fuzz_target!(|input: Input| {
    let Some(program) = Program::new(&input) else { return };
    let mut store = Store::default();
    let instance = program.instantiate(&mut store).expect("instantiate");

    for (index, call) in program.calls.iter().enumerate() {
        let is_tail = call.tail && call.kind != CallKind::Test;
        let expected = program.expect_call(call);
        let expected = expected.map(|value| if is_tail { value } else { value + instance_value(Home::Main) });
        let expected = expected.map_err(Error::Trap);
        let function = instance.func::<i32, i32>(&store, &format!("call{index}")).expect("export");
        let context = || format!("call{index}\n{}\n{}", program.library(), program.main());

        let result = function.call(&mut store, call.index as i32);
        assert_eq!(result, expected, "uninterrupted {}", context());

        let mut execution = function.call_resumable(&mut store, call.index as i32).expect("start");
        let result = loop {
            match execution.resume_with_fuel(input.fuel as u32 + 1) {
                Ok(ExecProgress::Suspended) => {}
                Ok(ExecProgress::Completed(result)) => break Ok(result),
                Err(error) => break Err(error),
            }
        };
        drop(execution);
        assert_eq!(result, expected, "in slices {}", context());
    }
});
