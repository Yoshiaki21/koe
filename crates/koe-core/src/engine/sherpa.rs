//! sherpa-onnx の OfflineRecognizer（transducer）を使うエンジン。

use std::path::Path;
use std::time::Instant;

use sherpa_onnx::{OfflineRecognizer, OfflineRecognizerConfig, OfflineTransducerModelConfig};

use super::{AsrEngine, EngineError, Transcript};
use crate::audio::SAMPLE_RATE;
use crate::models::ModelPreset;
use crate::paths::Home;

pub struct SherpaTransducerEngine {
    id: String,
    recognizer: OfflineRecognizer,
}

impl SherpaTransducerEngine {
    pub fn new(home: &Home, preset: &ModelPreset, num_threads: i32) -> Result<Self, EngineError> {
        let encoder = preset.file_path(home, &preset.encoder);
        let decoder = preset.sibling(home, "decoder.onnx");
        let joiner = preset.sibling(home, "joiner.onnx");
        let tokens = preset.sibling(home, "tokens.txt");
        for p in [&encoder, &decoder, &joiner, &tokens] {
            if !p.is_file() {
                return Err(EngineError::MissingFile(p.display().to_string()));
            }
        }

        let mut config = OfflineRecognizerConfig::default();
        config.model_config.transducer = OfflineTransducerModelConfig {
            encoder: Some(path_str(&encoder)),
            decoder: Some(path_str(&decoder)),
            joiner: Some(path_str(&joiner)),
        };
        config.model_config.tokens = Some(path_str(&tokens));
        // icefall 形式の stateless transducer として扱う
        config.model_config.model_type = Some("transducer".into());
        config.model_config.num_threads = num_threads;
        config.model_config.provider = Some("cpu".into());
        config.decoding_method = Some("greedy_search".into());

        let recognizer = OfflineRecognizer::create(&config).ok_or_else(|| {
            EngineError::Load("sherpa-onnx が OfflineRecognizer を作成できませんでした".into())
        })?;
        Ok(Self {
            id: preset.id.clone(),
            recognizer,
        })
    }
}

impl AsrEngine for SherpaTransducerEngine {
    fn id(&self) -> &str {
        &self.id
    }

    fn sample_rate(&self) -> u32 {
        SAMPLE_RATE
    }

    fn transcribe(&self, samples: &[f32]) -> Result<Transcript, EngineError> {
        let start = Instant::now();
        let stream = self.recognizer.create_stream();
        stream.accept_waveform(SAMPLE_RATE as i32, samples);
        self.recognizer.decode(&stream);
        let result = stream
            .get_result()
            .ok_or_else(|| EngineError::Decode("結果を取得できませんでした".into()))?;
        Ok(Transcript {
            // Kanaria の語彙は "▁" を空白として使う（公式 recognize.py と同じ扱い）
            text: result.text.replace('▁', " ").trim().to_string(),
            decode_ms: start.elapsed().as_millis() as u64,
        })
    }
}

fn path_str(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}
