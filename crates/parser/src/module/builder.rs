use super::{Validator, sections};
#[cfg(parallel_parser)]
use crate::compiler::{FunctionValidation, parallel};
use crate::{
    ParseError, ParseLimitKind, ParserOptions, Result, SectionKind, TypeKind,
    compiler::{FunctionCode, FunctionCompiler, FunctionContext, ModuleMetadata},
    log::debug,
    types::{convert_heap_type, convert_rec_group},
};
use alloc::{boxed::Box, vec::Vec};
use core::marker::PhantomData;
use core::ops::Range;
use tinywasm_types::*;
use wasmparser::Payload;

/// Assembles a module from parsed payloads and compiled function bodies.
#[derive(Default)]
pub(crate) struct ModuleBuilder<'a> {
    compiler: FunctionCompiler,
    compiler_metadata: Option<ModuleMetadata>,

    marker: PhantomData<&'a [u8]>,

    pub(crate) start_func: Option<u32>,
    pub(crate) types: TypeSection,
    pub(crate) code_type_addrs: Box<[u32]>,
    code_results: Box<[ValueCounts]>,
    pub(crate) exports: Shared<[Export]>,
    code: Vec<FunctionCode>,
    pub(crate) globals: Box<[Global]>,
    pub(crate) tables: Box<[TableDefinition]>,
    pub(crate) memory_types: Box<[MemoryType]>,
    pub(crate) tags: Box<[TagType]>,
    pub(crate) imports: Box<[Import]>,
    pub(crate) data: Box<[Data]>,
    pub(crate) elements: Box<[Element]>,
    pub(crate) end_reached: bool,
    imported_func_count: usize,
    global_types: Vec<WasmType>,

    #[cfg(parallel_parser)]
    pending_functions: Option<Vec<parallel::PendingFunction<'a>>>,
}

impl<'a> ModuleBuilder<'a> {
    fn prepare_compiler_metadata(&mut self) {
        if self.compiler_metadata.is_none() {
            self.compiler_metadata = Some(ModuleMetadata::new(
                &self.types,
                &self.code_type_addrs,
                &self.imports,
                &self.globals,
                &self.memory_types,
                &self.tables,
                &self.tags,
            ));
        }
    }

