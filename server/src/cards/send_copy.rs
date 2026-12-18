//! Display copy only. This module never decides whether a transfer is valid.
#[derive(Clone, Copy)]
pub(super) enum Status {
    Review,
    Failed,
    Unverified,
    Reopen,
}

struct Replies {
    review: &'static str,
    failed: &'static str,
    unverified: &'static str,
    reopen: &'static str,
}

const EN: Replies = Replies {
    review: "Transfer prepared. Review the network, recipient, asset, amount and fee. Nothing has been sent.",
    failed: "No transfer prepared. Check the recipient, network, token, amount and balance including fees. Nothing has been sent.",
    unverified: "Network verification failed. Check the transfer details and try again. Nothing has been sent.",
    reopen: "Review the amount and recipient in the previous transfer draft. Nothing has been sent.",
};

const RU: Replies = Replies {
    review: "Перевод подготовлен. Проверь сеть, адрес получателя, токен, сумму и комиссию. Ничего не отправлено.",
    failed: "Перевод не подготовлен. Проверь адрес получателя, сеть, токен, сумму и остаток с учётом комиссии. Ничего не отправлено.",
    unverified: "Не удалось проверить перевод в сети. Проверь данные и попробуй ещё раз. Ничего не отправлено.",
    reopen: "Открой черновик последнего перевода и проверь сумму и адрес. Ничего не отправлено.",
};

const ES: Replies = Replies {
    review: "Transferencia preparada. Revisa la red, el destinatario, el token, el importe y la comisión. No se ha enviado nada.",
    failed: "No se pudo preparar la transferencia. Revisa el destinatario, la red, el token, el importe y el saldo para cubrir la comisión. No se ha enviado nada.",
    unverified: "No se pudo verificar la transferencia en la red. Revisa los datos e inténtalo de nuevo. No se ha enviado nada.",
    reopen: "Revisa el importe y el destinatario del borrador anterior. No se ha enviado nada.",
};

const FR: Replies = Replies {
    review: "Virement préparé. Vérifiez le réseau, le destinataire, le jeton, le montant et les frais. Rien n’a été envoyé.",
    failed: "Impossible de préparer le virement. Vérifiez le destinataire, le réseau, le jeton, le montant et le solde disponible, frais compris. Rien n’a été envoyé.",
    unverified: "Vérification du réseau impossible. Vérifiez les détails du virement et réessayez. Rien n’a été envoyé.",
    reopen: "Vérifiez le montant et le destinataire du dernier brouillon. Rien n’a été envoyé.",
};

const PT: Replies = Replies {
    review: "Transferência preparada. Confira a rede, o destinatário, o token, o valor e a taxa. Nada foi enviado.",
    failed: "Não foi possível preparar a transferência. Confira o destinatário, a rede, o token, o valor e o saldo para cobrir a taxa. Nada foi enviado.",
    unverified: "Não foi possível verificar a transferência na rede. Confira os dados e tente de novo. Nada foi enviado.",
    reopen: "Confira o valor e o destinatário no rascunho anterior. Nada foi enviado.",
};

const UK: Replies = Replies {
    review: "Переказ підготовлено. Перевір мережу, адресу отримувача, токен, суму й комісію. Нічого не надіслано.",
    failed: "Переказ не підготовлено. Перевір адресу отримувача, мережу, токен, суму й баланс з урахуванням комісії. Нічого не надіслано.",
    unverified: "Не вдалося перевірити переказ у мережі. Перевір дані й спробуй ще раз. Нічого не надіслано.",
    reopen: "Перевір суму й адресу отримувача в попередній чернетці. Нічого не надіслано.",
};

const DE: Replies = Replies {
    review: "Überweisung vorbereitet. Prüfe Netzwerk, Empfänger, Token, Betrag und Gebühr. Es wurde nichts gesendet.",
    failed: "Überweisung konnte nicht vorbereitet werden. Prüfe Empfänger, Netzwerk, Token, Betrag und Guthaben einschließlich der Gebühr. Es wurde nichts gesendet.",
    unverified: "Die Überweisung konnte im Netzwerk nicht geprüft werden. Prüfe die Angaben und versuche es erneut. Es wurde nichts gesendet.",
    reopen: "Prüfe Betrag und Empfänger im letzten Entwurf. Es wurde nichts gesendet.",
};

