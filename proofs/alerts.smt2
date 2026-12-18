; One arbitrary selection from the outbox. Age is monotonic elapsed whole seconds.
(declare-const transition Bool)
(declare-const errors Int)
(declare-const previousSummary Bool)
(declare-const age Int)
(assert (and (>= errors 0) (>= age 0)))
(define-fun cooling () Bool (and previousSummary (< age 60)))
(define-fun emit () Bool
  (not (and (not transition) (or (= errors 0) cooling))))
(define-fun summary () Bool (and emit (> errors 0)))
(define-fun pending () Int (ite summary 0 errors))
(define-fun nextAge () Int (ite summary 0 age))
(define-fun hasSummary () Bool (or previousSummary summary))

; One sendMessage completion, including the final attempt before another message.
; retryAfter is the normalized Retry value, clamped to 1..u32::MAX.
(declare-const transient Bool)
(declare-const incident Bool)
(declare-const attempt Int)
(declare-const retryAfter Int)
(assert (and (<= 0 attempt 4294967295) (<= 1 retryAfter 4294967295)))
; 5 << min(attempt, 6), without exponentiation.
(define-fun rawDelay () Int
  (ite (= attempt 0) 5 (ite (= attempt 1) 10 (ite (= attempt 2) 20
  (ite (= attempt 3) 40 (ite (= attempt 4) 80 (ite (= attempt 5) 160 320)))))))
(define-fun backoff () Int (ite (> rawDelay 300) 300 rawDelay))
(define-fun delay () Int (ite transient (ite (> retryAfter backoff) retryAfter backoff) 4))
(define-fun retry () Bool (and transient (or incident (< attempt 2))))
(define-fun nextAttempt () Int (ite (= attempt 4294967295) attempt (+ attempt 1)))
