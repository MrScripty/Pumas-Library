//! Audio containers through the host's FFmpeg.
//!
//! FFmpeg is host-owned, as for video (ADR 0010): Pumas finds the `ffmpeg`
//! executable on the `PATH` it passes to the runtimes it launches, never
//! installs it, and reports its absence as the reason a format is refused.
//! Pumas decodes audio files to the PCM primitive before any runtime sees
//! them, so llama.cpp and Torch receive the same samples, and encodes speech
//! results into the container a caller asks for. WAV needs no FFmpeg.
//!
//! Each conversion runs one `ffmpeg` child on pipes: the caller's bytes on
//! stdin, the converted bytes on stdout (bounded), its own error text on
//! stderr (bounded, reported only as a reason). No path or URL from a caller
//! ever reaches the command line; the input is always `pipe:0`. Nor may the
//! input name one: FFmpeg would open what a playlist or manifest points to, so
//! it is told which container it reads, one that holds its own audio, and may
//! use no protocol but the pipe.
use super::audio::{self, Pcm};
use std::ffi::OsStr;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// The decoded audio a request may carry: the 30-second bound at 192 kHz,
/// stereo, 16-bit, plus a WAV header.
pub(super) const MAX_DECODED_BYTES: usize = 30 * 192_000 * 2 * 2 + 4096;
/// The encoded speech the response may carry.
const MAX_ENCODED_BYTES: usize = 32 * 1024 * 1024;
const MAX_STDERR_BYTES: usize = 4096;
/// Far longer than 30 seconds of audio take.
pub(super) const TIME_LIMIT: Duration = Duration::from_secs(60);

fn at(file: &[u8], offset: usize, magic: &[u8]) -> bool {
    file.get(offset..)
        .is_some_and(|rest| rest.starts_with(magic))
}

/// The audio formats [`audio_container`] knows.
pub(super) const AUDIO_FORMATS: &str =
    "a WAV, MP3, AAC, AC-3, FLAC, WavPack, Ogg, M4A or MP4, WebM or Matroska, AIFF, AU, CAF, W64, \
     AMR or WMA file";

/// How many empty bytes some programs leave before an MP3's first frame.
const MOST_PADDING: usize = 4096;

/// FFmpeg's name for the container `file` begins as, one that holds its own
/// sound. Of a file with an ID3 tag, `file` must reach past the tag.
fn audio_container(file: &[u8]) -> Option<&'static str> {
    if let Some(length) = tag_length(file) {
        // Padding and damaged tags are common before MP3 only.
        return Some(
            match file.get(length..).filter(|rest| tag_length(rest).is_none()) {
                Some(rest) => match audio_container(rest) {
                    Some(container @ ("aac" | "flac")) => container,
                    _ => "mp3",
                },
                None => "mp3",
            },
        );
    }
    Some(match file {
        _ if at(file, 0, b"RIFF") && at(file, 8, b"WAVE") => "wav",
        _ if at(file, 0, b"RF64") && at(file, 8, b"WAVE") => "wav",
        _ if at(file, 0, b"riff\x2e\x91\xcf\x11\xa5\xd6\x28\xdb") => "w64",
        _ if at(file, 0, b".snd") => "au",
        _ if at(file, 0, b"wvpk") => "wv",
        // The sixth byte begins with the version; above 10 it is E-AC-3.
        [0x0b, 0x77, _, _, _, version, ..] if version >> 3 <= 10 => "ac3",
        [0x0b, 0x77, _, _, _, version, ..] if version >> 3 <= 16 => "eac3",
        _ if at(file, 0, b"fLaC") => "flac",
        _ if at(file, 0, b"OggS") => "ogg",
        // QuickTime files from before `ftyp` begin with another box.
        _ if [&b"ftyp"[..], b"moov", b"mdat", b"wide", b"free", b"skip"]
            .iter()
            .any(|kind| at(file, 4, kind)) =>
        {
            "mov"
        }
        _ if at(file, 0, b"\x1a\x45\xdf\xa3") => "matroska",
        _ if at(file, 0, b"FORM") && (at(file, 8, b"AIFF") || at(file, 8, b"AIFC")) => "aiff",
        _ if at(file, 0, b"caff") => "caf",
        _ if at(file, 0, b"#!AMR") => "amr",
        _ if at(file, 0, b"\x30\x26\xb2\x75\x8e\x66\xcf\x11") => "asf",
        // An MPEG audio frame: layer 0 is AAC in ADTS.
        [0xff, second, ..] if second & 0xf6 == 0xf0 => "aac",
        [0xff, second, ..] if second & 0xe0 == 0xe0 && second & 0x06 != 0 => "mp3",
        [0, ..] => {
            let start = file
                .iter()
                .take(MOST_PADDING + 1)
                .position(|byte| *byte != 0)?;
            return audio_container(&file[start..]).filter(|container| *container == "mp3");
        }
        _ => return None,
    })
}

