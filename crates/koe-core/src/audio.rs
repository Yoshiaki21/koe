//! 音声の入力元の抽象化と、共通の音声処理（音声ファイルの読み込み、リサンプリング）。
//!
//! - wav は hound で読む（フェーズ0で公式の recognize.py と一致を確認した経路を変えないため）。
//! - それ以外（mp3、flac、ogg/Vorbis、m4a/AAC・ALAC、aiff、mkv）は symphonia で読む。Opus は非対応。

use std::path::Path;

use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, TrackType};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;

/// サーバ内部の音声のサンプリングレート
pub const SAMPLE_RATE: u32 = 16000;

#[derive(Debug, thiserror::Error)]
pub enum AudioError {
    #[error("wav ファイルを読めません: {0}")]
    Wav(#[from] hound::Error),
    #[error("対応していない wav の形式です: {0}")]
    Unsupported(String),
    #[error("リサンプラーを作成できません")]
    Resampler,
    #[error("音声の入力元のエラー: {0}")]
    Source(String),
    #[error("音声ファイルを読めません: {0}（対応形式：wav、mp3、flac、ogg、m4a、aiff、mkv）")]
    Decode(String),
    #[error("ファイルを開けません: {0}")]
    Io(#[from] std::io::Error),
}

/// 音声ファイル（wav 以外も）を読み、16kHz モノラル f32 に変換する。長いファイルは [`decode_stream_16k`] を使う
pub fn read_audio_16k_mono(path: &Path) -> Result<Vec<f32>, AudioError> {
    if is_wav_file(path) {
        return read_wav_16k_mono(path);
    }
    let file = std::fs::File::open(path)?;
    collect(Box::new(file), ext_of(path).as_deref())
}

/// 音声のバイト列（リクエストの本文など）を 16kHz モノラル f32 に変換する。`ext` は形式の手がかり（省略可）
pub fn decode_bytes_16k_mono(bytes: Vec<u8>, ext: Option<&str>) -> Result<Vec<f32>, AudioError> {
    if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WAVE") {
        return decode_wav_16k_mono(std::io::Cursor::new(bytes));
    }
    collect(Box::new(std::io::Cursor::new(bytes)), ext)
}

fn collect(src: Box<dyn MediaSource>, ext: Option<&str>) -> Result<Vec<f32>, AudioError> {
    let mut stream = AudioStream::open(src, ext)?;
    let mut out = Vec::new();
    while let Some(c) = stream.next_chunk()? {
        out.extend_from_slice(&c);
    }
    Ok(out)
}

fn ext_of(path: &Path) -> Option<String> {
    path.extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
}

fn is_wav_file(path: &Path) -> bool {
    use std::io::Read;
    let mut head = [0u8; 12];
    std::fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut head))
        .is_ok()
        && &head[..4] == b"RIFF"
        && &head[8..12] == b"WAVE"
}

/// 音声ファイルの情報（分かる範囲で）
#[derive(Debug, Clone, Default)]
pub struct AudioInfo {
    /// 長さ（ms）。コンテナに書かれていなければ None
    pub duration_ms: Option<u64>,
}

/// 音声ファイルを少しずつ読み、16kHz モノラル f32 の塊を返す（長いファイルでも全体をメモリに載せない）
pub struct AudioStream {
    pub info: AudioInfo,
    format: Box<dyn symphonia::core::formats::FormatReader>,
    decoder: Box<dyn symphonia::core::codecs::audio::AudioDecoder>,
    track_id: u32,
    resampler: Option<(u32, StreamResampler)>,
    interleaved: Vec<f32>,
    done: bool,
}

fn dec_err(e: SymError) -> AudioError {
    match e {
        SymError::Unsupported(_) => AudioError::Decode(
            "この形式（またはコーデック）には対応していません。Opus などは wav や mp3 に変換してください".into(),
        ),
        e => AudioError::Decode(e.to_string()),
    }
}

