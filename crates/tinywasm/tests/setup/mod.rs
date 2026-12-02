use tinywasm_cli::error::CliError;
use tinywasm_cli::wast::{TestFile, WastRunner};

/// Run fixtures supplied by `wasm-testsuite`.
pub(super) fn run<'a>(files: impl IntoIterator<Item = wasm_testsuite::data::TestFile<'a>>) -> Result<(), CliError> {
    WastRunner::new().run_files(files.into_iter().map(|file| TestFile {
        name: file.name().into(),
        parent: file.parent().into(),
        contents: file.raw(),
    }))
}
