//! A small streaming Matroska writer: what the ffmpeg writer feeds ffmpeg on its standard input.
//!
//! The raw NV12 frames and the 16-bit PCM of every audio track travel in one stream, so ffmpeg
//! reads them through one input, in the order they are written. (Separate pipes per track would
//! need ffmpeg to open its inputs one after another and keep them in step itself: ffmpeg 7 and
//! newer stop reading an input that runs more than 100 ms ahead of the others, and the export
//! writes its sound a little behind its frames, so the two could wait on each other for good.)
//!
//! The stream is what ffmpeg's own Matroska muxer writes for raw video (`V_UNCOMPRESSED` with
//! the FourCC `NV12` as its colour space) and PCM (`A_PCM/INT/LIT`), with BT.709 limited-range
//! colour tags (see `nv12.rs`). The segment has no size (the stream ends when the pipe closes),
//! and every block is a cluster of its own, timed in microseconds: a cluster's timestamp has no
//! range limit, where a block's own timestamp is 16 bits.

// Built off Linux only for its tests.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

/// Nanoseconds per timestamp unit: block times are in microseconds.
pub(crate) const TIMESTAMP_SCALE_NS: u64 = 1_000;

/// A Matroska size of "unknown" (all value bits set, 8 bytes): the segment ends with the stream.
const UNKNOWN_SIZE: [u8; 8] = [0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF];

// Element IDs (Matroska specification, RFC 9559), with their length markers.
const EBML: u32 = 0x1A45_DFA3;
const EBML_VERSION: u32 = 0x4286;
const EBML_READ_VERSION: u32 = 0x42F7;
const EBML_MAX_ID_LENGTH: u32 = 0x42F2;
const EBML_MAX_SIZE_LENGTH: u32 = 0x42F3;
const DOC_TYPE: u32 = 0x4282;
const DOC_TYPE_VERSION: u32 = 0x4287;
const DOC_TYPE_READ_VERSION: u32 = 0x4285;
const SEGMENT: u32 = 0x1853_8067;
const INFO: u32 = 0x1549_A966;
const TIMESTAMP_SCALE: u32 = 0x2A_D7B1;
const MUXING_APP: u32 = 0x4D80;
const WRITING_APP: u32 = 0x5741;
const TRACKS: u32 = 0x1654_AE6B;
const TRACK_ENTRY: u32 = 0xAE;
const TRACK_NUMBER: u32 = 0xD7;
const TRACK_UID: u32 = 0x73C5;
const TRACK_TYPE: u32 = 0x83;
const FLAG_LACING: u32 = 0x9C;
const CODEC_ID: u32 = 0x86;
const DEFAULT_DURATION: u32 = 0x23_E383;
const VIDEO: u32 = 0xE0;
const PIXEL_WIDTH: u32 = 0xB0;
const PIXEL_HEIGHT: u32 = 0xBA;
const FLAG_INTERLACED: u32 = 0x9A;
const COLOUR_SPACE: u32 = 0x2E_B524;
const COLOUR: u32 = 0x55B0;
const MATRIX_COEFFICIENTS: u32 = 0x55B1;
const RANGE: u32 = 0x55B9;
const TRANSFER_CHARACTERISTICS: u32 = 0x55BA;
const PRIMARIES: u32 = 0x55BB;
const AUDIO: u32 = 0xE1;
const SAMPLING_FREQUENCY: u32 = 0xB5;
const CHANNELS: u32 = 0x9F;
const BIT_DEPTH: u32 = 0x6264;
const CLUSTER: u32 = 0x1F43_B675;
const TIMESTAMP: u32 = 0xE7;
const SIMPLE_BLOCK: u32 = 0xA3;

/// The video track: always track 1.
pub(crate) const VIDEO_TRACK: u8 = 1;

/// The raw video track.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct VideoTrack {
    /// Pixels.
    pub width: u32,
    /// Pixels.
    pub height: u32,
    /// One frame's length in nanoseconds (rounded), a hint for the frame rate.
    pub frame_ns: u64,
}

/// One PCM audio track (16-bit, interleaved).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AudioTrack {
    /// Samples per second.
    pub sample_rate: u32,
    /// 1 or 2.
    pub channels: u16,
}