impl AudioStream {
    /// `ext` は形式の手がかり（拡張子。省略可）
    pub fn open(src: Box<dyn MediaSource>, ext: Option<&str>) -> Result<Self, AudioError> {
        let mss = MediaSourceStream::new(src, Default::default());
        let mut hint = Hint::new();
        if let Some(e) = ext {
            hint.with_extension(e);
        }
        let format = symphonia::default::get_probe()
            .probe(
                &hint,
                mss,
                FormatOptions::default(),
                MetadataOptions::default(),
            )
            .map_err(dec_err)?;
        let track = format
            .default_track(TrackType::Audio)
            .ok_or_else(|| AudioError::Decode("音声のトラックがありません".into()))?;
        let params = track
            .codec_params
            .as_ref()
            .and_then(|p| p.audio())
            .ok_or_else(|| AudioError::Decode("音声の形式が分かりません".into()))?
            .clone();
        let decoder = symphonia::default::get_codecs()
            .make_audio_decoder(&params, &AudioDecoderOptions::default())
            .map_err(dec_err)?;
        let duration_ms = match (track.num_frames, params.sample_rate) {
            (Some(n), Some(rate)) if rate > 0 => Some(n * 1000 / rate as u64),
            _ => None,
        };
        let track_id = track.id;
        Ok(Self {
            info: AudioInfo { duration_ms },
            format,
            decoder,
            track_id,
            resampler: None,
            interleaved: Vec::new(),
            done: false,
        })
    }

    /// 次の塊（16kHz モノラル f32）。終わりなら None。空の塊は返さない
    pub fn next_chunk(&mut self) -> Result<Option<Vec<f32>>, AudioError> {
        while !self.done {
            let packet = match self.format.next_packet() {
                Ok(Some(p)) => p,
                Ok(None) => {
                    self.done = true;
                    break;
                }
                // 末尾が欠けたファイルは、読めたところまでとする
                Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                    self.done = true;
                    break;
                }
                Err(e) => return Err(dec_err(e)),
            };
            if packet.track_id != self.track_id {
                continue;
            }
            let buf = match self.decoder.decode(&packet) {
                Ok(b) => b,
                // 壊れたパケットは飛ばす
                Err(SymError::DecodeError(_)) => continue,
                Err(e) => return Err(dec_err(e)),
            };
            let rate = buf.spec().rate();
            let channels = buf.spec().channels().count().max(1);
            self.interleaved.resize(buf.samples_interleaved(), 0.0);
            buf.copy_to_slice_interleaved(&mut self.interleaved);
            let mono: Vec<f32> = if channels == 1 {
                self.interleaved.clone()
            } else {
                self.interleaved
                    .chunks_exact(channels)
                    .map(|c| c.iter().sum::<f32>() / channels as f32)
                    .collect()
            };
            let mut out = Vec::new();
            if mono.is_empty() {
                continue;
            }
            if self.resampler.as_ref().map(|(r, _)| *r) != Some(rate) {
                // 途中でレートが変わったら（まれ）、それまでの分を出し切ってから作り直す
                if let Some((_, old)) = self.resampler.take() {
                    out = old.process(&[], true);
                }
                self.resampler = Some((rate, StreamResampler::new(rate)?));
            }
            if let Some((_, r)) = &self.resampler {
                out.extend(r.process(&mono, false));
            }
            if !out.is_empty() {
                return Ok(Some(out));
            }
        }
        // 終わり：リサンプラーに残っている分
        if let Some((_, r)) = self.resampler.take() {
            let tail = r.process(&[], true);
            if !tail.is_empty() {
                return Ok(Some(tail));
            }
        }
        Ok(None)
    }
}

/// wav ファイルを読み、16kHz モノラル f32（-1.0〜1.0）に変換する
pub fn read_wav_16k_mono(path: &Path) -> Result<Vec<f32>, AudioError> {
    let file = std::io::BufReader::new(std::fs::File::open(path).map_err(hound::Error::from)?);
    decode_wav_16k_mono(file)
}

