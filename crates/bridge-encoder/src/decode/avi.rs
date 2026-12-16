//! The chunks of the AVI stream a decode with sound writes to its pipe.
//!
//! `ffmpeg -f avi pipe:1` cannot seek back, so its sizes in `RIFF` and `LIST movi` are not
//! known: they say `0xFFFFFFFF`. The reader does not use them. It steps into every `RIFF` and
//! `LIST` (12 bytes) and reads the chunks inside, one after the other. A chunk is a 4 byte name, a
//! 4 byte size and the data, padded to an even size.
//!
//! - `00dc` and `00db` are a picture, one whole frame of the length the caller says.
//! - `01wb` is sound: interleaved `f32` samples.
//! - Everything else (`avih`, `strh`, `strf`, `vprp`, `JUNK`, a second `RIFF` of a long stream) is
//!   skipped.

use std::fmt;
use std::io::{self, ErrorKind, Read};

/// The longest sound chunk taken: 4 MiB, 23 s of stereo. `ffmpeg` writes about 21 ms.
const MAX_SOUND_CHUNK: u32 = 4 * 1024 * 1024;

/// One picture or one run of sound from the stream.
#[derive(Debug, Clone, PartialEq)]
pub enum Chunk {
    /// A whole frame, as the pixel format of the decode lays it out.
    Picture(Vec<u8>),
    /// Interleaved little endian `f32` samples.
    Sound(Vec<u8>),
}

/// Why the stream cannot be read on.
#[derive(Debug)]
pub enum AviError {
    /// The pipe broke.
    Io(io::Error),
    /// A picture is not as long as a frame of the decode.
    PictureLength {
        /// The bytes of one frame.
        expected: usize,
        /// The size the chunk says.
        found: u32,
    },
    /// A sound chunk larger than any `ffmpeg` writes.
    SoundTooLong(u32),
}

impl fmt::Display for AviError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "cannot read the decoded stream: {error}"),
            Self::PictureLength { expected, found } => {
                write!(formatter, "a picture of {found} bytes in the stream, not {expected}")
            }
            Self::SoundTooLong(size) => write!(formatter, "a sound chunk of {size} bytes in the stream"),
        }
    }
}

impl std::error::Error for AviError {}

/// Reads the chunks of a decode's AVI stream.
#[derive(Debug)]
pub struct AviReader<R> {
    input: R,
    picture_len: usize,
    /// The last chunk had an odd size: one byte of padding comes before the next header.
    pad: bool,
}

impl<R: Read> AviReader<R> {
    /// Reads `input`, where every picture has `picture_len` bytes.
    pub const fn new(input: R, picture_len: usize) -> Self {
        Self {
            input,
            picture_len,
            pad: false,
        }
    }

    /// The next picture or sound chunk. `None` at the end of the stream, also when it ends in the
    /// middle of a chunk: the half chunk is not given out.
    ///
    /// # Errors
    ///
    /// A broken pipe, a picture of the wrong length, or a sound chunk that is far too long.
    pub fn next_chunk(&mut self) -> Result<Option<Chunk>, AviError> {
        loop {
            if std::mem::take(&mut self.pad) && !self.skip(1)? {
                return Ok(None);
            }
            let mut head = [0_u8; 8];
            if !self.fill(&mut head)? {
                return Ok(None);
            }
            let name = [head[0], head[1], head[2], head[3]];
            let size = u32::from_le_bytes([head[4], head[5], head[6], head[7]]);
            if &name == b"RIFF" || &name == b"LIST" {
                // The size is not the length of what follows: step inside, over the form type.
                if !self.skip(4)? {
                    return Ok(None);
                }
                continue;
            }
            self.pad = size % 2 == 1;
            match kind(name) {
                Some(Kind::Picture) => {
                    if usize::try_from(size) != Ok(self.picture_len) {
                        return Err(AviError::PictureLength {
                            expected: self.picture_len,
                            found: size,
                        });
                    }
                    let mut data = vec![0; self.picture_len];
                    return Ok(self.fill(&mut data)?.then_some(Chunk::Picture(data)));
                }
                Some(Kind::Sound) => {
                    if size > MAX_SOUND_CHUNK {
                        return Err(AviError::SoundTooLong(size));
                    }
                    let mut data = vec![0; size as usize];
                    return Ok(self.fill(&mut data)?.then_some(Chunk::Sound(data)));
                }
                None => {
                    if !self.skip(u64::from(size))? {
                        return Ok(None);
                    }
                }
            }
        }
    }

