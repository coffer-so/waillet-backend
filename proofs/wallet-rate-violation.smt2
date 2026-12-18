; The two most recent admissions suffice. Only a granted request can
; move the window, and pruning must never lose a live admission.
(assert (or (and allowed hasPrevious (< (- now previous) 60000000))
            (and (not allowed) (or (not hasPrevious) (>= (- now previous) 60000000)))
            (and allowed (or (distinct nextLatest now) (distinct nextPrevious latest)))
            (and (not allowed) (or (distinct nextLatest latest) (distinct nextPrevious previous)))
            (and prune (< (- now latest) 60000000))))
