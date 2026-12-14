use std::fmt;

use bpaf::{Parser, ShellComp, positional};
use owo_colors::Style;
use tinywasm::types::{ExportType, ImportType};

use crate::error::Result;
use crate::{load_module, stdout_style};

/// Input for inspecting a module.
pub(crate) struct InspectCommand {
    module: String,
}

impl InspectCommand {
    /// Parse the arguments for this command.
    pub(crate) fn parser() -> impl Parser<Self> {
        positional("MODULE")
            .help("Module path, or `-` to read from stdin")
            .complete_shell(ShellComp::File { mask: None })
            .map(|module| Self { module })
    }

    /// Print a module's imports and exports.
    pub(crate) fn run(self) -> Result<()> {
        let module = load_module(&self.module, true)?;

        let bold = stdout_style(Style::new().bold());
        let blue = stdout_style(Style::new().blue());
        let cyan = stdout_style(Style::new().cyan());
        let green = stdout_style(Style::new().green());
        let yellow = stdout_style(Style::new().yellow());

        println!("{}", bold.style("Imports"));
        let mut imports = module.imports().peekable();
        if imports.peek().is_none() {
            println!("  {}", yellow.style("(none)"));
        }
        for import in imports {
            println!(
                "  {}.{}: {}",
                blue.style(import.module),
                cyan.style(import.name),
                yellow.style(Signature(import.ty))
            );
        }

        println!();
        println!("{}", bold.style("Exports"));
        let mut exports = module.exports().peekable();
        if exports.peek().is_none() {
            println!("  {}", yellow.style("(none)"));
        }
        for export in exports {
            println!("  {}: {}", green.style(export.name), yellow.style(Signature(export.ty)));
        }

        Ok(())
    }
}

struct Signature<T>(T);

macro_rules! display_signature {
    ($ty:ident) => {
        impl fmt::Display for Signature<$ty<'_>> {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                match &self.0 {
                    $ty::Func(ty) | $ty::Tag(ty) => {
                        let kind = if matches!(self.0, $ty::Func(_)) { "func" } else { "tag" };
                        write!(f, "{kind} {:?}", ty.params())?;
                        if !ty.results().is_empty() {
                            write!(f, " -> {:?}", ty.results())?;
                        }
                        Ok(())
                    }
                    $ty::Global(ty) => {
                        let mutability = if ty.mutable { "mut" } else { "const" };
                        write!(f, "global[{mutability} {:?}]", ty.ty)
                    }
                    $ty::Memory(ty) => {
                        write!(f, "memory[{:?}] initial={}", ty.arch(), ty.page_count_initial())?;
                        if let Some(max) = ty.page_count_max_declared() {
                            write!(f, " max={max}")?;
                        }
                        write!(f, " page_size={}", ty.page_size())?;
                        if ty.shared() {
                            f.write_str(" shared")?;
                        }
                        Ok(())
                    }
                    $ty::Table(ty) => {
                        write!(f, "table[{:?} {:?}] initial={}", ty.arch(), ty.element_type, ty.size_initial)?;
                        if let Some(max) = ty.size_max {
                            write!(f, " max={max}")?;
                        }
                        Ok(())
                    }
                }
            }
        }
    };
}

display_signature!(ImportType);
display_signature!(ExportType);
