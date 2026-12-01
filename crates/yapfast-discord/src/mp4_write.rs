//! H.264 frames in an MP4 file, which Discord takes as a clip once
//! [`crate::api::mark_clip`] ends it: for a picture that is turned into a
//! video to go as one ([`crate::api::CLIP_LIMIT`]).
//!
//! The layout is the one clips have, `ftyp`, then `moov`, then `mdat`, so
//! the file plays as it arrives, with the sample tables of one chunk. A frame
//! comes as the encoder gives it, in Annex B form, and goes in as Discord's
//! players read it, each NAL unit after its length; the parameter sets go in
//! the `avcC` box instead.

/// One encoded frame and how long it shows.
pub struct Sample {
    /// The frame's NAL units, each after a start code.
    pub data: Vec<u8>,
    /// How long it shows, in milliseconds.
    pub millis: u32,
    /// Whether it can be played from, as an IDR frame can.
    pub key: bool,
}

/// The time scale of the file: milliseconds.
const SCALE: u32 = 1000;

/// A box: its size, its name and what it holds.
fn boxed(kind: &[u8; 4], parts: &[&[u8]]) -> Vec<u8> {
    let size = 8 + parts.iter().map(|part| part.len()).sum::<usize>();
    let mut out = Vec::with_capacity(size);
    out.extend_from_slice(&u32::try_from(size).unwrap_or(u32::MAX).to_be_bytes());
    out.extend_from_slice(kind);
    for part in parts {
        out.extend_from_slice(part);
    }
    out
}

/// A box that begins with a version and flags: both as `version_flags`.
fn full(kind: &[u8; 4], version_flags: u32, parts: &[&[u8]]) -> Vec<u8> {
    let head = version_flags.to_be_bytes();
    let mut all: Vec<&[u8]> = vec![&head];
    all.extend_from_slice(parts);
    boxed(kind, &all)
}

fn be(value: u32) -> [u8; 4] {
    value.to_be_bytes()
}

/// The NAL units of `data`, which has a start code before each, without them.
fn nal_units(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut at = 0;
    while at + 3 <= data.len() {
        if data[at] == 0 && data[at + 1] == 0 && data[at + 2] == 1 {
            starts.push((at, at + 3));
            at += 3;
        } else {
            at += 1;
        }
    }
    let mut units = Vec::with_capacity(starts.len());
    for (index, &(_, from)) in starts.iter().enumerate() {
        let to = starts.get(index + 1).map_or(data.len(), |next| next.0);
        let mut unit = &data[from..to];
        // A four-byte start code leaves a zero of the one before it.
        while let [rest @ .., 0] = unit {
            unit = rest;
        }
        if !unit.is_empty() {
            units.push(unit);
        }
    }
    units
}

/// The `avcC` box: how the stream is coded, and its parameter sets.
fn avcc(sps: &[u8], pps: &[u8]) -> Vec<u8> {
    let mut body = vec![1, sps[1], sps[2], sps[3], 0xff, 0xe1];
    body.extend_from_slice(&u16::try_from(sps.len()).unwrap_or(0).to_be_bytes());
    body.extend_from_slice(sps);
    body.push(1);
    body.extend_from_slice(&u16::try_from(pps.len()).unwrap_or(0).to_be_bytes());
    body.extend_from_slice(pps);
    boxed(b"avcC", &[&body])
}

/// The `avc1` sample description of a `width` by `height` picture.
fn avc1(width: u16, height: u16, avcc: &[u8]) -> Vec<u8> {
    let mut entry = Vec::new();
    entry.extend_from_slice(&[0; 6]);
    entry.extend_from_slice(&1u16.to_be_bytes());
    entry.extend_from_slice(&[0; 16]);
    entry.extend_from_slice(&width.to_be_bytes());
    entry.extend_from_slice(&height.to_be_bytes());
    // 72 dpi each way, no more data, one frame a sample, no name.
    entry.extend_from_slice(&be(0x0048_0000));
    entry.extend_from_slice(&be(0x0048_0000));
    entry.extend_from_slice(&[0; 4]);
    entry.extend_from_slice(&1u16.to_be_bytes());
    entry.extend_from_slice(&[0; 32]);
    entry.extend_from_slice(&0x0018u16.to_be_bytes());
    entry.extend_from_slice(&0xffffu16.to_be_bytes());
    boxed(b"avc1", &[&entry, avcc])
}

