use super::*;

#[test]
fn service_ack_does_not_accept_a_rejection_or_conflicting_fields() {
    for (kind, tag) in [(2, 3), (3, 4)] {
        assert_eq!(
            codec::service_confirmation(&inner(kind, tag, &[])).unwrap(),
            kind == 2
        );
        assert!(codec::service_confirmation(&inner(kind, tag, &integer(1, 1))).is_err());
        assert!(
            codec::service_confirmation(&inner(
                kind,
                tag,
                &[integer(1, 1), integer(1, 0)].concat()
            ))
            .is_err()
        );
        assert!(codec::service_confirmation(&integer(1, kind)).is_err());
        assert!(
            codec::service_confirmation(&[inner(kind, tag, &[]), message(5, &[])].concat())
                .is_err()
        );
    }
}

#[test]
fn missing_mime_only_inherits_a_matching_plain_text_reply() {
    let body = [integer(1, 23), integer(2, 0)].concat();
    assert!(codec::check_request(&inner(0, 2, &body), QUERY).is_err());
    for extra in [
        integer(3, 0),
        integer(3, 237),
        integer(4, 1),
        message(3, &[]),
    ] {
        let packet = inner(2, 4, &[body.clone(), extra, message(5, b"wrong")].concat());
        assert!(codec::text(&packet, QUERY).is_err());
    }
}

#[test]
fn reject_mismatched_items_mime_status_and_tampered_media() -> Result<()> {
    let data = codec::response(QUERY, "test")?;
    for q in [
        Query {
            sequence: 22,
            ..QUERY
        },
        Query { item: 1, ..QUERY },
    ] {
        assert!(codec::text(&data, q).is_err());
        assert!(codec::check_request(&codec::request(QUERY), q).is_err());
    }
    for (code, status) in [(237, 0), (236, 1)] {
        let body = [
            integer(1, 23),
            integer(2, 0),
            integer(3, code),
            integer(4, status),
            message(5, b"ignored"),
        ]
        .concat();
        assert!(codec::text(&inner(2, 4, &body), QUERY).is_err());
    }
    assert!(codec::response(QUERY, &"a".repeat(MAX_TEXT + 1)).is_err());
    let mut packet = codec::application(&SESSION, &data)?;
    for index in 0..packet.len() {
        assert!(codec::decrypt(&SESSION, &packet[..index]).is_err());
    }
    packet[7] = 2;
    assert!(codec::decrypt(&SESSION, &packet).is_err());
    packet[7] = 1;
    packet[10] ^= 1;
    assert!(codec::decrypt(&SESSION, &packet).is_err());
    Ok(())
}
