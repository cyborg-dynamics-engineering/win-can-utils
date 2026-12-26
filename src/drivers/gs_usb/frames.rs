use super::constants::*;
use crosscan::can::CanFrame;

#[derive(Debug)]
pub(super) enum Record {
    Frame(CanFrame),
    Echo(u32),
    Discard,
}

// USB carries fixed-size host records. DLC describes meaningful bytes, not
// record length. Only an incomplete record may return None.
pub(super) fn parse_host_frame_at(
    bytes: &[u8],
    channel_index: u8,
    timestamp_enabled: bool,
    last_ts64: &mut Option<u64>,
    out_wmax: usize,
    pad_pkts_enabled: bool,
) -> Option<(Record, usize)> {
    let header = bytes.get(..GS_HEADER_LEN)?;
    let fd = header[10] & GS_CAN_FLAG_FD != 0;
    let ts_off = GS_HEADER_LEN + if fd { GS_MAX_DATA } else { 8 };
    let mut consumed = ts_off + if timestamp_enabled { GS_TS_LEN } else { 0 };
    if pad_pkts_enabled && out_wmax > 0 {
        consumed = consumed.next_multiple_of(out_wmax);
    }
    bytes.get(..consumed)?;

    let echo = u32::from_le_bytes(header[0..4].try_into().unwrap());
    let raw = u32::from_le_bytes(header[4..8].try_into().unwrap());
    let dlc = usize::from(header[8]);
    let extended = raw & CAN_EFF_FLAG != 0;
    let remote = raw & CAN_RTR_FLAG != 0;
    let error = raw & CAN_ERR_FLAG != 0;
    let id = raw & CAN_EFF_MASK;
    if fd
        || dlc > 8
        || header[9] != channel_index
        || header[10] & (GS_CAN_FLAG_BRS | GS_CAN_FLAG_ESI) != 0
        || (error && (extended || remote))
        || (!error && !extended && id > CAN_SFF_MASK)
    {
        log::warn!(
            "Discarding unsupported gs_usb record: id={raw:#x} dlc={dlc} channel={}",
            header[9]
        );
        return Some((Record::Discard, consumed));
    }
    if echo != GS_CAN_ECHO_ID_UNUSED {
        return Some((Record::Echo(echo), consumed));
    }
    let data = &bytes[GS_HEADER_LEN..GS_HEADER_LEN + dlc];
    let frame = if error {
        CanFrame::new_error(id)
    } else if remote {
        CanFrame::new_remote(id, dlc, extended)
    } else if extended {
        CanFrame::new_eff(id, data)
    } else {
        CanFrame::new(id, data)
    };
    let Ok(mut frame) = frame else {
        return Some((Record::Discard, consumed));
    };

    // Timestamp (if present, may be zero on your device when only MODE flag is set)
    if timestamp_enabled {
        let ts32 = u32::from_le_bytes(bytes[ts_off..ts_off + 4].try_into().unwrap());
        let ts64 = match *last_ts64 {
            Some(prev) => {
                let prev32 = (prev & 0xffff_ffff) as u32;
                let mut base64 = prev & !0xffff_ffff;
                if ts32 < prev32 {
                    base64 += 1u64 << 32;
                }
                base64 | ts32 as u64
            }
            None => ts32 as u64,
        };
        *last_ts64 = Some(ts64);
        frame.set_timestamp(Some(ts64));
        log::debug!("rx: ts32=0x{:08x} → ts64={}", ts32, ts64);
    }

    Some((Record::Frame(frame), consumed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_padded_classic_record_on_fd_adapter_has_one_frame_and_timestamp() {
        let mut bytes = vec![0; 128];
        bytes[..4].copy_from_slice(&u32::MAX.to_le_bytes());
        bytes[4..8].copy_from_slice(&0x123u32.to_le_bytes());
        bytes[8] = 8;
        bytes[12..20].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        bytes[20..24].copy_from_slice(&42u32.to_le_bytes());
        let mut timestamp = None;
        for split in 0..128 {
            assert!(
                parse_host_frame_at(&bytes[..split], 0, true, &mut timestamp, 128, true).is_none()
            );
        }
        let (frame, consumed) =
            parse_host_frame_at(&bytes, 0, true, &mut timestamp, 128, true).unwrap();
        let Record::Frame(frame) = frame else {
            panic!("expected frame")
        };
        assert_eq!(consumed, 128);
        assert_eq!(frame.id(), 0x123);
        assert_eq!(frame.data(), &[1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(frame.timestamp(), Some(42));
    }

    #[test]
    fn incomplete_frame_without_timestamp_waits_for_payload() {
        let mut bytes = [0; 20];
        bytes[..4].copy_from_slice(&u32::MAX.to_le_bytes());
        bytes[8] = 8;
        for split in 0..20 {
            assert!(parse_host_frame_at(&bytes[..split], 0, false, &mut None, 0, false).is_none());
        }
        assert!(matches!(
            parse_host_frame_at(&bytes, 0, false, &mut None, 0, false),
            Some((Record::Frame(_), 20))
        ));
    }

    #[test]
    fn invalid_record_does_not_block_the_next_thousand_frames() {
        let mut good = [0; 20];
        good[..4].copy_from_slice(&u32::MAX.to_le_bytes());
        good[4] = 123;
        for (dlc, flags, len) in [
            (9, 0, 20),
            (15, 0, 20),
            (255, 0, 20),
            (10, GS_CAN_FLAG_FD, 76),
        ] {
            let mut bytes = vec![0; len];
            bytes[..4].copy_from_slice(&u32::MAX.to_le_bytes());
            bytes[8] = dlc;
            bytes[10] = flags;
            bytes.extend(good.repeat(1000));
            let (record, n) = parse_host_frame_at(&bytes, 0, false, &mut None, 64, false).unwrap();
            assert!(matches!(record, Record::Discard));
            assert_eq!(n, len);
            let mut rest = &bytes[n..];
            for _ in 0..1000 {
                let (record, n) =
                    parse_host_frame_at(rest, 0, false, &mut None, 64, false).unwrap();
                assert!(matches!(record,Record::Frame(ref f) if f.id()==123));
                rest = &rest[n..];
            }
            assert!(rest.is_empty());
        }
        good[5] = 9;
        assert!(matches!(
            parse_host_frame_at(&good, 0, false, &mut None, 64, false),
            Some((Record::Discard, 20))
        ));
    }
}
