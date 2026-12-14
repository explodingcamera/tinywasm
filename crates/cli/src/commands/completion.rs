use bpaf::{Args, Parser, positional};

use crate::cli::Cli;
use crate::error::Result;

/// Shell to generate completions for.
pub(crate) struct CompletionCommand(String);

impl CompletionCommand {
    /// Parse the requested shell.
    pub(crate) fn parser() -> impl Parser<Self> {
        positional::<String>("SHELL")
            .help("Shell to generate completions for: bash, elvish, fish, or zsh")
            .guard(
                |shell| matches!(shell.as_str(), "bash" | "elvish" | "fish" | "zsh"),
                "expected bash, elvish, fish, or zsh",
            )
            .map(Self)
    }

    /// Ask bpaf to print the completion script and exit.
    pub(crate) fn run(self) -> Result<()> {
        let input = [format!("--bpaf-complete-style-{}", self.0)];
        let _ = Cli::options().run_inner(Args::from(input.as_slice()).set_name("tinywasm"));
        Err("failed to generate shell completions".into())
    }
}
