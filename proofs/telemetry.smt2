; One Telegram update and any simultaneous alert. Missing numeric IDs map to 0.
(declare-const owner Int)
(declare-const chat Int)
(declare-const sender Int)
(declare-const privateChat Bool)
(declare-const human Bool)
(declare-const correctTarget Bool)
(declare-const command String)
(declare-const queued Int)
(declare-const alert Bool)
(assert (and (> owner 0) (< owner 4503599627370496) (<= 0 queued 10)))
(define-fun recognized () Bool
  (or (= command "/start") (= command "/help") (= command "/stats")
      (= command "/status") (= command "/tokens") (= command "/usage")
      (= command "/chats") (= command "/users") (= command "/load")
      (= command "/health") (= command "/logs")))
(define-fun accepted () Bool
  (and privateChat (= chat owner) (= sender owner) human correctTarget recognized))
(define-fun reply () Bool (and accepted (< queued 10)))
(define-fun recipient () Int owner)

; Project one event. The request content can vary independently of the
; matched route template and all publicly released operational quantities.
(declare-const route String)
(declare-const privateA String)
(declare-const privateB String)
(declare-const timestamp Int)
(declare-const status Int)
(declare-const elapsed Int)
(declare-datatypes () ((Event (event (at Int) (kind String) (code Int) (ms Int)))))
(define-fun recorded ((payload String)) Event
  (event timestamp
    (ite (= route "/v1/challenge") "challenge"
    (ite (= route "/v1/login") "login"
    (ite (= route "/v1/reset") "reset"
    (ite (= route "/v1/chat") "chat"
    (ite (= route "/v1/coffer/faq") "faq"
    (ite (= route "/v1/wallet") "wallet"
    (ite (or (= route "/health") (= route "/ready")) "database" "unknown")))))))
    status elapsed))

; Snapshot labels are untrusted at the bot boundary, even for the last error.
(declare-const label String)
(define-fun known ((k String)) Bool
  (or (= k "challenge") (= k "login") (= k "wallet") (= k "chat") (= k "faq")
      (= k "reset") (= k "sweep") (= k "panic") (= k "model")
      (= k "rpc") (= k "mcp") (= k "jupiter") (= k "kamino")
      (= k "vybe") (= k "budget") (= k "database") (= k "startup")
      (= k "cancelled")))
(define-fun rendered ((k String)) Event
  (event timestamp (ite (known k) k "unknown") status elapsed))