/// The length of the ID3v2 tag that `file` begins with.
fn tag_length(file: &[u8]) -> Option<usize> {
    let Some([b'I', b'D', b'3', _, _, flags, size @ ..]) = file.get(..10) else {
        return None;
    };
    let size = size
        .iter()
        .fold(0, |size, byte| (size << 7) | usize::from(byte & 0x7f));
    Some(10 + size + if flags & 0x10 == 0 { 0 } else { 10 })
}

/// A container a speech result can be encoded into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::handlers) enum SpeechContainer {
    Mp3,
    /// Opus in Ogg.
    Opus,
    Flac,
    /// AAC in ADTS.
    Aac,
}

impl SpeechContainer {
    pub(in crate::handlers) fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "mp3" => Self::Mp3,
            "opus" => Self::Opus,
            "flac" => Self::Flac,
            "aac" => Self::Aac,
            _ => return None,
        })
    }
    pub(in crate::handlers) fn content_type(self) -> &'static str {
        match self {
            Self::Mp3 => "audio/mpeg",
            Self::Opus => "audio/ogg",
            Self::Flac => "audio/flac",
            Self::Aac => "audio/aac",
        }
    }
    fn arguments(self) -> &'static [&'static str] {
        match self {
            Self::Mp3 => &["-c:a", "libmp3lame", "-f", "mp3"],
            Self::Opus => &["-c:a", "libopus", "-f", "ogg"],
            Self::Flac => &["-c:a", "flac", "-f", "flac"],
            Self::Aac => &["-c:a", "aac", "-f", "adts"],
        }
    }
}

/// The host tool's executable on `path`.
fn locate(path: Option<&OsStr>, tool: &str) -> Option<PathBuf> {
    pumas_library::platform::host_program::locate_on_path(path, tool)
}

/// The one reason every FFmpeg-backed feature gives for missing host tools.
fn needs(purpose: &str, tools: &str) -> String {
    format!("{purpose} needs {tools} on the PATH of the runtime; install FFmpeg on this host")
}

/// The host tool's executable on `path`, or the reason `purpose` cannot run.
fn find_tool(path: Option<&OsStr>, tool: &str, purpose: &str) -> Result<PathBuf, String> {
    locate(path, tool).ok_or_else(|| needs(purpose, tool))
}

/// The reason `purpose` cannot run when any of `tools` is missing from
/// `path`, naming every missing one; `None` when all are present. Runtimes
/// that run FFmpeg themselves (llama.cpp video) are checked with this too.
pub(super) fn missing_tools(path: Option<&OsStr>, tools: &[&str], purpose: &str) -> Option<String> {
    let missing: Vec<&str> = tools
        .iter()
        .copied()
        .filter(|tool| locate(path, tool).is_none())
        .collect();
    (!missing.is_empty()).then(|| needs(purpose, &missing.join(" and ")))
}

fn ffmpeg(purpose: &str) -> Result<PathBuf, String> {
    find_tool(std::env::var_os("PATH").as_deref(), "ffmpeg", purpose)
}

/// Whether the host has FFmpeg; tests that need it skip without it.
#[cfg(test)]
pub(in crate::handlers) fn available() -> bool {
    ffmpeg("audio conversion").is_ok()
}

/// A second of sound as FFmpeg writes it to a file of that name, with its
/// index at the end where the format has one; none without FFmpeg.
#[cfg(test)]
pub(super) async fn recorded(name: &str, codec: &str) -> Option<Vec<u8>> {
    let program = ffmpeg("a test").ok()?;
    let directory = tempfile::TempDir::new().unwrap();
    let path = directory.path().join(name);
    let made = tokio::process::Command::new(program)
        .args(["-v", "error", "-nostdin", "-f", "lavfi", "-i"])
        .args(["sine=duration=1", "-c:a", codec])
        .arg(&path)
        .status()
        .await
        .unwrap();
    assert!(made.success(), "{name}");
    Some(std::fs::read(path).unwrap())
}

