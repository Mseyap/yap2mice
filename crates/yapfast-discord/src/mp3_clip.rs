//! An MP3 file as a clip, as YABDP4Nitro's *audio clips* make one: Discord
//! takes a clip of up to [`crate::api::CLIP_LIMIT`] from any account, and plays
//! one's audio, so an MP3 goes as an MP4 whose video is a black picture that
//! shows as long as the audio plays (`assets/black.h264`, 300 by 100, one
//! frame) and whose audio is the MP3's frames, as they are: not decoded or
//! encoded again. The clip mark ends it.
//!
//! The file is read in two passes, neither holding it: the first finds its
//! frames, only their sizes kept, and the second copies them after the video,
//! into the one buffer that goes to Discord.

use std::{
    fs::File,
    io::{self, BufReader, Read, Seek, SeekFrom},
    path::Path,
};

use crate::{
    api::mark_clip,
    mp4_write::{Mp3Track, Sample, h264_mp3_head},
};

/// The picture a clip shows: one black frame, as NAL units after start codes.
const BLACK: &[u8] = include_bytes!("../assets/black.h264");
/// Its size.
const WIDTH: u32 = 300;
const HEIGHT: u32 = 100;

/// An MP3 stream found in a file: its track, and where its frames are.
#[derive(Debug, PartialEq, Eq)]
pub struct Mp3 {
    pub sample_rate: u32,
    pub channels: u16,
    pub samples_per_frame: u32,
    pub sizes: Vec<u32>,
    /// Where its first frame starts in the file.
    pub start: u64,
}

/// What a frame's four-byte header says, if it is one of Layer III.
struct Header {
    /// MPEG 1, which has 1152 samples a frame, or 2 and 2.5, which have 576.
    first: bool,
    sample_rate: u32,
    channels: u16,
    /// The frame's size in bytes.
    size: u32,
}

fn header(bytes: [u8; 4]) -> Option<Header> {
    if bytes[0] != 0xFF || bytes[1] & 0xE0 != 0xE0 {
        return None;
    }
    // 0 is MPEG 2.5, 1 is reserved, 2 is MPEG 2, 3 is MPEG 1.
    let version = (bytes[1] >> 3) & 3;
    // Layer III is 1; the others aren't played from an MP4's `esds` this way.
    if version == 1 || (bytes[1] >> 1) & 3 != 1 {
        return None;
    }
    let first = version == 3;
    let bitrate_index = usize::from(bytes[2] >> 4);
    let rate_index = usize::from((bytes[2] >> 2) & 3);
    // Neither a free format, whose frames have no size to read, nor a bad one.
    if bitrate_index == 0 || bitrate_index == 15 || rate_index == 3 {
        return None;
    }
    const BITRATES: [[u32; 15]; 2] = [
        [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160],
        [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320],
    ];
    const RATES: [[u32; 3]; 3] = [[11025, 12000, 8000], [0; 3], [22050, 24000, 16000]];
    let bitrate = BITRATES[usize::from(first)][bitrate_index] * 1000;
    let sample_rate = if first {
        [44100, 48000, 32000][rate_index]
    } else {
        RATES[usize::from(version)][rate_index]
    };
    let padding = u32::from((bytes[2] >> 1) & 1);
    let slot = if first { 144 } else { 72 };
    let size = slot * bitrate / sample_rate + padding;
    Some(Header {
        first,
        sample_rate,
        // 3 is mono.
        channels: if bytes[3] >> 6 == 3 { 1 } else { 2 },
        size,
    })
}

/// Reads and drops `count` bytes, or says there weren't that many.
fn skip(reader: &mut impl Read, count: u64) -> bool {
    io::copy(&mut reader.take(count), &mut io::sink()).is_ok_and(|read| read == count)
}