const IT: Replies = Replies {
    review: "Trasferimento preparato. Verifica rete, destinatario, token, importo e commissione. Nessun invio effettuato.",
    failed: "Impossibile preparare il trasferimento. Verifica destinatario, rete, token, importo e saldo disponibile per la commissione. Nessun invio effettuato.",
    unverified: "Verifica in rete non riuscita. Controlla i dati del trasferimento e riprova. Nessun invio effettuato.",
    reopen: "Controlla importo e destinatario nella bozza precedente. Nessun invio effettuato.",
};

const NL: Replies = Replies {
    review: "Overboeking voorbereid. Controleer het netwerk, de ontvanger, de token, het bedrag en de kosten. Er is niets verzonden.",
    failed: "De overboeking kon niet worden voorbereid. Controleer de ontvanger, het netwerk, de token, het bedrag en je saldo inclusief kosten. Er is niets verzonden.",
    unverified: "De overboeking kon niet via het netwerk worden gecontroleerd. Controleer de gegevens en probeer opnieuw. Er is niets verzonden.",
    reopen: "Controleer het bedrag en de ontvanger in het vorige concept. Er is niets verzonden.",
};

const PL: Replies = Replies {
    review: "Przelew przygotowany. Sprawdź sieć, odbiorcę, token, kwotę i opłatę. Nic nie wysłano.",
    failed: "Nie udało się przygotować przelewu. Sprawdź odbiorcę, sieć, token, kwotę i saldo z uwzględnieniem opłaty. Nic nie wysłano.",
    unverified: "Nie udało się zweryfikować przelewu w sieci. Sprawdź dane i spróbuj ponownie. Nic nie wysłano.",
    reopen: "Sprawdź kwotę i odbiorcę w poprzednim szkicu przelewu. Nic nie wysłano.",
};

const TR: Replies = Replies {
    review: "Transfer hazırlandı. Ağı, alıcıyı, tokeni, tutarı ve ücreti kontrol et. Hiçbir şey gönderilmedi.",
    failed: "Transfer hazırlanamadı. Alıcıyı, ağı, tokeni, tutarı ve ücret dahil bakiyeni kontrol et. Hiçbir şey gönderilmedi.",
    unverified: "Transfer ağda doğrulanamadı. Bilgileri kontrol edip tekrar dene. Hiçbir şey gönderilmedi.",
    reopen: "Önceki taslaktaki tutarı ve alıcıyı kontrol et. Hiçbir şey gönderilmedi.",
};

const ID: Replies = Replies {
    review: "Transfer telah disiapkan. Periksa jaringan, penerima, token, jumlah, dan biaya. Belum ada dana yang dikirim.",
    failed: "Transfer tidak dapat disiapkan. Periksa penerima, jaringan, token, jumlah, dan kecukupan saldo termasuk biaya. Belum ada dana yang dikirim.",
    unverified: "Transfer tidak dapat diverifikasi di jaringan. Periksa detailnya dan coba lagi. Belum ada dana yang dikirim.",
    reopen: "Periksa jumlah dan penerima pada draf sebelumnya. Belum ada dana yang dikirim.",
};

