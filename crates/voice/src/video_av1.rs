//! AV1 for Go Live, sent and watched: a DAVE-encrypted frame packetized as AOM's AV1 RTP payload
//! format (v1.0.0, one spatial layer), the way libwebrtc's packetizer does in Discord's
//! client (its log: "payload_name: AV1", NVIDIA's encoder at preset P6).
//!
//! NVIDIA's encoder gives each picture as OBUs, each with its size. DAVE (davey) drops the
//! temporal delimiter, keeps every OBU's header and size in clear, and writes the last one
//! without a size so its trailer can follow; that last OBU runs to the frame's end. Here
//! each OBU becomes an element without its size field (the element's length says it), in
//! packets that start with the aggregation header: Z (the first element continues the last
//! packet's), Y (the last one continues in the next), W = 0 (every element has a length
//! prefix) and N (a keyframe's first packet: a new coded video sequence). The picture's last
//! packet has the marker bit. A viewer rebuilds every OBU with its size and the last one
//! without, which is what DAVE authenticated: `Fragments` does that for a watched stream
//! (it follows Serein's receiver, which was checked against Discord's traffic), and
//! `for_decoder` turns the decrypted picture into the stream a decoder takes.
use crate::video::Packet;

/// The payload types offered for AV1 and its retransmissions (Serein's numbering).
pub(crate) const AV1_PAYLOAD_TYPE: u8 = 105;
pub(crate) const AV1_RTX_PAYLOAD_TYPE: u8 = 106;

const OBU_SEQUENCE_HEADER: u8 = 1;
const OBU_TEMPORAL_DELIMITER: u8 = 2;
/// The most a picture may be: as for H.264.
const MAX_FRAME: usize = 2 * 1024 * 1024 + 64 * 1024;

/// A LEB128 value and its length in bytes.
fn leb(data: &[u8]) -> Option<(usize, usize)> {
    let mut value = 0usize;
    for (i, &byte) in data.iter().take(8).enumerate() {
        value |= usize::from(byte & 127) << (i * 7);
        if byte & 128 == 0 {
            return Some((value, i + 1));
        }
    }
    None
}

fn write_leb(mut value: usize, out: &mut Vec<u8>) {
    while value >= 128 {
        out.push((value as u8 & 127) | 128);
        value >>= 7;
    }
    out.push(value as u8);
}

fn leb_len(value: usize) -> usize {
    let mut length = 1;
    let mut value = value >> 7;
    while value > 0 {
        length += 1;
        value >>= 7;
    }
    length
}

/// One OBU: its type, header (with its extension byte), and payload.
struct Obu<'a> {
    kind: u8,
    header: &'a [u8],
    payload: &'a [u8],
}

/// The OBUs of a frame; one without a size runs to the end. `None` if it's malformed.
fn obus(mut data: &[u8]) -> Option<Vec<Obu<'_>>> {
    let mut out = Vec::new();
    while !data.is_empty() {
        let first = data[0];
        if first & 0x80 != 0 {
            return None;
        }
        let header_len = if first & 4 != 0 { 2 } else { 1 };
        let header = data.get(..header_len)?;
        let (size, size_len) = if first & 2 != 0 {
            leb(data.get(header_len..)?)?
        } else {
            (data.len() - header_len, 0)
        };
        let start = header_len + size_len;
        let payload = data.get(start..start.checked_add(size)?)?;
        out.push(Obu { kind: (first >> 3) & 15, header, payload });
        data = &data[start + size..];
        if out.len() > 4096 {
            return None;
        }
    }
    (!out.is_empty()).then_some(out)
}

/// Whether NVIDIA's encoder gave a well-formed AV1 picture.
pub(crate) fn validate_source(frame: &[u8]) -> Result<(), &'static str> {
    if frame.len() > 2 * 1024 * 1024 {
        return Err("AV1 frame exceeds the sharing limit");
    }
    obus(frame).map(|_| ()).ok_or("Malformed AV1 frame")
}

