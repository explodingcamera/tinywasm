use bpaf::{Parser, ShellComp, any, construct, long, positional};
use tinywasm::engine::Config;
use tinywasm::types::{FuncType, WasmType, WasmValue};
use tinywasm::{Engine, Imports, Module, ModuleInstance, StackConfig, Store};
use tinywasm_wasi::p1::{self, WasiCtx};

use crate::error::{CliError, Result};
use crate::load_module;

/// Options for running a module or invoking an export.
pub(crate) struct RunCommand {
    invoke: Option<String>,
    dirs: Vec<(String, String)>,
    env: Vec<(String, String)>,
    module: String,
    args: Vec<String>,
}

impl RunCommand {
    /// Parse the arguments for this command.
    pub(crate) fn parser() -> impl Parser<Self> {
        let invoke = long("invoke")
            .help("Invoke a named export instead of the default entrypoint")
            .argument("EXPORT")
            .optional();
        let dirs = long("dir")
            .help("Share a host directory with a WASI guest")
            .argument::<String>("HOST[::GUEST]")
            .parse(|value| {
                let (host, guest) = value.split_once("::").unwrap_or((&value, &value));
                if host.is_empty() || guest.is_empty() {
                    return Err("expected HOST or HOST::GUEST");
                }
                Ok((host.to_owned(), guest.to_owned()))
            })
            .many();
        let env = long("env")
            .help("Set an environment variable for a WASI guest")
            .argument::<String>("NAME=VALUE")
            .parse(|value| {
                let (name, value) = value.split_once('=').ok_or("expected NAME=VALUE")?;
                if name.is_empty() {
                    return Err("expected a nonempty environment variable name");
                }
                Ok((name.to_owned(), value.to_owned()))
            })
            .many();
        let module = positional("MODULE")
            .help("Module path, or `-` to read from stdin")
            .complete_shell(ShellComp::File { mask: None });
        let argument = positional::<String>("ARG").help("Guest arguments or parameters for --invoke");
        // bpaf can tokenize negative numbers such as `-1` as short options.
        let negative =
            any("ARG", |value: String| (value.starts_with('-') && value.parse::<f64>().is_ok()).then_some(value))
                .hide();
        let args = construct!([argument, negative]).many();
        construct!(Self { invoke, dirs, env, module, args })
    }

    /// Run a module entrypoint or an exported function.
    pub(crate) fn run(self) -> Result<()> {
        let module = load_module(&self.module, true)?;
        let mut store = Store::new(Engine::new(Self::engine_config()));
        if !module.imports.iter().any(|import| import.module.as_ref() == "wasi_snapshot_preview1") {
            if !self.dirs.is_empty() || !self.env.is_empty() {
                return Err("--dir and --env require a WASI Preview 1 module".into());
            }
            return self.run_module(&module, &mut store, None);
        }

        let guest_args = if self.invoke.is_some() { &[] } else { self.args.as_slice() };
        let mut wasi = WasiCtx::new()
            .inherit_stdio()
            .with_args(core::iter::once(self.module.as_str()).chain(guest_args.iter().map(String::as_str)))?
            .with_env(self.env.iter().map(|(name, value)| (name.as_str(), value.as_str())))?;
        for (host, guest) in &self.dirs {
            wasi = wasi.preopen_dir(host, guest)?;
        }
        store = store.with_state(wasi);
        let result = self.run_module(&module, &mut store, Some(&p1::imports()));
        match store.state_mut::<WasiCtx>().and_then(WasiCtx::take_exit_status) {
            Some(0) => Ok(()),
            Some(status) => Err(CliError::WasiExit(status)),
            None => result,
        }
    }

