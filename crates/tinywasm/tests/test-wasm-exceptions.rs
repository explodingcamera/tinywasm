mod setup;

use tinywasm_cli::error::CliError;
use wasm_testsuite::data::{Proposal, proposal};

fn main() -> Result<(), CliError> {
    setup::run(proposal(&Proposal::ExceptionHandling))
}
