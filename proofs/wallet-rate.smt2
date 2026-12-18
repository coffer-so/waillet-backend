; One verified wallet across all devices and processes. Admissions are
; serialized by the row lock. Times are integer microseconds.
(set-logic QF_LIA)
(declare-const previous Int)
(declare-const latest Int)
(declare-const now Int)
(declare-const hasPrevious Bool)
(assert (<= previous latest))
(assert (<= latest now))
(define-fun limit () Int (- now 60000000))
(define-fun allowed () Bool (or (not hasPrevious) (<= previous limit)))
(define-fun nextPrevious () Int (ite allowed latest previous))
(define-fun nextLatest () Int (ite allowed now latest))
(define-fun prune () Bool (<= latest limit))