/// The frames of the MP3 stream `reader` holds from its start: after an ID3v2
/// tag, if it has one, and the zeros some write after it, and up to a tag
/// at its end or whatever else isn't a frame. None for a stream that doesn't
/// begin with a frame, changes its sample rate or its version, or has none.
/// A frame that holds only the length of a stream, as an encoder writes at
/// the start of one, isn't audio, and isn't counted.
pub fn read_mp3(reader: &mut impl Read) -> Option<Mp3> {
    let mut at = 0u64;
    let mut first = [0u8; 4];
    reader.read_exact(&mut first).ok()?;
    at += 4;
    if &first[..3] == b"ID3" {
        // The rest of the header: a version, flags, and a size in 7 bits of
        // each of four bytes.
        let mut rest = [0u8; 6];
        reader.read_exact(&mut rest).ok()?;
        let size = rest[2..]
            .iter()
            .fold(0u64, |size, byte| (size << 7) | u64::from(byte & 0x7F));
        let footer = if rest[1] & 0x10 != 0 { 10 } else { 0 };
        if !skip(reader, size + footer) {
            return None;
        }
        at += 6 + size + footer;
        reader.read_exact(&mut first).ok()?;
        at += 4;
    }
    // Zeros that were written after the tag.
    while first[0] == 0 {
        first.copy_within(1.., 0);
        let mut next = [0u8; 1];
        reader.read_exact(&mut next).ok()?;
        first[3] = next[0];
        at += 1;
        if at > 1 << 20 {
            return None;
        }
    }
    let mut start = at - 4;
    let mut found = header(first)?;
    let (sample_rate, channels, version) = (found.sample_rate, found.channels, found.first);
    let mut sizes = Vec::new();
    let mut counted = false;
    loop {
        if found.sample_rate != sample_rate || found.first != version {
            break;
        }
        let body = u64::from(found.size).checked_sub(4)?;
        if !counted && sizes.is_empty() {
            // The first frame may hold a length rather than audio: the `Xing`
            // or `Info` of a VBR stream's, or the `VBRI` of Fraunhofer's.
            let mut frame = vec![0u8; usize::try_from(body).ok()?];
            if reader.read_exact(&mut frame).is_err() {
                return None;
            }
            counted = true;
            let tagged = [b"Xing", b"Info", b"VBRI"].iter().any(|tag| {
                frame
                    .windows(4)
                    .take(40)
                    .any(|window| window == tag.as_slice())
            });
            if tagged {
                start += u64::from(found.size);
            } else {
                sizes.push(found.size);
            }
        } else {
            if !skip(reader, body) {
                break;
            }
            sizes.push(found.size);
        }
        let mut next = [0u8; 4];
        if reader.read_exact(&mut next).is_err() {
            break;
        }
        match header(next) {
            Some(next) => found = next,
            None => break,
        }
    }
    (!sizes.is_empty()).then_some(Mp3 {
        sample_rate,
        channels,
        samples_per_frame: if version { 1152 } else { 576 },
        sizes,
        start,
    })
}

/// Whether `name` is an MP3 file's.
pub fn is_mp3(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("mp3"))
}