/// What went wrong converting audio. `Unavailable` is a missing host tool;
/// `Invalid` is input or output FFmpeg could not convert, with its reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::handlers) enum ConversionError {
    Unavailable(String),
    Invalid(String),
}

/// Run `ffmpeg` with `arguments` between `pipe:0`, which holds the `container`,
/// and `pipe:1`.
async fn run(
    program: &Path,
    container: &str,
    arguments: &[&str],
    input: &[u8],
    max_output: usize,
) -> Result<Vec<u8>, ConversionError> {
    let running = convert(program, container, arguments, input, max_output);
    within(TIME_LIMIT, running).await
}

/// End a conversion, and FFmpeg with it, that takes longer than `limit`.
async fn within(
    limit: Duration,
    running: impl Future<Output = Result<Vec<u8>, ConversionError>>,
) -> Result<Vec<u8>, ConversionError> {
    tokio::time::timeout(limit, running)
        .await
        .unwrap_or_else(|_| {
            Err(ConversionError::Invalid(format!(
                "FFmpeg did not convert the audio within {} seconds",
                limit.as_secs()
            )))
        })
}

async fn convert(
    program: &Path,
    container: &str,
    arguments: &[&str],
    input: &[u8],
    max_output: usize,
) -> Result<Vec<u8>, ConversionError> {
    let mut child = tokio::process::Command::new(program)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-nostdin",
            "-protocol_whitelist",
            "pipe",
            "-f",
            container,
        ])
        // A QuickTime file can keep its sound in another file.
        .args(if container == "mov" {
            &["-enable_drefs", "0", "-use_absolute_path", "0"][..]
        } else {
            &[]
        })
        .args(["-i", "pipe:0"])
        .args(arguments)
        .arg("pipe:1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // A dropped request (disconnect, shutdown) ends the conversion.
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| {
            ConversionError::Unavailable(format!("FFmpeg could not be started: {}", error.kind()))
        })?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    let write = async move {
        // FFmpeg may stop reading early (a broken pipe) on input it rejects;
        // its own error text says why.
        let _ = stdin.write_all(input).await;
        drop(stdin);
    };
    // Output past the bound kills FFmpeg at once: it may be blocked writing
    // into the pipe, and waiting for it would never end.
    let read = async {
        let mut output = Vec::new();
        let mut chunk = vec![0_u8; 64 * 1024];
        loop {
            let read = stdout
                .read(&mut chunk)
                .await
                .map_err(|_| ConversionError::Invalid("FFmpeg output could not be read".into()))?;
            if read == 0 {
                return Ok(output);
            }
            if output.len() + read > max_output {
                let _ = child.start_kill();
                return Err(ConversionError::Invalid(format!(
                    "the converted audio is larger than {max_output} bytes"
                )));
            }
            output.extend_from_slice(&chunk[..read]);
        }
    };
    // Error text is drained to the end so FFmpeg never blocks on it; only
    // its beginning is kept.
    let errors = async {
        let mut kept = Vec::new();
        let mut chunk = [0_u8; 4096];
        while let Ok(read) = stderr.read(&mut chunk).await {
            if read == 0 {
                break;
            }
            let room = MAX_STDERR_BYTES.saturating_sub(kept.len());
            kept.extend_from_slice(&chunk[..read.min(room)]);
        }
        kept
    };
    let ((), output, errors) = tokio::join!(write, read, errors);
    let status = child
        .wait()
        .await
        .map_err(|_| ConversionError::Invalid("FFmpeg did not finish".into()))?;
    let output = output?;
    if !status.success() {
        let reason = String::from_utf8_lossy(&errors)
            .lines()
            .map(str::trim)
            .rfind(|line| !line.is_empty())
            .unwrap_or("no reason given")
            .chars()
            .take(300)
            .collect::<String>();
        return Err(ConversionError::Invalid(format!(
            "FFmpeg could not convert the audio: {reason}"
        )));
    }
    Ok(output)
}

