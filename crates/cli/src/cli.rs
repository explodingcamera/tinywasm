use bpaf::{OptionParser, Parser, construct, long};

#[cfg(feature = "wast")]
use crate::commands::WastCommand;
use crate::commands::{CompileCommand, CompletionCommand, DumpCommand, InspectCommand, RunCommand};
use crate::error::Result;

pub struct Cli {
    #[cfg(feature = "log")]
    log_level: log::LevelFilter,
    command: Commands,
}

enum Commands {
    Compile(CompileCommand),
    Completion(CompletionCommand),
    Dump(DumpCommand),
    Inspect(InspectCommand),
    Run(RunCommand),
    #[cfg(feature = "wast")]
    Wast(WastCommand),
}

impl Cli {
    /// Parse the process arguments and initialize logging when enabled.
    pub fn parse() -> Self {
        let cli = Self::options().run();
        #[cfg(feature = "log")]
        env_logger::Builder::new().filter_level(cli.log_level).init();
        cli
    }

    /// Run the parsed command. bpaf prints the completion script and exits for `completion`.
    pub fn run(self) -> Result<()> {
        match self.command {
            Commands::Run(command) => command.run(),
            Commands::Compile(command) => command.run(),
            Commands::Dump(command) => command.run(),
            Commands::Inspect(command) => command.run(),
            #[cfg(feature = "wast")]
            Commands::Wast(command) => command.run(),
            Commands::Completion(command) => command.run(),
        }
    }

    /// Build the parser used for command-line arguments and shell completions.
    pub(crate) fn options() -> OptionParser<Self> {
        let run = RunCommand::parser().to_options().descr("Run a module").command("run").map(Commands::Run);
        let implicit_run = RunCommand::parser().map(Commands::Run);
        let compile = CompileCommand::parser()
            .to_options()
            .descr("Compile a Wasm/WAT module to a .twasm archive")
            .command("compile")
            .map(Commands::Compile);
        let dump = DumpCommand::parser()
            .to_options()
            .descr("Dump lowered TinyWasm bytecode")
            .command("dump")
            .map(Commands::Dump);
        let inspect = InspectCommand::parser()
            .to_options()
            .descr("Inspect imports and exports")
            .command("inspect")
            .map(Commands::Inspect);
        let completion = CompletionCommand::parser()
            .to_options()
            .descr("Generate shell completions")
            .command("completion")
            .map(Commands::Completion);
        #[cfg(feature = "wast")]
        let wast = WastCommand::parser()
            .to_options()
            .descr("Execute WebAssembly spec scripts (.wast)")
            .command("wast")
            .map(Commands::Wast);

        #[cfg(feature = "wast")]
        let command = construct!([run, implicit_run, compile, dump, inspect, completion, wast]);
        #[cfg(not(feature = "wast"))]
        let command = construct!([run, implicit_run, compile, dump, inspect, completion]);

        #[cfg(feature = "log")]
        let parser = {
            let log_level = long("log-level")
                .help("Logging verbosity: trace, debug, info (default), warn, or error")
                .argument::<String>("LEVEL")
                .parse(|level| match level.as_str() {
                    "trace" => Ok(log::LevelFilter::Trace),
                    "debug" => Ok(log::LevelFilter::Debug),
                    "info" => Ok(log::LevelFilter::Info),
                    "warn" => Ok(log::LevelFilter::Warn),
                    "error" => Ok(log::LevelFilter::Error),
                    _ => Err("expected trace, debug, info, warn, or error"),
                })
                .fallback(log::LevelFilter::Info);
            construct!(Self { log_level, command })
        };
        #[cfg(not(feature = "log"))]
        let parser = construct!(Self { command });

        parser.to_options().descr("TinyWasm CLI").version(env!("CARGO_PKG_VERSION")).fallback_to_usage()
    }
}
