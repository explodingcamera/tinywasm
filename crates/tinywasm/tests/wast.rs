use std::path::Path;

use tinywasm_cli::error::CliError;
use tinywasm_cli::wast::{TestFile, WastRunner};
use wasm_testsuite::data::{Proposal, SpecVersion, proposal, spec};

const SUPPLEMENTAL_PROPOSALS: &[Proposal] = &[
    Proposal::Annotations,
    Proposal::BulkMemoryOperations,
    Proposal::CompactImportSection,
    Proposal::CustomPageSizes,
    Proposal::ExceptionHandling,
    Proposal::ExtendedConst,
    Proposal::FunctionReferences,
    Proposal::GC,
    Proposal::Memory64,
    Proposal::MultiMemory,
    Proposal::MultiValue,
    Proposal::NontrappingFloatToIntConversions,
    Proposal::RelaxedSimd,
    Proposal::SignExtensionOps,
    Proposal::Simd,
    Proposal::TailCall,
    Proposal::Threads,
    Proposal::WideArithmetic,
];

fn main() -> Result<(), CliError> {
    let mut args = std::env::args().skip(1);
    let suite = args.next();
    let file = args.next();
    if (file.is_some() && suite.as_deref() != Some("local")) || args.next().is_some() {
        return Err("usage: cargo test-wast [local [<file>]|latest|v1|v2|v3|<proposal>]".into());
    }

    match suite.as_deref() {
        None => {
            let upstream = run(spec(SpecVersion::Latest).chain(SUPPLEMENTAL_PROPOSALS.iter().flat_map(proposal)));
            let local = run_local(None);
            upstream.and(local)
        }
        Some("local") => run_local(file.as_deref()),
        Some("latest") => run(spec(SpecVersion::Latest)),
        Some("v1") => run(spec(SpecVersion::V1)),
        Some("v2") => run(spec(SpecVersion::V2)),
        Some("v3") => run(spec(SpecVersion::V3)),
        Some(name) => {
            let suite = name.parse::<Proposal>().map_err(|()| format!("unknown WebAssembly suite: {name}"))?;
            run(proposal(suite))
        }
    }
}

fn run_local(file: Option<&str>) -> Result<(), CliError> {
    let path = Path::new("tests/wast").join(file.unwrap_or_default());
    WastRunner::new().run_paths(&[path])
}

fn run(files: impl IntoIterator<Item = wasm_testsuite::data::TestFile<'static>>) -> Result<(), CliError> {
    WastRunner::new().run_files(files.into_iter().map(|file| {
        let path = format!("{}/{}", file.parent, file.name);
        TestFile { name: path.clone(), parent: path, contents: file.contents }
    }))
}