/// Packetize a DAVE-encrypted AV1 frame; `keyframe` sets N on its first packet.
pub(crate) fn packetize(
    frame: &[u8],
    sequence: &mut u16,
    timestamp: u32,
    ssrc: u32,
    max_payload: usize,
) -> Result<Vec<Packet>, &'static str> {
    if frame.len() > MAX_FRAME {
        return Err("DAVE AV1 frame exceeds the sharing limit");
    }
    let obus = obus(frame).ok_or("Malformed DAVE AV1 frame")?;
    let new_sequence = obus.iter().any(|obu| obu.kind == OBU_SEQUENCE_HEADER);
    // Each element: the header without its size flag, then the payload.
    let elements: Vec<(u8, &[u8], &[u8])> = obus
        .iter()
        .filter(|obu| obu.kind != OBU_TEMPORAL_DELIMITER)
        .map(|obu| (obu.header[0] & !2, &obu.header[1..], obu.payload))
        .collect();
    if elements.is_empty() {
        return Err("AV1 frame has no OBUs");
    }
    let mut packets = Vec::new();
    let mut payload = Vec::with_capacity(max_payload);
    payload.push(0);
    // The packet being filled starts with the rest of an element (its Z bit).
    let mut z = false;
    for &(first, extension, body) in &elements {
        let total = 1 + extension.len() + body.len();
        // Bytes of this element already sent.
        let mut done = 0;
        while done < total {
            let room = max_payload.saturating_sub(payload.len());
            // A length prefix and at least one byte, or the next packet.
            if room < 2 {
                finish(&mut packets, &mut payload, z, false, new_sequence, false, sequence, timestamp, ssrc)?;
                z = false;
                continue;
            }
            let mut take = (total - done).min(room - 1);
            while leb_len(take) + take > room {
                take -= 1;
            }
            write_leb(take, &mut payload);
            // The element's bytes from `done` to `done + take`: header, extension, payload.
            let end = done + take;
            let mut at = done;
            if at == 0 {
                payload.push(first);
                at = 1;
            }
            if at < end && at < 1 + extension.len() {
                let to = end.min(1 + extension.len());
                payload.extend_from_slice(&extension[at - 1..to - 1]);
                at = to;
            }
            if at < end {
                let skip = 1 + extension.len();
                payload.extend_from_slice(&body[at - skip..end - skip]);
            }
            done = end;
            if done < total {
                // Fragmented: this packet is full, the next starts with the rest.
                finish(&mut packets, &mut payload, z, true, new_sequence, false, sequence, timestamp, ssrc)?;
                z = true;
            }
        }
    }
    finish(&mut packets, &mut payload, z, false, new_sequence, true, sequence, timestamp, ssrc)?;
    Ok(packets)
}

/// Send the packet being filled: its aggregation header, then the next one starts.
#[allow(clippy::too_many_arguments)]
fn finish(
    packets: &mut Vec<Packet>,
    payload: &mut Vec<u8>,
    continues: bool,
    fragmented: bool,
    new_sequence: bool,
    marker: bool,
    sequence: &mut u16,
    timestamp: u32,
    ssrc: u32,
) -> Result<(), &'static str> {
    if packets.len() == crate::video::MAX_FRAGMENTS {
        return Err("AV1 frame exceeds fragment limit");
    }
    payload[0] = u8::from(continues) << 7 | u8::from(fragmented) << 6 | u8::from(new_sequence && packets.is_empty()) << 3;
    let mut header = [0u8; 12];
    header[0] = 0x80;
    header[1] = AV1_PAYLOAD_TYPE | u8::from(marker) << 7;
    header[2..4].copy_from_slice(&sequence.to_be_bytes());
    header[4..8].copy_from_slice(&timestamp.to_be_bytes());
    header[8..12].copy_from_slice(&ssrc.to_be_bytes());
    *sequence = sequence.wrapping_add(1);
    let capacity = payload.capacity();
    packets.push(Packet { header, payload: std::mem::replace(payload, Vec::with_capacity(capacity)) });
    payload.push(0);
    Ok(())
}

