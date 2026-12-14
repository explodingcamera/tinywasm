mod compile;
mod completion;
mod dump;
mod inspect;
mod run;
#[cfg(feature = "wast")]
mod wast;

pub(crate) use compile::CompileCommand;
pub(crate) use completion::CompletionCommand;
pub(crate) use dump::DumpCommand;
pub(crate) use inspect::InspectCommand;
pub(crate) use run::RunCommand;
#[cfg(feature = "wast")]
pub(crate) use wast::WastCommand;