/// The identity matrix, as MP4 writes it.
fn matrix() -> Vec<u8> {
    [0x0001_0000, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000]
        .iter()
        .flat_map(|value: &u32| value.to_be_bytes())
        .collect()
}

/// An MP3 stream as an audio track of an MP4 file: what it says of the
/// stream, and its frames' sizes. The frames themselves follow the video's
/// data in the file, one chunk, the way [`h264_mp3_head`] leaves room for them.
pub struct Mp3Track {
    pub sample_rate: u32,
    pub channels: u16,
    /// How many samples a frame holds: 1152, or 576 below 32 kHz.
    pub samples_per_frame: u32,
    /// Each frame's size in bytes.
    pub sizes: Vec<u32>,
}

impl Mp3Track {
    /// How many bytes its frames take together.
    pub fn bytes(&self) -> u64 {
        self.sizes.iter().map(|size| u64::from(*size)).sum()
    }

    /// How many samples it holds.
    fn samples(&self) -> u64 {
        self.sizes.len() as u64 * u64::from(self.samples_per_frame)
    }

    /// How long it plays, in milliseconds.
    pub fn millis(&self) -> u32 {
        u32::try_from(self.samples() * 1000 / u64::from(self.sample_rate.max(1))).unwrap_or(u32::MAX)
    }
}

/// The `trak` box of an MP3 stream whose frames start `offset` bytes into the
/// file. Its length doesn't depend on the offset.
fn audio_trak(track: &Mp3Track, offset: u32) -> Vec<u8> {
    let count = u32::try_from(track.sizes.len()).unwrap_or(0);
    let duration = track.millis();
    let tkhd = full(
        b"tkhd",
        3,
        &[
            &be(0),
            &be(0),
            &be(2),
            &be(0),
            &be(duration),
            &[0; 8],
            &[0; 4],
            // Full volume.
            &[1, 0, 0, 0],
            &matrix(),
            &be(0),
            &be(0),
        ],
    );
    let mdhd = full(
        b"mdhd",
        0,
        &[
            &be(0),
            &be(0),
            &be(track.sample_rate),
            &be(u32::try_from(track.samples()).unwrap_or(u32::MAX)),
            &0x55c4u16.to_be_bytes(),
            &[0; 2],
        ],
    );
    let hdlr = full(
        b"hdlr",
        0,
        &[&be(0), b"soun", &[0; 12], b"SoundHandler\0"],
    );
    let smhd = full(b"smhd", 0, &[&[0; 4]]);
    let url = full(b"url ", 1, &[]);
    let dref = full(b"dref", 0, &[&be(1), &url]);
    let dinf = boxed(b"dinf", &[&dref]);
    // MPEG-1 audio, as an `esds` box says: the object type 0x6B, which has no
    // decoder specific information, and the average bit rate.
    let bitrate = u32::try_from(track.bytes() * 8 * 1000 / u64::from(duration.max(1))).unwrap_or(0);
    let mut config = vec![0x6B, 0x15, 0, 0, 0];
    config.extend_from_slice(&be(bitrate));
    config.extend_from_slice(&be(bitrate));
    let mut descriptor = vec![0x03, 3 + 2 + config.len() as u8 + 3, 0, 0, 0, 0x04, config.len() as u8];
    descriptor.extend_from_slice(&config);
    descriptor.extend_from_slice(&[0x06, 1, 2]);
    let esds = full(b"esds", 0, &[&descriptor]);
    let mut entry = Vec::new();
    entry.extend_from_slice(&[0; 6]);
    entry.extend_from_slice(&1u16.to_be_bytes());
    entry.extend_from_slice(&[0; 8]);
    entry.extend_from_slice(&track.channels.to_be_bytes());
    entry.extend_from_slice(&16u16.to_be_bytes());
    entry.extend_from_slice(&[0; 4]);
    entry.extend_from_slice(&(track.sample_rate << 16).to_be_bytes());
    let mp4a = boxed(b"mp4a", &[&entry, &esds]);
    let stsd = full(b"stsd", 0, &[&be(1), &mp4a]);
    let stts = full(b"stts", 0, &[&be(1), &be(count), &be(track.samples_per_frame)]);
    let stsc = full(b"stsc", 0, &[&be(1), &be(1), &be(count), &be(1)]);
    let size_bytes: Vec<u8> = track.sizes.iter().flat_map(|size| be(*size)).collect();
    let stsz = full(b"stsz", 0, &[&be(0), &be(count), &size_bytes]);
    let stco = full(b"stco", 0, &[&be(1), &be(offset)]);
    let stbl = boxed(b"stbl", &[&stsd, &stts, &stsc, &stsz, &stco]);
    let minf = boxed(b"minf", &[&smhd, &dinf, &stbl]);
    let mdia = boxed(b"mdia", &[&mdhd, &hdlr, &minf]);
    boxed(b"trak", &[&tkhd, &mdia])
}

