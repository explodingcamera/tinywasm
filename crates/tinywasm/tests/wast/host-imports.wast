;; Mixed-width arguments must reach the Rust callback in source order.
(module
  (import "tinywasm" "reorder" (func $reorder (param i32 i64 i32 i64) (result i64 i32 i64 i32)))
  (func (export "call_reorder") (param i32 i64 i32 i64) (result i64 i32 i64 i32)
    (call $reorder (local.get 0) (local.get 1) (local.get 2) (local.get 3))))

(assert_return
  (invoke "call_reorder" (i32.const 12) (i64.const 0x100_0000_0000) (i32.const 34) (i64.const 0x1_0000_0000_0000))
  (i64.const 0x1_0000_0000_0000) (i32.const 34) (i64.const 0x100_0000_0000) (i32.const 12))

;; Linked calls switch instruction streams and restore the caller's stream on return.
(module $adder
  (import "tinywasm" "bump" (func $bump (param i32) (result i32)))
  (func (export "add") (param i32) (result i32)
    (i32.add (call $bump (local.get 0)) (i32.const 2))))
(register "adder" $adder)

(module
  (type $unary (func (param i32) (result i32)))
  (import "adder" "add" (func $add (type $unary)))
  (table 1 funcref)
  (elem (i32.const 0) $add)
  (func $local (param i32) (result i32)
    (i32.add (local.get 0) (i32.const 4)))
  (func (export "main") (param $input i32) (result i32)
    (local $acc i32)
    (local $i i32)
    (local.set $acc (local.get $input))
    (loop $again
      (local.set $acc (call $add (call $local (call_indirect (type $unary) (local.get $acc) (i32.const 0)))))
      (br_if $again (i32.lt_u (local.tee $i (i32.add (local.get $i) (i32.const 1))) (i32.const 64))))
    (local.get $acc)))

(assert_return (invoke "main" (i32.const 32)) (i32.const 672))

;; Two instances share the same host-created table and its non-null initializer.
(module definition $table_user
  (import "tinywasm" "table" (table 3 funcref))
  (func (export "slot_is_null") (param i32) (result i32)
    (ref.is_null (table.get (local.get 0))))
  (func (export "clear_slot") (param i32)
    (table.set (local.get 0) (ref.null func))))

(module instance $first $table_user)
(module instance $second $table_user)
(assert_return (invoke $first "slot_is_null" (i32.const 0)) (i32.const 0))
(assert_return (invoke $second "slot_is_null" (i32.const 1)) (i32.const 0))
(invoke $first "clear_slot" (i32.const 0))
(assert_return (invoke $second "slot_is_null" (i32.const 0)) (i32.const 1))

;; Host callbacks from different instances access the same per-script store state.
(module definition $counter_user
  (func (export "add") (import "tinywasm" "add_to_counter") (param i32) (result i32)))
(module instance $incrementer $counter_user)
(module instance $observer $counter_user)
(assert_return (invoke $incrementer "add" (i32.const 2)) (i32.const 42))
(assert_return (invoke $observer "add" (i32.const 0)) (i32.const 42))

;; A host memory without a maximum can link only if the import permits it.
(module (import "tinywasm" "memory_unbounded" (memory 0)))
(assert_unlinkable
  (module (import "tinywasm" "memory_unbounded" (memory 0 65536)))
  "incompatible import type")

;; A shared import cannot use an ordinary memory with the same limits.
(module (import "spectest" "memory" (memory 1 2)))
(assert_unlinkable
  (module (import "spectest" "memory" (memory 1 2 shared)))
  "incompatible import type")