/// The MP3 at `path` as a clip's bytes, or why it can't be one.
pub fn mp3_clip(path: &Path) -> Result<Vec<u8>, String> {
    let open = || File::open(path).map_err(|error| error.to_string());
    let found = read_mp3(&mut BufReader::new(open()?))
        .ok_or_else(|| "it isn't an MP3 stream of one rate".to_owned())?;
    let track = Mp3Track {
        sample_rate: found.sample_rate,
        channels: found.channels,
        samples_per_frame: found.samples_per_frame,
        sizes: found.sizes,
    };
    // The picture shows as long as the sound plays.
    let video = [Sample {
        data: BLACK.to_vec(),
        millis: track.millis().max(1),
        key: true,
    }];
    let mut out = h264_mp3_head(WIDTH, HEIGHT, &video, &track)
        .ok_or_else(|| "its frames couldn't be put in a video".to_owned())?;
    let mut file = open()?;
    file.seek(SeekFrom::Start(found.start))
        .map_err(|error| error.to_string())?;
    let wanted = track.bytes();
    let copied = io::copy(&mut file.take(wanted), &mut out).map_err(|error| error.to_string())?;
    if copied != wanted {
        return Err("it changed as it was read".to_owned());
    }
    mark_clip(&mut out);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::CLIP_MARK;

    /// A file in the temporary folder that this test removes.
    struct Temporary(std::path::PathBuf);

    impl Temporary {
        fn new(name: &str, contents: &[u8]) -> Self {
            let folder = std::env::temp_dir().join(format!("yapfast-mp3-clip-{name}"));
            std::fs::create_dir_all(&folder).unwrap();
            let path = folder.join(name);
            std::fs::write(&path, contents).unwrap();
            Self(path)
        }
    }

    impl Drop for Temporary {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(self.0.parent().unwrap());
        }
    }

    /// A frame of MPEG 1 Layer III at 128 kbit/s and 44.1 kHz, stereo: 417
    /// bytes, filled with `fill`.
    fn frame(fill: u8) -> Vec<u8> {
        let mut frame = vec![fill; 417];
        frame[..4].copy_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);
        frame
    }

    fn find(data: &[u8], needle: &[u8]) -> Option<usize> {
        data.windows(needle.len())
            .position(|window| window == needle)
    }

    fn word(data: &[u8], at: usize) -> u32 {
        u32::from_be_bytes(data[at..at + 4].try_into().unwrap())
    }

    #[test]
    fn reads_the_frames_of_a_stream() {
        let stream = [frame(1), frame(2), frame(3)].concat();
        let found = read_mp3(&mut stream.as_slice()).unwrap();
        assert_eq!(found.sizes, [417, 417, 417]);
        assert_eq!(
            (found.sample_rate, found.channels, found.samples_per_frame),
            (44100, 2, 1152)
        );
        assert_eq!(found.start, 0);
    }

    #[test]
    fn leaves_out_a_tag_before_and_one_after() {
        let mut stream = b"ID3\x04\x00\x00\x00\x00\x00\x05hello".to_vec();
        stream.extend_from_slice(&[0, 0]);
        stream.extend_from_slice(&frame(1));
        stream.extend_from_slice(&frame(2));
        stream.extend_from_slice(b"TAG");
        stream.extend_from_slice(&[0; 125]);
        let found = read_mp3(&mut stream.as_slice()).unwrap();
        assert_eq!(found.sizes, [417, 417]);
        // The tag's ten bytes and five more, then two zeros.
        assert_eq!(found.start, 17);
    }

    #[test]
    fn a_frame_that_holds_a_length_isnt_audio() {
        let mut first = frame(0);
        first[36..40].copy_from_slice(b"Xing");
        let stream = [first, frame(1), frame(2)].concat();
        let found = read_mp3(&mut stream.as_slice()).unwrap();
        assert_eq!(found.sizes.len(), 2);
        assert_eq!(found.start, 417);
    }

    #[test]
    fn a_frame_cut_short_ends_the_stream() {
        let mut stream = [frame(1), frame(2)].concat();
        stream.extend_from_slice(&frame(3)[..100]);
        assert_eq!(read_mp3(&mut stream.as_slice()).unwrap().sizes.len(), 2);
    }

    #[test]
    fn what_isnt_a_stream_is_none() {
        assert!(read_mp3(&mut &b"RIFF....WAVEfmt "[..]).is_none());
        assert!(read_mp3(&mut &b"no"[..]).is_none());
        // Layer II, which an `esds` box here doesn't describe.
        assert!(header([0xFF, 0xFD, 0x90, 0x00]).is_none());
        // A free format, and a bad sample rate.
        assert!(header([0xFF, 0xFB, 0x00, 0x00]).is_none());
        assert!(header([0xFF, 0xFB, 0x9C, 0x00]).is_none());
    }

    #[test]
    fn sizes_a_frame_by_its_version() {
        // MPEG 2 at 64 kbit/s and 22.05 kHz, with a byte of padding.
        let found = header([0xFF, 0xF3, 0x82, 0xC0]).unwrap();
        assert!(!found.first);
        assert_eq!(found.sample_rate, 22050);
        assert_eq!(found.channels, 1);
        assert_eq!(found.size, 72 * 64_000 / 22050 + 1);
    }

    #[test]
    fn a_stream_becomes_a_clip_of_black_video_and_its_frames() {
        let stream = [frame(0x11), frame(0x22), frame(0x33)].concat();
        let file = Temporary::new("song.mp3", &stream);
        let clip = mp3_clip(&file.0).expect("a clip");
        assert_eq!(&clip[4..8], b"ftyp");
        assert!(clip.ends_with(&CLIP_MARK));
        // A video track and an audio one, the audio MPEG-1 audio.
        assert_eq!(clip.windows(4).filter(|window| *window == b"trak").count(), 2);
        assert!(find(&clip, b"avcC").is_some());
        assert!(find(&clip, b"mp4a").is_some());
        let esds = find(&clip, b"esds").unwrap();
        assert!(find(&clip[esds..esds + 40], &[0x04, 13, 0x6B]).is_some());
        // The audio's frames are in the file, in a chunk where its table says.
        let sound = find(&clip, b"soun").unwrap();
        let stco = sound + find(&clip[sound..], b"stco").unwrap();
        let chunk = word(&clip, stco + 12) as usize;
        assert_eq!(&clip[chunk..chunk + 3], &[0xFF, 0xFB, 0x90]);
        assert_eq!(&clip[chunk..chunk + 417], &frame(0x11)[..]);
        assert_eq!(clip[chunk + 417 * 3 - 1], 0x33);
        assert_eq!(&clip[chunk + 417 * 3..], &CLIP_MARK[..]);
        // Three frames of 1152 samples at 44.1 kHz.
        let stsz = sound + find(&clip[sound..], b"stsz").unwrap();
        assert_eq!(word(&clip, stsz + 12), 3);
        assert_eq!(word(&clip, stsz + 16), 417);
        // The file's `mdat` holds the picture and the frames, and ends before
        // the mark.
        let mdat = find(&clip, b"mdat").unwrap() - 4;
        assert_eq!(mdat + word(&clip, mdat) as usize, clip.len() - CLIP_MARK.len());
    }

    #[test]
    fn something_that_isnt_an_mp3_says_so() {
        let file = Temporary::new("notes.mp3", b"not music at all");
        assert!(mp3_clip(&file.0).is_err());
    }
}
