(assert (or
  (and success
       (or (not watchVisible) (not pollVisible) (< watchAge 0) (< pollAge 0)
           (>= watchAge 20000000000) (>= pollAge 75000000000)))
  (and watchVisible pollVisible
       (<= 0 watchAge 19999999999) (<= 0 pollAge 74999999999) (not success))
  (distinct refreshWatch probeCompleted)
  (distinct refreshPoll updatesValidated)))
