(assert
 (or (and permit (> after budget))
     (and permit (< identity 2) (> (* 4 after) (* 3 budget)))
     (and permit (= identity 0) (> (* 100 (+ faq request)) (* 35 budget)))
     (and permit (= identity 1) (> (* 100 (+ guests request)) (* 40 budget)))
     (and (= identity 2) (<= (+ prior request) budget) (not permit))
     (and (not permit) (distinct prior after))))
