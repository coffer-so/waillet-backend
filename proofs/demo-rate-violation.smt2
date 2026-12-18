(assert (or (and grant seen (< (- now lastAt) 10000000))
            (and (not grant) (or (not seen) (>= (- now lastAt) 10000000)))
            (and grant (distinct nextAt now))
            (and (not grant) (distinct nextAt lastAt))))
