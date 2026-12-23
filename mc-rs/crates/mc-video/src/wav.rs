//! WAV files: 16-bit sound as it is, which every sound and video editor reads.

use std::fs::File;
use std::io::{self, BufWriter, Seek, SeekFrom, Write};
use std::path::Path;

/// Bytes before the first sample.
const HEADER: usize = 44;

/// A WAV file that is being written.
#[derive(Debug)]
pub struct WavWriter {
    file: BufWriter<File>,
    /// Bytes of sound written so far.
    length: u64,
}

impl WavWriter {
    /// Begin the file at `path`, over whatever is there.
    ///
    /// # Errors
    /// File system errors.
    pub fn create(path: &Path, sample_rate: u32, channels: u16) -> io::Result<WavWriter> {
        let mut file = BufWriter::with_capacity(1 << 16, File::create(path)?);
        let frame = channels * 2;
        let mut header = Vec::with_capacity(HEADER);
        // The two lengths are known at the end.
        header.extend_from_slice(b"RIFF\0\0\0\0WAVEfmt ");
        header.extend_from_slice(&16_u32.to_le_bytes());
        // Plain samples.
        header.extend_from_slice(&1_u16.to_le_bytes());
        header.extend_from_slice(&channels.to_le_bytes());
        header.extend_from_slice(&sample_rate.to_le_bytes());
        header.extend_from_slice(&(sample_rate * u32::from(frame)).to_le_bytes());
        header.extend_from_slice(&frame.to_le_bytes());
        header.extend_from_slice(&16_u16.to_le_bytes());
        header.extend_from_slice(b"data\0\0\0\0");
        file.write_all(&header)?;
        Ok(WavWriter { file, length: 0 })
    }

    /// The next samples, those of the channels in turns.
    ///
    /// # Errors
    /// File system errors.
    pub fn write(&mut self, samples: impl IntoIterator<Item = i16>) -> io::Result<()> {
        for sample in samples {
            self.file.write_all(&sample.to_le_bytes())?;
            self.length += 2;
        }
        Ok(())
    }

    /// Write how long it became.
    ///
    /// # Errors
    /// File system errors.
    pub fn finish(mut self) -> io::Result<()> {
        // More than 4 GB do not fit into the format's numbers: programs then read to the end.
        let fits = |length: u64| u32::try_from(length).unwrap_or(u32::MAX).to_le_bytes();
        let all = fits(self.length + HEADER as u64 - 8);
        self.file.seek(SeekFrom::Start(4))?;
        self.file.write_all(&all)?;
        self.file.seek(SeekFrom::Start(HEADER as u64 - 4))?;
        self.file.write_all(&fits(self.length))?;
        self.file.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_says_what_is_in_it() {
        let folder = std::env::temp_dir().join(format!("mc-video-wav-{}", std::process::id()));
        std::fs::create_dir_all(&folder).expect("a folder");
        let path = folder.join("sound.wav");
        let mut wav = WavWriter::create(&path, 48_000, 2).expect("a file");
        wav.write([1, -2, 300]).expect("written");
        wav.write([-32768]).expect("written");
        wav.finish().expect("finished");
        let bytes = std::fs::read(&path).expect("the file");
        let mut expected = b"RIFF".to_vec();
        expected.extend_from_slice(&(36 + 8_u32).to_le_bytes());
        expected.extend_from_slice(b"WAVEfmt \x10\0\0\0\x01\0\x02\0");
        expected.extend_from_slice(&48_000_u32.to_le_bytes());
        expected.extend_from_slice(&192_000_u32.to_le_bytes());
        expected.extend_from_slice(b"\x04\0\x10\0data\x08\0\0\0");
        expected.extend_from_slice(&[1, 0, 0xFE, 0xFF, 0x2C, 0x01, 0, 0x80]);
        assert_eq!(bytes, expected);
        let _ = std::fs::remove_dir_all(&folder);
    }
}