/// Decode an audio file into PCM with the host's FFmpeg.
/// WAV of 16-bit or float PCM is read without FFmpeg. More than two channels
/// are averaged to one.
pub(in crate::handlers) async fn decode(file: &[u8]) -> Result<Pcm, ConversionError> {
    if let Ok(pcm) = audio::read_wav(file) {
        return Ok(pcm);
    }
    let container = audio_container(file)
        .ok_or_else(|| ConversionError::Invalid(format!("the audio must be {AUDIO_FORMATS}")))?;
    let program = ffmpeg("audio in a format other than 16-bit or float WAV")
        .map_err(ConversionError::Unavailable)?;
    let wav = run(
        &program,
        container,
        &[
            "-map",
            "0:a:0",
            "-vn",
            "-sn",
            "-dn",
            "-map_metadata",
            "-1",
            "-acodec",
            "pcm_s16le",
            "-f",
            "wav",
        ],
        file,
        MAX_DECODED_BYTES,
    )
    .await?;
    let pcm = audio::read_streamed_wav(&wav).map_err(ConversionError::Invalid)?;
    Ok(if pcm.channels > 2 {
        audio::downmix(pcm)
    } else {
        pcm
    })
}

/// Encode PCM into `container` with the host's FFmpeg.
pub(in crate::handlers) async fn encode(
    pcm: &Pcm,
    container: SpeechContainer,
) -> Result<Vec<u8>, ConversionError> {
    let program = ffmpeg(&format!(
        "speech in {} format",
        format!("{container:?}").to_lowercase()
    ))
    .map_err(ConversionError::Unavailable)?;
    let wav = audio::write_wav(pcm);
    run(
        &program,
        "wav",
        container.arguments(),
        &wav,
        MAX_ENCODED_BYTES,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::super::audio::SampleFormat;
    use super::*;

    /// The PCM encoding a decoded file arrives in.
    const DECODED_ENCODING: SampleFormat = SampleFormat::S16le;

    #[test]
    fn a_missing_tool_names_itself_and_ffmpeg() {
        let directory = tempfile::TempDir::new().unwrap();
        let path = std::env::join_paths([directory.path()]).unwrap();
        let reason = find_tool(Some(&path), "ffmpeg", "audio in MP3").unwrap_err();
        assert_eq!(
            reason,
            "audio in MP3 needs ffmpeg on the PATH of the runtime; install FFmpeg on this host"
        );
        assert!(find_tool(None, "ffmpeg", "x").is_err());
        let tool = directory
            .path()
            .join(format!("ffmpeg{}", std::env::consts::EXE_SUFFIX));
        std::fs::write(&tool, b"").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // Not executable yet.
            assert!(find_tool(Some(&path), "ffmpeg", "x").is_err());
            std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert_eq!(find_tool(Some(&path), "ffmpeg", "x").unwrap(), tool);
    }

    #[test]
    fn speech_containers_name_their_formats() {
        for (name, container, content_type) in [
            ("mp3", SpeechContainer::Mp3, "audio/mpeg"),
            ("opus", SpeechContainer::Opus, "audio/ogg"),
            ("flac", SpeechContainer::Flac, "audio/flac"),
            ("aac", SpeechContainer::Aac, "audio/aac"),
        ] {
            assert_eq!(SpeechContainer::parse(name), Some(container));
            assert_eq!(container.content_type(), content_type);
        }
        assert_eq!(SpeechContainer::parse("wav"), None);
    }

    #[tokio::test]
    async fn wav_decodes_without_ffmpeg() {
        let pcm = Pcm {
            encoding: SampleFormat::S16le,
            sample_rate_hz: 16_000,
            channels: 1,
            data: vec![1, 0, 2, 0],
        };
        assert_eq!(decode(&audio::write_wav(&pcm)).await.unwrap(), pcm);
    }

    /// A file that points to others is not read, whatever comes before the
    /// pointer, and nothing it names is opened.
    #[tokio::test]
    async fn a_file_that_names_another_opens_nothing() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/a.m4a", listener.local_addr().unwrap());
        let dash = format!(
            r#"<?xml version="1.0"?><MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static" mediaPresentationDuration="PT1S" profiles="urn:mpeg:dash:profile:isoff-on-demand:2011"><Period><AdaptationSet mimeType="audio/mp4"><Representation id="a" bandwidth="1"><BaseURL>{url}</BaseURL></Representation></AdaptationSet></Period></MPD>"#
        );
        let hls = format!("#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXTINF:1,\n{url}\n#EXT-X-ENDLIST\n");
        let concat = format!("ffconcat version 1.0\nfile {url}\n");
        let opened = async {
            listener.accept().await.unwrap();
        };
        let tried = async {
            for text in [dash, hls, concat] {
                assert!(audio_container(text.as_bytes()).is_none());
                assert!(decode(text.as_bytes()).await.is_err());
                for magic in [
                    &b"ID3\x04\0\0\0\0\0\0"[..],
                    b"\xff\xfb",
                    b"OggS",
                    b"RIFF\0\0\0\0WAVE",
                ] {
                    let file = [magic, text.as_bytes()].concat();
                    assert!(audio_container(&file).is_some());
                    if available() {
                        assert!(decode(&file).await.is_err());
                    }
                }
            }
        };
        tokio::select! {
            () = opened => panic!("FFmpeg opened the address"),
            () = tried => {}
        }
    }

    /// MP3 and Ogg round trips through the host's FFmpeg, when it has one.
    #[tokio::test]
    async fn containers_round_trip_through_host_ffmpeg() {
        if !available() {
            eprintln!("skipping: no ffmpeg on PATH");
            return;
        }
        // One second of a 440 Hz tone at 16 kHz.
        let samples: Vec<u8> = (0..16_000)
            .flat_map(|n| {
                let value =
                    (f32::sin(n as f32 * 440.0 * std::f32::consts::TAU / 16_000.0) * 8000.0) as i16;
                value.to_le_bytes()
            })
            .collect();
        let pcm = Pcm {
            encoding: SampleFormat::S16le,
            sample_rate_hz: 16_000,
            channels: 1,
            data: samples,
        };
        for container in [
            SpeechContainer::Mp3,
            SpeechContainer::Opus,
            SpeechContainer::Flac,
            SpeechContainer::Aac,
        ] {
            let file = encode(&pcm, container).await.unwrap();
            let decoded = decode(&file).await.unwrap();
            assert_eq!(decoded.encoding, DECODED_ENCODING, "{container:?}");
            // Lossy codecs pad and resample; the length stays near one second.
            let seconds = decoded.frames() as f64 / f64::from(decoded.sample_rate_hz);
            assert!((0.9..1.2).contains(&seconds), "{container:?}: {seconds}");
        }
        // Output past the bound ends FFmpeg instead of waiting on a full pipe.
        let program = ffmpeg("test").unwrap();
        let file = encode(&pcm, SpeechContainer::Flac).await.unwrap();
        let bounded = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            run(&program, "flac", &["-f", "wav"], &file, 1024),
        )
        .await
        .expect("an oversized conversion must end");
        assert!(matches!(
            bounded,
            Err(ConversionError::Invalid(reason)) if reason.contains("larger than 1024 bytes")
        ));
        // So does one that never ends: silence is added to the sound for ever.
        let endless = convert(
            &program,
            "flac",
            &["-af", "apad", "-f", "null"],
            &file,
            1024,
        );
        let ended = tokio::time::timeout(
            Duration::from_secs(30),
            within(Duration::from_secs(1), endless),
        )
        .await
        .expect("a conversion must end at its limit");
        assert!(matches!(
            ended,
            Err(ConversionError::Invalid(reason)) if reason.contains("within 1 seconds")
        ));
        assert!(matches!(
            decode(b"fLaC but not audio at all").await,
            Err(ConversionError::Invalid(reason)) if reason.starts_with("FFmpeg could not convert")
        ));
    }

    #[tokio::test]
    async fn files_of_every_kind_are_read() {
        for (name, codec) in [
            ("a.m4a", "aac"),
            ("a.mp4", "aac"),
            ("a.webm", "libopus"),
            ("a.mka", "flac"),
            ("a.ogg", "libopus"),
            ("a.mp3", "libmp3lame"),
            ("a.flac", "flac"),
            ("a.aac", "aac"),
            ("a.aiff", "pcm_s16be"),
            ("a.caf", "pcm_s16le"),
            ("a.wma", "wmav2"),
            ("a.wav", "pcm_s24le"),
            ("a.w64", "pcm_s16le"),
            ("a.au", "pcm_s16be"),
            ("a.wv", "wavpack"),
            ("a.ac3", "ac3"),
            ("a.eac3", "eac3"),
            ("padded.mp3", "libmp3lame"),
        ] {
            let Some(mut file) = recorded(name, codec).await else {
                eprintln!("skipping: no ffmpeg on PATH");
                return;
            };
            if name == "padded.mp3" {
                // Without the tag that FFmpeg writes first.
                let tag = tag_length(&file).unwrap_or_default();
                file.splice(..tag, [0; 600]);
            }
            let decoded = decode(&file).await.unwrap();
            assert_eq!(decoded.encoding, DECODED_ENCODING, "{name}");
            let seconds = decoded.frames() as f64 / f64::from(decoded.sample_rate_hz);
            assert!((0.9..1.2).contains(&seconds), "{name}: {seconds}");
        }
    }
}
