use std::collections::BTreeMap;

use bpaf::{Parser, ShellComp, positional};
use owo_colors::Style;
use tinywasm::types::{ExternalKind, ImportKind};

use crate::error::Result;
use crate::{load_module, stdout_style};

/// Input for dumping a module's lowered instructions.
pub(crate) struct DumpCommand {
    module: String,
}

impl DumpCommand {
    /// Parse the arguments for this command.
    pub(crate) fn parser() -> impl Parser<Self> {
        positional("MODULE")
            .help("Module path, or `-` to read from stdin")
            .complete_shell(ShellComp::File { mask: None })
            .map(|module| Self { module })
    }

    /// Dump a module's lowered instructions.
    pub(crate) fn run(self) -> Result<()> {
        let module = load_module(&self.module, true)?;

        let imported_func_count =
            module.imports.iter().filter(|import| matches!(import.kind, ImportKind::Function(_))).count() as u32;
        let mut exports_by_function = BTreeMap::<_, Vec<_>>::new();
        for export in module.exports.iter() {
            if export.kind == ExternalKind::Func {
                exports_by_function.entry(export.index).or_default().push(export.name.as_ref());
            }
        }
        let header_style = stdout_style(Style::new().blue().bold());
        let gray = stdout_style(Style::new().bright_black());
        let cyan = stdout_style(Style::new().cyan());

        for (func_idx, func) in module.funcs.iter().enumerate() {
            let global_idx = imported_func_count + func_idx as u32;

            let header = format_args!("func[{func_idx}]");
            let header = header_style.style(header);
            if let Some(exports) = exports_by_function.get(&global_idx) {
                println!("{header} {}{}", gray.style("exports="), cyan.style(format_args!("{exports:?}")));
            } else {
                println!("{header}");
            }

            for (ip, instr) in func.instructions.iter().enumerate() {
                println!("  {}: {instr:?}", gray.style(format_args!("{ip:04}")));
            }
            println!();
        }

        Ok(())
    }
}
