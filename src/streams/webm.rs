//! Minimal streaming WebM/Opus muxer.

use super::SAMPLE_RATE;

fn ebml_size(size: usize) -> Vec<u8> {
    for len in 1..=8usize {
        let bits = 7 * len;
        let max = if bits >= 64 { u64::MAX } else { (1u64 << bits) - 1 };
        if (size as u64) < max || len == 8 {
            let marker = 1u64 << bits;
            let value = marker | size as u64;
            return value.to_be_bytes()[8 - len..].to_vec();
        }
    }
    vec![0xFF]
}

fn ebml_element(id: &[u8], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(id.len() + 9 + payload.len());
    out.extend_from_slice(id);
    out.extend_from_slice(&ebml_size(payload.len()));
    out.extend_from_slice(payload);
    out
}

fn ebml_uint_payload(value: u64) -> Vec<u8> {
    let bytes = value.to_be_bytes();
    let first = bytes.iter().position(|&b| b != 0).unwrap_or(7);
    bytes[first..].to_vec()
}

fn ebml_uint(id: &[u8], value: u64) -> Vec<u8> {
    ebml_element(id, &ebml_uint_payload(value))
}

fn ebml_float(id: &[u8], value: f64) -> Vec<u8> {
    ebml_element(id, &value.to_be_bytes())
}

fn ebml_str(id: &[u8], value: &str) -> Vec<u8> {
    ebml_element(id, value.as_bytes())
}

fn opus_head() -> Vec<u8> {
    let mut out = Vec::with_capacity(19);
    out.extend_from_slice(b"OpusHead");
    out.push(1); // version
    out.push(2); // channels
    out.extend_from_slice(&312u16.to_le_bytes()); // pre-skip
    out.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    out.extend_from_slice(&0i16.to_le_bytes()); // output gain
    out.push(0); // channel mapping family
    out
}

pub(super) fn header() -> Vec<u8> {
    let mut ebml_body = Vec::new();
    ebml_body.extend(ebml_uint(&[0x42, 0x86], 1));
    ebml_body.extend(ebml_uint(&[0x42, 0xF7], 1));
    ebml_body.extend(ebml_uint(&[0x42, 0xF2], 4));
    ebml_body.extend(ebml_uint(&[0x42, 0xF3], 8));
    ebml_body.extend(ebml_str(&[0x42, 0x82], "webm"));
    ebml_body.extend(ebml_uint(&[0x42, 0x87], 4));
    ebml_body.extend(ebml_uint(&[0x42, 0x85], 2));
    let ebml = ebml_element(&[0x1A, 0x45, 0xDF, 0xA3], &ebml_body);

    let mut info_body = Vec::new();
    info_body.extend(ebml_uint(&[0x2A, 0xD7, 0xB1], 1_000_000));
    info_body.extend(ebml_str(&[0x4D, 0x80], "kairo"));
    info_body.extend(ebml_str(&[0x57, 0x41], "kairo"));
    let info = ebml_element(&[0x15, 0x49, 0xA9, 0x66], &info_body);

    let mut audio_body = Vec::new();
    audio_body.extend(ebml_float(&[0xB5], f64::from(SAMPLE_RATE)));
    audio_body.extend(ebml_uint(&[0x9F], 2));
    let audio = ebml_element(&[0xE1], &audio_body);

    let mut track_body = Vec::new();
    track_body.extend(ebml_uint(&[0xD7], 1));
    track_body.extend(ebml_uint(&[0x73, 0xC5], 1));
    track_body.extend(ebml_uint(&[0x83], 2));
    track_body.extend(ebml_uint(&[0x9C], 0));
    track_body.extend(ebml_str(&[0x86], "A_OPUS"));
    track_body.extend(ebml_element(&[0x63, 0xA2], &opus_head()));
    track_body.extend(ebml_uint(&[0x23, 0xE3, 0x83], 20_000_000));
    track_body.extend(audio);
    let track = ebml_element(&[0xAE], &track_body);
    let tracks = ebml_element(&[0x16, 0x54, 0xAE, 0x6B], &track);

    let mut out = Vec::with_capacity(ebml.len() + 64 + info.len() + tracks.len());
    out.extend_from_slice(&ebml);
    out.extend_from_slice(&[
        0x18, 0x53, 0x80, 0x67, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
    ]);
    out.extend_from_slice(&info);
    out.extend_from_slice(&tracks);
    out
}

pub(super) fn cluster(timecode_ms: u64, opus: &[u8]) -> Vec<u8> {
    let mut block = Vec::with_capacity(4 + opus.len());
    block.push(0x81); // track 1
    block.extend_from_slice(&0i16.to_be_bytes()); // relative timecode
    block.push(0x80); // keyframe
    block.extend_from_slice(opus);
    let mut cluster_body = ebml_uint(&[0xE7], timecode_ms);
    cluster_body.extend(ebml_element(&[0xA3], &block));
    ebml_element(&[0x1F, 0x43, 0xB6, 0x75], &cluster_body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ebml_sizes_roundtrip() {
        for (value, expected) in [(0usize, vec![0x80]), (1, vec![0x81]), (126, vec![0xFE])] {
            assert_eq!(ebml_size(value), expected);
        }
        let two = ebml_size(200);
        assert_eq!(two.len(), 2);
        assert_eq!(two[0] & 0x40, 0x40);
    }

    #[test]
    fn webm_header_has_doctype_and_opus_track() {
        let header = header();
        assert_eq!(&header[..4], &[0x1A, 0x45, 0xDF, 0xA3]);
        assert!(header.windows(4).any(|w| w == b"webm"));
        assert!(header.windows(6).any(|w| w == b"A_OPUS"));
        assert!(header.windows(8).any(|w| w == b"OpusHead"));
    }

    #[test]
    fn cluster_contains_simpleblock() {
        let block = cluster(40, &[0xF8, 0xFF, 0xFE]);
        assert_eq!(&block[..4], &[0x1F, 0x43, 0xB6, 0x75]);
        assert!(
            block.windows(9).any(|w| w == [0xA3, 0x87, 0x81, 0x00, 0x00, 0x80, 0xF8, 0xFF, 0xFE])
        );
    }
}
