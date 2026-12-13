use super::{FunctionCode, FunctionCompiler, FunctionContext, FunctionValidation, ModuleMetadata};
use crate::{ParseError, ParserOptions, Result};
use alloc::vec::Vec;
use core::ops::Range;
use tinywasm_types::{Shared, ValueCounts};

pub(crate) enum FunctionBodyInput<'a> {
    Borrowed(wasmparser::FunctionBody<'a>),
    Owned(OwnedFunctionBody),
}

impl FunctionBodyInput<'_> {
    fn len(&self) -> usize {
        match self {
            Self::Borrowed(func) => func.as_bytes().len(),
            Self::Owned(body) => body.body_range.len(),
        }
    }
}

pub(crate) struct OwnedFunctionBody {
    // Queued functions share one copy of the streamed code section.
    pub section_bytes: Shared<[u8]>,
    pub body_range: Range<usize>,
    pub body_offset: u64,
}

pub(crate) struct PendingFunction<'a> {
    pub ordinal: usize,
    pub results: ValueCounts,
    pub func_to_validate: Option<FunctionValidation>,
    pub ty_idx: u32,
    pub body: FunctionBodyInput<'a>,
}

const MIN_FUNCTIONS: usize = 8;
const MIN_CODE_SECTION_BYTES: usize = 16 * 1024;
const MIN_FUNCTION_BODY_BYTES: usize = 16;
const MIN_FUNCTIONS_PER_WORKER: usize = 4;
const MAX_WORKERS: usize = 12;

pub(crate) fn should_use_parallel(options: &ParserOptions, num_functions: usize, code_section_bytes: usize) -> bool {
    num_functions >= MIN_FUNCTIONS
        && code_section_bytes >= MIN_CODE_SECTION_BYTES
        && code_section_bytes / num_functions >= MIN_FUNCTION_BODY_BYTES
        && worker_count(options, num_functions) > 1
}

fn worker_count(options: &ParserOptions, num_functions: usize) -> usize {
    let requested =
        options.threads().unwrap_or_else(|| std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1)).max(1);
    requested.min(MAX_WORKERS).min(num_functions.div_ceil(MIN_FUNCTIONS_PER_WORKER)).max(1)
}

fn compile_chunk(
    jobs: Vec<PendingFunction<'_>>,
    metadata: &ModuleMetadata,
    options: &ParserOptions,
    imported_func_count: usize,
) -> Result<Vec<FunctionCode>> {
    let mut compiler = FunctionCompiler::default();
    let mut codes = Vec::with_capacity(jobs.len());

    for job in jobs {
        let context = FunctionContext {
            ty_idx: job.ty_idx,
            self_func_addr: imported_func_count
                .checked_add(job.ordinal)
                .and_then(|idx| u32::try_from(idx).ok())
                .ok_or(ParseError::Other("function index is too large"))?,
            imported_func_count: imported_func_count as u32,
            function_results: job.results,
        };
        let body = match job.body {
            FunctionBodyInput::Borrowed(func) => func,
            FunctionBodyInput::Owned(ref body) => {
                let reader =
                    wasmparser::BinaryReader::new(&body.section_bytes[body.body_range.clone()], body.body_offset);
                wasmparser::FunctionBody::new(reader)
            }
        };
        let code = compiler.compile(body, job.func_to_validate, metadata, context, options)?;
        codes.push(code);
    }

    Ok(codes)
}

pub(crate) fn compile_pending(
    pending: Vec<PendingFunction<'_>>,
    metadata: &ModuleMetadata,
    options: &ParserOptions,
    imported_func_count: usize,
) -> Result<Vec<FunctionCode>> {
    let num_workers = worker_count(options, pending.len());
    if num_workers == 1 {
        return compile_chunk(pending, metadata, options, imported_func_count);
    }
    let code_count = pending.len();
    let chunk_size = pending.len().div_ceil(num_workers);
    let chunk_bytes = pending.iter().map(|job| job.body.len()).sum::<usize>().div_ceil(num_workers);
    std::thread::scope(|scope| {
        let mut jobs = pending.into_iter();
        let mut handles = Vec::with_capacity(num_workers);
        while let Some(first) = jobs.next() {
            let mut chunk = Vec::with_capacity(chunk_size);
            let mut bytes = first.body.len();
            chunk.push(first);
            while bytes < chunk_bytes
                && let Some(job) = jobs.next()
            {
                bytes += job.body.len();
                chunk.push(job);
            }
            handles.push(scope.spawn(move || compile_chunk(chunk, metadata, options, imported_func_count)));
        }

        let mut codes = Vec::with_capacity(code_count);
        for handle in handles {
            let chunk = handle.join().map_err(|_| ParseError::Other("worker thread panicked"))??;
            codes.extend(chunk);
        }
        Ok(codes)
    })
}
