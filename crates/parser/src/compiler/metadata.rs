use crate::{IndexKind, ParseError, Result, TypeKind};
use alloc::{boxed::Box, vec::Vec};
use tinywasm_types::*;

/// The lane for each function parameter and result.
pub(super) struct Signature {
    pub(super) params: Vec<ValueLane>,
    pub(super) results: Vec<ValueLane>,
}

enum AggregateFields {
    Other,
    Struct(Box<[ValueLane]>),
    Array(ValueLane),
}

/// Module-wide facts used during instruction lowering.
#[derive(Clone, Copy)]
pub(super) struct LoweringContext {
    /// Number of imported memories at the start of the memory index space.
    pub(super) imported_memories: u32,
    /// Whether memory zero exists, is unshared, and uses 32-bit addresses.
    pub(super) mem0_is_unshared_wasm32: bool,
}

/// Module types and lanes needed to compile functions.
pub(crate) struct ModuleMetadata {
    signatures: Vec<Option<Signature>>,
    functions: Vec<u32>,
    globals: Vec<ValueLane>,
    memories: Vec<ValueLane>,
    tables: Vec<ValueLane>,
    tags: Vec<u32>,
    aggregate_fields: Vec<AggregateFields>,
    pub(super) lowering: LoweringContext,
}

impl ModuleMetadata {
    fn address_lane(arch: MemoryArch) -> ValueLane {
        match arch {
            MemoryArch::I32 => ValueLane::S32,
            MemoryArch::I64 => ValueLane::S64,
        }
    }

    /// Collects the types and operand lanes needed for function lowering.
    pub(crate) fn new(
        types: &TypeSection,
        code_type_addrs: &[u32],
        imports: &[Import],
        globals: &[Global],
        memories: &[MemoryType],
        tables: &[TableDefinition],
        tags: &[TagType],
    ) -> Self {
        let mut functions = Vec::with_capacity(imports.len() + code_type_addrs.len());
        let mut global_sizes = Vec::with_capacity(imports.len() + globals.len());
        let mut memory_sizes = Vec::with_capacity(imports.len() + memories.len());
        let mut mem0 = memories.first();
        let mut table_sizes = Vec::with_capacity(imports.len() + tables.len());
        let mut tag_types = Vec::with_capacity(imports.len() + tags.len());
        for import in imports {
            match &import.kind {
                ImportKind::Function(ty) => functions.push(*ty),
                ImportKind::Global(ty) => global_sizes.push(ValueLane::from(&ty.ty)),
                ImportKind::Memory(ty) => {
                    if memory_sizes.is_empty() {
                        mem0 = Some(ty);
                    }
                    memory_sizes.push(Self::address_lane(ty.arch()));
                }
                ImportKind::Table(ty) => table_sizes.push(Self::address_lane(ty.arch())),
                ImportKind::Tag(ty) => tag_types.push(ty.type_idx),
            }
        }
        let lowering = LoweringContext {
            imported_memories: memory_sizes.len() as u32,
            mem0_is_unshared_wasm32: mem0.is_some_and(|ty| ty.arch() == MemoryArch::I32 && !ty.shared()),
        };

        functions.extend_from_slice(code_type_addrs);
        global_sizes.extend(globals.iter().map(|global| ValueLane::from(&global.ty.ty)));
        memory_sizes.extend(memories.iter().map(|ty| Self::address_lane(ty.arch())));
        table_sizes.extend(tables.iter().map(|table| Self::address_lane(table.ty.arch())));
        tag_types.extend(tags.iter().map(|tag| tag.type_idx));

        let signatures = types
            .types
            .iter()
            .map(|ty| {
                ty.as_func().map(|ty| Signature {
                    params: ty.params().iter().map(ValueLane::from).collect(),
                    results: ty.results().iter().map(ValueLane::from).collect(),
                })
            })
            .collect();
        let aggregate_fields = types
            .types
            .iter()
            .map(|ty| {
                if let Some(ty) = ty.as_struct() {
                    AggregateFields::Struct(ty.fields.iter().map(|field| Self::storage_size(field.storage)).collect())
                } else if let Some(ty) = ty.as_array() {
                    AggregateFields::Array(Self::storage_size(ty.field.storage))
                } else {
                    AggregateFields::Other
                }
            })
            .collect();
        Self {
            signatures,
            functions,
            globals: global_sizes,
            memories: memory_sizes,
            tables: table_sizes,
            tags: tag_types,
            aggregate_fields,
            lowering,
        }
    }