/// The `moov` box of a video of `width` by `height`, whose samples are
/// `sizes` long and show for `samples`' times, with its data `offset` bytes
/// into the file, and an MP3 track after it, whose frames start at the offset
/// it comes with. Its length doesn't depend on the offsets.
fn moov(
    width: u16,
    height: u16,
    samples: &[Sample],
    sizes: &[u32],
    avcc: &[u8],
    offset: u32,
    audio: Option<(&Mp3Track, u32)>,
) -> Vec<u8> {
    let duration: u32 = samples.iter().map(|sample| sample.millis).sum();
    let mvhd = full(
        b"mvhd",
        0,
        &[
            &be(0),
            &be(0),
            &be(SCALE),
            &be(duration),
            &be(0x0001_0000),
            &0x0100u16.to_be_bytes(),
            &[0; 10],
            &matrix(),
            &[0; 24],
            // The next track's number.
            &be(if audio.is_some() { 3 } else { 2 }),
        ],
    );
    let tkhd = full(
        b"tkhd",
        3,
        &[
            &be(0),
            &be(0),
            &be(1),
            &be(0),
            &be(duration),
            &[0; 8],
            &[0; 4],
            &[0; 4],
            &matrix(),
            &(u32::from(width) << 16).to_be_bytes(),
            &(u32::from(height) << 16).to_be_bytes(),
        ],
    );
    let mdhd = full(
        b"mdhd",
        0,
        &[
            &be(0),
            &be(0),
            &be(SCALE),
            &be(duration),
            // The language is undetermined.
            &0x55c4u16.to_be_bytes(),
            &[0; 2],
        ],
    );
    let hdlr = full(
        b"hdlr",
        0,
        &[&be(0), b"vide", &[0; 12], b"VideoHandler\0"],
    );
    let vmhd = full(b"vmhd", 1, &[&[0; 8]]);
    let url = full(b"url ", 1, &[]);
    let dref = full(b"dref", 0, &[&be(1), &url]);
    let dinf = boxed(b"dinf", &[&dref]);
    let stsd = full(b"stsd", 0, &[&be(1), &avc1(width, height, avcc)]);
    // The times as runs of the same.
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for sample in samples {
        match runs.last_mut() {
            Some((count, millis)) if *millis == sample.millis => *count += 1,
            _ => runs.push((1, sample.millis)),
        }
    }
    let run_bytes: Vec<u8> = runs
        .iter()
        .flat_map(|(count, millis)| [be(*count), be(*millis)].concat())
        .collect();
    let stts = full(
        b"stts",
        0,
        &[&be(u32::try_from(runs.len()).unwrap_or(0)), &run_bytes],
    );
    // Which samples can be played from, unless every one can.
    let keys: Vec<u8> = samples
        .iter()
        .enumerate()
        .filter(|(_, sample)| sample.key)
        .flat_map(|(index, _)| be(u32::try_from(index + 1).unwrap_or(0)))
        .collect();
    let stss = (keys.len() / 4 != samples.len()).then(|| {
        full(
            b"stss",
            0,
            &[&be(u32::try_from(keys.len() / 4).unwrap_or(0)), &keys],
        )
    });
    let count = u32::try_from(samples.len()).unwrap_or(0);
    let stsc = full(b"stsc", 0, &[&be(1), &be(1), &be(count), &be(1)]);
    let size_bytes: Vec<u8> = sizes.iter().flat_map(|size| be(*size)).collect();
    let stsz = full(b"stsz", 0, &[&be(0), &be(count), &size_bytes]);
    let stco = full(b"stco", 0, &[&be(1), &be(offset)]);
    let mut table: Vec<&[u8]> = vec![&stsd, &stts];
    if let Some(stss) = &stss {
        table.push(stss);
    }
    table.extend_from_slice(&[&stsc, &stsz, &stco]);
    let stbl = boxed(b"stbl", &table);
    let minf = boxed(b"minf", &[&vmhd, &dinf, &stbl]);
    let mdia = boxed(b"mdia", &[&mdhd, &hdlr, &minf]);
    let trak = boxed(b"trak", &[&tkhd, &mdia]);
    let sound = audio
        .map(|(track, offset)| audio_trak(track, offset))
        .unwrap_or_default();
    boxed(b"moov", &[&mvhd, &trak, &sound])
}

