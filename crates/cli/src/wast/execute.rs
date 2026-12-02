use std::collections::HashMap;
use std::panic::{self, AssertUnwindSafe};

#[cfg(feature = "log")]
use log::{debug, error};
use tinywasm::types::{MemoryType, RefType, RefValue, TableType, WasmType, WasmValue};
use tinywasm::{
    ExecProgress, Global, HostFunction, Imports, Memory, MemoryShared, Module, ModuleInstance, Store, Table,
};
use wast::QuoteWat;

use crate::error::{CliError, Result};

use super::convert::{ExpectedValue, convert_arguments};
use super::{TestFile, WastRunner};

#[cfg(not(feature = "log"))]
macro_rules! debug ( ($($tt:tt)*) => {{}} );
#[cfg(not(feature = "log"))]
macro_rules! error ( ($($tt:tt)*) => {{}} );

const TEST_FUEL_SLICE: u32 = 64 * 1024;
const TEST_MAX_SUSPENSIONS: u32 = 1000;
const ACCEPTED_MALFORMED_MESSAGES: &[&str] = &[
    // Older suites reject encodings that wasmparser accepts with the latest feature set.
    "integer representation too long",
    "zero byte expected",
    "zero flag expected",
    // The WAT encoder still accepts these forms rejected by the latest suite.
    "import after tag",
    "illegal escape",
];
const ACCEPTED_INVALID_MESSAGES: &[&str] = &["multiple memories", "multiple tables"];

struct Counter(i32);

#[derive(Default)]
struct ModuleRegistry {
    host_imports: Imports,
    definitions: HashMap<String, Module>,
    instances: HashMap<String, ModuleInstance>,
    registered: HashMap<String, ModuleInstance>,
    last_definition: Option<Module>,
    last_instance: Option<ModuleInstance>,
}

impl ModuleRegistry {
    fn define(&mut self, module: Module, name: Option<String>) {
        self.last_definition = Some(module.clone());
        if let Some(name) = name {
            self.definitions.insert(name, module);
        }
    }

    fn definition(&self, id: Option<wast::token::Id<'_>>) -> Option<&Module> {
        match id {
            Some(id) => self.definitions.get(id.name()),
            None => self.last_definition.as_ref(),
        }
    }

    fn update_last_instance(&mut self, instance: ModuleInstance, name: Option<String>) {
        self.last_instance = Some(instance.clone());
        if let Some(name) = name {
            self.instances.insert(name, instance);
        }
    }

    fn register(&mut self, name: String, id: Option<wast::token::Id<'_>>) -> bool {
        let Some(instance) = self.instance(id).cloned() else { return false };
        debug!("registering module: {name}");
        self.registered.insert(name, instance);
        true
    }

    fn instance(&self, id: Option<wast::token::Id<'_>>) -> Option<&ModuleInstance> {
        match id {
            Some(id) => self.registered.get(id.name()).or_else(|| self.instances.get(id.name())),
            None => self.last_instance.as_ref(),
        }
    }

    fn imports(&self) -> Result<Imports> {
        let mut imports = self.host_imports.clone();
        for (name, module) in &self.registered {
            imports.link_module(name, module.clone())?;
        }
        Ok(imports)
    }
}

impl WastRunner {
    fn add_tinywasm_imports(store: &mut Store, imports: &mut Imports) -> Result<()> {
        let bump = HostFunction::from(|_, value: i32| Ok(value.wrapping_add(1)));
        let reorder = HostFunction::from(|_, (first32, first64, last32, last64): (i32, i64, i32, i64)| {
            Ok((last64, last32, first64, first32))
        });
        let add_to_counter = HostFunction::from(|mut context, value: i32| {
            let counter = context.state_mut::<Counter>().expect("counter state");
            counter.0 = counter.0.wrapping_add(value);
            Ok(counter.0)
        });
        let init = HostFunction::from(|_, ()| Ok(())).instantiate(store)?.as_func_ref(store)?;
        let table = Table::try_new(store, TableType::new(RefType::FUNCREF, 3, None), init.into())?;
        let memory = Memory::try_new(store, MemoryType::default())?;

        imports
            .define("tinywasm", "bump", bump)
            .define("tinywasm", "reorder", reorder)
            .define("tinywasm", "add_to_counter", add_to_counter)
            .define("tinywasm", "table", table)
            .define("tinywasm", "memory_unbounded", memory);
        Ok(())
    }

