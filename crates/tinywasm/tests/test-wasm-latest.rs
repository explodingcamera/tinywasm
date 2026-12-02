mod setup;

use tinywasm_cli::error::CliError;
use wasm_testsuite::data::{SpecVersion, spec};

fn main() -> Result<(), CliError> {
    setup::run(spec(&SpecVersion::Latest))
}
