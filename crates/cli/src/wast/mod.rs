//! WebAssembly spec script execution.

use std::collections::BTreeMap;
use std::fmt::{Arguments, Display, Formatter};
use std::fs::canonicalize;
use std::num::NonZeroU32;
use std::path::PathBuf;

use owo_colors::Style;

use crate::error::{CliError, Result};
use crate::stdout_style;

mod convert;
mod execute;

#[derive(Default)]
pub struct WastRunner {
    groups: BTreeMap<String, TestGroup>,
    fuel: Option<NonZeroU32>,
}

impl WastRunner {
    pub fn new() -> Self {
        Self::default()
    }

    /// Override the fuel slice for each script when a value is supplied.
    pub(crate) fn with_fuel(mut self, fuel: Option<NonZeroU32>) -> Self {
        self.fuel = fuel;
        self
    }

    pub fn run_paths(&mut self, tests: &[PathBuf]) -> Result<()> {
        for path in expand_paths(tests)? {
            let contents = std::fs::read_to_string(&path)
                .map_err(|source| CliError::ReadInput { path: path.to_string_lossy().into_owned(), source })?;

            let file = TestFile {
                contents: &contents,
                name: path.to_string_lossy().to_string(),
                parent: canonicalize(&path)?.to_string_lossy().to_string(),
            };

            self.run_file(file)?;
        }

        self.report_status()
    }

    fn report_status(&self) -> Result<()> {
        let mut failed = false;
        for group in self.groups.values() {
            for test in &group.failures {
                failed = true;
                eprintln!(
                    "{}:{}:{} {} failed: {}",
                    group.file,
                    test.linecol.0 + 1,
                    test.linecol.1 + 1,
                    test.name,
                    test.error
                );
            }
        }
        println!("{self}");
        if failed { Err("failed one or more tests".into()) } else { Ok(()) }
    }

    fn test_group(&mut self, name: &str, file: &str) -> &mut TestGroup {
        self.groups.entry(name.to_string()).or_insert_with(|| TestGroup::new(file))
    }

    /// Run in-memory scripts and report the results.
    pub fn run_files<'a>(&mut self, tests: impl IntoIterator<Item = TestFile<'a>>) -> Result<()> {
        for file in tests {
            self.run_file(file)?;
        }
        self.report_status()
    }
}

impl Display for WastRunner {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        let heading = stdout_style(Style::new().bold().underline());
        let passed = stdout_style(Style::new().green());
        let failed = stdout_style(Style::new().red());

        let mut total_passed = 0;
        let mut total_failed = 0;

        for (name, group) in &self.groups {
            total_passed += group.passed;
            total_failed += group.failures.len();

            writeln!(f, "{}", heading.style(name))?;
            writeln!(f, "  Tests Passed: {}", passed.style(group.passed))?;
            if !group.failures.is_empty() {
                writeln!(f, "  Tests Failed: {}", failed.style(group.failures.len()))?;
            }
        }

        writeln!(f, "\n{}", heading.style("Total Test Summary:"))?;
        writeln!(f, "  Total Tests: {}", total_passed + total_failed)?;
        writeln!(f, "  Total Passed: {}", passed.style(total_passed))?;
        writeln!(f, "  Total Failed: {}", failed.style(total_failed))?;
        Ok(())
    }
}

#[derive(Debug)]
struct TestGroup {
    passed: usize,
    failures: Vec<TestFailure>,
    file: String,
}

impl TestGroup {
    fn new(file: &str) -> Self {
        Self { passed: 0, failures: Vec::new(), file: file.to_string() }
    }

    fn add_result(&mut self, name: Arguments<'_>, linecol: impl FnOnce() -> (usize, usize), result: Result<()>) {
        match result {
            Ok(()) => self.passed += 1,
            Err(error) => self.failures.push(TestFailure { name: name.to_string(), linecol: linecol(), error }),
        }
    }
}

#[derive(Debug)]
struct TestFailure {
    name: String,
    linecol: (usize, usize),
    error: CliError,
}

fn expand_paths(paths: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    let mut pending = paths.to_vec();
    while let Some(path) = pending.pop() {
        if path.is_dir() {
            for entry in std::fs::read_dir(&path)? {
                let entry = entry?;
                let path = entry.path();
                if entry.file_type()?.is_dir() {
                    pending.push(path);
                } else if path.extension().is_some_and(|ext| ext == "wast") {
                    files.push(path);
                }
            }
        } else {
            files.push(path);
        }
    }
    files.sort();
    Ok(files)
}

#[derive(Debug)]
pub struct TestFile<'a> {
    pub name: String,
    pub contents: &'a str,
    pub parent: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_simple_wast_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("simple.wast");
        std::fs::write(
            &path,
            "(module (func (export \"add\") (result i32) i32.const 1))\n(assert_return (invoke \"add\") (i32.const 1))",
        )
        .unwrap();

        let mut runner = WastRunner::new();
        runner.run_paths(&[path]).unwrap();
    }

    #[test]
    fn recursively_runs_wast_files_and_ignores_other_files() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("nested");
        std::fs::create_dir(&nested).unwrap();
        std::fs::write(dir.path().join("README.md"), "not a wast file").unwrap();
        std::fs::write(nested.join("simple.wast"), "(module)").unwrap();

        let mut runner = WastRunner::new();
        runner.run_paths(&[dir.path().to_path_buf()]).unwrap();
    }

    #[test]
    fn runs_module_definition_and_instance_directives() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("instance.wast");
        std::fs::write(
            &path,
            r#"
            (module definition $M (global (export "g") i32 (i32.const 42)))
            (module instance $I $M)
            (register "I" $I)
            (module
              (import "I" "g" (global $g i32))
              (func (export "get") (result i32) global.get $g))
            (assert_return (invoke "get") (i32.const 42))
            "#,
        )
        .unwrap();

        let mut runner = WastRunner::new();
        runner.run_paths(&[path]).unwrap();
    }
}
