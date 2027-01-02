//! The audio primitive at the edges where audio arrives in a container:
//! WAV files a runtime returns (llama.cpp `/tts`) or a caller uploads (the
//! OpenAI-compatible `/v1/audio/transcriptions` route), and conversion
//! between the primitive's two sample encodings.
//!
//! Only uncompressed little-endian PCM in RIFF/WAVE is read: 16-bit integer
//! or 32-bit float samples, one or two channels, as plain `fmt ` chunks or
//! `WAVE_FORMAT_EXTENSIBLE` with a PCM or float subformat. Every length is
//! checked before it is used; anything else is refused with its reason.
use super::types::{AudioEncoding, OperationResult};
use base64::{engine::general_purpose::STANDARD, Engine};

const FORMAT_PCM: u16 = 1;
const FORMAT_FLOAT: u16 = 3;
const FORMAT_EXTENSIBLE: u16 = 0xFFFE;

/// The sample format of decoded PCM: the audio primitive's two encodings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::handlers) enum SampleFormat {
    S16le,
    F32le,
}

impl SampleFormat {
    /// The primitive's name for this format.
    pub(in crate::handlers) fn encoding(self) -> AudioEncoding {
        match self {
            Self::S16le => AudioEncoding::PcmS16le,
            Self::F32le => AudioEncoding::PcmF32le,
        }
    }
    /// The format a PCM encoding names; `None` for an audio file.
    pub(in crate::handlers) fn of(encoding: AudioEncoding) -> Option<Self> {
        match encoding {
            AudioEncoding::PcmS16le => Some(Self::S16le),
            AudioEncoding::PcmF32le => Some(Self::F32le),
            AudioEncoding::File => None,
        }
    }
}

/// Decoded PCM in one of the primitive's encodings.
#[derive(Debug, Clone, PartialEq)]
pub(in crate::handlers) struct Pcm {
    pub encoding: SampleFormat,
    pub sample_rate_hz: u32,
    pub channels: u16,
    /// Interleaved little-endian samples.
    pub data: Vec<u8>,
}

impl Pcm {
    fn sample_bytes(&self) -> usize {
        match self.encoding {
            SampleFormat::S16le => 2,
            SampleFormat::F32le => 4,
        }
    }
    /// Frames per channel.
    pub(in crate::handlers) fn frames(&self) -> u64 {
        (self.data.len() / (self.sample_bytes() * usize::from(self.channels))) as u64
    }
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}
fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

/// Read a RIFF/WAVE file holding 16-bit or float PCM.
pub(in crate::handlers) fn read_wav(bytes: &[u8]) -> Result<Pcm, String> {
    read(bytes, false)
}

/// Read WAV written to a pipe by FFmpeg, which cannot seek back to record
/// the data chunk's length: its data runs to the end of the output.
pub(in crate::handlers) fn read_streamed_wav(bytes: &[u8]) -> Result<Pcm, String> {
    read(bytes, true)
}

fn read(bytes: &[u8], streamed: bool) -> Result<Pcm, String> {
    if bytes.len() < 12 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("the file is not a RIFF/WAVE file".into());
    }
    let mut format = None;
    let mut at = 12usize;
    while at + 8 <= bytes.len() {
        let id = &bytes[at..at + 4];
        let size = u32_at(bytes, at + 4).ok_or("a WAV chunk header is truncated")? as usize;
        let start = at + 8;
        let declared = start
            .checked_add(size)
            .filter(|end| *end <= bytes.len() && !(streamed && id == b"data" && size == 0));
        let end = match declared {
            Some(end) => end,
            // A streamed data chunk declares an unknown length (all ones or 0).
            None if streamed && id == b"data" => {
                let block = format
                    .map(|(format, _, channels): (SampleFormat, u32, u16)| {
                        usize::from(channels) * if format == SampleFormat::S16le { 2 } else { 4 }
                    })
                    .unwrap_or(1);
                start + (bytes.len() - start) / block * block
            }
            None => return Err("a WAV chunk is longer than the file".into()),
        };
        let chunk = &bytes[start..end];
        match id {
            b"fmt " => format = Some(read_format(chunk, streamed)?),
            b"data" => {
                let (encoding, sample_rate_hz, channels) =
                    format.ok_or("the WAV data chunk comes before its fmt chunk")?;
                let block = usize::from(channels)
                    * if encoding == SampleFormat::S16le {
                        2
                    } else {
                        4
                    };
                if chunk.is_empty() || !chunk.len().is_multiple_of(block) {
                    return Err("the WAV data is empty or not a whole number of frames".into());
                }
                return Ok(Pcm {
                    encoding,
                    sample_rate_hz,
                    channels,
                    data: chunk.to_vec(),
                });
            }
            _ => {}
        }
        // Chunks are padded to an even length.
        at = end + (size % 2);
    }
    Err("the WAV file has no data chunk".into())
}

