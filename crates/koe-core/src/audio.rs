//! 音声の入力元の抽象化と、共通の音声処理（wav の読み込み、リサンプリング）。

use std::path::Path;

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
}

/// 入力元が音声を流し込む先（16kHz モノラル f32）
pub type AudioSink = Box<dyn FnMut(&[f32]) + Send>;

/// 音声の入力元。OS ごとの差はこの実装の中に閉じ込める
pub trait AudioSource: Send {
    /// 16kHz モノラル f32 を sink へ流す
    fn start(&mut self, sink: AudioSink) -> Result<(), AudioError>;
    fn stop(&mut self) -> Result<(), AudioError>;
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
    if rate == SAMPLE_RATE {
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
