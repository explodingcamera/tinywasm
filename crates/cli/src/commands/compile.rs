use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::Path;

use bpaf::{Parser, ShellComp, construct, positional, short};

use crate::error::{CliError, Result};
use crate::load_module;

/// Options for compiling a module to an archive.
pub(crate) struct CompileCommand {
    output: Option<String>,
    force: bool,
    input: String,
}

impl CompileCommand {
    /// Parse the arguments for this command.
    pub(crate) fn parser() -> impl Parser<Self> {
        let output = short('o')
            .long("output")
            .help("Output path, or `-` to write to stdout")
            .argument("OUTPUT")
            .complete_shell(ShellComp::File { mask: None })
            .optional();
        let force = short('f').long("force").help("Overwrite the output file if it already exists").switch();
        let input = positional("INPUT")
            .help("Input module path, or `-` to read from stdin")
            .complete_shell(ShellComp::File { mask: None });
        construct!(Self { output, force, input })
    }

    /// Compile and write a TinyWasm archive.
    pub(crate) fn run(self) -> Result<()> {
        let module = load_module(&self.input, false)?;
        let twasm = module.serialize_twasm().map_err(CliError::WriteArchive)?;
        let output = match self.output {
            Some(output) => output,
            None if self.input == "-" => return Err("--output is required when compiling from stdin".into()),
            None => Path::new(&self.input).with_extension("twasm").to_string_lossy().into_owned(),
        };

        if output == "-" {
            let mut stdout = io::stdout().lock();
            return stdout
                .write_all(&twasm)
                .and_then(|()| stdout.flush())
                .map_err(|source| CliError::WriteOutput { path: output, source });
        }

        let mut file = match OpenOptions::new()
            .write(true)
            .create(self.force)
            .truncate(self.force)
            .create_new(!self.force)
            .open(&output)
        {
            Ok(file) => file,
            Err(error) if !self.force && error.kind() == io::ErrorKind::AlreadyExists => {
                return Err(format!("output file already exists: {output}; pass --force to overwrite").into());
            }
            Err(source) => return Err(CliError::WriteOutput { path: output, source }),
        };
        file.write_all(&twasm).map_err(|source| CliError::WriteOutput { path: output, source })
    }
}
