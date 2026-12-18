; Newest wallet admission in demo mode.
(set-logic QF_LIA)
(declare-const lastAt Int)
(declare-const now Int)
(declare-const seen Bool)
(assert (<= lastAt now))
(define-fun grant () Bool (or (not seen) (<= lastAt (- now 10000000))))
(define-fun nextAt () Int (ite grant now lastAt))
