(define-fun eligible ((t Int)) Bool
    (and (or (= hourCount 0) (>= (+ newest t) 5000000))
         (or (< hourCount 60) (>= (+ oldestHour t) 3600000000))
         (or (< minuteCount 50) (>= (+ oldestMinute t) 60000000))))
(assert (or (distinct grant (eligible 0))
            (> (+ hourCount extra) 60) (> (+ minuteCount extra) 50)
            (distinct extra (ite (eligible 0) 1 0))
            (not (eligible (* retry 1000000)))
            (and (> retry 0) (eligible (* (- retry 1) 1000000)))))