fn read_format(chunk: &[u8], streamed: bool) -> Result<(SampleFormat, u32, u16), String> {
    let truncated = || "the WAV fmt chunk is truncated".to_string();
    let mut tag = u16_at(chunk, 0).ok_or_else(truncated)?;
    let channels = u16_at(chunk, 2).ok_or_else(truncated)?;
    let sample_rate = u32_at(chunk, 4).ok_or_else(truncated)?;
    let bits = u16_at(chunk, 14).ok_or_else(truncated)?;
    if tag == FORMAT_EXTENSIBLE {
        // The subformat GUID's first two bytes are the format tag.
        tag = u16_at(chunk, 24).ok_or_else(truncated)?;
    }
    let encoding = match (tag, bits) {
        (FORMAT_PCM, 16) => SampleFormat::S16le,
        (FORMAT_FLOAT, 32) => SampleFormat::F32le,
        (FORMAT_PCM | FORMAT_FLOAT, bits) => {
            return Err(format!(
                "the WAV file has {bits}-bit samples; 16-bit integer or 32-bit float PCM is supported"
            ))
        }
        _ => {
            return Err(
                "the WAV file is compressed or not PCM; 16-bit integer or 32-bit float PCM is supported"
                    .into(),
            )
        }
    };
    // FFmpeg's own output keeps every channel; Pumas downmixes it afterwards.
    if channels == 0 || (!streamed && channels > 2) {
        return Err(format!(
            "the WAV file has {channels} channels; 1 or 2 are supported"
        ));
    }
    if sample_rate == 0 {
        return Err("the WAV file declares a sample rate of 0".into());
    }
    Ok((encoding, sample_rate, channels))
}

/// Average every frame's channels into one.
pub(in crate::handlers) fn downmix(pcm: Pcm) -> Pcm {
    let channels = usize::from(pcm.channels);
    let data = match pcm.encoding {
        SampleFormat::S16le => pcm
            .data
            .chunks_exact(2 * channels)
            .flat_map(|frame| {
                let sum: i32 = frame
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|s| i32::from(i16::from_le_bytes(*s)))
                    .sum();
                ((sum / channels as i32) as i16).to_le_bytes()
            })
            .collect(),
        SampleFormat::F32le => pcm
            .data
            .chunks_exact(4 * channels)
            .flat_map(|frame| {
                let sum: f32 = frame
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|s| f32::from_le_bytes(*s))
                    .sum();
                (sum / channels as f32).to_le_bytes()
            })
            .collect(),
    };
    Pcm {
        channels: 1,
        data,
        ..pcm
    }
}

/// Convert PCM to `encoding`. Float samples become 16-bit by scaling and
/// rounding with saturation; 16-bit samples become float exactly.
pub(super) fn convert(pcm: Pcm, encoding: SampleFormat) -> Pcm {
    if pcm.encoding == encoding {
        return pcm;
    }
    let data = match encoding {
        SampleFormat::F32le => pcm
            .data
            .as_chunks::<2>()
            .0
            .iter()
            .flat_map(|sample| {
                let value = f32::from(i16::from_le_bytes(*sample)) / 32768.0;
                value.to_le_bytes()
            })
            .collect(),
        SampleFormat::S16le => pcm
            .data
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|sample| {
                let value = f32::from_le_bytes(*sample);
                let scaled = (value * 32768.0).round().clamp(-32768.0, 32767.0) as i16;
                scaled.to_le_bytes()
            })
            .collect(),
    };
    Pcm {
        encoding,
        data,
        ..pcm
    }
}