    fn spectest_imports(store: &mut Store) -> Result<Imports> {
        let mut imports = Imports::new();

        let table = Table::try_new(store, TableType::new(RefType::FUNCREF, 10, Some(20)), RefValue::Null.into())?;
        let table64 = Table::try_new(store, TableType::new64(RefType::FUNCREF, 10, Some(20)), RefValue::Null.into())?;
        let memory =
            Memory::try_new(store, MemoryType::default().with_page_count_initial(1).with_page_count_max(Some(2)))?;
        let shared_memory =
            MemoryShared::try_new(MemoryType::default().with_page_count_initial(1).with_page_count_max(Some(2)))?;
        let global_i32 =
            Global::try_new(store, tinywasm::types::GlobalType::new(WasmType::I32, false), WasmValue::I32(666))?;
        let global_i64 =
            Global::try_new(store, tinywasm::types::GlobalType::new(WasmType::I64, false), WasmValue::I64(666))?;
        let global_f32 =
            Global::try_new(store, tinywasm::types::GlobalType::new(WasmType::F32, false), WasmValue::F32(666.6))?;
        let global_f64 =
            Global::try_new(store, tinywasm::types::GlobalType::new(WasmType::F64, false), WasmValue::F64(666.6))?;

        imports
            .define("spectest", "memory", memory)
            .define("spectest", "shared_memory", shared_memory)
            .define("spectest", "table", table)
            .define("spectest", "table64", table64)
            .define("spectest", "global_i32", global_i32)
            .define("spectest", "global_i64", global_i64)
            .define("spectest", "global_f32", global_f32)
            .define("spectest", "global_f64", global_f64)
            .define("spectest", "print", HostFunction::from(|_ctx: tinywasm::FuncContext, (): ()| Ok(())))
            .define("spectest", "print_i32", HostFunction::from(|_ctx: tinywasm::FuncContext, _arg: i32| Ok(())))
            .define("spectest", "print_i64", HostFunction::from(|_ctx: tinywasm::FuncContext, _arg: i64| Ok(())))
            .define("spectest", "print_f32", HostFunction::from(|_ctx: tinywasm::FuncContext, _arg: f32| Ok(())))
            .define("spectest", "print_f64", HostFunction::from(|_ctx: tinywasm::FuncContext, _arg: f64| Ok(())))
            .define(
                "spectest",
                "print_i32_f32",
                HostFunction::from(|_ctx: tinywasm::FuncContext, _args: (i32, f32)| Ok(())),
            )
            .define(
                "spectest",
                "print_f64_f64",
                HostFunction::from(|_ctx: tinywasm::FuncContext, _args: (f64, f64)| Ok(())),
            );

        Ok(imports)
    }

    fn instantiate_module(store: &mut Store, registry: &ModuleRegistry, module: &Module) -> Result<ModuleInstance> {
        let imports = registry.imports()?;
        Ok(ModuleInstance::instantiate(store, module, Some(&imports))?)
    }

    fn execute_assertion(
        exec: wast::WastExecute<'_>,
        store: &mut Store,
        registry: &ModuleRegistry,
        results: &mut Vec<WasmValue>,
        fuel_slice: u32,
    ) -> std::thread::Result<tinywasm::Result<()>> {
        catch_unwind_silent(|| {
            let invoke = match exec {
                wast::WastExecute::Wat(mut wat) => {
                    let module = tinywasm::parse_bytes(&wat.encode().expect("failed to encode module"))
                        .expect("failed to parse module");
                    let imports = registry.imports().unwrap();
                    ModuleInstance::instantiate(store, &module, Some(&imports))?;
                    return Ok(());
                }
                wast::WastExecute::Get { .. } => panic!("get not supported"),
                wast::WastExecute::Invoke(invoke) => invoke,
            };
            let module = registry.instance(invoke.module);
            let args = convert_arguments(store, invoke.args).map_err(|err| tinywasm::Error::Other(err.to_string()))?;
            exec_fn_instance(module, store, invoke.name, &args, results, fuel_slice)
        })
    }