    /// Fills `buffer`. `false` when the stream ends first.
    fn fill(&mut self, buffer: &mut [u8]) -> Result<bool, AviError> {
        match self.input.read_exact(buffer) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == ErrorKind::UnexpectedEof => Ok(false),
            Err(error) => Err(AviError::Io(error)),
        }
    }

    /// Reads and drops `count` bytes. `false` when the stream ends first.
    fn skip(&mut self, count: u64) -> Result<bool, AviError> {
        match io::copy(&mut self.input.by_ref().take(count), &mut io::sink()) {
            Ok(done) => Ok(done == count),
            Err(error) => Err(AviError::Io(error)),
        }
    }
}

enum Kind {
    Picture,
    Sound,
}

/// What a chunk is by its name: stream 0 is the picture, stream 1 the sound.
fn kind(name: [u8; 4]) -> Option<Kind> {
    match (&name[..2], &name[2..]) {
        (b"00", b"dc" | b"db") => Some(Kind::Picture),
        (b"01", b"wb") => Some(Kind::Sound),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use pretty_assertions::assert_eq;

    use super::*;

    const START: &[u8] = include_bytes!("../../tests/fixtures/ffmpeg/sound_avi-head.avi");

    fn chunk(name: [u8; 4], data: &[u8]) -> Vec<u8> {
        let mut bytes = name.to_vec();
        bytes.extend(u32::try_from(data.len()).expect("small").to_le_bytes());
        bytes.extend(data);
        if data.len() % 2 == 1 {
            bytes.push(0);
        }
        bytes
    }

    fn list(name: [u8; 4], form: [u8; 4]) -> Vec<u8> {
        let mut bytes = name.to_vec();
        // The size of a pipe is not known.
        bytes.extend(u32::MAX.to_le_bytes());
        bytes.extend(form);
        bytes
    }

    fn read_all(bytes: &[u8], picture_len: usize) -> (Vec<Chunk>, Option<String>) {
        let mut reader = AviReader::new(Cursor::new(bytes), picture_len);
        let mut chunks = Vec::new();
        loop {
            match reader.next_chunk() {
                Ok(Some(chunk)) => chunks.push(chunk),
                Ok(None) => return (chunks, None),
                Err(error) => return (chunks, Some(error.to_string())),
            }
        }
    }

    /// The pictures and sound a stream of this shape holds, in order.
    fn stream() -> (Vec<u8>, Vec<Chunk>) {
        let mut bytes = list(*b"RIFF", *b"AVI ");
        bytes.extend(list(*b"LIST", *b"hdrl"));
        bytes.extend(chunk(*b"avih", &[7; 56]));
        // An odd size, with its padding byte, and JUNK around.
        bytes.extend(chunk(*b"JUNK", &[0; 3]));
        bytes.extend(chunk(*b"strf", &[1; 5]));
        bytes.extend(chunk(*b"JUNK", &[]));
        bytes.extend(list(*b"LIST", *b"movi"));
        let expected = vec![
            Chunk::Picture(vec![1; 6]),
            Chunk::Sound(vec![2; 8]),
            Chunk::Picture(vec![3; 6]),
            Chunk::Sound(vec![4; 4]),
        ];
        bytes.extend(chunk(*b"00dc", &[1; 6]));
        bytes.extend(chunk(*b"01wb", &[2; 8]));
        // Neither picture nor sound: skipped, with its padding byte.
        bytes.extend(chunk(*b"02tx", &[9; 7]));
        bytes.extend(chunk(*b"00db", &[3; 6]));
        bytes.extend(chunk(*b"JUNK", &[0; 1]));
        bytes.extend(chunk(*b"01wb", &[4; 4]));
        (bytes, expected)
    }

    #[test]
    fn the_start_of_a_real_stream() {
        let (chunks, error) = read_all(START, 64 * 36 * 3 / 2);
        // The fixture ends in the middle of a chunk: the half chunk is not given out.
        assert_eq!(error, None);
        let sizes: Vec<(bool, usize)> = chunks
            .iter()
            .map(|chunk| match chunk {
                Chunk::Picture(data) => (true, data.len()),
                Chunk::Sound(data) => (false, data.len()),
            })
            .collect();
        assert_eq!(
            sizes,
            [
                (true, 3456),
                (false, 8192),
                (false, 8192),
                (true, 3456),
                // The fifth chunk, a sound of 8192 bytes, is cut: it is not given out.
            ]
        );
        // The first picture is the white flash, the first sound the beep.
        let Chunk::Picture(first) = &chunks[0] else {
            unreachable!()
        };
        assert!(first[..64 * 36].iter().all(|luma| *luma > 200), "{:?}", &first[..8]);
        let Chunk::Sound(sound) = &chunks[1] else {
            unreachable!()
        };
        let peak = sound
            .as_chunks::<4>()
            .0
            .iter()
            .map(|raw| f32::from_le_bytes(*raw).abs())
            .fold(0.0, f32::max);
        assert!(peak > 0.05, "{peak}");
    }

    #[test]
    fn odd_sizes_junk_and_lists_are_stepped_over() {
        let (bytes, expected) = stream();
        let (chunks, error) = read_all(&bytes, 6);
        assert_eq!((chunks, error), (expected, None));
    }

    #[test]
    fn a_second_riff_of_a_long_stream_is_stepped_into() {
        let (mut bytes, mut expected) = stream();
        bytes.extend(list(*b"RIFF", *b"AVIX"));
        bytes.extend(list(*b"LIST", *b"movi"));
        bytes.extend(chunk(*b"00dc", &[5; 6]));
        expected.push(Chunk::Picture(vec![5; 6]));
        assert_eq!(read_all(&bytes, 6), (expected, None));
    }

    #[test]
    fn an_odd_sound_chunk_keeps_the_next_header_in_place() {
        let mut bytes = list(*b"LIST", *b"movi");
        bytes.extend(chunk(*b"01wb", &[1; 5]));
        bytes.extend(chunk(*b"00dc", &[2; 6]));
        let (chunks, error) = read_all(&bytes, 6);
        assert_eq!(
            (chunks, error),
            (vec![Chunk::Sound(vec![1; 5]), Chunk::Picture(vec![2; 6])], None)
        );
    }

    #[test]
    fn a_stream_cut_anywhere_ends_without_a_half_chunk() {
        let (bytes, expected) = stream();
        for end in 0..bytes.len() {
            let (chunks, error) = read_all(&bytes[..end], 6);
            assert_eq!(error, None, "cut at {end}");
            assert_eq!(chunks[..], expected[..chunks.len()], "cut at {end}");
        }
    }

    #[test]
    fn a_picture_of_the_wrong_length_is_an_error() {
        let mut bytes = list(*b"LIST", *b"movi");
        bytes.extend(chunk(*b"00dc", &[1; 6]));
        bytes.extend(chunk(*b"00dc", &[1; 8]));
        let (chunks, error) = read_all(&bytes, 6);
        assert_eq!(chunks, vec![Chunk::Picture(vec![1; 6])]);
        assert_eq!(error.as_deref(), Some("a picture of 8 bytes in the stream, not 6"));
    }

    #[test]
    fn a_huge_sound_chunk_is_an_error_and_not_an_allocation() {
        let mut bytes = b"01wb".to_vec();
        bytes.extend(u32::MAX.to_le_bytes());
        let (chunks, error) = read_all(&bytes, 6);
        assert_eq!(chunks, vec![]);
        assert_eq!(
            error.as_deref(),
            Some("a sound chunk of 4294967295 bytes in the stream")
        );
    }

    /// A pipe gives a few bytes at a time.
    struct Trickle<'a>(&'a [u8]);

    impl Read for Trickle<'_> {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let count = self.0.len().min(buffer.len()).min(3);
            buffer[..count].copy_from_slice(&self.0[..count]);
            self.0 = &self.0[count..];
            Ok(count)
        }
    }

    #[test]
    fn a_pipe_that_gives_three_bytes_at_a_time_reads_the_same() {
        let (bytes, expected) = stream();
        let mut reader = AviReader::new(Trickle(&bytes), 6);
        let mut chunks = Vec::new();
        while let Some(chunk) = reader.next_chunk().expect("chunk") {
            chunks.push(chunk);
        }
        assert_eq!(chunks, expected);
    }
}