    /// Validates and adds a module payload outside the code section.
    pub(crate) fn add_payload(
        &mut self,
        payload: Payload<'_>,
        validator: Option<&mut Validator>,
        options: &ParserOptions,
    ) -> Result<()> {
        #[cfg(feature = "validate")]
        let mut validator = validator;
        #[cfg(not(feature = "validate"))]
        let _ = validator;
        match payload {
            Payload::Version { num: _num, encoding, range: _range } => {
                #[cfg(feature = "validate")]
                if let Some(validator) = validator.as_mut() {
                    validator.version(_num, encoding, &_range)?;
                }
                if let wasmparser::Encoding::Component = encoding {
                    return Err(ParseError::InvalidEncoding(encoding));
                }
            }
            Payload::StartSection { func, range } => {
                #[cfg(feature = "validate")]
                if let Some(validator) = validator.as_mut() {
                    validator.start_section(func, &range)?;
                }
                #[cfg(not(feature = "validate"))]
                let _ = range;
                self.start_func = Some(func);
            }
            Payload::TypeSection(reader) => {
                options.limits.check(ParseLimitKind::SectionItems, reader.count() as usize)?;
                #[cfg(feature = "validate")]
                if let Some(validator) = validator.as_mut() {
                    validator.type_section(&reader)?;
                }
                let mut types = Vec::with_capacity(reader.count() as usize);
                let mut rec_group_lengths = Vec::with_capacity(reader.count() as usize);
                for group in reader {
                    let group = group?;
                    let expanded = types
                        .len()
                        .checked_add(group.types().len())
                        .ok_or(ParseError::Other("type section item count overflow"))?;
                    options.limits.check(ParseLimitKind::SectionItems, expanded)?;
                    let group_start =
                        u32::try_from(types.len()).map_err(|_| ParseError::Other("type section is too large"))?;
                    let group_len = convert_rec_group(group, group_start, &mut types)?;
                    rec_group_lengths.push(group_len);
                }
                self.types = TypeSection {
                    types: types.into_boxed_slice(),
                    rec_group_lengths: rec_group_lengths.into_boxed_slice(),
                };
            }
            Payload::GlobalSection(reader) => {
                options.limits.check(ParseLimitKind::SectionItems, reader.count() as usize)?;
                #[cfg(feature = "validate")]
                if let Some(validator) = validator.as_mut() {
                    validator.global_section(&reader)?;
                }
                self.globals = sections::convert_globals(reader, &mut self.global_types)?;
            }
            Payload::TableSection(reader) => {
                options.limits.check(ParseLimitKind::SectionItems, reader.count() as usize)?;
                #[cfg(feature = "validate")]
                if let Some(validator) = validator.as_mut() {
                    validator.table_section(&reader)?;
                }
                let mut tables = Vec::with_capacity(reader.count() as usize);
                for table in reader {
                    let table = table?;
                    let element_type = convert_heap_type(
                        table.ty.element_type.heap_type(),
                        table.ty.element_type.is_nullable(),
                        None,
                    )?;
                    let ty = if table.ty.table64 {
                        TableType::new64(element_type, table.ty.initial, table.ty.maximum)
                    } else {
                        TableType::new(element_type, table.ty.initial, table.ty.maximum)
                    };
                    let init = match table.init {
                        wasmparser::TableInit::RefNull => None,
                        wasmparser::TableInit::Expr(expr) => {
                            Some(sections::lower_const_expr(expr, &self.global_types)?)
                        }
                    };
                    tables.push(TableDefinition { ty, init });
                }
                self.tables = tables.into_boxed_slice();
            }
            Payload::MemorySection(reader) => {
                options.limits.check(ParseLimitKind::SectionItems, reader.count() as usize)?;
                #[cfg(feature = "validate")]
                if let Some(validator) = validator.as_mut() {
                    validator.memory_section(&reader)?;
                }
                self.memory_types = reader
                    .into_iter()
                    .map(|memory| Ok(sections::convert_memory_type(memory?)))
                    .collect::<Result<_>>()?;
            }
            Payload::TagSection(reader) => {
                options.limits.check(ParseLimitKind::SectionItems, reader.count() as usize)?;
                #[cfg(feature = "validate")]
                if let Some(validator) = validator.as_mut() {
                    validator.tag_section(&reader)?;
                }
                let mut tags = Vec::with_capacity(reader.count() as usize);
                for tag in reader {
                    let tag = sections::convert_tag_type(tag?);
                    let ty = self.types.get(tag.type_idx).and_then(SubType::as_func).ok_or(
                        ParseError::InvalidTypeReference { expected: TypeKind::Function, index: tag.type_idx },
                    )?;
                    if !ty.results().is_empty() {
                        return Err(ParseError::Other("tag type must not have results"));
                    }
                    tags.push(tag);
                }
                self.tags = tags.into_boxed_slice();
            }
            Payload::ElementSection(reader) => {
                debug!("Found element section");
                options.limits.check(ParseLimitKind::SectionItems, reader.count() as usize)?;
                #[cfg(feature = "validate")]
                if let Some(validator) = validator.as_mut() {
                    validator.element_section(&reader)?;
                }
                self.elements = reader
                    .into_iter()
                    .map(|element| sections::convert_element(element?, &self.global_types))
                    .collect::<Result<_>>()?;
            }
            Payload::DataSection(reader) => {
                options.limits.check(ParseLimitKind::SectionItems, reader.count() as usize)?;
                #[cfg(feature = "validate")]
                if let Some(validator) = validator.as_mut() {
                    validator.data_section(&reader)?;
                }
                self.data = reader
                    .into_iter()
                    .map(|data| sections::convert_data(data?, &self.global_types))
                    .collect::<Result<_>>()?;
            }
            Payload::DataCountSection { count, range } => {
                debug!("Found data count section");
                options.limits.check(ParseLimitKind::SectionItems, count as usize)?;
                #[cfg(feature = "validate")]
                if let Some(validator) = validator.as_mut() {
                    validator.data_count_section(count, &range)?;
                }
                #[cfg(not(feature = "validate"))]
                let _ = (count, range);
            }
            Payload::FunctionSection(reader) => {
                options.limits.check(ParseLimitKind::SectionItems, reader.count() as usize)?;
                #[cfg(feature = "validate")]
                if let Some(validator) = validator.as_mut() {
                    validator.function_section(&reader)?;
                }
                let mut type_addrs = Vec::with_capacity(reader.count() as usize);
                let mut results = Vec::with_capacity(reader.count() as usize);
                for ty_idx in reader {
                    let ty_idx = ty_idx?;
                    let ty = self
                        .types
                        .get(ty_idx)
                        .and_then(SubType::as_func)
                        .ok_or(ParseError::InvalidTypeReference { expected: TypeKind::Function, index: ty_idx })?;
                    type_addrs.push(ty_idx);
                    results.push(ValueCounts::from_iter(ty.results()));
                }
                self.code_type_addrs = type_addrs.into_boxed_slice();
                self.code_results = results.into_boxed_slice();
            }
            Payload::ImportSection(reader) => {
                options.limits.check(ParseLimitKind::SectionItems, reader.count() as usize)?;
                if options.limits.max_section_items.is_some() {
                    // Count expanded imports before the validator allocates them.
                    let mut expanded = 0usize;
                    for group in reader.clone() {
                        let group = group?;
                        let group_len = match group {
                            wasmparser::Imports::Single(..) => 1,
                            wasmparser::Imports::Compact1 { items, .. } => items.count() as usize,
                            wasmparser::Imports::Compact2 { names, .. } => names.count() as usize,
                        };
                        expanded = expanded
                            .checked_add(group_len)
                            .ok_or(ParseError::Other("import section item count overflow"))?;
                        options.limits.check(ParseLimitKind::SectionItems, expanded)?;
                    }
                }
                #[cfg(feature = "validate")]
                if let Some(validator) = validator.as_mut() {
                    validator.import_section(&reader)?;
                }
                let mut imports = Vec::with_capacity(reader.count() as usize);
                for import in reader.into_imports() {
                    let import = sections::convert_import(import?)?;
                    match import.kind {
                        ImportKind::Function(type_idx) => {
                            if self.types.get(type_idx).and_then(SubType::as_func).is_none() {
                                return Err(ParseError::InvalidTypeReference {
                                    expected: TypeKind::Function,
                                    index: type_idx,
                                });
                            }
                            self.imported_func_count += 1;
                        }
                        ImportKind::Global(ty) => self.global_types.push(ty.ty),
                        ImportKind::Tag(tag) => {
                            let ty = self.types.get(tag.type_idx).and_then(SubType::as_func).ok_or(
                                ParseError::InvalidTypeReference { expected: TypeKind::Function, index: tag.type_idx },
                            )?;
                            if !ty.results().is_empty() {
                                return Err(ParseError::Other("tag import type must not have results"));
                            }
                        }
                        _ => {}
                    }
                    imports.push(import);
                }
                self.imports = imports.into_boxed_slice();
            }
            Payload::ExportSection(reader) => {
                options.limits.check(ParseLimitKind::SectionItems, reader.count() as usize)?;
                #[cfg(feature = "validate")]
                if let Some(validator) = validator.as_mut() {
                    validator.export_section(&reader)?;
                }
                self.exports =
                    reader.into_iter().map(|export| sections::convert_export(export?)).collect::<Result<_>>()?;
            }
            Payload::End(offset) => {
                debug!("Reached end of module");
                #[cfg(feature = "validate")]
                if let Some(validator) = validator.as_mut() {
                    validator.end(offset)?;
                }
                #[cfg(not(feature = "validate"))]
                let _ = offset;
                self.end_reached = true;
            }
            Payload::CustomSection(_reader) => {
                debug!("Found custom section");
                debug!("Skipping custom section: {:?}", _reader.name());
            }
            Payload::CodeSectionStart { .. } | Payload::CodeSectionEntry(_) => {
                unreachable!("code section payload handled separately")
            }
            Payload::UnknownSection { id, .. } => return Err(ParseError::UnsupportedSection(SectionKind::Unknown(id))),
            _section => {
                debug!("unsupported parser payload: {_section:?}");
                return Err(ParseError::Other("unsupported parser payload"));
            }
        }

        Ok(())
    }

