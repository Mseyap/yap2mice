//! A picture too large for a message, as a clip: Discord takes a video of up
//! to [`yapfast_discord::api::CLIP_LIMIT`] from any account, so the picture
//! goes as one. A still is one H.264 frame that shows for a couple of
//! seconds; a GIF is its frames, each as long as the GIF shows it. They are
//! encoded by x264 as the Go Live encoder is ([`crate::encode`]), put in an
//! MP4 ([`yapfast_discord::mp4_write`]) and marked as a clip.
//!
//! One frame at a time is held: a still is decoded once and a GIF as it
//! plays, each as RGBA and then scaled to fit [`FIT`], and only the encoded
//! frames, a small part of the picture's size, are kept. A picture of more
//! than [`PIXELS_MOST`] isn't opened, as decoding it would take too much
//! memory.

use std::{fs::File, io::BufReader, path::Path};

use image::{
    AnimationDecoder, ImageFormat, ImageReader, RgbaImage,
    codecs::gif::GifDecoder,
    imageops::{self, FilterType},
};
use yapfast_discord::{
    api::mark_clip,
    mp4_write::{Sample, h264_mp4},
    rtp::Codec,
};

use crate::encode::{CLOCK, Effort, Encoder};

/// The most pixels of a picture it opens.
pub const PIXELS_MOST: u64 = 40_000_000;
/// What a picture is scaled down to fit, in either direction: 4K, which
/// players decode.
const FIT: (u32, u32) = (3840, 2160);
/// How long a still shows, in milliseconds.
const STILL: u32 = 2000;
/// The most frames of a GIF it takes.
const FRAMES_MOST: usize = 3000;
/// The frame rate the encoder aims its bitrate by; each frame shows for as
/// long as the picture says.
const FPS: u32 = 25;
/// What shows through a transparent picture, which H.264 can't keep: the
/// chat's tone.
const BACKGROUND: [u8; 3] = [0x2b, 0x2d, 0x31];

/// The size a `width` by `height` picture is encoded at: scaled to fit
/// [`FIT`] if larger, and even, as H.264's chroma needs.
fn fitted(width: u32, height: u32) -> (u32, u32) {
    let (long, short) = (width.max(height), width.min(height));
    let scale = (f64::from(FIT.0) / f64::from(long))
        .min(f64::from(FIT.1) / f64::from(short))
        .min(1.0);
    let even = |side: u32| ((f64::from(side) * scale + 1e-6) as u32 & !1).max(2);
    (even(width), even(height))
}

/// A frame as the encoder takes it: over the background where it's
/// transparent, and of `size`.
fn prepared(mut frame: RgbaImage, size: (u32, u32)) -> RgbaImage {
    for pixel in frame.pixels_mut() {
        let alpha = u32::from(pixel[3]);
        if alpha != 255 {
            for channel in 0..3 {
                pixel[channel] = ((u32::from(pixel[channel]) * alpha
                    + u32::from(BACKGROUND[channel]) * (255 - alpha))
                    / 255) as u8;
            }
            pixel[3] = 255;
        }
    }
    if frame.dimensions() == size {
        frame
    } else {
        imageops::resize(&frame, size.0, size.1, FilterType::Triangle)
    }
}

/// What the encoder aims for in kbit/s: about 3 bits a pixel for a still,
/// and 0.15 a pixel of each frame of an animation.
fn kbps(size: (u32, u32), animated: bool) -> u32 {
    let pixels = u64::from(size.0) * u64::from(size.1);
    let kbps = if animated {
        pixels * u64::from(FPS) * 15 / 100_000
    } else {
        pixels * 3 / 1000
    };
    kbps.clamp(300, 200_000) as u32
}

