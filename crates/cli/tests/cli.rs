#![cfg(any(feature = "wat", feature = "wast"))]

use std::fs;
use std::io::Write;
use std::process::{Command, Output, Stdio};

use tempfile::tempdir;

fn run(args: &[&str], input: Option<&str>) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tinywasm"));
    command.args(args).env("NO_COLOR", "1").env("FORCE_COLOR", "0");

    match input {
        None => command.output().unwrap(),
        Some(input) => {
            let mut child =
                command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
            child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
            child.wait_with_output().unwrap()
        }
    }
}

fn stdout(output: Output) -> String {
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout).unwrap()
}

#[cfg(feature = "wat")]
const ADD_MODULE: &str = r#"(module
    (func (export "add") (param i32 i32) (result i32)
        local.get 0
        local.get 1
        i32.add))"#;

#[cfg(feature = "wat")]
fn write_module(dir: &tempfile::TempDir, name: &str, source: &str) -> String {
    let path = dir.path().join(name);
    fs::write(&path, source).unwrap();
    path.to_string_lossy().into_owned()
}

#[cfg(feature = "wat")]
#[test]
fn run_invoke_accepts_positional_args() {
    let dir = tempdir().unwrap();
    let module = write_module(&dir, "add.wat", ADD_MODULE);

    let output = stdout(run(&["run", "--invoke", "add", &module, "1", "-2"], None));
    assert!(output.contains("i32(-1)"), "{output}");
}

#[cfg(feature = "wat")]
#[test]
fn compile_and_run_twasm() {
    let dir = tempdir().unwrap();
    let input = write_module(&dir, "add.wat", ADD_MODULE);
    let output = dir.path().join("add.twasm");
    let output = output.to_str().unwrap();

    stdout(run(&["compile", &input, "-o", output], None));

    let output = stdout(run(&["run", "--invoke", "add", output, "3", "4"], None));
    assert!(output.contains("i32(7)"), "{output}");
}

#[cfg(feature = "wat")]
#[test]
fn bare_run_requires_default_entrypoint() {
    let dir = tempdir().unwrap();
    let module = write_module(&dir, "add.wat", r#"(module (func (export "add") (result i32) i32.const 1))"#);

    let output = run(&[&module], None);
    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("no start function or `_start` export"), "{stderr}");
}

#[cfg(feature = "wat")]
#[test]
fn inspect_lists_exports() {
    let dir = tempdir().unwrap();
    let module = write_module(
        &dir,
        "inspect.wat",
        r#"(module
            (memory (export "memory") 1)
            (func (export "answer") (result i32) i32.const 42))"#,
    );

    let output = stdout(run(&["inspect", &module], None));
    assert!(output.contains("answer: func [] -> [I32]"), "{output}");
    assert!(output.contains("memory: memory[I32]"), "{output}");
}

#[cfg(feature = "wat")]
#[test]
fn dump_prints_lowered_instructions() {
    let dir = tempdir().unwrap();
    let module = write_module(&dir, "dump.wat", r#"(module (func (export "noop")))"#);

    let output = stdout(run(&["dump", &module], None));
    assert!(output.contains("func[0]"), "{output}");
    assert!(output.contains("0000:"), "{output}");
}

#[cfg(feature = "wat")]
#[test]
fn run_accepts_wat_from_stdin() {
    let output = stdout(run(&["run", "--invoke", "add", "-", "8", "9"], Some(ADD_MODULE)));
    assert!(output.contains("i32(17)"), "{output}");
}

#[cfg(feature = "wast")]
#[test]
fn wast_command_runs_simple_spec_script() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("simple.wast");
    fs::write(
        &path,
        "(module (func (export \"add\") (result i32) i32.const 1))\n(assert_return (invoke \"add\") (i32.const 1))",
    )
    .unwrap();

    let output = stdout(run(&["wast", path.to_str().unwrap()], None));
    assert!(output.contains("Tests Passed:"), "{output}");
}
