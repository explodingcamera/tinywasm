use super::{FunctionCode, FunctionCompiler, FunctionContext, FunctionValidation, ModuleMetadata};
use crate::{ParseError, ParserOptions, Result};
use alloc::vec::Vec;
use tinywasm_types::ValueCounts;

pub(crate) struct PendingFunction<'a> {
    pub ordinal: usize,
    pub results: ValueCounts,
    pub func_to_validate: Option<FunctionValidation>,
    pub ty_idx: u32,
    pub body: wasmparser::FunctionBody<'a>,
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
        let code = compiler.compile(job.body, job.func_to_validate, metadata, context, options)?;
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
    let (mut remaining_bytes, largest_body) =
        pending.iter().map(|job| job.body.as_bytes().len()).fold((0, 0), |(sum, max), len| (sum + len, max.max(len)));
    let chunk_bytes = remaining_bytes.div_ceil(num_workers);
    // Keep the original grouping for small or evenly sized bodies.
    let rebalance = chunk_bytes >= MIN_CODE_SECTION_BYTES && largest_body > chunk_bytes / 2;
    std::thread::scope(|scope| {
        let mut jobs = pending.into_iter();
        let mut handles = Vec::with_capacity(num_workers);
        while let Some(first) = jobs.next() {
            let workers_left = num_workers - handles.len();
            let target = if rebalance { remaining_bytes.div_ceil(workers_left) } else { chunk_bytes };
            let mut chunk = Vec::with_capacity(chunk_size);
            let mut bytes = first.body.as_bytes().len();
            chunk.push(first);
            while workers_left == 1 || bytes < target {
                // Leave the next body for another worker if it would overshoot by more.
                if rebalance
                    && workers_left > 1
                    && let Some(next) = jobs.as_slice().first()
                    && (bytes + next.body.as_bytes().len()).abs_diff(target) > target - bytes
                {
                    break;
                }
                let Some(job) = jobs.next() else { break };
                bytes += job.body.as_bytes().len();
                chunk.push(job);
            }
            remaining_bytes -= bytes;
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
