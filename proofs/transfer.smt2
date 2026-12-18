; Stream order from left to right. u64::to_le_bytes and the independent decoder.
(define-sort U64 () (_ BitVec 64))
(declare-const amount U64)
(declare-const decimals (_ BitVec 8))
(assert (distinct amount #x0000000000000000))
(assert (bvule decimals #x13))
(define-fun little ((x U64)) U64
  (concat ((_ extract 7 0) x) ((_ extract 15 8) x) ((_ extract 23 16) x)
          ((_ extract 31 24) x) ((_ extract 39 32) x) ((_ extract 47 40) x)
          ((_ extract 55 48) x) ((_ extract 63 56) x)))
(define-fun decode ((wire U64)) U64
  (bvor
    (bvshl ((_ zero_extend 56) ((_ extract 7 0) wire)) #x0000000000000038)
    (bvshl ((_ zero_extend 56) ((_ extract 15 8) wire)) #x0000000000000030)
    (bvshl ((_ zero_extend 56) ((_ extract 23 16) wire)) #x0000000000000028)
    (bvshl ((_ zero_extend 56) ((_ extract 31 24) wire)) #x0000000000000020)
    (bvshl ((_ zero_extend 56) ((_ extract 39 32) wire)) #x0000000000000018)
    (bvshl ((_ zero_extend 56) ((_ extract 47 40) wire)) #x0000000000000010)
    (bvshl ((_ zero_extend 56) ((_ extract 55 48) wire)) #x0000000000000008)
    ((_ zero_extend 56) ((_ extract 63 56) wire))))
(define-fun systemData () (_ BitVec 96) (concat #x02000000 (little amount)))
(define-fun tokenData () (_ BitVec 80) (concat #x0c (little amount) decimals))

; Post-compilation account roles. In each writable/read-only group either key
; may sort first. The fee payer is key zero and supersedes its readonly flag.
(declare-const sender Int)
(declare-const recipient Int)
(declare-const mint Int)
(declare-const tokenProgram Int)
(declare-const systemProgram Int)
(declare-fun ata (Int Int) Int)
(define-fun src () Int (ata sender mint))
(define-fun dst () Int (ata recipient mint))
(assert (distinct sender recipient systemProgram))
(assert (distinct sender mint src dst tokenProgram))
(declare-const srcFirst Bool)
(declare-const mintFirst Bool)
(define-fun key ((idx Int)) Int
  (ite (= idx 0) sender
    (ite (<= idx 2) (ite (= (= idx 1) srcFirst) src dst)
                    (ite (= (= idx 3) mintFirst) mint tokenProgram))))
(define-fun sourceIx () Int (ite srcFirst 1 2))
(define-fun mintIx () Int (ite mintFirst 3 4))
(define-fun destIx () Int (ite srcFirst 2 1))
(define-fun programIx () Int (ite mintFirst 4 3))
