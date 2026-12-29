use super::*;

#[test]
fn sender_honors_sdk_limits_and_fragment_cap() -> Result<()> {
    let text = "📋".repeat(MAX_TEXT / 4);
    let response = codec::response(QUERY, &text)?;
    for limit in [1024, 4096, 0xff00] {
        let packets = codec::application_packets(&SESSION, &response, limit)?;
        let mut parts = codec::Fragments::default();
        let mut record = None;
        for packet in packets {
            assert!(packet.len() <= limit as usize);
            assert!(record.is_none());
            record = parts.push(&SESSION, &packet)?;
        }
        assert_eq!(codec::text(codec::payload(&record.unwrap())?, QUERY)?, text);
    }
    for limit in [0, 32, 36, 512, 65536] {
        assert!(codec::application_packets(&SESSION, &response, limit).is_err());
    }
    Ok(())
}

#[test]
fn sdk_fragments_require_order_consistent_counts_and_authentication() -> Result<()> {
    let fragment = |index: u16, count: u16, bytes: &[u8]| -> Result<Vec<u8>> {
        let mut packet = vec![0x82, 0x18];
        packet.extend(u16::try_from(bytes.len() + 36)?.to_be_bytes());
        packet.extend(index.to_be_bytes());
        packet.extend(count.to_be_bytes());
        packet.extend(seal(&SESSION, bytes)?);
        Ok(packet)
    };
    let first = fragment(0, 2, b"first")?;
    let second = fragment(1, 2, b"second")?;
    let mut parts = codec::Fragments::default();
    assert!(parts.push(&SESSION, &second).is_err());
    assert!(parts.push(&SESSION, &first)?.is_none());
    assert!(parts.push(&SESSION, &first).is_err());
    assert!(parts.push(&SESSION, &fragment(1, 3, b"bad")?).is_err());
    assert!(parts.push(&[0; 32], &second).is_err());
    assert_eq!(
        parts.push(&SESSION, &second)?.unwrap().as_slice(),
        b"firstsecond"
    );
    assert!(parts.push(&SESSION, &fragment(0, 65, b"a")?).is_err());
    assert!(
        parts
            .push(&SESSION, &fragment(0, 2, &[0; 40000])?)?
            .is_none()
    );
    assert!(parts.push(&SESSION, &fragment(1, 2, &[0; 40000])?).is_err());
    Ok(())
}