/// The track number of audio track `index` (0 = the first): they follow the video track.
pub(crate) fn audio_track_number(index: usize) -> u8 {
    u8::try_from(index + 2).unwrap_or(u8::MAX)
}

/// An element ID's bytes: its value, big-endian, without leading zero bytes.
fn push_id(out: &mut Vec<u8>, id: u32) {
    let bytes = id.to_be_bytes();
    let skip = bytes.iter().position(|&b| b != 0).unwrap_or(3);
    out.extend_from_slice(&bytes[skip..]);
}

/// A size as an EBML variable-length integer, as short as it can be. The value with all bits
/// set means "unknown" at every length, so it takes the next length.
fn push_size(out: &mut Vec<u8>, size: u64) {
    let mut length = 1;
    while length < 8 && size >= (1_u64 << (7 * length)) - 1 {
        length += 1;
    }
    let marked = size | (1_u64 << (7 * length));
    out.extend_from_slice(&marked.to_be_bytes()[8 - length..]);
}

fn element(out: &mut Vec<u8>, id: u32, payload: &[u8]) {
    push_id(out, id);
    push_size(out, payload.len() as u64);
    out.extend_from_slice(payload);
}

fn uint(out: &mut Vec<u8>, id: u32, value: u64) {
    let bytes = value.to_be_bytes();
    let skip = bytes.iter().position(|&b| b != 0).unwrap_or(7);
    element(out, id, &bytes[skip..]);
}

fn float(out: &mut Vec<u8>, id: u32, value: f64) {
    element(out, id, &value.to_be_bytes());
}

fn string(out: &mut Vec<u8>, id: u32, value: &str) {
    element(out, id, value.as_bytes());
}

fn video_entry(video: &VideoTrack) -> Vec<u8> {
    let mut colour = Vec::new();
    // ISO/IEC 23091-2 code points: 1 is BT.709 for all three; range 1 is broadcast (16-235).
    uint(&mut colour, MATRIX_COEFFICIENTS, 1);
    uint(&mut colour, RANGE, 1);
    uint(&mut colour, TRANSFER_CHARACTERISTICS, 1);
    uint(&mut colour, PRIMARIES, 1);
    let mut settings = Vec::new();
    uint(&mut settings, PIXEL_WIDTH, u64::from(video.width));
    uint(&mut settings, PIXEL_HEIGHT, u64::from(video.height));
    // 2: progressive.
    uint(&mut settings, FLAG_INTERLACED, 2);
    element(&mut settings, COLOUR_SPACE, b"NV12");
    element(&mut settings, COLOUR, &colour);
    let mut entry = Vec::new();
    uint(&mut entry, TRACK_NUMBER, u64::from(VIDEO_TRACK));
    uint(&mut entry, TRACK_UID, u64::from(VIDEO_TRACK));
    uint(&mut entry, TRACK_TYPE, 1);
    uint(&mut entry, FLAG_LACING, 0);
    string(&mut entry, CODEC_ID, "V_UNCOMPRESSED");
    uint(&mut entry, DEFAULT_DURATION, video.frame_ns.max(1));
    element(&mut entry, VIDEO, &settings);
    entry
}

fn audio_entry(number: u8, audio: &AudioTrack) -> Vec<u8> {
    let mut settings = Vec::new();
    float(
        &mut settings,
        SAMPLING_FREQUENCY,
        f64::from(audio.sample_rate),
    );
    uint(&mut settings, CHANNELS, u64::from(audio.channels));
    uint(&mut settings, BIT_DEPTH, 16);
    let mut entry = Vec::new();
    uint(&mut entry, TRACK_NUMBER, u64::from(number));
    uint(&mut entry, TRACK_UID, u64::from(number));
    uint(&mut entry, TRACK_TYPE, 2);
    uint(&mut entry, FLAG_LACING, 0);
    string(&mut entry, CODEC_ID, "A_PCM/INT/LIT");
    element(&mut entry, AUDIO, &settings);
    entry
}