    /// Execute a script and record its directive results.
    pub(super) fn run_file(&mut self, file: TestFile<'_>) -> Result<()> {
        let wast_raw = file.contents;
        let script_fuel = wast_raw.lines().next().and_then(|line| line.strip_prefix(";; tinywasm-fuel:"));
        let fuel_slice = match (self.fuel, script_fuel) {
            (Some(fuel), _) => fuel.get(),
            (None, Some(value)) => value
                .trim()
                .parse::<std::num::NonZeroU32>()
                .map_err(|source| CliError::InvalidFuelSlice { path: file.name.clone(), source })?
                .get(),
            (None, None) => TEST_FUEL_SLICE,
        };
        let mut lexer = wast::lexer::Lexer::new(wast_raw);
        lexer.allow_confusing_unicode(true);
        let buffer = wast::parser::ParseBuffer::new_with_lexer(lexer).map_err(CliError::ParseScript)?;
        let directives = wast::parser::parse::<wast::Wast<'_>>(&buffer).map_err(CliError::ParseScript)?.directives;

        let mut store = Store::default().with_state(Counter(40));
        let mut host_imports = Self::spectest_imports(&mut store)?;
        Self::add_tinywasm_imports(&mut store, &mut host_imports)?;
        let mut module_registry = ModuleRegistry { host_imports, ..ModuleRegistry::default() };
        let test_group = self.test_group(&file.name, &file.parent);
        let mut call_results = Vec::new();

        println!("running {} tests for group: {}", directives.len(), file.name);
        for (i, directive) in directives.into_iter().enumerate() {
            let span = directive.span();
            use wast::WastDirective::{
                AssertException, AssertExhaustion, AssertInvalid, AssertMalformed, AssertReturn, AssertTrap,
                AssertUnlinkable, Invoke, Module as Wat, ModuleDefinition, ModuleInstance as Instance, Register,
            };

            match directive {
                Register { span, name, module } => {
                    if !module_registry.register(name.to_string(), module) {
                        test_group.add_result(
                            format_args!("Register({i})"),
                            span.linecol_in(wast_raw),
                            Err("module instance to register was not found".into()),
                        );
                        continue;
                    }
                    test_group.add_result(format_args!("Register({i})"), span.linecol_in(wast_raw), Ok(()));
                }
                Wat(module) => {
                    let result = catch_unwind_silent(|| {
                        let (name, module) = parse_quote_module(module).expect("failed to parse module bytes");
                        let instance = Self::instantiate_module(&mut store, &module_registry, &module)
                            .expect("failed to instantiate module");
                        (name, instance)
                    })
                    .map_err(|e| CliError::Message(format!("failed to parse wat module: {}", try_downcast_panic(e))));

                    match &result {
                        Err(_err) => debug!("failed to parse module: {_err:?}"),
                        Ok((name, instance)) => module_registry.update_last_instance(instance.clone(), name.clone()),
                    };

                    test_group.add_result(format_args!("Wat({i})"), span.linecol_in(wast_raw), result.map(|_| ()));
                }
                ModuleDefinition(module) => {
                    let result =
                        catch_unwind_silent(|| parse_quote_module(module).expect("failed to parse module definition"))
                            .map_err(|err| {
                                CliError::Message(format!(
                                    "failed to parse module definition: {}",
                                    try_downcast_panic(err)
                                ))
                            });

                    if let Ok((name, module)) = &result {
                        module_registry.define(module.clone(), name.clone());
                    }

                    test_group.add_result(
                        format_args!("ModuleDefinition({i})"),
                        span.linecol_in(wast_raw),
                        result.map(|_| ()),
                    );
                }
                Instance { span, instance, module } => {
                    let name = instance.map(|id| id.name().to_string());
                    let result = catch_unwind_silent(|| {
                        let module = module_registry.definition(module).ok_or("module definition was not found")?;
                        Self::instantiate_module(&mut store, &module_registry, module)
                    })
                    .map_err(|err| {
                        CliError::Message(format!(
                            "failed to instantiate module definition: {}",
                            try_downcast_panic(err)
                        ))
                    })
                    .and_then(|result| result);

                    if let Ok(instance) = &result {
                        module_registry.update_last_instance(instance.clone(), name);
                    }
                    test_group.add_result(
                        format_args!("ModuleInstance({i})"),
                        span.linecol_in(wast_raw),
                        result.map(|_| ()),
                    );
                }
                AssertMalformed { span, mut module, message } => {
                    let Ok(encoded) = module.encode() else {
                        test_group.add_result(format_args!("AssertMalformed({i})"), span.linecol_in(wast_raw), Ok(()));
                        continue;
                    };
                    let parsed =
                        catch_unwind_silent(|| tinywasm::parse_bytes(&encoded)).is_ok_and(|result| result.is_ok());
                    test_group.add_result(
                        format_args!("AssertMalformed({i})"),
                        span.linecol_in(wast_raw),
                        if parsed && !ACCEPTED_MALFORMED_MESSAGES.contains(&message) {
                            Err(format!("expected module to be malformed: {message}").into())
                        } else {
                            Ok(())
                        },
                    );
                }
                AssertInvalid { span, mut module, message } => {
                    let parsed = catch_unwind_silent(move || tinywasm::parse_bytes(&module.encode().unwrap()))
                        .is_ok_and(|result| result.is_ok());
                    test_group.add_result(
                        format_args!("AssertInvalid({i})"),
                        span.linecol_in(wast_raw),
                        if parsed && !ACCEPTED_INVALID_MESSAGES.contains(&message) {
                            Err(format!("expected module to be invalid: {message}").into())
                        } else {
                            Ok(())
                        },
                    );
                }
                AssertExhaustion { call, message, span } => {
                    let module = module_registry.instance(call.module);
                    let args = convert_arguments(&mut store, call.args)?;
                    let res = catch_unwind_silent(|| {
                        exec_fn_instance(module, &mut store, call.name, &args, &mut call_results, fuel_slice)
                    });
                    let result = match res {
                        // Function entry can exhaust a value lane before the call-frame stack.
                        Ok(Err(tinywasm::Error::Trap(
                            tinywasm::Trap::CallStackOverflow | tinywasm::Trap::ValueStackOverflow,
                        ))) => Ok(()),
                        Ok(Err(tinywasm::Error::Trap(trap))) => {
                            Err(format!("expected stack exhaustion ({message}), got: {}", trap.message()).into())
                        }
                        _ => Err("expected trap".into()),
                    };
                    test_group.add_result(format_args!("AssertExhaustion({i})"), span.linecol_in(wast_raw), result);
                }
                AssertTrap { exec, message, span } => {
                    let outcome =
                        Self::execute_assertion(exec, &mut store, &module_registry, &mut call_results, fuel_slice);
                    let result = match outcome {
                        Err(err) => Err(format!("test panicked: {}", try_downcast_panic(err)).into()),
                        Ok(Err(tinywasm::Error::Trap(trap))) => {
                            let actual = trap.message();
                            if message.starts_with(actual) || actual.starts_with(message) {
                                Ok(())
                            } else {
                                Err(format!("expected trap: {message}, got: {actual}").into())
                            }
                        }
                        Ok(Err(err)) => Err(format!("expected trap, {message}, got: {err:?}").into()),
                        Ok(Ok(())) => Err(format!("expected trap {message}, got Ok").into()),
                    };
                    test_group.add_result(format_args!("AssertTrap({i})"), span.linecol_in(wast_raw), result);
                }
                AssertException { exec, span } => {
                    let outcome =
                        Self::execute_assertion(exec, &mut store, &module_registry, &mut call_results, fuel_slice);
                    let result = match outcome {
                        Err(err) => Err(format!("test panicked: {}", try_downcast_panic(err)).into()),
                        Ok(Err(tinywasm::Error::Exception(_))) => Ok(()),
                        Ok(Err(err)) => Err(format!("expected exception, got: {err:?}").into()),
                        Ok(Ok(())) => Err("expected exception, got Ok".into()),
                    };
                    test_group.add_result(format_args!("AssertException({i})"), span.linecol_in(wast_raw), result);
                }
                AssertUnlinkable { mut module, span, message } => {
                    let res = catch_unwind_silent(|| {
                        let module = tinywasm::parse_bytes(&module.encode().expect("failed to encode module"))
                            .expect("failed to parse module");
                        let imports = module_registry.imports().unwrap();
                        ModuleInstance::instantiate(&mut store, &module, Some(&imports))
                    });
                    let result = match res {
                        Err(err) => Err(format!("test panicked: {}", try_downcast_panic(err)).into()),
                        Ok(Err(tinywasm::Error::Linker(err))) => {
                            let actual = err.message();
                            if actual == "memory types incompatible"
                                && message != "incompatible import type"
                                && message != actual
                            {
                                Err(format!("expected linker error: {message}, got: {actual}").into())
                            } else {
                                Ok(())
                            }
                        }
                        Ok(Err(err)) => Err(format!("expected linker error, {message}, got: {err:?}").into()),
                        Ok(Ok(_)) => Err(format!("expected linker error {message}, got Ok").into()),
                    };
                    test_group.add_result(format_args!("AssertUnlinkable({i})"), span.linecol_in(wast_raw), result);
                }
                Invoke(invoke) => {
                    let name = invoke.name;
                    let res = catch_unwind_silent(|| -> Result<()> {
                        let args = convert_arguments(&mut store, invoke.args)?;
                        let module = module_registry.instance(invoke.module);
                        exec_fn_instance(module, &mut store, invoke.name, &args, &mut call_results, fuel_slice)
                            .inspect_err(|_err| error!("failed to execute function: {_err:?}"))?;
                        Ok(())
                    });
                    let res = res
                        .map_err(|e| CliError::Message(format!("test panicked: {}", try_downcast_panic(e))))
                        .and_then(|r| r);
                    test_group.add_result(format_args!("Invoke({name}-{i})"), span.linecol_in(wast_raw), res);
                }
                AssertReturn { span, exec, results } => {
                    let expected =
                        match results.into_iter().map(ExpectedValue::alternatives).collect::<Result<Vec<_>>>() {
                            Err(err) => {
                                test_group.add_result(
                                    format_args!("AssertReturn(unsupported-{i})"),
                                    span.linecol_in(wast_raw),
                                    Err(format!("failed to convert expected results: {err:?}").into()),
                                );
                                continue;
                            }
                            Ok(expected) => expected,
                        };

                    let invoke = match exec {
                        wast::WastExecute::Wat(_) => {
                            test_group.add_result(
                                format_args!("AssertReturn(unsupported-{i})"),
                                span.linecol_in(wast_raw),
                                Err("unsupported directive: wat not supported".into()),
                            );
                            continue;
                        }
                        wast::WastExecute::Get { module: module_id, global, .. } => {
                            let result = (|| -> Result<()> {
                                let module =
                                    module_registry.instance(module_id).ok_or("no module to get global from")?;
                                let value = module
                                    .global_get(&mut store, global)
                                    .map_err(|err| format!("failed to get global: {err:?}"))?;
                                if expected.iter().all(|choices| !choices.is_empty())
                                    && expected.first().is_some_and(|choices| {
                                        choices.iter().any(|choice| choice.matches(&value, &store, module))
                                    })
                                {
                                    Ok(())
                                } else {
                                    Err(format!("global value did not match any expected alternative: {value:?}")
                                        .into())
                                }
                            })();
                            let name = if result.is_ok() { global } else { "unsupported" };
                            test_group.add_result(
                                format_args!("AssertReturn({name}-{i})"),
                                span.linecol_in(wast_raw),
                                result,
                            );
                            continue;
                        }
                        wast::WastExecute::Invoke(invoke) => invoke,
                    };

                    let invoke_name = invoke.name;
                    let res = catch_unwind_silent(|| -> Result<()> {
                        let args = convert_arguments(&mut store, invoke.args)?;
                        let module = module_registry.instance(invoke.module).ok_or("module instance was not found")?;
                        exec_fn_instance(Some(module), &mut store, invoke.name, &args, &mut call_results, fuel_slice)
                            .inspect_err(|_err| error!("failed to execute function: {_err:?}"))?;
                        if expected.len() != call_results.len() {
                            return Err(
                                format!("expected {} results, got {}", expected.len(), call_results.len()).into()
                            );
                        }
                        if call_results.iter().zip(&expected).all(|(outcome, choices)| {
                            choices.iter().any(|choice| choice.matches(outcome, &store, module))
                        }) {
                            Ok(())
                        } else {
                            Err("results did not match any expected alternative".into())
                        }
                    });

                    let res = res
                        .map_err(|e| CliError::Message(format!("test panicked: {}", try_downcast_panic(e))))
                        .and_then(|r| r);
                    test_group.add_result(
                        format_args!("AssertReturn({invoke_name}-{i})"),
                        span.linecol_in(wast_raw),
                        res,
                    );
                }
                _ => test_group.add_result(
                    format_args!("Unknown({i})"),
                    span.linecol_in(wast_raw),
                    Err("unsupported directive".into()),
                ),
            }
        }

        Ok(())
    }
}

