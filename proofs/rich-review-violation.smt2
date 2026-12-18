(assert (or (and review (or (not explicit) opened (not builderOK) (not bound)
                            (not eligible) (<= deadline now)))
            (and review (> expires (+ now 45)))
            (and explicit builderOK bound eligible (not opened) (> deadline now) (not review))))
