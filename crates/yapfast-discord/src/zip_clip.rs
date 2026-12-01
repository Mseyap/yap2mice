//! Any file as a clip: Discord takes a clip of up to
//! [`crate::api::CLIP_LIMIT`] from any account, so a file it wouldn't take goes
//! behind a short silent video, as YABDP4Nitro's *ZipClip* does. The video
//! (`assets/silent.mp4`, a second of silence as ffmpeg writes it), the clip
//! mark ([`crate::api::CLIP_MARK`]) and then the file, zipped; an archive goes
//! as it is. Whoever downloads it takes the `.mp4` off the name, and has the
//! zip, or the archive.
//!
//! The zip is written as it is made: one pass over the file, which is
//! deflated into the clip's bytes, its sizes and checksum in a data
//! descriptor after it. Its offsets count from where it starts, and a zip
//! reader finds it after the video, as it does after any other bytes.

use std::{
    fs::File,
    io::{self, Read, Write},
    path::Path,
};

use flate2::{Compression, Crc, write::DeflateEncoder};

use crate::api::CLIP_MARK;

/// The video a file goes behind.
pub const SILENT: &[u8] = include_bytes!("../assets/silent.mp4");

/// The extensions of archives, which go behind the video as they are.
const ARCHIVES: [&str; 7] = ["7z", "bz", "bz2", "rar", "tar", "gz", "zip"];

/// The extension of `name`, in lower case.
fn extension(name: &str) -> Option<String> {
    Path::new(name)
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_lowercase)
}

/// Whether `name` is an archive, which isn't zipped again.
fn is_archive(name: &str) -> bool {
    extension(name).is_some_and(|extension| ARCHIVES.contains(&extension.as_str()))
}

/// The name a file goes under as a clip: an archive's with `.mp4`; another
/// file's with `.zip.mp4`, in place of its extension unless the extension has
/// a digit in it, such as `7z` or `001`, which a part of an archive has, and
/// is kept.
pub fn clip_name(name: &str) -> String {
    if is_archive(name) {
        return format!("{name}.mp4");
    }
    let keeps_extension = extension(name)
        .is_some_and(|extension| extension.bytes().any(|byte| byte.is_ascii_digit()));
    let stem = match name.rsplit_once('.') {
        Some((stem, _)) if !keeps_extension && !stem.is_empty() => stem,
        _ => name,
    };
    format!("{stem}.zip.mp4")
}

/// A zip's date and time for a file of no date: the 1st of January 1980.
const DOS_TIME: u16 = 0;
const DOS_DATE: u16 = 0x0021;
/// The entry's flags: its sizes come after it, and its name is UTF-8.
const FLAGS: u16 = 0x0808;
/// How hard the file is deflated, as YABDP4Nitro does.
const LEVEL: u32 = 6;

fn put16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn put32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

/// The file at `path` as the bytes of a clip, named `name`: the silent video,
/// the clip mark, then the file as it is if it is an archive, else zipped.
pub fn zip_clip(path: &Path, name: &str) -> io::Result<Vec<u8>> {
    let mut file = File::open(path)?;
    let size = usize::try_from(file.metadata()?.len()).unwrap_or(usize::MAX);
    let mut out = Vec::with_capacity(
        SILENT.len() + CLIP_MARK.len() + size.saturating_add(size / 1000 + 1024),
    );
    out.extend_from_slice(SILENT);
    out.extend_from_slice(&CLIP_MARK);
    if is_archive(name) {
        io::copy(&mut file, &mut out)?;
        return Ok(out);
    }
    let zip = out.len();
    let name_bytes = name.as_bytes();
    let name_length = u16::try_from(name_bytes.len()).unwrap_or(u16::MAX);
    let name_bytes = &name_bytes[..usize::from(name_length)];
    // The local file header, its sizes and checksum left for after the data.
    put32(&mut out, 0x0403_4b50);
    put16(&mut out, 20);
    put16(&mut out, FLAGS);
    put16(&mut out, 8);
    put16(&mut out, DOS_TIME);
    put16(&mut out, DOS_DATE);
    put32(&mut out, 0);
    put32(&mut out, 0);
    put32(&mut out, 0);
    put16(&mut out, name_length);
    put16(&mut out, 0);
    out.extend_from_slice(name_bytes);
    // The file, deflated as it is read.
    let data = out.len();
    let mut crc = Crc::new();
    let mut encoder = DeflateEncoder::new(out, Compression::new(LEVEL));
    let mut chunk = vec![0; 64 * 1024];
    loop {
        let read = file.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        crc.update(&chunk[..read]);
        encoder.write_all(&chunk[..read])?;
    }
    let mut out = encoder.finish()?;
    let compressed = u32::try_from(out.len() - data).map_err(|_| too_large())?;
    let sum = crc.sum();
    let whole = crc.amount();
    // The data descriptor.
    put32(&mut out, 0x0807_4b50);
    put32(&mut out, sum);
    put32(&mut out, compressed);
    put32(&mut out, whole);
    // The central directory, with the same entry.
    let directory = out.len();
    put32(&mut out, 0x0201_4b50);
    put16(&mut out, 20);
    put16(&mut out, 20);
    put16(&mut out, FLAGS);
    put16(&mut out, 8);
    put16(&mut out, DOS_TIME);
    put16(&mut out, DOS_DATE);
    put32(&mut out, sum);
    put32(&mut out, compressed);
    put32(&mut out, whole);
    put16(&mut out, name_length);
    put16(&mut out, 0);
    put16(&mut out, 0);
    put16(&mut out, 0);
    put16(&mut out, 0);
    put32(&mut out, 0);
    // Where the entry starts, from where the zip does.
    put32(&mut out, 0);
    out.extend_from_slice(name_bytes);
    let length = u32::try_from(out.len() - directory).map_err(|_| too_large())?;
    // The end of the central directory.
    put32(&mut out, 0x0605_4b50);
    put16(&mut out, 0);
    put16(&mut out, 0);
    put16(&mut out, 1);
    put16(&mut out, 1);
    put32(&mut out, length);
    put32(&mut out, u32::try_from(directory - zip).map_err(|_| too_large())?);
    put16(&mut out, 0);
    Ok(out)
}

