(assert (or
  ; An untrusted update can request telemetry, or a full queue admits a reply.
  (and reply (or (not privateChat) (distinct sender owner) (distinct chat owner)
                 (not human) (not correctTarget) (not recognized) (>= queued 10)))
  ; An alert or reply can be addressed to anyone other than the configured owner.
  (and (or alert reply) (distinct recipient owner))
  ; Two private request bodies alter a recorded field under identical public inputs.
  (distinct (recorded privateA) (recorded privateB))
  ; A label outside the fixed vocabulary escapes via /logs or an error summary.
  (and (not (known label)) (distinct (kind (rendered label)) "unknown"))
  (and (known label) (distinct (kind (rendered label)) label))))
