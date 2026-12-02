use std::io::Read;
use std::path::Path;

use owo_colors::Style;
use supports_color::{Stream, on_cached};
use tinywasm::Module;

use crate::error::{CliError, Result};

mod commands;

pub mod cli;
pub mod error;

#[cfg(feature = "wast")]
pub mod wast;

fn load_module(input: &str, allow_archives: bool) -> Result<Module> {
    let bytes = if input == "-" {
        let mut bytes = Vec::new();
        std::io::stdin()
            .read_to_end(&mut bytes)
            .map_err(|source| CliError::ReadInput { path: input.into(), source })?;
        bytes
    } else {
        std::fs::read(input).map_err(|source| CliError::ReadInput { path: input.into(), source })?
    };
    let bytes = bytes.as_slice();

    if bytes.starts_with(b"TWAS") {
        let module =
            Module::try_from_twasm(bytes).map_err(|source| CliError::ReadArchive { path: input.into(), source })?;
        if !allow_archives {
            return Err("input is already a twasm archive; use `run`, `dump`, or `inspect` instead".into());
        }
        return Ok(module);
    }

    let extension = Path::new(input).extension().and_then(|ext| ext.to_str());
    #[cfg(not(feature = "wat"))]
    if extension == Some("wat") {
        return Err("wat support is not enabled in this build".into());
    }

    #[cfg(feature = "wat")]
    let bytes = match (input, extension) {
        (_, Some("wat")) => {
            wat::parse_bytes(bytes).map_err(|source| CliError::ParseWat { path: input.into(), source })?
        }
        ("-", _) if !bytes.starts_with(b"\0asm") => {
            wat::parse_bytes(bytes).unwrap_or(std::borrow::Cow::Borrowed(bytes))
        }
        _ => std::borrow::Cow::Borrowed(bytes),
    };

    tinywasm::parse_bytes(bytes.as_ref()).map_err(|source| CliError::ParseWasm { path: input.into(), source })
}

fn stdout_style(style: Style) -> Style {
    if on_cached(Stream::Stdout).is_some() { style } else { Style::new() }
}
