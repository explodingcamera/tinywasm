;; Conditional branches preserve live values and use the right condition.
(module
  (func (export "retained-value-before-update-branch") (param i32 i32) (result i32)
    (block (result i32)
      local.get 0
      i32.eqz
      local.get 1
      i32.const 1
      i32.add
      local.tee 1
      br_if 0
    )
    drop
    local.get 1
  )

  (func (export "compare-eqz-br-if") (param i32 i32) (result i32)
    block
      i32.const 1
      local.get 0
      local.get 1
      i32.lt_u
      i32.eqz
      br_if 0
      drop
      i32.const 2
      return
    end
    i32.const 3
  )
  (func (export "compare-unsigned-local-bound") (param $index i32) (param $bound i32) (result i32 i32)
    i32.const 42
    (if (result i32) (i32.lt_u (i32.shl (local.get $index) (i32.const 1)) (local.get $bound))
      (then (i32.const 7))
      (else (i32.const 9))))
  (func (export "compare-immediate-width") (param $value i32) (result i32 i32)
    (if (result i32) (i32.eq (i32.add (local.get $value) (local.get $value)) (i32.const -32768))
      (then (i32.const 1))
      (else (i32.const 2)))
    (if (result i32) (i32.eq (i32.add (local.get $value) (local.get $value)) (i32.const 65536))
      (then (i32.const 3))
      (else (i32.const 4))))
  (func (export "compare-unsigned-local64") (param $left i64) (param $right i64) (result i32 i32)
    (i64.lt_u (local.get $left) (local.get $right))
    (i64.gt_u (local.get $left) (local.get $right)))
)

(assert_return (invoke "retained-value-before-update-branch" (i32.const 0) (i32.const 0)) (i32.const 1))
(assert_return (invoke "retained-value-before-update-branch" (i32.const 1) (i32.const -1)) (i32.const 0))
(assert_return (invoke "compare-eqz-br-if" (i32.const 1) (i32.const 2)) (i32.const 2))
(assert_return (invoke "compare-eqz-br-if" (i32.const 2) (i32.const 1)) (i32.const 3))
(assert_return (invoke "compare-unsigned-local-bound" (i32.const 1) (i32.const 3)) (i32.const 42) (i32.const 7))
(assert_return (invoke "compare-unsigned-local-bound" (i32.const 1) (i32.const 2)) (i32.const 42) (i32.const 9))
(assert_return (invoke "compare-unsigned-local-bound" (i32.const 0x40000000) (i32.const 1)) (i32.const 42) (i32.const 9))
(assert_return (invoke "compare-immediate-width" (i32.const -16384)) (i32.const 1) (i32.const 4))
(assert_return (invoke "compare-immediate-width" (i32.const 32768)) (i32.const 2) (i32.const 3))
(assert_return (invoke "compare-unsigned-local64" (i64.const -1) (i64.const 0)) (i32.const 0) (i32.const 1))

;; An update-and-branch compares the stored value, including when it reads the destination.
(module
  (func (export "add-local-alias") (param $src i64) (param $step i64) (param $dst i64) (result i32 i64)
    (if (result i32)
      (i64.gt_u (local.tee $dst (i64.add (local.get $src) (local.get $step))) (local.get $dst))
      (then (i32.const 0))
      (else (i32.const 1)))
    (local.get $dst))
  (func (export "add-constant") (param $value i64) (param $bound i64) (result i32 i64)
    (if (result i32)
      (i64.gt_u (local.tee $value (i64.add (local.get $value) (i64.const 4294967296))) (local.get $bound))
      (then (i32.const 0))
      (else (i32.const 1)))
    (local.get $value)))

(assert_return (invoke "add-local-alias" (i64.const -2) (i64.const 1) (i64.const 1)) (i32.const 1) (i64.const -1))
(assert_return (invoke "add-constant" (i64.const -4294967296) (i64.const 0)) (i32.const 1) (i64.const 0))
(assert_return (invoke "add-constant" (i64.const -4294967297) (i64.const 0)) (i32.const 0) (i64.const -1))