    pub(crate) fn begin_code_section(
        &mut self,
        count: u32,
        range: Range<u64>,
        size: u32,
        validator: Option<&mut Validator>,
        options: &ParserOptions,
    ) -> Result<bool> {
        debug!("Found code section ({count} functions)");
        options.limits.check(ParseLimitKind::SectionItems, count as usize)?;
        #[cfg(feature = "validate")]
        if let Some(validator) = validator {
            validator.code_section_start(&range)?;
        }
        #[cfg(not(feature = "validate"))]
        let _ = (range, validator);

        #[cfg(parallel_parser)]
        if parallel::should_use_parallel(options, count as usize, size as usize) {
            debug!("Queuing {count} functions from {size} byte code section");
            self.pending_functions = Some(Vec::with_capacity(count as usize));
            return Ok(true);
        }

        #[cfg(not(parallel_parser))]
        let _ = size;
        self.code.reserve(count as usize);
        Ok(false)
    }

    /// Compiles a function immediately and adds it to the module.
    pub(crate) fn compile_function(
        &mut self,
        function: wasmparser::FunctionBody<'_>,
        validator: Option<&mut Validator>,
        options: &ParserOptions,
    ) -> Result<()> {
        debug!("Found code section entry");

        #[cfg(feature = "validate")]
        let validation = validator.map(|validator| validator.code_section_entry(&function)).transpose()?;
        #[cfg(not(feature = "validate"))]
        let validation = {
            let _ = validator;
            None
        };

        let ordinal = self.code.len();
        let ty_idx =
            *self.code_type_addrs.get(ordinal).ok_or(ParseError::Other("code entry has no function signature"))?;
        let context = FunctionContext {
            ty_idx,
            self_func_addr: self
                .imported_func_count
                .checked_add(ordinal)
                .and_then(|idx| u32::try_from(idx).ok())
                .ok_or(ParseError::Other("function index is too large"))?,
            imported_func_count: self.imported_func_count as u32,
            function_results: self.code_results[ordinal],
        };
        self.prepare_compiler_metadata();
        let metadata = self.compiler_metadata.as_ref().unwrap();
        let code = self.compiler.compile(function, validation, metadata, context, options)?;
        self.code.push(code);
        Ok(())
    }