/// The stream's start: the EBML header, the segment (of unknown size), its info and its tracks
/// (video as track 1, then the audio tracks in order).
pub(crate) fn header(video: &VideoTrack, audio: &[AudioTrack]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut ebml = Vec::new();
    uint(&mut ebml, EBML_VERSION, 1);
    uint(&mut ebml, EBML_READ_VERSION, 1);
    uint(&mut ebml, EBML_MAX_ID_LENGTH, 4);
    uint(&mut ebml, EBML_MAX_SIZE_LENGTH, 8);
    string(&mut ebml, DOC_TYPE, "matroska");
    // Version 4: the Colour element.
    uint(&mut ebml, DOC_TYPE_VERSION, 4);
    uint(&mut ebml, DOC_TYPE_READ_VERSION, 2);
    element(&mut out, EBML, &ebml);
    push_id(&mut out, SEGMENT);
    out.extend_from_slice(&UNKNOWN_SIZE);
    let mut info = Vec::new();
    uint(&mut info, TIMESTAMP_SCALE, TIMESTAMP_SCALE_NS);
    string(&mut info, MUXING_APP, "mc-video");
    string(&mut info, WRITING_APP, "mc-video");
    element(&mut out, INFO, &info);
    let mut tracks = Vec::new();
    element(&mut tracks, TRACK_ENTRY, &video_entry(video));
    for (index, track) in audio.iter().enumerate() {
        element(
            &mut tracks,
            TRACK_ENTRY,
            &audio_entry(audio_track_number(index), track),
        );
    }
    element(&mut out, TRACKS, &tracks);
    out
}

/// Everything of one block up to its data: a cluster at `time_us` holding one keyframe block of
/// `track` with `data_len` bytes of data. The data follows these bytes directly.
pub(crate) fn block_header(track: u8, time_us: u64, data_len: usize) -> Vec<u8> {
    let mut timestamp = Vec::new();
    uint(&mut timestamp, TIMESTAMP, time_us);
    // The block: its track (a 1-byte number), a timestamp relative to the cluster's (0), and the
    // keyframe flag (raw frames and PCM are all keyframes).
    let block_len = 4 + data_len as u64;
    let mut block = Vec::new();
    push_id(&mut block, SIMPLE_BLOCK);
    push_size(&mut block, block_len);
    block.extend_from_slice(&[0x80 | (track & 0x7F), 0, 0, 0x80]);
    let mut out = Vec::new();
    push_id(&mut out, CLUSTER);
    push_size(
        &mut out,
        (timestamp.len() + block.len()) as u64 + data_len as u64,
    );
    out.extend_from_slice(&timestamp);
    out.extend_from_slice(&block);
    out
}

/// When frame `index` of `rate` starts, in microseconds, rounded to the nearest one.
pub(crate) fn frame_time_us(rate: crate::FrameRate, index: u64) -> u64 {
    let num = u128::from(rate.num.max(1));
    let scaled = u128::from(index) * 1_000_000 * u128::from(rate.den);
    ((scaled + num / 2) / num) as u64
}

