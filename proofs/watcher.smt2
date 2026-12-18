; Heartbeat ages are whole nanoseconds at the two filesystem reads.
; Sleep, wall-clock jumps, missing files and two independent workers are allowed.
(declare-const watchVisible Bool)
(declare-const pollVisible Bool)
(declare-const watchAge Int)
(declare-const pollAge Int)
(define-fun watchAlive () Bool
  (and watchVisible (>= watchAge 0) (< watchAge 20000000000)))
(define-fun pollAlive () Bool
  (and pollVisible (>= pollAge 0) (< pollAge 75000000000)))
(define-fun success () Bool (and watchAlive pollAlive))

; A completed failed API probe is still evidence of a working monitor.
; Only a validated Telegram response counts as polling progress.
(declare-const probeCompleted Bool)
(declare-const apiAvailable Bool)
(declare-const identityValidated Bool)
(declare-const updatesValidated Bool)
(assert (=> updatesValidated identityValidated))
(define-fun refreshWatch () Bool probeCompleted)
(define-fun refreshPoll () Bool updatesValidated)