/// The picture at `path` as a clip's bytes, or why it can't be one.
pub fn picture_clip(path: &Path) -> Result<Vec<u8>, String> {
    let open = || -> Result<ImageReader<BufReader<File>>, String> {
        let file = File::open(path).map_err(|error| error.to_string())?;
        ImageReader::new(BufReader::new(file))
            .with_guessed_format()
            .map_err(|error| error.to_string())
    };
    let (width, height) = open()?
        .into_dimensions()
        .map_err(|_| "it isn't a picture Yapfast can read".to_owned())?;
    if u64::from(width) * u64::from(height) > PIXELS_MOST {
        return Err(format!(
            "it is {width} by {height} pixels, more than the {} million Yapfast opens",
            PIXELS_MOST / 1_000_000
        ));
    }
    let reader = open()?;
    let animated = reader.format() == Some(ImageFormat::Gif);
    let size = fitted(width, height);
    let mut encoder = Encoder::new(
        Codec::H264,
        size.0,
        size.1,
        FPS,
        kbps(size, animated),
        Effort::High,
        false,
    )
    .map_err(|error| error.to_string())?;
    let mut samples: Vec<Sample> = Vec::new();
    let mut add = |frame: RgbaImage, millis: u32| -> Result<(), String> {
        if samples.len() >= FRAMES_MOST {
            return Err(format!("it has more than {FRAMES_MOST} frames"));
        }
        let frame = prepared(frame, size);
        let pts = samples.len() as u64 * CLOCK / u64::from(FPS);
        match encoder
            .encode(frame.as_raw(), pts, samples.is_empty())
            .map_err(|error| error.to_string())?
        {
            Some(encoded) => samples.push(Sample {
                data: encoded.data.to_vec(),
                millis,
                key: encoded.keyframe,
            }),
            // A frame the encoder held back shows as part of the last.
            None => {
                if let Some(last) = samples.last_mut() {
                    last.millis += millis;
                }
            }
        }
        Ok(())
    };
    if animated {
        let decoder = GifDecoder::new(reader.into_inner()).map_err(|error| error.to_string())?;
        for frame in decoder.into_frames() {
            let frame = frame.map_err(|error| error.to_string())?;
            let (numerator, denominator) = frame.delay().numer_denom_ms();
            // A GIF that gives no time is shown as browsers show it.
            let millis = match numerator / denominator.max(1) {
                0..=19 => 100,
                millis => millis,
            };
            add(frame.into_buffer(), millis)?;
        }
    } else {
        let picture = reader.decode().map_err(|error| error.to_string())?;
        add(picture.into_rgba8(), STILL)?;
    }
    let mut clip = h264_mp4(size.0, size.1, &samples)
        .ok_or_else(|| "its frames couldn't be encoded".to_owned())?;
    mark_clip(&mut clip);
    Ok(clip)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Delay, Frame, Rgba, codecs::gif::GifEncoder};

    /// A file in the temporary folder that this test removes.
    struct Temporary(std::path::PathBuf);

    impl Temporary {
        fn new(name: &str) -> Self {
            let folder = std::env::temp_dir().join(format!("yapfast-picture-clip-{}", name));
            std::fs::create_dir_all(&folder).unwrap();
            Self(folder.join(name))
        }
    }

    impl Drop for Temporary {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(self.0.parent().unwrap());
        }
    }

    /// Where `needle` first is in `data`.
    fn find(data: &[u8], needle: &[u8]) -> Option<usize> {
        data.windows(needle.len())
            .position(|window| window == needle)
    }

    fn gradient(width: u32, height: u32, shift: u32) -> RgbaImage {
        RgbaImage::from_fn(width, height, |x, y| {
            Rgba([
                ((x + shift) * 255 / width.max(1)) as u8,
                (y * 255 / height.max(1)) as u8,
                128,
                255,
            ])
        })
    }

    #[test]
    fn a_picture_is_scaled_to_fit_and_made_even() {
        assert_eq!(fitted(1000, 501), (1000, 500));
        assert_eq!(fitted(3840, 2160), (3840, 2160));
        assert_eq!(fitted(7680, 4320), (3840, 2160));
        assert_eq!(fitted(4320, 7680), (2160, 3840));
        // A tall strip fits by its long side.
        assert_eq!(fitted(100, 8000), (48, 3840));
        assert_eq!(fitted(1, 1), (2, 2));
    }

    #[test]
    fn a_transparent_pixel_shows_the_background() {
        let mut frame = RgbaImage::new(2, 2);
        frame.put_pixel(0, 0, Rgba([255, 0, 0, 0]));
        frame.put_pixel(1, 0, Rgba([255, 0, 0, 255]));
        let frame = prepared(frame, (2, 2));
        assert_eq!(frame.get_pixel(0, 0).0, [0x2b, 0x2d, 0x31, 255]);
        assert_eq!(frame.get_pixel(1, 0).0, [255, 0, 0, 255]);
    }

    #[test]
    fn a_still_becomes_a_clip() {
        let file = Temporary::new("still.png");
        gradient(96, 54, 0).save(&file.0).unwrap();
        let clip = picture_clip(&file.0).expect("a clip");
        assert_eq!(&clip[4..8], b"ftyp");
        assert!(find(&clip, b"avcC").is_some());
        // Marked as a clip: marking it again changes nothing.
        let mut again = clip.clone();
        mark_clip(&mut again);
        assert_eq!(again.len(), clip.len());
        // One frame, which shows for the still's time.
        let stsz = find(&clip, b"stsz").unwrap();
        assert_eq!(&clip[stsz + 12..stsz + 16], &1u32.to_be_bytes());
        let mdhd = find(&clip, b"mdhd").unwrap();
        assert_eq!(&clip[mdhd + 20..mdhd + 24], &STILL.to_be_bytes());
    }

    #[test]
    fn a_gif_becomes_a_clip_of_its_frames() {
        let file = Temporary::new("moving.gif");
        let mut bytes = Vec::new();
        {
            let mut encoder = GifEncoder::new(&mut bytes);
            let frames = (0..3).map(|shift| {
                Frame::from_parts(
                    gradient(64, 36, shift * 20),
                    0,
                    0,
                    Delay::from_numer_denom_ms(100, 1),
                )
            });
            encoder.encode_frames(frames).unwrap();
        }
        std::fs::write(&file.0, bytes).unwrap();
        let clip = picture_clip(&file.0).expect("a clip");
        let stsz = find(&clip, b"stsz").unwrap();
        assert_eq!(&clip[stsz + 12..stsz + 16], &3u32.to_be_bytes());
        let mdhd = find(&clip, b"mdhd").unwrap();
        assert_eq!(&clip[mdhd + 20..mdhd + 24], &300u32.to_be_bytes());
    }

    #[test]
    fn something_that_isnt_a_picture_says_so() {
        let file = Temporary::new("notes.png");
        std::fs::write(&file.0, b"not a picture at all").unwrap();
        assert!(picture_clip(&file.0).is_err());
    }
}