fn too_large() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "the file is too large to zip")
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::read::DeflateDecoder;

    /// A file in the temporary folder that this test removes.
    struct Temporary(std::path::PathBuf);

    impl Temporary {
        fn new(name: &str, contents: &[u8]) -> Self {
            let folder = std::env::temp_dir().join(format!("yapfast-zip-clip-{name}"));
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

    fn word(data: &[u8], at: usize) -> usize {
        u32::from_le_bytes(data[at..at + 4].try_into().unwrap()) as usize
    }

    #[test]
    fn names_a_clip_as_the_clips_of_yabdp4nitro_are() {
        assert_eq!(clip_name("notes.txt"), "notes.zip.mp4");
        assert_eq!(clip_name("Song.WAV"), "Song.zip.mp4");
        // An extension with a digit is kept: a part of an archive has one.
        assert_eq!(clip_name("backup.001"), "backup.001.zip.mp4");
        assert_eq!(clip_name("movie.h264"), "movie.h264.zip.mp4");
        assert_eq!(clip_name("README"), "README.zip.mp4");
        assert_eq!(clip_name("data.tar"), "data.tar.mp4");
        assert_eq!(clip_name("pack.RAR"), "pack.RAR.mp4");
    }

    #[test]
    fn a_zipped_file_follows_the_silent_video_and_the_mark() {
        let text: Vec<u8> = b"yap yap yap ".iter().copied().cycle().take(50_000).collect();
        let file = Temporary::new("notes.txt", &text);
        let clip = zip_clip(&file.0, "notes.txt").unwrap();
        assert_eq!(&clip[..SILENT.len()], SILENT);
        let zip = SILENT.len() + CLIP_MARK.len();
        assert_eq!(&clip[SILENT.len()..zip], &CLIP_MARK);
        assert!(crate::api::is_clip(&clip));
        // The end of the central directory is the last thing in the file.
        let end = clip.len() - 22;
        assert_eq!(word(&clip, end), 0x0605_4b50);
        let directory = zip + word(&clip, end + 16);
        assert_eq!(word(&clip, directory), 0x0201_4b50);
        let (sum, compressed, whole) = (
            word(&clip, directory + 16) as u32,
            word(&clip, directory + 20),
            word(&clip, directory + 24),
        );
        assert_eq!(whole, text.len());
        assert!(compressed < text.len() / 10, "it is deflated");
        let name_length = usize::from(u16::from_le_bytes(
            clip[directory + 28..directory + 30].try_into().unwrap(),
        ));
        assert_eq!(&clip[directory + 46..directory + 46 + name_length], b"notes.txt");
        // The entry it points to, from where the zip starts.
        let entry = zip + word(&clip, directory + 42);
        assert_eq!(entry, zip);
        assert_eq!(word(&clip, entry), 0x0403_4b50);
        let data = entry + 30 + name_length;
        let mut inflated = Vec::new();
        DeflateDecoder::new(&clip[data..data + compressed])
            .read_to_end(&mut inflated)
            .unwrap();
        assert_eq!(inflated, text);
        let mut crc = Crc::new();
        crc.update(&inflated);
        assert_eq!(crc.sum(), sum);
        // The sizes that follow the data say the same.
        assert_eq!(word(&clip, data + compressed), 0x0807_4b50);
        assert_eq!(word(&clip, data + compressed + 4) as u32, sum);
        assert_eq!(word(&clip, data + compressed + 8), compressed);
        assert_eq!(word(&clip, data + compressed + 12), whole);
    }

    #[test]
    fn an_archive_follows_the_mark_as_it_is() {
        let file = Temporary::new("pack.7z", b"7z archive bytes");
        let clip = zip_clip(&file.0, "pack.7z").unwrap();
        let zip = SILENT.len() + CLIP_MARK.len();
        assert_eq!(&clip[zip..], b"7z archive bytes");
        assert!(crate::api::is_clip(&clip));
    }

    #[test]
    fn a_file_that_isnt_there_is_an_error() {
        assert!(zip_clip(Path::new("no/such/file.bin"), "file.bin").is_err());
    }
}
