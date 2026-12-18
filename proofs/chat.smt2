; One arbitrary chats row. Keys and UUIDs are opaque equality classes.
(declare-const owner Int)
(declare-const device Int)
(declare-const sid Int)
(declare-const revision Int)
(declare-const turns Int)
(declare-const actor Int)
(declare-const install Int)
(declare-const replacement Int)
(declare-const reset Bool)
(declare-const expired Bool)
(declare-const savedOwner Int)
(declare-const savedDevice Int)
(declare-const savedSid Int)
(declare-const savedRev Int)
(declare-const liveAtSave Bool)
(assert (and (>= revision 0) (<= 0 turns) (<= turns 24)))
(assert (distinct sid replacement))

; current, ON CONFLICT(address,device), cases for session and history.
(define-fun touches () Bool (and (= owner actor) (= device install)))
(define-fun rotate () Bool (and touches (or reset expired)))
(define-fun currentSid () Int (ite rotate replacement sid))
(define-fun currentTurns () Int (ite rotate 0 turns))

; save of an arbitrary in-flight request after the upsert.
(define-fun canSave ((actualRev Int)) Bool
  (and (= owner savedOwner) (= device savedDevice) (= currentSid savedSid)
       (= actualRev savedRev) liveAtSave))
(define-fun accepted () Bool (canSave revision))
(define-fun nextRev () Int (ite accepted (+ revision 1) revision))
(define-fun nextTurns () Int
  (ite accepted (+ 1 (ite (>= currentTurns 24) (- currentTurns 1) currentTurns)) currentTurns))
