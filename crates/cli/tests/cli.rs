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
fn wasi_command_gets_guest_args_and_returns_exit_status() {
    let dir = tempdir().unwrap();
    let module = write_module(
        &dir,
        "wasi.wat",
        r#"(module
            (import "wasi_snapshot_preview1" "args_get" (func $args (param i32 i32) (result i32)))
            (import "wasi_snapshot_preview1" "proc_exit" (func $exit (param i32)))
            (memory (export "memory") 1)
            (func $init i32.const 8 i32.const 7 i32.store)
            (start $init)
            (func (export "_start")
                i32.const 0 i32.const 16 call $args drop
                i32.const 4 i32.load i32.load8_u i32.const 45 i32.ne
                if unreachable end
                i32.const 8 i32.load call $exit
                unreachable))"#,
    );

    let output = run(&["run", &module, "--", "--guest-flag"], None);
    assert_eq!(output.status.code(), Some(7), "{:?}", output);
    assert!(output.stderr.is_empty(), "{:?}", output);
}

#[cfg(feature = "wat")]
#[test]
fn wasi_env_and_directories_are_explicit() {
    let dir = tempdir().unwrap();
    let module = write_module(
        &dir,
        "resources.wat",
        r#"(module
            (import "wasi_snapshot_preview1" "environ_sizes_get" (func $env (param i32 i32) (result i32)))
            (import "wasi_snapshot_preview1" "fd_prestat_get" (func $prestat (param i32 i32) (result i32)))
            (memory (export "memory") 1)
            (func (export "resources") (result i32)
                i32.const 0 i32.const 4 call $env drop
                i32.const 0 i32.load
                i32.const 3 i32.const 8 call $prestat i32.eqz
                i32.add))"#,
    );
    let output = stdout(run(&["run", "--invoke", "resources", &module], None));
    assert_eq!(output.trim(), "i32(0)");

    let mapping = format!("{}::/data", dir.path().display());
    let output = stdout(run(&["run", "--invoke", "resources", "--dir", &mapping, "--env", "MODE=test", &module], None));
    assert_eq!(output.trim(), "i32(2)");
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
