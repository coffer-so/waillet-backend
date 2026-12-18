(assert (or
  ; An actor changed a different wallet or device during a reset.
  (and (or (distinct owner actor) (distinct device install))
       (or (distinct currentSid sid) (distinct currentTurns turns)))
  ; A same-key reset or expiration failed to empty and replace the old chat.
  (and (= owner actor) (= device install) (or reset expired)
       (or (= sid currentSid) (distinct currentTurns 0)))
  ; An unrelated, stale or expired write committed.
  (and accepted (or (distinct owner savedOwner) (distinct device savedDevice)
                    (distinct savedRev revision) (distinct savedSid currentSid)
                    (not liveAtSave)))
  ; A late response from the replaced session was accepted.
  (and rotate (= savedSid sid) accepted)
  ; Two responses from a single snapshot both commit.
  (and accepted (canSave nextRev))
  (< nextTurns 0) (> nextTurns 24)))
