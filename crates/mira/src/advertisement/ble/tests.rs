use super::*;

const HEADER: [u8; 7] = [0, 0, 1, 1, 2, 3, 4];
const EXT: [u8; 8] = [0x34, 0x12, 192, 168, 1, 8, 0x12, 0x34];
fn decode(data: &[u8]) -> Option<Advertisement> {
    let mut frame = Fragments::default();
    frame.add_service("FCC0", data);
    frame.decode()
}

#[test]
fn same_event_carriers_and_truncation() {
    let mut frame = Fragments::default();
    frame.add_service("fcc1", &HEADER);
    frame.add_manufacturer(1, &[9, 0x12, 1]);
    assert!(frame.decode().is_none());
    for split in [0, 3, 7] {
        let mut frame = Fragments::default();
        frame.add_service("0000FCC0-0000-1000-8000-00805F9B34FB", &HEADER[..split]);
        if split < 7 {
            frame.add_manufacturer(COMPANY, &[&[255, 0x12][..], &HEADER[split..]].concat());
        }
        if split == 0 {
            assert!(frame.decode().is_none());
            continue;
        }
        let ad = frame.decode().unwrap();
        assert_eq!((ad.kind, ad.id), (1, [1, 2, 3, 4]));
    }
    for m in [vec![1], vec![1, 0x13, 4], vec![0, 0x12, 4]] {
        assert!(
            Fragments {
                service: HEADER[..6].to_vec(),
                manufacturer: m
            }
            .decode()
            .is_none()
        );
    }
    assert!(decode(&vec![0; MAX_PACKET + 1]).is_none());
}

#[test]
fn all_optional_layouts_and_short_fallback() {
    for flags in 0..8 {
        let mut p = HEADER.to_vec();
        p[1] = flags | 0x40;
        if flags & 1 != 0 {
            p.extend([1, 2]);
        }
        if flags & 2 != 0 {
            p.extend([3, 4]);
        }
        if flags & 4 != 0 {
            p.extend([5, 6, 7]);
        }
        let mut boundary = p.len();
        p.extend([0x25, b'a', b'b', b'c', b'd', b'e', 0xa3, 0x20, 0x34, 0x12]);
        // Encode in the opposite direction to the receive-side rotations.
        for (bit, later, start) in [(1, 6, 7), (2, 4, 9)] {
            if flags & bit == 0 && flags & later != 0 {
                boundary += 2;
                p[start..boundary].rotate_right(2);
                let short = decode(&p[..boundary + 1]).unwrap();
                assert!(
                    short.address.is_none() && short.account_hash.is_none() && short.name.is_none()
                );
            }
        }
        let ad = decode(&p).unwrap();
        assert!(ad.screen_on);
        assert_eq!(ad.account_hash, (flags & 1 != 0).then_some([1, 2]));
        assert_eq!(ad.group_id, (flags & 2 != 0).then_some(0x304));
        assert_eq!(ad.no_group_id, (flags & 4 != 0).then_some([5, 6, 7]));
        assert_eq!(ad.name.as_deref(), Some("abcde"));
        assert_eq!(ad.state_version, Some(0x1234));
    }
}

#[test]
fn service_widths_and_endpoint_validation() {
    for long in [false, true] {
        for info in [0, 1] {
            let mut p = HEADER.to_vec();
            p[0] = u8::from(long);
            let len = if info == 0 { 2 } else { 8 };
            p.extend([0x11, 1, 0x31, 2, 0xa3]);
            if long {
                p.extend([len + 1, info]);
            } else {
                p.push(len << 4 | info);
            }
            p.extend(&EXT[..usize::from(len)]);
            let ad = decode(&p).unwrap();
            assert_eq!(ad.state_version, Some(0x1234));
            assert_eq!(
                ad.address,
                (info == 1).then(|| "192.168.1.8:4660".parse().unwrap())
            );
            for end in 0..p.len() {
                assert!(decode(&p[..end]).is_none_or(|ad| ad.address.is_none()));
            }
        }
    }
    for tail in [
        [8, 8, 8, 8, 0, 42],
        [127, 0, 0, 1, 0, 42],
        [192, 168, 1, 2, 0, 0],
        [224, 0, 0, 1, 0, 42],
    ] {
        let p = [&HEADER[..], &[0xa3, 0x81, 0, 0], &tail].concat();
        assert!(decode(&p).unwrap().address.is_none());
    }
}

#[test]
fn fixed_wire_layout_reassembles_address_with_no_account_or_group() {
    let continuation = [7, 0x12, 0x12, 192, 168, 1, 8, 0x12, 0x34, 0xff];
    let mut isolated = Fragments::default();
    isolated.add_manufacturer(COMPANY, &continuation);
    assert!(isolated.decode().is_none());

    // N only: [7..11] carries the first four displaced service bytes.
    let mut frame = Fragments::default();
    frame.add_service("fcc0", &[1, 4, 1, 1, 2, 3, 4, 0xa3, 9, 1, 0x34, 5, 6, 7]);
    frame.add_manufacturer(COMPANY, &continuation);
    let ad = frame.decode().unwrap();
    assert_eq!(ad.no_group_id, Some([5, 6, 7]));
    assert_eq!(ad.address, Some("192.168.1.8:4660".parse().unwrap()));
    assert_eq!(ad.state_version, Some(0x1234));
}

#[test]
fn checksum_and_invalid_fields_fail_closed() {
    let frame = |sum| Fragments {
        service: [&HEADER[..], &[0x04, 7, 1, 2, sum]].concat(),
        manufacturer: vec![2, 0x12, 0x11, 0xff],
    };
    assert!(frame(0xef).decode().is_some());
    assert!(frame(0xee).decode().is_none());
    for tail in [
        &[0x01, 4][..],
        &[0x15, 0, 0, 0, 0, 0],
        &[0x39, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        &[0xa3, 0x21, 1, 2],
        &[0xa3],
        &[0x21, 0xff],
        &[0x21, 10],
        &[0x23, 0xe2, 0x80, 0xae],
    ] {
        assert!(decode(&[&HEADER[..], tail].concat()).is_none());
    }
    let mut hidden = [&HEADER[..], &[0x21, 0xff]].concat();
    hidden[1] = 8;
    let decoded = decode(&hidden).unwrap();
    assert!(decoded.name.is_none());
    assert!(decoded.name_hidden);
}
