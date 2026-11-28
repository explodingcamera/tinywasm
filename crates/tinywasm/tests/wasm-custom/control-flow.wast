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
)

(assert_return (invoke "retained-value-before-update-branch" (i32.const 0) (i32.const 0)) (i32.const 1))
(assert_return (invoke "retained-value-before-update-branch" (i32.const 1) (i32.const -1)) (i32.const 0))
(assert_return (invoke "compare-eqz-br-if" (i32.const 1) (i32.const 2)) (i32.const 2))
(assert_return (invoke "compare-eqz-br-if" (i32.const 2) (i32.const 1)) (i32.const 3))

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
