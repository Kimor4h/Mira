use super::*;

#[test]
fn raw_topics_use_last_clipboard_entry_and_reject_broken_suffixes() {
    // Single-byte protobuf lengths for small, independently assembled peer messages.
    let receive = |topics: &[u8]| {
        let size = u8::try_from(topics.len() + 1).unwrap();
        let mut payload = vec![1, 8, 4, 66, size + 2, 10, size, 0];
        payload.extend(topics);
        clipboard_event(&payload)
    };
    let mut topics = vec![2, 0x20, 0, 236, 1, b'a', 2, 0x20, 2, 236, 1, b'b'];
    topics.extend([7, 0, 0]);
    assert_eq!(receive(&topics), Some(ClipboardEvent::Text("b".into())));
    topics.extend([2, 0x30, 255, 157, 239, 1, b'!']);
    assert_eq!(
        receive(&topics),
        Some(ClipboardEvent::Fetch(Query {
            sequence: 127,
            item: 1
        }))
    );
    topics.extend([2, 0x20, 4, 236, 1, 0xff]);
    assert_eq!(receive(&topics), Some(ClipboardEvent::Unsupported));
    topics.extend([7, 0, 0x80]);
    assert_eq!(receive(&topics), None);
}

#[test]
fn inline_text_roundtrip_handles_utf8_and_length_boundaries() {
    // Expected lengths include the inner topic and then the enclosing bytes field.
    // Each pair is written directly in protobuf wire order.
    for (size, outer, inner, extension) in [
        (128, &[138, 1][..], &[135, 1][..], &[128, 1][..]),
        (11, &[19][..], &[17][..], &[11][..]),
        (3072, &[138, 24][..], &[135, 24][..], &[128, 24][..]),
        (127, &[136, 1][..], &[133, 1][..], &[127][..]),
    ] {
        let mut text = "海🦀".repeat(size / 7);
        text.push_str(&"abcdef"[..size % 7]);
        assert_eq!(text.len(), size);
        for (sequence, header) in [(37, [0x25, 74]), (127, [0x2f, 254])] {
            let expected = [
                &[1, 8, 4, 66][..],
                outer,
                &[10],
                inner,
                &[0, 2],
                &header,
                &[236],
                extension,
                text.as_bytes(),
            ]
            .concat();
            let encoded = text_payload(&text, sequence).unwrap();
            assert_eq!(encoded, expected);
            assert_eq!(
                clipboard_event(&encoded),
                Some(ClipboardEvent::Text(text.clone()))
            );
        }
    }
    assert_eq!(MAX_INLINE_TEXT, 3072);
    let mut too_long = "🌱".repeat(768);
    too_long.push('!');
    for invalid in [too_long.as_str(), ""] {
        assert_eq!(text_payload(invalid, 0), None);
    }
    assert_eq!(clipboard_event(&[0, 8, 4]), None);
}

#[test]
fn inline_text_rejects_nul_and_oversized_incoming_payloads() {
    for text in ["a\0b".to_owned(), "汉".repeat(MAX_INLINE_TEXT / 3 + 1)] {
        assert!(text_payload(&text, 0).is_none());
        let topic = Topic {
            id: CLIPBOARD_TOPIC,
            base: &[0, MIME_TEXT],
            extension: text.as_bytes(),
        };
        assert!(topic.short_text().is_none());
    }
}

#[test]
fn raw_topic_decodes_multibyte_text_with_independent_sequence_bits() {
    let text = "云端同步剪贴板";
    assert_eq!(text.len(), 21);
    for (header, flags) in [(0x2b, 0x84), (0x21, 0xfe)] {
        let mut raw = vec![1, 8, 4, 66, 29, 10, 27, 0, 2, header, flags, 236, 21];
        raw.extend(text.as_bytes());
        assert_eq!(
            clipboard_event(&raw),
            Some(ClipboardEvent::Text(text.to_owned()))
        );
        raw.pop();
        assert_eq!(clipboard_event(&raw), None);
    }
}

#[test]
fn unsupported_and_malformed_topics_never_become_text() {
    let classify = |id, flags, mime| {
        let mut raw = vec![1, 8, 4, 66, 11, 10, 9, 0, id, 0x26, flags, mime, 3];
        raw.extend("星".as_bytes());
        for end in 0..raw.len() {
            assert_eq!(clipboard_event(&raw[..end]), None);
        }
        clipboard_event(&raw)
    };
    assert_eq!(classify(3, 0, 236), None);
    assert_eq!(
        classify(2, 1, 236),
        Some(ClipboardEvent::Fetch(Query {
            sequence: 0,
            item: 0
        }))
    );
    assert_eq!(classify(2, 0, 237), Some(ClipboardEvent::Unsupported));
    let mut record = vec![0, 2, 0x29, 18, 236, 0x80, 1];
    record.extend("λ".repeat(64).as_bytes());
    assert!(decode(&record).is_some());
    while record.pop().is_some() {
        assert!(decode(&record).is_none());
    }
    assert!(decode(&vec![0; MAX_PACKET + 1]).is_none());
    assert!(decode(&[0, 255, 0, 0]).is_none());
}

#[test]
fn lazy_text_keeps_the_desktop_advanced_bit_separate_from_inline_size() {
    for size in [3073, 3078, 3486, 11100, 20479, 20480, MAX_TEXT] {
        let payload = offer_payload(3, size);
        let raw = wire::bytes_field(wire::bytes_field(&payload[1..], 8).unwrap(), 1).unwrap();
        let flags = if size < 20480 { 6 } else { 7 };
        assert_eq!(raw, [0, 2, 0x23, flags, 236, 0]);
        assert_eq!(
            clipboard_event(&payload),
            Some(ClipboardEvent::Fetch(Query {
                sequence: 3,
                item: 0
            }))
        );
    }
}