// Match complete words only. Never search inside an address or copy input into a reply.
fn language(text: &str) -> &'static Replies {
    let normalized = text.to_lowercase();
    let words: Vec<_> = normalized
        .split_whitespace()
        .map(|w| w.trim_end_matches(['.', ',', '!', ':', '?']))
        .filter(|w| !w.is_empty())
        .collect();
    match words.join(" ").as_str() {
        "делай"
        | "сделай"
        | "давай"
        | "давай делай"
        | "да делай"
        | "делай перевод"
        | "сделай перевод"
        | "выполняй"
        | "подтверждаю"
        | "отправляй"
        | "переводи" => return &RU,
        "роби" | "зроби" => return &UK,
        "hazlo" | "adelante" => return &ES,
        "faça" => return &PT,
        "mach es" => return &DE,
        "vas y" | "vas-y" => return &FR,
        "fallo" | "procedi" => return &IT,
        "doe het" | "ga door" => return &NL,
        "zrób to" => return &PL,
        "yap" | "devam et" => return &TR,
        "lakukan" | "lanjutkan" => return &ID,
        _ => {}
    }
    for word in &words {
        return match *word {
            "send" | "transfer" | "pay" => &EN,
            "отправь"
            | "отправьте"
            | "отправить"
            | "переведи"
            | "переведите"
            | "перевести"
            | "скинь"
            | "скиньте"
            | "скинуть"
            | "кинь"
            | "закинь"
            | "перекинь"
            | "пошли"
            | "вышли"
            | "отошли"
            | "пришли" => &RU,
            "надішли"
            | "надіслати"
            | "відправ"
            | "відправити"
            | "перекажи"
            | "надішліть"
            | "відправте"
            | "переказати" => &UK,
            "envía" | "envíe" | "transfiere" => &ES,
            "envie" | "mande" | "transfira" => &PT,
            "envia" | "enviar" | "manda" | "mandar" | "transferir" => {
                if words.iter().any(|w| {
                    matches!(
                        *w,
                        "endereço"
                            | "endereco"
                            | "carteira"
                            | "destinatário"
                            | "para"
                            | "ao"
                            | "pra"
                    )
                }) {
                    &PT
                } else {
                    &ES
                }
            }
            "invia" | "inviare" | "trasferisci" | "trasferire" => &IT,
            "envoie" | "envoyer" | "envoyez" | "transfère" | "transfere" | "transférer"
            | "transferer" => &FR,
            "sende" | "senden" | "schick" | "schicke" | "schicken" | "überweise" | "ueberweise"
            | "überweisen" => &DE,
            "stuur" | "verstuur" => &NL,
            "wyślij" | "wyslij" | "przelej" | "prześlij" | "przeslij" | "wysłać" => &PL,
            "gönder" | "gonder" => &TR,
            "kirim" => &ID,
            _ => continue,
        };
    }
    &EN
}

pub(super) fn status(text: &str, state: Status) -> &'static str {
    let copy = language(text);
    match state {
        Status::Review => copy.review,
        Status::Failed => copy.failed,
        Status::Unverified => copy.unverified,
        Status::Reopen => copy.reopen,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Status::*;

    #[test]
    fn exact_commands_and_confirmations_select_all_four_states() {
        for (request, confirmation, messages, ending) in [
            ("Please send", "do it", &EN, "Nothing has been sent."),
            (
                "Пожалуйста, переведи",
                "Да, делай!",
                &RU,
                "Ничего не отправлено.",
            ),
            ("Envía", "hazlo", &ES, "No se ha enviado nada."),
            ("ENVOIE", "vas y", &FR, "Rien n’a été envoyé."),
            ("Envie", "faça", &PT, "Nada foi enviado."),
            ("Будь ласка, надішли", "зроби", &UK, "Нічого не надіслано."),
            (
                "Bitte überweise",
                "mach es",
                &DE,
                "Es wurde nichts gesendet.",
            ),
            ("Invia", "procedi", &IT, "Nessun invio effettuato."),
            ("Stuur", "doe het", &NL, "Er is niets verzonden."),
            ("WYŚLIJ", "zrób to", &PL, "Nic nie wysłano."),
            ("Gönder", "devam et", &TR, "Hiçbir şey gönderilmedi."),
            ("Kirim", "lanjutkan", &ID, "Belum ada dana yang dikirim."),
        ] {
            let input = format!("{request} 1 SOL So11111111111111111111111111111111111111112");
            for (state, expected) in [
                (Review, messages.review),
                (Failed, messages.failed),
                (Unverified, messages.unverified),
                (Reopen, messages.reopen),
            ] {
                let reply = status(&input, state);
                assert_eq!(reply, expected, "{request}");
                assert!(reply.ends_with(ending));
                assert!(!reply.contains("1111"));
            }
            assert_eq!(status(confirmation, Reopen), messages.reopen);
            assert_ne!(messages.review, messages.failed);
            assert_ne!(messages.unverified, messages.failed);
        }
    }

    #[test]
    fn addresses_and_substrings_are_never_language_signals() {
        assert_eq!(
            status("stuur1111111111111111111111111111111111", Failed),
            EN.failed
        );
        assert_eq!(status("заотправьте отправька", Failed), EN.failed);
        assert_eq!(
            status("gonder1111111111111111111 переведи 1 SOL", Review),
            RU.review
        );
        assert_eq!(status("send 1 SOL на адрес", Review), EN.review);
        assert_eq!(status("EnvIa 1 SOL para carteira", Review), PT.review);
        assert_eq!(status("Envia 1 SOL a dirección", Review), ES.review);
        assert_eq!(status("stuur maar", Reopen), NL.reopen);
        assert_eq!(status("да, делай ещё", Reopen), EN.reopen);
    }
}
