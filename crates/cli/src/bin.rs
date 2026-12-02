use tinywasm_cli::cli::Cli;
use tinywasm_cli::error::CliError;

fn main() -> Result<(), CliError> {
    Cli::parse().run()
}