(module
  (func (export "set32-and-test") (param $value i32) (result i32 i32)
    (local.set $value (i32.add (local.get $value) (i32.const 1)))
    (if (result i32) (i32.ne (local.get $value) (i32.const 0))
      (then (i32.const 1))
      (else (i32.const 0)))
    (local.get $value))
  (func (export "tee64-and-test") (param $value i64) (result i32 i64)
    (if (result i32)
      (i64.eq (i64.const 0) (local.tee $value (i64.sub (local.get $value) (i64.const 4294967296))))
      (then (i32.const 1))
      (else (i32.const 0)))
    (local.get $value)))

(assert_return (invoke "set32-and-test" (i32.const -1)) (i32.const 0) (i32.const 0))
(assert_return (invoke "set32-and-test" (i32.const 2147483647)) (i32.const 1) (i32.const -2147483648))
(assert_return (invoke "tee64-and-test" (i64.const 4294967296)) (i32.const 1) (i64.const 0))
(assert_return (invoke "tee64-and-test" (i64.const 4294967295)) (i32.const 0) (i64.const -1))

;; Bit-test branches mask the shift count and preserve values in the other lane.
(module
  (global $bits32 i32 (i32.const -2147483648))
  (global $bits64 i64 (i64.const -9223372036854775808))

  (func (export "bit-test32") (param $shift i32) (result i64 i32)
    i64.const 42
    (if (result i32)
      (i32.and (i32.shr_u (global.get $bits32) (local.get $shift)) (i32.const 1))
      (then (i32.const 1))
      (else (i32.const 0))))

  (func (export "bit-test64") (param $shift i64) (result i32 i64)
    i32.const 42
    (if (result i64)
      (i64.eqz (i64.and (i64.shr_u (global.get $bits64) (local.get $shift)) (i64.const 1)))
      (then (i64.const 0))
      (else (i64.const 1)))))

(assert_return (invoke "bit-test32" (i32.const 63)) (i64.const 42) (i32.const 1))
(assert_return (invoke "bit-test32" (i32.const 62)) (i64.const 42) (i32.const 0))
(assert_return (invoke "bit-test64" (i64.const 127)) (i32.const 42) (i64.const 1))
(assert_return (invoke "bit-test64" (i64.const 126)) (i32.const 42) (i64.const 0))

;; A result-carrying branch from the then arm bypasses the else arm.
(module
  (func (export "if-then-branch") (param i32 i32) (result i32)
    (block (result i32)
      (if (result i32) (local.get 0)
        (then (br 1 (i32.const 3)))
        (else (local.get 1)))))
)
(assert_return (invoke "if-then-branch" (i32.const 0) (i32.const 6)) (i32.const 6))
(assert_return (invoke "if-then-branch" (i32.const 1) (i32.const 6)) (i32.const 3))

;; A branch preserves its mixed-width results while discarding lane-specific
;; temporaries above values that predate the block.
(module
  (func (export "mixed-width-branch") (result i64)
    i64.const 40
    (block (result i64 i32)
      i32.const 99
      i64.const 98
      v128.const i32x4 1 2 3 4
      i64.const 9
      i32.const 7
      br 0)
    drop
    i64.add)
)
(assert_return (invoke "mixed-width-branch") (i64.const 49))

;; Local reads on either side of a loop header must remain separate.
(module
  (func (export "i32-add-locals-across-loop-boundary") (param i32) (result i32)
    (block (result i32)
      (local.get 0)
      (loop (param i32) (result i32)
        (local.get 0)
        (i32.add)
        (br 1))))

  (func (export "i64-add-locals-across-loop-boundary") (param i64) (result i64)
    (block (result i64)
      (local.get 0)
      (loop (param i64) (result i64)
        (local.get 0)
        (i64.add)
        (br 1))))
)
(assert_return (invoke "i32-add-locals-across-loop-boundary" (i32.const 7)) (i32.const 14))
(assert_return (invoke "i64-add-locals-across-loop-boundary" (i64.const 9)) (i64.const 18))