/// When sample frame `index` of a `sample_rate` track starts, in microseconds, rounded to the
/// nearest one (half a microsecond is far below one sample at any rate here).
pub(crate) fn sample_time_us(sample_rate: u32, index: u64) -> u64 {
    let rate = u128::from(sample_rate.max(1));
    ((u128::from(index) * 1_000_000 + rate / 2) / rate) as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FrameRate;

    /// One element read back: its ID, where its data starts, and its size (`None`: unknown).
    fn read_element(data: &[u8], at: usize) -> (u32, usize, Option<u64>) {
        let first = data[at];
        let id_len = first.leading_zeros() as usize + 1;
        let id = data[at..at + id_len]
            .iter()
            .fold(0_u32, |acc, &b| (acc << 8) | u32::from(b));
        let size_at = at + id_len;
        let size_len = data[size_at].leading_zeros() as usize + 1;
        let mut size = u64::from(data[size_at]) & ((1 << (8 - size_len)) - 1);
        for &b in &data[size_at + 1..size_at + size_len] {
            size = (size << 8) | u64::from(b);
        }
        let unknown = size == (1_u64 << (7 * size_len)) - 1;
        (id, size_at + size_len, (!unknown).then_some(size))
    }

    /// The children of the element whose data is `data[start..end]`.
    fn children(data: &[u8], start: usize, end: usize) -> Vec<(u32, usize, usize)> {
        let mut out = Vec::new();
        let mut at = start;
        while at < end {
            let (id, body, size) = read_element(data, at);
            let size = size.expect("a known size") as usize;
            out.push((id, body, body + size));
            at = body + size;
        }
        assert_eq!(at, end, "children end exactly where their parent does");
        out
    }

    fn uint_of(data: &[u8], (_, start, end): (u32, usize, usize)) -> u64 {
        data[start..end]
            .iter()
            .fold(0_u64, |acc, &b| (acc << 8) | u64::from(b))
    }

    fn find(list: &[(u32, usize, usize)], id: u32) -> (u32, usize, usize) {
        *list
            .iter()
            .find(|(found, _, _)| *found == id)
            .unwrap_or_else(|| panic!("no element {id:X}"))
    }

    #[test]
    fn sizes_take_the_shortest_length_that_is_not_unknown() {
        let size = |value: u64| {
            let mut out = Vec::new();
            push_size(&mut out, value);
            out
        };
        assert_eq!(size(0), [0x80]);
        assert_eq!(size(126), [0xFE]);
        // 127 is "unknown" in one byte.
        assert_eq!(size(127), [0x40, 0x7F]);
        assert_eq!(size(16_382), [0x7F, 0xFE]);
        assert_eq!(size(16_383), [0x20, 0x3F, 0xFF]);
        // A 4K NV12 frame and an 8K one.
        assert_eq!(size(12_441_600), [0x10, 0xBD, 0xD8, 0x00]);
        assert_eq!(size(49_766_400 + 4), [0x12, 0xF7, 0x60, 0x04]);
        for value in [0, 1, 126, 127, 128, 70_000, 1 << 30, (1 << 49) + 5] {
            let bytes = size(value);
            let (_, body, read) = read_element(&[&[0xEC_u8][..], &bytes].concat(), 0);
            assert_eq!(read, Some(value), "{value}");
            assert_eq!(body, 1 + bytes.len());
        }
    }

    #[test]
    fn ids_keep_their_length_markers() {
        let id = |value: u32| {
            let mut out = Vec::new();
            push_id(&mut out, value);
            out
        };
        assert_eq!(id(EBML), [0x1A, 0x45, 0xDF, 0xA3]);
        assert_eq!(id(TIMESTAMP_SCALE), [0x2A, 0xD7, 0xB1]);
        assert_eq!(id(MUXING_APP), [0x4D, 0x80]);
        assert_eq!(id(SIMPLE_BLOCK), [0xA3]);
    }

    #[test]
    fn the_header_describes_nv12_video_and_pcm_tracks() {
        let video = VideoTrack {
            width: 1920,
            height: 1080,
            frame_ns: 16_666_667,
        };
        let audio = [
            AudioTrack {
                sample_rate: 48_000,
                channels: 2,
            },
            AudioTrack {
                sample_rate: 48_000,
                channels: 2,
            },
        ];
        let data = header(&video, &audio);
        let (id, body, size) = read_element(&data, 0);
        assert_eq!(id, EBML);
        let ebml = children(&data, body, body + size.unwrap() as usize);
        let doc = find(&ebml, DOC_TYPE);
        assert_eq!(&data[doc.1..doc.2], b"matroska");
        assert_eq!(uint_of(&data, find(&ebml, DOC_TYPE_VERSION)), 4);
        let segment_at = body + size.unwrap() as usize;
        let (id, segment_body, size) = read_element(&data, segment_at);
        assert_eq!(id, SEGMENT);
        assert_eq!(size, None, "the segment's size is unknown");
        let top = children(&data, segment_body, data.len());
        assert_eq!(
            top.iter().map(|(id, _, _)| *id).collect::<Vec<_>>(),
            [INFO, TRACKS]
        );
        let info = children(&data, top[0].1, top[0].2);
        assert_eq!(
            uint_of(&data, find(&info, TIMESTAMP_SCALE)),
            TIMESTAMP_SCALE_NS
        );
        let tracks = children(&data, top[1].1, top[1].2);
        assert_eq!(tracks.len(), 3);
        // The video track.
        let entry = children(&data, tracks[0].1, tracks[0].2);
        assert_eq!(uint_of(&data, find(&entry, TRACK_NUMBER)), 1);
        assert_eq!(uint_of(&data, find(&entry, TRACK_TYPE)), 1);
        let codec = find(&entry, CODEC_ID);
        assert_eq!(&data[codec.1..codec.2], b"V_UNCOMPRESSED");
        assert_eq!(uint_of(&data, find(&entry, DEFAULT_DURATION)), 16_666_667);
        let settings = find(&entry, VIDEO);
        let settings = children(&data, settings.1, settings.2);
        assert_eq!(uint_of(&data, find(&settings, PIXEL_WIDTH)), 1920);
        assert_eq!(uint_of(&data, find(&settings, PIXEL_HEIGHT)), 1080);
        let fourcc = find(&settings, COLOUR_SPACE);
        assert_eq!(&data[fourcc.1..fourcc.2], b"NV12");
        let colour = find(&settings, COLOUR);
        let colour = children(&data, colour.1, colour.2);
        for id in [
            MATRIX_COEFFICIENTS,
            RANGE,
            TRANSFER_CHARACTERISTICS,
            PRIMARIES,
        ] {
            assert_eq!(uint_of(&data, find(&colour, id)), 1, "{id:X}");
        }
        // The audio tracks follow as 2 and 3.
        for (index, track) in tracks[1..].iter().enumerate() {
            let entry = children(&data, track.1, track.2);
            assert_eq!(uint_of(&data, find(&entry, TRACK_NUMBER)), index as u64 + 2);
            assert_eq!(uint_of(&data, find(&entry, TRACK_TYPE)), 2);
            let codec = find(&entry, CODEC_ID);
            assert_eq!(&data[codec.1..codec.2], b"A_PCM/INT/LIT");
            let settings = find(&entry, AUDIO);
            let settings = children(&data, settings.1, settings.2);
            let rate = find(&settings, SAMPLING_FREQUENCY);
            let rate = f64::from_be_bytes(data[rate.1..rate.2].try_into().unwrap());
            assert_eq!(rate, 48_000.0);
            assert_eq!(uint_of(&data, find(&settings, CHANNELS)), 2);
            assert_eq!(uint_of(&data, find(&settings, BIT_DEPTH)), 16);
        }
    }

    /// A block's cluster ends exactly where its data does, at any data size.
    #[test]
    fn a_cluster_holds_exactly_its_block() {
        for (len, time) in [
            (0_usize, 0_u64),
            (5, 1),
            (3_110_400, 16_667),
            (300, 1 << 40),
        ] {
            let header = block_header(3, time, len);
            let mut data = header.clone();
            data.resize(header.len() + len, 0x55);
            let (id, body, size) = read_element(&data, 0);
            assert_eq!(id, CLUSTER);
            assert_eq!(body + size.unwrap() as usize, data.len(), "{len}");
            let inside = children(&data, body, data.len());
            assert_eq!(uint_of(&data, find(&inside, TIMESTAMP)), time);
            let block = find(&inside, SIMPLE_BLOCK);
            assert_eq!(&data[block.1..block.1 + 4], [0x83, 0, 0, 0x80]);
            assert_eq!(block.2 - block.1, 4 + len);
        }
    }

    #[test]
    fn times_round_to_the_nearest_microsecond() {
        let rate = FrameRate::whole(60);
        assert_eq!(frame_time_us(rate, 0), 0);
        assert_eq!(frame_time_us(rate, 1), 16_667);
        assert_eq!(frame_time_us(rate, 2), 33_333);
        assert_eq!(frame_time_us(rate, 60), 1_000_000);
        // An hour of 144 fps never drifts.
        assert_eq!(
            frame_time_us(FrameRate::whole(144), 144 * 3600),
            3_600_000_000
        );
        assert_eq!(
            frame_time_us(FrameRate::new(60_000, 1001), 60_000),
            1_001_000_000
        );
        assert_eq!(frame_time_us(FrameRate::whole(2000), 3), 1_500);
        // 4096 samples at 48 kHz are 85333.3 us: the error stays far below one sample.
        assert_eq!(sample_time_us(48_000, 4096), 85_333);
        assert_eq!(sample_time_us(44_100, 4096), 92_880);
        for index in (0..1_000_000_u64).step_by(4096) {
            let back = sample_time_us(48_000, index) as f64 * 48_000.0 / 1e6;
            assert!((back - index as f64).abs() < 0.03, "{index}");
        }
    }
}
