use std::num::NonZeroU32;
use std::path::PathBuf;

use bpaf::{Parser, ShellComp, construct, long, positional};

use crate::error::Result;
use crate::wast::WastRunner;

/// Files and directories to run as WebAssembly spec scripts.
pub(crate) struct WastCommand {
    fuel: Option<NonZeroU32>,
    paths: Vec<PathBuf>,
}

impl WastCommand {
    /// Parse the script paths.
    pub(crate) fn parser() -> impl Parser<Self> {
        let fuel = long("fuel")
            .help("Fuel per resume, overriding the script setting and the default")
            .argument("UNITS")
            .optional();
        let paths = positional("PATH")
            .help("WAST files or directories containing .wast files")
            .complete_shell(ShellComp::File { mask: None })
            .some("expected at least one WAST file or directory");
        construct!(Self { fuel, paths })
    }

    /// Run the requested scripts and report their results.
    pub(crate) fn run(self) -> Result<()> {
        WastRunner::new().with_fuel(self.fuel).run_paths(&self.paths)
    }
}
