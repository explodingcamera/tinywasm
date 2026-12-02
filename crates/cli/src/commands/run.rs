use bpaf::{Parser, ShellComp, any, construct, long, positional};
use tinywasm::engine::Config;
use tinywasm::types::{FuncType, WasmType, WasmValue};
use tinywasm::{Engine, ModuleInstance, StackConfig, Store};

use crate::error::Result;
use crate::load_module;

/// Options for running a module or invoking an export.
pub(crate) struct RunCommand {
    invoke: Option<String>,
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
        let module = positional("MODULE")
            .help("Module path, or `-` to read from stdin")
            .complete_shell(ShellComp::File { mask: None });
        let argument = positional::<String>("ARG").help("Arguments passed to the invoked Wasm function");
        // bpaf can tokenize negative numbers such as `-1` as short options.
        let negative =
            any("ARG", |value: String| (value.starts_with('-') && value.parse::<f64>().is_ok()).then_some(value))
                .hide();
        let args = construct!([argument, negative]).many();
        construct!(Self { invoke, module, args })
    }

    /// Run a module entrypoint or an exported function.
    pub(crate) fn run(self) -> Result<()> {
        let module_path = &self.module;
        let module = load_module(module_path, true)?;
        let mut store = Store::new(Engine::new(Self::engine_config()));
        let instance = ModuleInstance::instantiate_no_start(&mut store, &module, None)?;

        let Some(export) = self.invoke.as_deref() else {
            if instance.start_func(&store)?.is_some() {
                let _ = instance.start(&mut store)?;
                return Ok(());
            }

            let start = instance.func_untyped(&store, "_start").map_err(|_| {
            format!(
                "module has no start function or `_start` export. Use `tinywasm inspect {module_path}` or `tinywasm run --invoke <export> {module_path}`"
            )
        })?;
            start.call(&mut store, &[], &mut [])?;
            return Ok(());
        };

        if module.start_func.is_some() {
            let _ = instance.start(&mut store)?;
        }

        let func = instance.func_untyped(&store, export)?;
        let func_ty = func.ty(&store)?;
        let params = self.parse_values(func_ty)?;
        let mut results = vec![WasmValue::I32(0); func_ty.results().len()];
        func.call(&mut store, &params, &mut results)?;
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
        RunCommand { invoke: None, module: String::new(), args: values.iter().map(|value| (*value).into()).collect() }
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
