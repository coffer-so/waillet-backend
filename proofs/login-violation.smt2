(assert (or
  (and firstOK secondOK)
  (and firstOK (or (not present) (not sig1) (>= time1 expiry)
                   (distinct nonce1 nonce) (distinct owner1 owner) (distinct device1 device)))
  (and secondOK (or (not present) (not sig2) (>= time2 expiry)
                    (distinct nonce2 nonce) (distinct owner2 owner) (distinct device2 device)))
  (and (not firstOK) (distinct present remains))))