fn try_downcast_panic(panic: Box<dyn std::any::Any + Send>) -> String {
    let info = panic.downcast_ref::<panic::PanicHookInfo>().map(ToString::to_string);
    let info_string = panic.downcast_ref::<String>().cloned();
    let info_str = panic.downcast::<&str>().ok().map(|s| *s);
    info.unwrap_or_else(|| info_str.unwrap_or(&info_string.unwrap_or("unknown panic".to_owned())).to_string())
}

fn exec_fn_instance(
    instance: Option<&ModuleInstance>,
    store: &mut Store,
    name: &str,
    args: &[WasmValue],
    results: &mut Vec<WasmValue>,
    fuel_slice: u32,
) -> tinywasm::Result<()> {
    let Some(instance) = instance else {
        return Err(tinywasm::Error::Other("no instance found".to_string()));
    };
    let func = instance.func_untyped(store, name)?;
    results.clear();
    results.resize(func.ty(store)?.results().len(), WasmValue::I32(0));
    let mut exec = func.call_resumable(store, args, results)?;
    for _ in 0..TEST_MAX_SUSPENSIONS {
        if let ExecProgress::Completed(()) = exec.resume_with_fuel(fuel_slice)? {
            return Ok(());
        }
    }
    Err(tinywasm::Error::Other(format!(
        "testsuite execution exhausted {TEST_MAX_SUSPENSIONS} fuel slices of {fuel_slice} units"
    )))
}

