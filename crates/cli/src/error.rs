use std::{error::Error, fmt, io};

use tinywasm::{parser::ParseError, types::archive::TwasmError};

/// An error from running a TinyWasm CLI command.
#[non_exhaustive]
pub enum CliError {
    ReadInput {
        path: String,
        source: io::Error,
    },
    WriteOutput {
        path: String,
        source: io::Error,
    },
    OutputExists {
        path: String,
    },
    ReadArchive {
        path: String,
        source: TwasmError,
    },
    WriteArchive(TwasmError),
    ParseWasm {
        path: String,
        source: ParseError,
    },
    #[cfg(feature = "wat")]
    ParseWat {
        path: String,
        source: wat::Error,
    },
    #[cfg(feature = "wast")]
    InvalidFuelSlice {
        path: String,
        source: std::num::ParseIntError,
    },
    #[cfg(feature = "wast")]
    ParseScript(wast::Error),
    WasiContext(tinywasm_wasi::p1::WasiCtxError),
    WasiExit(u32),
    Runtime(tinywasm::Error),
    Io(io::Error),
    Message(String),
}

pub(crate) type Result<T> = std::result::Result<T, CliError>;

impl fmt::Display for CliError {
    #[optimize(size)]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ReadInput { path, .. } if path == "-" => f.write_str("failed to read stdin"),
            Self::ReadInput { path, .. } => write!(f, "failed to read input `{path}`"),
            Self::WriteOutput { path, .. } if path == "-" => f.write_str("failed to write to stdout"),
            Self::WriteOutput { path, .. } => write!(f, "failed to write output file `{path}`"),
            Self::OutputExists { path } => write!(f, "output file already exists: {path}; pass --force to overwrite"),
            Self::ReadArchive { path, .. } => write!(f, "failed to read twasm input `{path}`"),
            Self::WriteArchive(_) => f.write_str("failed to serialize twasm archive"),
            Self::ParseWasm { path, .. } => write!(f, "failed to parse Wasm input `{path}`"),
            #[cfg(feature = "wat")]
            Self::ParseWat { path, .. } => write!(f, "failed to parse WAT input `{path}`"),
            #[cfg(feature = "wast")]
            Self::InvalidFuelSlice { path, .. } => write!(f, "{path}: expected a positive fuel slice"),
            #[cfg(feature = "wast")]
            Self::ParseScript(source) => source.fmt(f),
            Self::WasiContext(_) => f.write_str("failed to configure WASI"),
            Self::WasiExit(status) => write!(f, "WASI process exited with status {status}"),
            Self::Runtime(source) => source.fmt(f),
            Self::Io(source) => source.fmt(f),
            Self::Message(message) => f.write_str(message),
        }
    }
}

impl fmt::Debug for CliError {
    #[optimize(size)]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // A Result returned from main prints its error using Debug.
        fmt::Display::fmt(self, f)?;
        let mut source = self.source();
        while let Some(cause) = source {
            write!(f, "\n  Caused by: {cause}")?;
            source = cause.source();
        }
        Ok(())
    }
}

impl Error for CliError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::ReadInput { source, .. } | Self::WriteOutput { source, .. } => Some(source),
            Self::ReadArchive { source, .. } | Self::WriteArchive(source) => Some(source),
            Self::ParseWasm { source, .. } => Some(source),
            #[cfg(feature = "wat")]
            Self::ParseWat { source, .. } => Some(source),
            #[cfg(feature = "wast")]
            Self::InvalidFuelSlice { source, .. } => Some(source),
            #[cfg(feature = "wast")]
            Self::ParseScript(source) => source.source(),
            Self::WasiContext(source) => Some(source),
            Self::Runtime(source) => source.source(),
            Self::Io(source) => source.source(),
            Self::OutputExists { .. } | Self::Message(_) | Self::WasiExit(_) => None,
        }
    }
}

impl From<tinywasm_wasi::p1::WasiCtxError> for CliError {
    fn from(source: tinywasm_wasi::p1::WasiCtxError) -> Self {
        Self::WasiContext(source)
    }
}

impl From<tinywasm::Error> for CliError {
    fn from(source: tinywasm::Error) -> Self {
        Self::Runtime(source)
    }
}

impl From<io::Error> for CliError {
    fn from(source: io::Error) -> Self {
        Self::Io(source)
    }
}

impl From<String> for CliError {
    fn from(message: String) -> Self {
        Self::Message(message)
    }
}

impl From<&str> for CliError {
    fn from(message: &str) -> Self {
        Self::Message(message.into())
    }
}
