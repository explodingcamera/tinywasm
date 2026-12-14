mod builder;
mod sections;

pub(super) use builder::ModuleBuilder;

#[cfg(feature = "validate")]
pub(super) use wasmparser::Validator;
#[cfg(not(feature = "validate"))]
pub(super) type Validator = ();
