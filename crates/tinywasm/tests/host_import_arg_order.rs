use tinywasm::{HostFunction, Imports, ModuleInstance, Store};

#[test]
fn multi_arg_host_imports_preserve_source_order() {
    let wasm = wat::parse_str(
        r#"
        (module
          (import "env" "reorder" (func $reorder (param i32 i64 i32 i64) (result i64 i32 i64 i32)))
          (func (export "call_reorder") (param i32 i64 i32 i64) (result i64 i32 i64 i32)
            local.get 0
            local.get 1
            local.get 2
            local.get 3
            call $reorder))
        "#,
    )
    .unwrap();

    let module = tinywasm::parse_bytes(&wasm).unwrap();
    let reorder = HostFunction::from(|_ctx, (first32, first64, last32, last64): (i32, i64, i32, i64)| {
        Ok((last64, last32, first64, first32))
    });
    let mut imports = Imports::new();
    imports.define("env", "reorder", reorder);

    let mut store = Store::default();
    let instance = ModuleInstance::instantiate(&mut store, &module, Some(&imports)).unwrap();
    let func = instance.func::<(i32, i64, i32, i64), (i64, i32, i64, i32)>(&store, "call_reorder").unwrap();

    assert_eq!(func.call(&mut store, (12, 1 << 40, 34, 1 << 48)).unwrap(), (1 << 48, 34, 1 << 40, 12));
}