/// The typed audio result in the requested encoding. Float samples must be
/// finite and within [-1, 1], as the primitive requires.
pub(super) fn result(pcm: Pcm, encoding: SampleFormat) -> Result<OperationResult, String> {
    if pcm.encoding == SampleFormat::F32le
        && pcm.data.as_chunks::<4>().0.iter().any(|sample| {
            let value = f32::from_le_bytes(*sample);
            !(value.is_finite() && (-1.0..=1.0).contains(&value))
        })
    {
        return Err("float samples must be finite and within [-1, 1]".into());
    }
    let pcm = convert(pcm, encoding);
    Ok(OperationResult::Audio {
        encoding: pcm.encoding.encoding(),
        sample_rate_hz: pcm.sample_rate_hz,
        channels: pcm.channels,
        sample_count: pcm.frames(),
        data_base64: STANDARD.encode(&pcm.data),
    })
}

/// A minimal canonical WAV file for PCM, used to answer the OpenAI-compatible
/// speech route.
pub(in crate::handlers) fn write_wav(pcm: &Pcm) -> Vec<u8> {
    let (tag, bits): (u16, u16) = match pcm.encoding {
        SampleFormat::S16le => (FORMAT_PCM, 16),
        SampleFormat::F32le => (FORMAT_FLOAT, 32),
    };
    let block = pcm.channels * (bits / 8);
    let data_len = u32::try_from(pcm.data.len()).expect("audio is bounded below 4 GiB");
    let mut out = Vec::with_capacity(44 + pcm.data.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16_u32.to_le_bytes());
    out.extend_from_slice(&tag.to_le_bytes());
    out.extend_from_slice(&pcm.channels.to_le_bytes());
    out.extend_from_slice(&pcm.sample_rate_hz.to_le_bytes());
    out.extend_from_slice(&(pcm.sample_rate_hz * u32::from(block)).to_le_bytes());
    out.extend_from_slice(&block.to_le_bytes());
    out.extend_from_slice(&bits.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    out.extend_from_slice(&pcm.data);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pcm16(samples: &[i16], rate: u32, channels: u16) -> Pcm {
        Pcm {
            encoding: SampleFormat::S16le,
            sample_rate_hz: rate,
            channels,
            data: samples.iter().flat_map(|s| s.to_le_bytes()).collect(),
        }
    }

    #[test]
    fn written_wav_reads_back_exactly() {
        for pcm in [
            pcm16(&[0, 1, -1, i16::MAX, i16::MIN, 7], 24_000, 1),
            pcm16(&[0, 1, -1, 2], 48_000, 2),
            convert(pcm16(&[100, -100], 16_000, 1), SampleFormat::F32le),
        ] {
            assert_eq!(read_wav(&write_wav(&pcm)).unwrap(), pcm);
        }
    }

    #[test]
    fn extra_and_odd_chunks_are_skipped_and_extensible_formats_read() {
        let pcm = pcm16(&[5, -5, 9, -9], 22_050, 1);
        let plain = write_wav(&pcm);
        // RIFF header, then a 3-byte LIST chunk padded to 4, then fmt and data.
        let mut file = plain[..12].to_vec();
        file.extend_from_slice(b"LIST\x03\x00\x00\x00abc\x00");
        file.extend_from_slice(&plain[12..]);
        assert_eq!(read_wav(&file).unwrap(), pcm);
        // WAVE_FORMAT_EXTENSIBLE with a PCM subformat.
        let mut extensible = plain[..20].to_vec();
        extensible[16..20].copy_from_slice(&40_u32.to_le_bytes());
        let mut fmt = plain[20..36].to_vec();
        fmt[0..2].copy_from_slice(&FORMAT_EXTENSIBLE.to_le_bytes());
        fmt.extend_from_slice(&22_u16.to_le_bytes());
        fmt.extend_from_slice(&16_u16.to_le_bytes());
        fmt.extend_from_slice(&4_u32.to_le_bytes());
        fmt.extend_from_slice(&FORMAT_PCM.to_le_bytes());
        fmt.extend_from_slice(&[0; 14]);
        extensible.extend_from_slice(&fmt);
        extensible.extend_from_slice(&plain[36..]);
        assert_eq!(read_wav(&extensible).unwrap(), pcm);
    }

    #[test]
    fn streamed_wav_runs_to_the_end_and_many_channels_downmix() {
        let mut file = write_wav(&pcm16(&[1, 2, 3, 4, 5, 6], 8_000, 3));
        // FFmpeg on a pipe writes an unknown length; a stray byte is dropped.
        file[40..44].copy_from_slice(&u32::MAX.to_le_bytes());
        file.push(0);
        assert!(read_wav(&file).is_err());
        let pcm = read_streamed_wav(&file).unwrap();
        assert_eq!(pcm.frames(), 2);
        assert_eq!(downmix(pcm), pcm16(&[2, 5], 8_000, 1));
    }

    #[test]
    fn unsupported_or_malformed_files_say_why() {
        let pcm = pcm16(&[1, 2, 3, 4], 16_000, 1);
        let good = write_wav(&pcm);
        let mut eight_bit = good.clone();
        eight_bit[34..36].copy_from_slice(&8_u16.to_le_bytes());
        let mut compressed = good.clone();
        compressed[20..22].copy_from_slice(&0x55_u16.to_le_bytes());
        let mut surround = good.clone();
        surround[22..24].copy_from_slice(&6_u16.to_le_bytes());
        let mut long_chunk = good.clone();
        long_chunk[40..44].copy_from_slice(&1000_u32.to_le_bytes());
        let mut partial_frame = good.clone();
        partial_frame[40..44].copy_from_slice(&7_u32.to_le_bytes());
        partial_frame.truncate(44 + 7);
        for (file, reason) in [
            (b"ID3not a wav file".to_vec(), "not a RIFF/WAVE"),
            (eight_bit, "8-bit"),
            (compressed, "compressed or not PCM"),
            (surround, "6 channels"),
            (long_chunk, "longer than the file"),
            (partial_frame, "whole number of frames"),
            (good[..36].to_vec(), "no data chunk"),
        ] {
            let error = read_wav(&file).unwrap_err();
            assert!(error.contains(reason), "{error} lacks {reason}");
        }
    }

    #[test]
    fn conversion_scales_rounds_and_saturates() {
        let float = Pcm {
            encoding: SampleFormat::F32le,
            sample_rate_hz: 8_000,
            channels: 1,
            data: [1.0_f32, -1.0, 0.5, 0.0]
                .iter()
                .flat_map(|s| s.to_le_bytes())
                .collect(),
        };
        let int = convert(float.clone(), SampleFormat::S16le);
        let samples: Vec<i16> = int
            .data
            .as_chunks::<2>()
            .0
            .iter()
            .map(|s| i16::from_le_bytes(*s))
            .collect();
        assert_eq!(samples, [32767, -32768, 16384, 0]);
        assert_eq!(int.frames(), 4);
        // 16-bit to float is exact.
        assert_eq!(
            convert(int, SampleFormat::F32le).data,
            [32767.0_f32 / 32768.0, -1.0, 0.5, 0.0]
                .iter()
                .flat_map(|s| s.to_le_bytes())
                .collect::<Vec<_>>()
        );
        // Float output outside [-1, 1] is not a valid primitive.
        let loud = Pcm {
            data: 1.5_f32.to_le_bytes().to_vec(),
            ..float
        };
        assert!(result(loud, SampleFormat::F32le).is_err());
    }
}