#[test]
fn offers_and_dynamic_mixed_content_select_plain_text_without_pasting_previews() {
    assert_eq!(
        clipboard_event(&offer_payload(77, MAX_TEXT)),
        Some(ClipboardEvent::Fetch(Query {
            sequence: 77,
            item: 0
        }))
    );
    let name = b"topic.name:universalClipboard";
    let mut packet = vec![0, 255, 0, (name.len() + 3) as u8, 0, 2, name.len() as u8];
    packet.extend(name);
    packet.extend([254, 0x30, 10, 157, MIME_BOTH, 1, b'p']);
    let wrap = |packet: &[u8]| [vec![1], integer(1, 4), message(8, &message(1, packet))].concat();
    assert_eq!(
        clipboard_event(&wrap(&packet)),
        Some(ClipboardEvent::Fetch(Query {
            sequence: 5,
            item: 1
        }))
    );
    packet[7] = b'X';
    assert_eq!(clipboard_event(&wrap(&packet)), None);
}

#[test]
fn gallery_png_without_advanced_flag_is_a_fetch_not_inline_data() {
    let offer = |name: &[u8]| clipboard_event(&encode_topic(23, false, MIME_PNG, name));
    assert_eq!(
        offer(b"Gallery.PNG"),
        Some(ClipboardEvent::Image(Query {
            sequence: 23,
            item: 0
        }))
    );
    for invalid in [
        b"".as_slice(),
        b".png",
        b"a.jpg",
        b"../a.png",
        b"a\0.png",
        b"\xff.png",
    ] {
        assert_eq!(offer(invalid), Some(ClipboardEvent::Unsupported));
    }
}

#[test]
fn notes_jpeg_without_advanced_flag_still_requires_a_matching_safe_filename() {
    let offer = |name: &[u8]| clipboard_event(&encode_topic(23, false, MIME_JPEG, name));
    assert_eq!(
        offer(b"note.jpeg"),
        Some(ClipboardEvent::File(
            Query {
                sequence: 23,
                item: 0
            },
            "note.jpeg".into()
        ))
    );
    for invalid in [
        b"".as_slice(),
        b"note.png",
        b"../note.jpg",
        b"note.txt",
        b"\xff.jpg",
    ] {
        assert_eq!(offer(invalid), Some(ClipboardEvent::Unsupported));
    }
}

#[test]
fn dynamic_topic_registration_before_clipboard_is_ignored() {
    let bytes = b"\x00\xff\x00\x05\x00\x02\x02uv\x02\x20\x00\xec\x02ok";
    let decoded = decode(bytes).unwrap();
    let [registration, inline] = decoded.as_slice() else {
        panic!("expected exactly two records")
    };
    assert_eq!(registration.id, 255);
    assert_eq!(inline.short_text(), Some("ok"));
}

#[test]
fn local_and_wire_file_types_agree_and_reject_mismatches() {
    use crate::clipboard::files::kind;
    for (suffix, code, mime) in [
        ("PDF", 11, "application/pdf"),
        ("zip", 18, "application/zip"),
        (
            "docx",
            36,
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        ),
        (
            "xlsx",
            39,
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        ),
        (
            "pptx",
            42,
            "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        ),
        ("txt", 189, "text/plain"),
        ("mp3", 138, "audio/mpeg"),
        ("mp4", 222, "video/mp4"),
        ("JpG", 155, "image/jpeg"),
        ("jpeg", 155, "image/jpeg"),
    ] {
        let name = format!("文.{suffix}");
        let local = kind(&name).unwrap();
        assert_eq!((local.code, local.mime), (code, mime.as_bytes()));
        assert_eq!(
            clipboard_event(&file_payload(7, &name).unwrap()),
            Some(ClipboardEvent::File(
                Query {
                    sequence: 7,
                    item: 0
                },
                name.clone()
            ))
        );
        let wrong = if code == 11 { 18 } else { 11 };
        assert_eq!(
            clipboard_event(&encode_topic(7, true, wrong, name.as_bytes())),
            Some(ClipboardEvent::Unsupported)
        );
    }
    for name in [
        "../a.txt",
        "COM¹.txt",
        "a\u{202e}.txt",
        "a\0.txt",
        "x.png",
        "a.exe",
        ".a.txt",
    ] {
        assert!(kind(name).is_none());
        assert!(file_payload(7, name).is_none());
        assert_eq!(
            clipboard_event(&encode_topic(7, true, 189, name.as_bytes())),
            Some(ClipboardEvent::Unsupported)
        );
    }
}

#[test]
fn simulated_clipboard_and_wire_agree_on_utf8_byte_limits() {
    use crate::clipboard::{ClipboardSync, Outgoing};
    use std::sync::{Arc, Mutex};
    for (text, inline, allowed) in [
        ("文".repeat(1024), true, true),
        (format!("{}a", "文".repeat(1024)), false, true),
        ("文".repeat(20480), false, true),
        (format!("{}a", "文".repeat(20480)), false, false),
        ("a\0b".to_owned(), false, false),
    ] {
        let current = Arc::new(Mutex::new(String::new()));
        let mut sync = ClipboardSync::simulated(current.clone());
        *current.lock().unwrap() = text.clone();
        assert_eq!(
            matches!(sync.poll_for_send().unwrap(), Some(Outgoing::Send { .. })),
            allowed
        );
        assert_eq!(text_payload(&text, 1).is_some(), inline);
        assert_eq!(valid_text(&text), allowed);
    }
}
