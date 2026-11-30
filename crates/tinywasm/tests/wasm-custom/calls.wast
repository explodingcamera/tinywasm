;; tinywasm-fuel: 2
;; Each caller must recover its own memory after returning or catching a throw.
(module $leaf
  (tag (export "tag"))
  (memory 1)
  (data (i32.const 0) "\2a")
  (func (export "read") (result i32) (i32.load (i32.const 0)))
  (func (export "throw") (throw 0))
)
(register "leaf" $leaf)

(module $middle
  (import "leaf" "read" (func $read (result i32)))
  (import "leaf" "throw" (func $throw))
  (memory 1)
  (data (i32.const 0) "\07")
  (func $read-local (result i32) (i32.load (i32.const 0)))
  (func (export "normal") (result i32)
    (i32.add (call $read) (call $read-local)))
  (func $tail-read (param i32) (result i32) (local i64)
    (i32.add (call $read) (local.get 0)))
  (func (export "tail") (result i32) (return_call $tail-read (i32.const 0)))
  (func (export "throw") (return_call $throw))
)
(register "middle" $middle)

(module
  (import "middle" "normal" (func $normal (result i32)))
  (import "middle" "tail" (func $tail (result i32)))
  (import "leaf" "tag" (tag $tag))
  (import "leaf" "throw" (func $throw))
  (import "middle" "throw" (func $tail-throw))
  (memory 1)
  (data (i32.const 0) "\03")

  (func (export "normal") (result i32)
    (i32.add (call $normal) (i32.load (i32.const 0))))
  (func (export "tail") (result i32)
    (i32.add (call $tail) (i32.load (i32.const 0))))
  (func (export "catch-normal") (result i32)
    (block $caught (try_table (catch $tag $caught) (call $throw)))
    (i32.load (i32.const 0)))
  (func (export "catch-tail") (result i32)
    (block $caught (try_table (catch $tag $caught) (call $tail-throw)))
    (i32.load (i32.const 0)))
)
(assert_return (invoke "normal") (i32.const 52))
(assert_return (invoke "tail") (i32.const 45))
(assert_return (invoke "catch-normal") (i32.const 3))
(assert_return (invoke "catch-tail") (i32.const 3))

;; A self-tail call must reset non-parameter locals when reusing a frame.
(module
  (func $run (export "self-tail") (param $n i32) (param $arg i64) (result i64)
    (local $scratch i64)
    (if (i32.eqz (local.get $n))
      (then (return (i64.add (local.get $arg) (local.get $scratch)))))
    (local.set $scratch (i64.const 99))
    (return_call $run (i32.const 0) (local.get $arg))))
(assert_return (invoke "self-tail" (i32.const 1) (i64.const 42)) (i64.const 42))

;; The reused frame must read both source locals before overwriting either parameter.
(module
  (func $swap (export "self-tail-swap") (param $a i32) (param $b i32) (result i32 i32)
    (if (i32.eq (local.get $a) (i32.const 1))
      (then (return_call $swap (local.get $b) (local.get $a))))
    (local.get $a)
    (local.get $b)))
(assert_return (invoke "self-tail-swap" (i32.const 1) (i32.const 42)) (i32.const 42) (i32.const 1))

;; Ordinary calls keep earlier caller operands live across entry and resumption.
(module
  (func $count (param $n i32) (result i32)
    (if (i32.eqz (local.get $n)) (then (return (i32.const 0))))
    (local.set $n (i32.sub (local.get $n) (i32.const 1)))
    (i32.add (i32.const 1) (call $count (local.get $n))))
  (func (export "call-from-local") (param i32) (result i32)
    (i32.add (i32.const 100) (call $count (local.get 0)))))
(assert_return (invoke "call-from-local" (i32.const 4)) (i32.const 104))