    /// Queues a borrowed function for parallel compilation or compiles it immediately.
    pub(crate) fn add_borrowed_function(
        &mut self,
        function: wasmparser::FunctionBody<'a>,
        validator: Option<&mut Validator>,
        options: &ParserOptions,
    ) -> Result<()> {
        debug!("Found code section entry");

        #[cfg(parallel_parser)]
        if self.pending_functions.is_some() {
            #[cfg(feature = "validate")]
            let func_to_validate = validator.map(|validator| validator.code_section_entry(&function)).transpose()?;
            #[cfg(not(feature = "validate"))]
            let func_to_validate = None;
            return self.queue_function(parallel::FunctionBodyInput::Borrowed(function), func_to_validate);
        }

        self.compile_function(function, validator, options)
    }

    #[cfg(parallel_parser)]
    pub(crate) fn queue_owned_code_section(
        &mut self,
        count: u32,
        body_offset: u64,
        section_bytes: Shared<[u8]>,
        validator: Option<&mut Validator>,
    ) -> Result<()> {
        #[cfg(feature = "validate")]
        let mut validator = validator;
        #[cfg(not(feature = "validate"))]
        let _ = validator;
        let mut reader = wasmparser::BinaryReader::new(&section_bytes, body_offset);
        for _ in 0..count {
            let body_reader = reader.read_reader()?;
            let body_range = body_reader.range();
            let body_start = (body_range.start - body_offset) as usize;
            let body_end = (body_range.end - body_offset) as usize;
            #[cfg(feature = "validate")]
            let func_to_validate = {
                let function = wasmparser::FunctionBody::new(body_reader);
                validator.as_mut().map(|validator| validator.code_section_entry(&function)).transpose()?
            };
            #[cfg(not(feature = "validate"))]
            let func_to_validate = None;
            self.queue_function(
                parallel::FunctionBodyInput::Owned(parallel::OwnedFunctionBody {
                    section_bytes: section_bytes.clone(),
                    body_range: body_start..body_end,
                    body_offset: body_range.start,
                }),
                func_to_validate,
            )?;
        }

        if reader.bytes_remaining() != 0 {
            return Err(ParseError::TrailingBytes { offset: reader.original_position() });
        }

        Ok(())
    }