    fn run_module(&self, module: &Module, store: &mut Store, wasi_imports: Option<&Imports>) -> Result<()> {
        let instance = ModuleInstance::instantiate_no_start(store, module, wasi_imports)?;
        let started = instance.start(store)?.is_some();
        let Some(export) = self.invoke.as_deref() else {
            if started && wasi_imports.is_none() {
                return Ok(());
            }
            match instance.func_untyped(store, "_start") {
                Ok(start) => start.call(store, &[], &mut [])?,
                Err(_) if started => {}
                Err(_) => {
                    let module_path = &self.module;
                    return Err(format!(
                        "module has no start function or `_start` export. Use `tinywasm inspect {module_path}` or `tinywasm run --invoke <export> {module_path}`"
                    ).into());
                }
            }
            return Ok(());
        };

        let func = instance.func_untyped(store, export)?;
        let func_ty = func.ty(store)?;
        let params = self.parse_values(func_ty)?;
        let mut results = vec![WasmValue::I32(0); func_ty.results().len()];
        func.call(store, &params, &mut results)?;
        match results.as_slice() {
            [] => {}
            [value] => println!("{value:?}"),
            values => println!("{values:?}"),
        }
        Ok(())
    }

    fn engine_config() -> Config {
        let mut config = Config::new();
        config.value_stack_32 = StackConfig::dynamic(1024, config.value_stack_32.max_size);
        config.value_stack_64 = StackConfig::dynamic(1024, config.value_stack_64.max_size);
        config.value_stack_128 = StackConfig::dynamic(256, config.value_stack_128.max_size);
        config.call_stack = StackConfig::dynamic(64, config.call_stack.max_size);
        config
    }

    fn parse_values(&self, ty: &FuncType) -> Result<Vec<WasmValue>> {
        let params = ty.params();
        if self.args.len() != params.len() {
            return Err(format!("wrong number of arguments: expected {}, got {}", params.len(), self.args.len()).into());
        }

        params.iter().zip(&self.args).enumerate().map(|(index, (&ty, value))| parse_value(index, ty, value)).collect()
    }
}

fn parse_value(index: usize, ty: WasmType, value: &str) -> Result<WasmValue> {
    let position = index + 1;
    let parsed = match ty {
        WasmType::I32 => value.parse::<i32>().map(WasmValue::from).map_err(|error| error.to_string()),
        WasmType::I64 => value.parse::<i64>().map(WasmValue::from).map_err(|error| error.to_string()),
        WasmType::F32 => value.parse::<f32>().map(WasmValue::from).map_err(|error| error.to_string()),
        WasmType::F64 => value.parse::<f64>().map(WasmValue::from).map_err(|error| error.to_string()),
        WasmType::V128 => {
            value.parse::<i128>().map(|v| WasmValue::V128(v.to_le_bytes())).map_err(|error| error.to_string())
        }
        WasmType::Ref(reference) => {
            return Err(format!(
                "unsupported CLI argument type at position {position}: {reference:?}; use the embedding API for reference values"
            ).into());
        }
    };
    parsed.map_err(|error| format!("failed to parse argument {position} as {ty:?} from `{value}`: {error}").into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_args(values: &[&str]) -> RunCommand {
        RunCommand {
            invoke: None,
            dirs: Vec::new(),
            env: Vec::new(),
            module: String::new(),
            args: values.iter().map(|value| (*value).into()).collect(),
        }
    }

    #[test]
    fn parses_numeric_args() {
        let ty = FuncType::new(&[WasmType::I32, WasmType::F64], &[WasmType::I32]);
        let parsed = run_args(&["1", "2.5"]).parse_values(&ty).unwrap();
        assert_eq!(parsed, vec![WasmValue::I32(1), WasmValue::F64(2.5)]);
    }

    #[test]
    fn rejects_wrong_arity() {
        let ty = FuncType::new(&[WasmType::I32], &[]);
        let err = run_args(&[]).parse_values(&ty).unwrap_err();
        assert!(err.to_string().contains("wrong number of arguments"));
    }

    #[test]
    fn builds_dynamic_stack_engine() {
        let config = RunCommand::engine_config();
        let defaults = Config::new();
        for (stack, default) in [
            (config.value_stack_32, defaults.value_stack_32),
            (config.value_stack_64, defaults.value_stack_64),
            (config.value_stack_128, defaults.value_stack_128),
            (config.call_stack, defaults.call_stack),
        ] {
            assert!(stack.dynamic);
            assert!(stack.initial_size < stack.max_size);
            assert_eq!(stack.max_size, default.max_size);
        }
    }
}