/// The frames of a `width` by `height` H.264 video as an MP4 file, or none
/// when they can't make one: there are none, a frame has no picture, or the
/// stream has no parameter sets.
pub fn h264_mp4(width: u32, height: u32, samples: &[Sample]) -> Option<Vec<u8>> {
    h264_mp4_with(width, height, samples, None)
}

/// The same with an MP3 audio track, as far as where the audio starts: the
/// file ends where the video's data does, its `mdat` already as large as it
/// is with the frames of `track`, which the caller appends. The frames are
/// not copied here, so a long stream isn't held twice.
pub fn h264_mp3_head(
    width: u32,
    height: u32,
    samples: &[Sample],
    track: &Mp3Track,
) -> Option<Vec<u8>> {
    h264_mp4_with(width, height, samples, Some(track))
}

fn h264_mp4_with(
    width: u32,
    height: u32,
    samples: &[Sample],
    audio: Option<&Mp3Track>,
) -> Option<Vec<u8>> {
    let (width, height) = (u16::try_from(width).ok()?, u16::try_from(height).ok()?);
    if samples.is_empty() || width == 0 || height == 0 {
        return None;
    }
    let (mut sps, mut pps): (Option<&[u8]>, Option<&[u8]>) = (None, None);
    let mut sizes = Vec::with_capacity(samples.len());
    let mut data = Vec::new();
    for sample in samples {
        let mut size = 0usize;
        for unit in nal_units(&sample.data) {
            match unit[0] & 0x1f {
                7 => sps = sps.or(Some(unit)),
                8 => pps = pps.or(Some(unit)),
                // An access unit delimiter says only where a frame starts.
                9 => {}
                _ => {
                    data.extend_from_slice(&be(u32::try_from(unit.len()).ok()?));
                    data.extend_from_slice(unit);
                    size += 4 + unit.len();
                }
            }
        }
        if size == 0 {
            return None;
        }
        sizes.push(u32::try_from(size).ok()?);
    }
    let (sps, pps) = (sps.filter(|sps| sps.len() >= 4)?, pps?);
    let avcc = avcc(sps, pps);
    let ftyp = boxed(b"ftyp", &[b"isom", &be(512), b"isomiso2avc1mp41"]);
    let length = moov(width, height, samples, &sizes, &avcc, 0, audio.map(|track| (track, 0))).len();
    let offset = u32::try_from(ftyp.len() + length + 8).ok()?;
    // The audio's frames follow the video's.
    let audio_offset = u32::try_from(usize::try_from(offset).ok()? + data.len()).ok()?;
    let moov = moov(
        width,
        height,
        samples,
        &sizes,
        &avcc,
        offset,
        audio.map(|track| (track, audio_offset)),
    );
    let audio_bytes = audio.map_or(0, Mp3Track::bytes);
    let mdat_size = u32::try_from(8 + data.len() as u64 + audio_bytes).ok()?;
    // Room for the audio that follows, and a clip's mark after it.
    let room = usize::try_from(audio_bytes).ok()? + if audio.is_some() { 24 } else { 0 };
    let mut out = Vec::with_capacity(ftyp.len() + moov.len() + 8 + data.len() + room);
    out.extend_from_slice(&ftyp);
    out.extend_from_slice(&moov);
    out.extend_from_slice(&mdat_size.to_be_bytes());
    out.extend_from_slice(b"mdat");
    out.extend_from_slice(&data);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Where `needle` first is in `data`.
    fn find(data: &[u8], needle: &[u8]) -> Option<usize> {
        data.windows(needle.len())
            .position(|window| window == needle)
    }

    fn word(data: &[u8], at: usize) -> u32 {
        u32::from_be_bytes(data[at..at + 4].try_into().unwrap())
    }

    fn two_frames() -> Vec<Sample> {
        let first = [
            // A four-byte start code, as the encoder writes the parameter sets.
            &[0, 0, 0, 1, 0x67, 0x4d, 0x40, 0x1e, 0x95, 0xa8][..],
            &[0, 0, 0, 1, 0x68, 0xee, 0x3c, 0x80][..],
            &[0, 0, 0, 1, 0x65, 0x88, 0x84, 0x00, 0x33, 0xff][..],
        ]
        .concat();
        vec![
            Sample {
                data: first,
                millis: 100,
                key: true,
            },
            Sample {
                data: vec![0, 0, 1, 0x41, 0x9a, 0x22, 0x11],
                millis: 200,
                key: false,
            },
        ]
    }

    #[test]
    fn frames_make_a_file_that_plays_as_it_arrives() {
        let file = h264_mp4(64, 36, &two_frames()).expect("an MP4");
        // ftyp, then moov, then mdat.
        assert_eq!(&file[4..8], b"ftyp");
        let moov_at = word(&file, 0) as usize;
        assert_eq!(&file[moov_at + 4..moov_at + 8], b"moov");
        let mdat_at = moov_at + word(&file, moov_at) as usize;
        assert_eq!(&file[mdat_at + 4..mdat_at + 8], b"mdat");
        assert_eq!(mdat_at + word(&file, mdat_at) as usize, file.len());
        // The chunk starts where the frames do, the first after its length.
        let stco = find(&file, b"stco").expect("a chunk table");
        assert_eq!(word(&file, stco + 12) as usize, mdat_at + 8);
        assert_eq!(word(&file, mdat_at + 8), 6, "the slice's length");
        assert_eq!(file[mdat_at + 12], 0x65);
        // The sizes of the two samples, with each NAL unit's length.
        let stsz = find(&file, b"stsz").expect("a size table");
        assert_eq!(word(&file, stsz + 12), 2);
        assert_eq!(word(&file, stsz + 16), 4 + 6);
        assert_eq!(word(&file, stsz + 20), 4 + 4);
        // Two times that differ, and only the first can be played from.
        let stts = find(&file, b"stts").expect("a time table");
        assert_eq!(word(&file, stts + 8), 2);
        assert_eq!(word(&file, stts + 16), 100);
        assert_eq!(word(&file, stts + 24), 200);
        let stss = find(&file, b"stss").expect("a sync table");
        assert_eq!(word(&file, stss + 8), 1);
        assert_eq!(word(&file, stss + 12), 1);
        // The parameter sets are in avcC, not in the samples.
        let avcc = find(&file, b"avcC").expect("an avcC box");
        assert_eq!(&file[avcc + 4..avcc + 8], &[1, 0x4d, 0x40, 0x1e]);
        assert!(find(&file[mdat_at..], &[0x67, 0x4d]).is_none());
        // The size of the picture.
        let tkhd = find(&file, b"tkhd").expect("a header");
        assert_eq!(word(&file, tkhd + 4 + 76), 64 << 16);
        assert_eq!(word(&file, tkhd + 4 + 80), 36 << 16);
    }

    #[test]
    fn frames_that_all_can_be_played_from_need_no_sync_table() {
        let mut frames = two_frames();
        frames[1].key = true;
        let file = h264_mp4(64, 36, &frames).expect("an MP4");
        assert!(find(&file, b"stss").is_none());
    }

    #[test]
    fn nothing_that_isnt_a_video_makes_a_file() {
        assert!(h264_mp4(64, 36, &[]).is_none());
        // No parameter sets.
        let only = vec![Sample {
            data: vec![0, 0, 1, 0x41, 0x9a],
            millis: 100,
            key: false,
        }];
        assert!(h264_mp4(64, 36, &only).is_none());
        assert!(h264_mp4(0, 36, &two_frames()).is_none());
        assert!(h264_mp4(70_000, 36, &two_frames()).is_none());
    }
}