    /// Looks up a function signature by type index.
    pub(super) fn signature(&self, idx: u32) -> Result<&Signature> {
        self.signatures
            .get(idx as usize)
            .and_then(Option::as_ref)
            .ok_or(ParseError::InvalidTypeReference { expected: TypeKind::Function, index: idx })
    }

    /// Looks up the signature of a function by function index.
    pub(super) fn function_signature(&self, idx: u32) -> Result<&Signature> {
        let ty = *self
            .functions
            .get(idx as usize)
            .ok_or(ParseError::IndexOutOfBounds { kind: IndexKind::Function, index: idx })?;
        self.signature(ty)
    }

    /// Looks up the payload signature of a tag.
    pub(super) fn tag_signature(&self, idx: u32) -> Result<&Signature> {
        let ty =
            *self.tags.get(idx as usize).ok_or(ParseError::IndexOutOfBounds { kind: IndexKind::Tag, index: idx })?;
        self.signature(ty)
    }

    /// Returns the lane that stores a global's value.
    pub(super) fn global_value_lane(&self, idx: u32) -> Result<ValueLane> {
        Self::indexed_lane(&self.globals, IndexKind::Global, idx)
    }

    /// Returns the lane for a memory address.
    pub(super) fn memory_address_lane(&self, idx: u32) -> Result<ValueLane> {
        Self::indexed_lane(&self.memories, IndexKind::Memory, idx)
    }

    /// Returns the lane for a table index.
    pub(super) fn table_index_lane(&self, idx: u32) -> Result<ValueLane> {
        Self::indexed_lane(&self.tables, IndexKind::Table, idx)
    }

    fn indexed_lane(sizes: &[ValueLane], entity: IndexKind, idx: u32) -> Result<ValueLane> {
        sizes.get(idx as usize).copied().ok_or(ParseError::IndexOutOfBounds { kind: entity, index: idx })
    }

    fn storage_size(storage: StorageType) -> ValueLane {
        match storage {
            StorageType::I8 | StorageType::I16 => ValueLane::S32,
            StorageType::Value(ref ty) => ValueLane::from(ty),
        }
    }

    /// Returns the lanes for a struct's fields in declaration order.
    pub(super) fn struct_fields(&self, idx: u32) -> Result<&[ValueLane]> {
        self.aggregate_fields
            .get(idx as usize)
            .and_then(|fields| match fields {
                AggregateFields::Struct(fields) => Some(fields.as_ref()),
                AggregateFields::Other | AggregateFields::Array(_) => None,
            })
            .ok_or(ParseError::InvalidTypeReference { expected: TypeKind::Struct, index: idx })
    }

    /// Returns the lane for a struct field.
    pub(super) fn struct_field(&self, type_index: u32, field_index: u32) -> Result<ValueLane> {
        self.struct_fields(type_index)?
            .get(field_index as usize)
            .copied()
            .ok_or(ParseError::IndexOutOfBounds { kind: IndexKind::StructField, index: field_index })
    }

    /// Returns the lane for an array element.
    pub(super) fn array_element_lane(&self, idx: u32) -> Result<ValueLane> {
        self.aggregate_fields
            .get(idx as usize)
            .and_then(|fields| match fields {
                AggregateFields::Array(field) => Some(*field),
                AggregateFields::Other | AggregateFields::Struct(_) => None,
            })
            .ok_or(ParseError::InvalidTypeReference { expected: TypeKind::Array, index: idx })
    }
}