    #[cfg(parallel_parser)]
    fn queue_function(
        &mut self,
        body: parallel::FunctionBodyInput<'a>,
        func_to_validate: Option<FunctionValidation>,
    ) -> Result<()> {
        let ordinal = self.code.len() + self.pending_functions.as_ref().map_or(0, Vec::len);
        let results =
            *self.code_results.get(ordinal).ok_or(ParseError::Other("code entry has no function signature"))?;
        let ty_idx =
            *self.code_type_addrs.get(ordinal).ok_or(ParseError::Other("code entry has no function signature"))?;
        let job = parallel::PendingFunction { ordinal, results, func_to_validate, ty_idx, body };
        self.pending_functions.as_mut().ok_or(ParseError::Other("function queued without pending storage"))?.push(job);
        Ok(())
    }

    #[cfg(parallel_parser)]
    /// Compiles deferred function bodies before the module is returned.
    pub(crate) fn compile_pending_functions(&mut self, options: &ParserOptions) -> Result<()> {
        let Some(pending) = self.pending_functions.take().filter(|pending| !pending.is_empty()) else {
            return Ok(());
        };

        let imported_func_count = self.imported_func_count;
        self.prepare_compiler_metadata();
        let metadata = self.compiler_metadata.as_ref().unwrap();
        debug_assert!(self.code.is_empty());
        self.code = parallel::compile_pending(pending, metadata, options, imported_func_count)?;
        Ok(())
    }

    #[cfg(not(parallel_parser))]
    pub(crate) fn compile_pending_functions(&mut self, _options: &ParserOptions) -> Result<()> {
        Ok(())
    }

    /// Assembles the final module once all function bodies have been compiled.
    pub(crate) fn finish(self) -> Result<Module> {
        if !self.end_reached {
            return Err(ParseError::EndNotReached);
        }

        if self.code_type_addrs.len() != self.code.len() {
            return Err(ParseError::Other("Code and code type address count mismatch"));
        }

        let func_type_idxs = self
            .imports
            .iter()
            .filter_map(|import| match import.kind {
                ImportKind::Function(type_idx) => Some(type_idx),
                _ => None,
            })
            .chain(self.code_type_addrs.iter().copied())
            .collect();

        let imported_memory_count =
            self.imports.iter().filter(|import| matches!(import.kind, ImportKind::Memory(_))).count();
        let uses_local_memory = self.code.iter().any(|code| code.uses_local_memory);
        let exports_local_memory = self
            .exports
            .iter()
            .any(|export| export.kind == ExternalKind::Memory && export.index as usize >= imported_memory_count);
        let initializes_local_memory = self
            .data
            .iter()
            .any(|data| matches!(data.kind, DataKind::Active { mem, .. } if mem as usize >= imported_memory_count));
        let skip_local_memory_allocation =
            !self.memory_types.is_empty() && !uses_local_memory && !exports_local_memory && !initializes_local_memory;

        let funcs = self
            .code
            .into_iter()
            .zip(self.code_type_addrs)
            .zip(self.code_results)
            .map(|((code, ty_idx), results)| {
                let ty =
                    self.types.get(ty_idx).and_then(SubType::as_func).expect("function type was checked while parsing");
                let params = ValueCounts::from_iter(ty.params());

                Shared::new(WasmFunction {
                    instructions: code.instructions.into_boxed_slice(),
                    data: code.data,
                    locals: code.locals,
                    params,
                    results,
                    max_stack: code.max_stack,
                })
            })
            .collect();

        Ok(ModuleInner {
            funcs,
            types: self.types,
            func_type_idxs,
            globals: self.globals,
            tables: self.tables,
            imports: self.imports,
            start_func: self.start_func,
            data: self.data,
            exports: self.exports,
            elements: self.elements,
            memory_types: self.memory_types,
            skip_local_memory_allocation,
            tags: self.tags,
        }
        .into())
    }
}
