use tinywasm_cli::cli::Cli;
use tinywasm_cli::error::CliError;

fn main() -> Result<(), CliError> {
    match Cli::parse().run() {
        Err(CliError::WasiExit(status)) => std::process::exit(status as i32),
        result => result,
    }
}