const OBU_FRAME_HEADER: u8 = 3;
const OBU_FRAME: u8 = 6;

/// Whether a picture starts a new coded video sequence: a sequence header and a key frame.
pub(crate) fn is_keyframe(frame: &[u8]) -> bool {
    let Some(obus) = obus(frame) else { return false };
    obus.iter().any(|obu| obu.kind == OBU_SEQUENCE_HEADER)
        // show_existing_frame (1 bit) unset, frame_type (2 bits) KEY_FRAME.
        && obus.iter().any(|obu| matches!(obu.kind, OBU_FRAME_HEADER | OBU_FRAME) && obu.payload.first().is_some_and(|byte| byte >> 5 == 0))
}

/// A decrypted picture as decoders take it: a temporal delimiter, then every OBU with its
/// size. `None` if it's malformed.
pub(crate) fn for_decoder(frame: &[u8]) -> Option<Vec<u8>> {
    let obus = obus(frame)?;
    let mut out = Vec::with_capacity(frame.len() + 16);
    out.extend_from_slice(&[OBU_TEMPORAL_DELIMITER << 3 | 2, 0]);
    for obu in obus.iter().filter(|obu| obu.kind != OBU_TEMPORAL_DELIMITER) {
        out.push(obu.header[0] | 2);
        out.extend_from_slice(&obu.header[1..]);
        write_leb(obu.payload.len(), &mut out);
        out.extend_from_slice(obu.payload);
    }
    Some(out)
}

/// Rebuilds a picture's OBUs from its packets, in order. Adapted from Serein's
/// `crates/discord-voice/src/video_av1.rs` at fb2faa4 (MIT OR Apache-2.0).
#[derive(Default)]
pub(crate) struct Fragments {
    /// The element that continues in the next packet.
    partial: Vec<u8>,
}
impl Fragments {
    pub fn clear(&mut self) {
        self.partial.clear();
    }
    /// Append one packet's OBUs to `frame`; `marker` is the picture's last packet.
    pub fn append(&mut self, data: &[u8], marker: bool, frame: &mut Vec<u8>) -> Result<(), ()> {
        let &aggregation = data.first().ok_or(())?;
        let continues = aggregation & 128 != 0;
        let fragmented = aggregation & 64 != 0;
        let elements = usize::from(aggregation >> 4 & 3);
        if aggregation & 7 != 0 || (marker && fragmented) || continues == self.partial.is_empty() {
            return Err(());
        }
        let mut at = 1;
        let mut count = 0;
        while at < data.len() {
            count += 1;
            // Every element has a length, but the last of a packet that says how many it has.
            let length = if elements == 0 || count < elements {
                let (length, bytes) = leb(&data[at..]).ok_or(())?;
                at += bytes;
                length
            } else {
                data.len() - at
            };
            let element = data.get(at..at.checked_add(length).ok_or(())?).filter(|bytes| !bytes.is_empty()).ok_or(())?;
            at += length;
            let last = at == data.len();
            if count == 1 && continues || last && fragmented {
                if self.partial.len() + element.len() > MAX_FRAME {
                    return Err(());
                }
                self.partial.extend_from_slice(element);
                if !(last && fragmented) {
                    write_element(&self.partial, marker && last, frame).ok_or(())?;
                    self.partial.clear();
                }
            } else {
                write_element(element, marker && last, frame).ok_or(())?;
            }
        }
        (count > 0 && (elements == 0 || elements == count)).then_some(()).ok_or(())
    }
}