fn catch_unwind_silent<R>(f: impl FnOnce() -> R) -> std::thread::Result<R> {
    let prev_hook = panic::take_hook();
    panic::set_hook(Box::new(|_| {}));
    let result = panic::catch_unwind(AssertUnwindSafe(f));
    panic::set_hook(prev_hook);
    result
}

fn encode_quote_wat(module: QuoteWat) -> (Option<String>, Vec<u8>) {
    match module {
        QuoteWat::QuoteModule(_, quoted_wat) => {
            let wat = quoted_wat
                .iter()
                .map(|(_, s)| std::str::from_utf8(s).expect("failed to convert wast to utf8"))
                .collect::<Vec<_>>()
                .join("\n");
            let lexer = wast::lexer::Lexer::new(&wat);
            let buf = wast::parser::ParseBuffer::new_with_lexer(lexer).expect("failed to create parse buffer");
            let mut wat_data = wast::parser::parse::<wast::Wat>(&buf).expect("failed to parse wat");
            (None, wat_data.encode().expect("failed to encode module"))
        }
        QuoteWat::Wat(mut wat) => {
            let wast::Wat::Module(ref module) = wat else { unimplemented!("Not supported") };
            (module.id.map(|id| id.name().to_string()), wat.encode().expect("failed to encode module"))
        }
        QuoteWat::QuoteComponent(..) => unimplemented!("components are not supported"),
    }
}

fn parse_quote_module(module: QuoteWat) -> std::result::Result<(Option<String>, Module), tinywasm::parser::ParseError> {
    let (name, bytes) = encode_quote_wat(module);
    Ok((name, tinywasm::parse_bytes(&bytes)?))
}