;; Branches deliver the block result or loop parameter to the local.tee.
(module
  (func $forty-two (result i32) i32.const 42)

  (func (export "tee-after-block") (param i32 i32) (result i32)
    block (result i32)
      local.get 0
      i32.eqz
      if
        call $forty-two
        br 1
      end
      local.get 0
    end
    local.tee 1
    drop
    local.get 1)

  (func (export "tee-after-if") (param i32 i32) (result i32)
    local.get 0
    if (result i32)
      call $forty-two
    else
      local.get 0
    end
    local.tee 1
    drop
    local.get 1)

  (func (export "tee-at-loop-header") (param i32 i32) (result i32)
    local.get 0
    loop (param i32) (result i32)
      local.tee 1
      i32.const 40
      i32.lt_u
      if (result i32)
        local.get 1
        i32.const 21
        i32.add
        br 1
      else
        local.get 1
      end
    end)
)
(assert_return (invoke "tee-after-block" (i32.const 5) (i32.const 7)) (i32.const 5))
(assert_return (invoke "tee-after-block" (i32.const 0) (i32.const 7)) (i32.const 42))
(assert_return (invoke "tee-after-if" (i32.const 0) (i32.const 7)) (i32.const 0))
(assert_return (invoke "tee-after-if" (i32.const 1) (i32.const 7)) (i32.const 42))
(assert_return (invoke "tee-at-loop-header" (i32.const 40) (i32.const 7)) (i32.const 40))
(assert_return (invoke "tee-at-loop-header" (i32.const 0) (i32.const 7)) (i32.const 42))

;; A branch to a block with no results discards its temporary from the i64 lane,
;; even when the function is called repeatedly.
(module
  (func $branch (result i32)
    (block
      (i64.const 7)
      (i32.const 1)
      (br_if 0)
      (unreachable))
    (i32.const 0))

  (func (export "empty-branch-results") (param i32) (result i32)
    (local i32)
    (local.set 1 (local.get 0))
    (block
      (loop
        (br_if 1 (i32.eqz (local.get 1)))
        (drop (call $branch))
        (local.set 1 (i32.sub (local.get 1) (i32.const 1)))
        (br 0)))
    (i32.const 0))
)
(assert_return (invoke "empty-branch-results" (i32.const 40000)) (i32.const 0))

;; Reduced from miniz_oxide's Huffman-table builder. A branch to a block with
;; no results must discard the selection result before the next iteration.
(module
  (func (export "branch-drops-retained") (result i32)
    (local $iteration i32)
    (local $count i32)
    (local $result i32)
    block $done
      loop $outer
        block $scan-done
          i32.const 7
          i32.const 20
          local.get $iteration
          select
          local.get $iteration
          i32.eqz
          if
            br $scan-done
          end
          i32.const 2
          local.set $count
          loop $inner
            local.get $count
            i32.const 1
            i32.sub
            local.tee $count
            br_if $inner
          end
          local.set $result
          br $done
        end
        local.get $iteration
        i32.const 1
        i32.add
        local.set $iteration
        br $outer
      end
    end
    local.get $result)
)
(assert_return (invoke "branch-drops-retained") (i32.const 7))

;; A load used as a branch condition still writes the local and preserves
;; values that were live before the block.
(module
  (memory 1)
  (data (i32.const 4) "\07")
  (func (export "load-condition") (param i32 i64) (result i64 i32) (local i32)
    local.get 1
    (block $done
      (br_if $done (local.tee 2 (i32.load (local.get 0))))
      (local.set 2 (i32.const 9)))
    local.get 2))
(assert_return (invoke "load-condition" (i32.const 4) (i64.const 23)) (i64.const 23) (i32.const 7))
(assert_return (invoke "load-condition" (i32.const 0) (i64.const 23)) (i64.const 23) (i32.const 9))

;; A branch on a false comparison also takes the else arm for NaN.
(module
  (func (export "float-condition") (param f64) (result i32)
    (if (result i32) (f64.lt (local.get 0) (f64.const 1))
      (then (i32.const 5)) (else (i32.const 6))))
  (func (export "countdown") (param i32) (result i32)
    (loop $again
      (br_if $again (local.tee 0 (i32.sub (local.get 0) (i32.const 1)))))
    (local.get 0)))
(assert_return (invoke "float-condition" (f64.const 0)) (i32.const 5))
(assert_return (invoke "float-condition" (f64.const nan)) (i32.const 6))
;; More iterations than one default WAST fuel slice.
(assert_return (invoke "countdown" (i32.const 70000)) (i32.const 0))

;; The left operand is read before the right operand overwrites its local.
(module
  (func (export "add-before-local-write") (param i32) (result i32)
    (i32.add (local.get 0) (i32.clz (local.tee 0 (i32.const 16))))))
(assert_return (invoke "add-before-local-write" (i32.const 3)) (i32.const 30))