/// One whole element as an OBU, with its size unless it's the picture's last.
fn write_element(element: &[u8], last: bool, out: &mut Vec<u8>) -> Option<()> {
    let first = *element.first()?;
    let header = if first & 4 != 0 { 2 } else { 1 };
    let mut payload = element.get(header..)?;
    if first & 2 != 0 {
        let (size, bytes) = leb(payload)?;
        payload = payload.get(bytes..).filter(|rest| rest.len() == size)?;
    }
    if first & 0x80 != 0 || out.len() + element.len() + 8 > MAX_FRAME {
        return None;
    }
    out.push(if last { first & !2 } else { first | 2 });
    out.extend_from_slice(&element[1..header]);
    if !last {
        write_leb(payload.len(), out);
    }
    out.extend_from_slice(payload);
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rebuild(packets: &[Packet]) -> Vec<u8> {
        let mut fragments = Fragments::default();
        let mut frame = Vec::new();
        for packet in packets {
            let marker = packet.header[1] & 0x80 != 0;
            fragments.append(&packet.payload, marker, &mut frame).expect("the receiver takes the packet");
        }
        frame
    }

    /// An OBU with its size.
    fn obu(kind: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![kind << 3 | 2];
        write_leb(payload.len(), &mut out);
        out.extend_from_slice(payload);
        out
    }

    /// A keyframe as NVIDIA's encoder gives it: temporal delimiter, sequence header, frame.
    fn keyframe(frame_bytes: usize) -> Vec<u8> {
        let mut data = obu(OBU_TEMPORAL_DELIMITER, &[]);
        data.extend(obu(OBU_SEQUENCE_HEADER, &[0, 0, 0, 0x2a, 0xbf, 0x7f, 0x9c, 0x46, 0xd2]));
        data.extend(obu(6, &(0..frame_bytes).map(|i| (i * 7 % 251) as u8).collect::<Vec<_>>()));
        data
    }

    /// The frame DAVE encrypts (one OBU picture of each size, a keyframe and a delta) comes
    /// back byte for byte from Serein's receiver: every OBU but the last with its size, the
    /// last without, the DAVE trailer after it.
    #[test]
    fn dave_av1_frames_round_trip() {
        let server = crate::test_mls::Delivery::new();
        let mut alice = crate::crypto::Dave::new(1, Some(2), 3).unwrap();
        let mut bob = crate::crypto::Dave::new(2, Some(1), 3).unwrap();
        alice.session.set_external_sender(&server.external).unwrap();
        bob.session.set_external_sender(&server.external).unwrap();
        let (commit, welcome) = server.add(&mut alice, &bob.key_package().unwrap());
        let mut committed = vec![0, 5];
        committed.extend(commit);
        let mut welcomed = vec![0, 5];
        welcomed.extend(welcome);
        assert_eq!(alice.group_changed(29, &committed).unwrap(), 5);
        assert_eq!(bob.group_changed(30, &welcomed).unwrap(), 5);
        alice.execute(5).unwrap();
        bob.execute(5).unwrap();
        for (bytes, key) in [(10, true), (1100, true), (40_000, true), (3000, false), (1, false)] {
            let original = if key { keyframe(bytes) } else {
                let mut data = obu(OBU_TEMPORAL_DELIMITER, &[]);
                data.extend(obu(6, &vec![9; bytes]));
                data
            };
            validate_source(&original).unwrap();
            let encrypted = alice.session.encrypt(davey::MediaType::VIDEO, davey::Codec::AV1, &original).unwrap().into_owned();
            let mut sequence = 65_530;
            let packets = packetize(&encrypted, &mut sequence, 9000, 77, 1100).unwrap();
            assert!(packets.iter().all(|p| p.payload.len() <= 1100 && p.header[1] & 0x7f == AV1_PAYLOAD_TYPE));
            assert_eq!(packets.iter().filter(|p| p.header[1] & 0x80 != 0).count(), 1);
            assert!(packets.last().unwrap().header[1] & 0x80 != 0);
            assert_eq!(packets[0].payload[0] & 8 != 0, key, "N on a keyframe's first packet");
            assert!(packets.iter().skip(1).all(|p| p.payload[0] & 8 == 0));
            let rebuilt = rebuild(&packets);
            assert_eq!(rebuilt, encrypted, "{bytes} bytes");
            let decrypted = bob.session.decrypt(1, davey::MediaType::VIDEO, &rebuilt).unwrap();
            // DAVE drops the temporal delimiter and writes the last OBU without its size.
            let mut expected = original.clone();
            expected.drain(..2);
            let (last_size, size_len) = {
                let mut at = 0;
                let mut last = (0, 0);
                while at < expected.len() {
                    let (size, n) = leb(&expected[at + 1..]).unwrap();
                    last = (at, n);
                    at += 1 + n + size;
                }
                last
            };
            expected[last_size] &= !2;
            expected.drain(last_size + 1..last_size + 1 + size_len);
            assert_eq!(decrypted, expected, "{bytes} bytes");
            // A decoder gets what NVIDIA's encoder made.
            assert_eq!(for_decoder(&decrypted).as_ref(), Some(&original), "{bytes} bytes");
            assert_eq!(is_keyframe(&decrypted), key);
        }
    }

    /// Elements that end at a packet's end, OBUs with an extension byte, and a frame that
    /// needs the length prefix to grow: the receiver takes every packet.
    #[test]
    fn packet_boundaries_hold_for_every_split() {
        for max_payload in [3usize, 4, 5, 8, 13, 64, 130, 200] {
            for sizes in [&[1usize, 2, 3][..], &[126, 127, 128, 129], &[300], &[0, 0, 5]] {
                let mut frame = Vec::new();
                for (i, &size) in sizes.iter().enumerate() {
                    if i % 2 == 1 {
                        frame.push(6 << 3 | 4 | 2);
                        frame.push(1 << 5);
                    } else {
                        frame.push(6 << 3 | 2);
                    }
                    write_leb(size, &mut frame);
                    frame.extend((0..size).map(|b| b as u8));
                }
                let mut sequence = 0;
                let packets = packetize(&frame, &mut sequence, 0, 1, max_payload).unwrap();
                assert!(packets.iter().all(|p| p.payload.len() <= max_payload), "{max_payload} {sizes:?}");
                let rebuilt = rebuild(&packets);
                // The last OBU is written without its size.
                let mut expected = frame.clone();
                let mut at = 0;
                let mut last_at = (0, 0, 0);
                while at < expected.len() {
                    let header_len = if expected[at] & 4 != 0 { 2 } else { 1 };
                    let (size, n) = leb(&expected[at + header_len..]).unwrap();
                    last_at = (at, header_len, n);
                    at += header_len + n + size;
                }
                expected[last_at.0] &= !2;
                expected.drain(last_at.0 + last_at.1..last_at.0 + last_at.1 + last_at.2);
                assert_eq!(rebuilt, expected, "{max_payload} {sizes:?}");
            }
        }
    }

    /// Lost, repeated or cut packets never make a picture.
    #[test]
    fn broken_packets_are_refused() {
        let mut sequence = 0;
        let packets = packetize(&keyframe(3000), &mut sequence, 0, 1, 1100).unwrap();
        assert!(packets.len() > 2);
        let mut frame = Vec::new();
        let mut fragments = Fragments::default();
        assert!(fragments.append(&packets[1].payload, false, &mut frame).is_err(), "no start");
        fragments.append(&packets[0].payload, false, &mut frame).unwrap();
        assert!(fragments.append(&packets[0].payload, false, &mut frame).is_err(), "a start inside an element");
        for bad in [&[][..], &[0], &[0, 5, 1], &[0x20, 9, 1], &[1, 1, 0x30]] {
            assert!(Fragments::default().append(bad, true, &mut Vec::new()).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn malformed_frames_are_refused() {
        assert!(validate_source(&[]).is_err());
        assert!(validate_source(&[0x80]).is_err());
        assert!(validate_source(&[6 << 3 | 2, 5, 1]).is_err());
        let mut sequence = 0;
        assert!(packetize(&obu(OBU_TEMPORAL_DELIMITER, &[]), &mut sequence, 0, 1, 1100).is_err());
    }
}