/// wav のバイト列（ファイルやリクエストの本文）を 16kHz モノラル f32 に変換する
pub fn decode_wav_16k_mono<R: std::io::Read>(input: R) -> Result<Vec<f32>, AudioError> {
    let mut reader = hound::WavReader::new(input)?;
    let spec = reader.spec();
    let channels = spec.channels as usize;
    if channels == 0 {
        return Err(AudioError::Unsupported("チャンネル数が0です".into()));
    }
    let interleaved: Vec<f32> = match (spec.sample_format, spec.bits_per_sample) {
        (hound::SampleFormat::Float, 32) => reader.samples::<f32>().collect::<Result<_, _>>()?,
        (hound::SampleFormat::Int, bits @ (8 | 16 | 24 | 32)) => {
            let scale = 1.0 / (1u64 << (bits - 1)) as f32;
            reader
                .samples::<i32>()
                .map(|s| s.map(|v| v as f32 * scale))
                .collect::<Result<_, _>>()?
        }
        (fmt, bits) => {
            return Err(AudioError::Unsupported(format!("{fmt:?} {bits}bit")));
        }
    };
    // チャンネルの平均でモノラルにする
    let mono: Vec<f32> = if channels == 1 {
        interleaved
    } else {
        interleaved
            .chunks_exact(channels)
            .map(|c| c.iter().sum::<f32>() / channels as f32)
            .collect()
    };
    resample_to_16k(&mono, spec.sample_rate)
}

/// 任意のサンプリングレートから 16kHz へ変換する（入力元が何であってもここを通す）
pub fn resample_to_16k(samples: &[f32], rate: u32) -> Result<Vec<f32>, AudioError> {
    // 空の入力は LinearResampler に渡さない（StreamResampler::process と同じ理由）
    if rate == SAMPLE_RATE || samples.is_empty() {
        return Ok(samples.to_vec());
    }
    let r = sherpa_onnx::LinearResampler::create(rate as i32, SAMPLE_RATE as i32)
        .ok_or(AudioError::Resampler)?;
    Ok(r.resample(samples, true))
}

/// 少しずつ届く音声を 16kHz に変換する（WebSocket で受け取る音声用）
pub struct StreamResampler {
    inner: Option<sherpa_onnx::LinearResampler>,
}

impl StreamResampler {
    pub fn new(rate: u32) -> Result<Self, AudioError> {
        let inner = if rate == SAMPLE_RATE {
            None
        } else {
            Some(
                sherpa_onnx::LinearResampler::create(rate as i32, SAMPLE_RATE as i32)
                    .ok_or(AudioError::Resampler)?,
            )
        };
        Ok(Self { inner })
    }

    pub fn process(&self, samples: &[f32], flush: bool) -> Vec<f32> {
        // 音声ファイル対応で修正：sherpa-onnx の LinearResampler は空の入力を渡すと、
        // ときどき初期化されていない値（1e24 など）を返す（Vorbis の最初のパケットが 0 サンプルで発覚）。
        // 空の入力は渡さない（flush の場合も、残りは数サンプルなので捨てる）
        if samples.is_empty() {
            return Vec::new();
        }
        match &self.inner {
            None => samples.to_vec(),
            Some(r) => r.resample(samples, flush),
        }
    }
}

/// 16kHz モノラル f32 を 16bit の wav ファイルに書く（デバッグ用の録音）
pub fn write_wav_16k(path: &Path, samples: &[f32]) -> Result<(), AudioError> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: SAMPLE_RATE,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut w = hound::WavWriter::create(path, spec)?;
    for &x in samples {
        w.write_sample((x.clamp(-1.0, 1.0) * 32767.0) as i16)?;
    }
    w.finalize()?;
    Ok(())
}
