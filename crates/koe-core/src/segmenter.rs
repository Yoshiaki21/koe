//! 発話の区切り。silero VAD（sherpa-onnx）で、音声の流れを発話ごとに切り出す。
//!
//! - vad モード：VAD が区切った発話を返す。発話の始まりの前に pre_roll 分の音声を足す。
//! - ptt モード：flush されるまでの音声を1発話とし、VAD は前後の無音を削るためだけに使う。
//!
//! sherpa-onnx の VAD は区切りの位置しか調整できないので、pre_roll のために
//! 直近の音声を自前のバッファにも保持し、そこから切り出す。

use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sherpa_onnx::{SileroVadModelConfig, VadModelConfig, VoiceActivityDetector};

use crate::audio::SAMPLE_RATE;
use crate::config::VadConfig;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    Vad,
    Ptt,
}

#[derive(Debug)]
pub enum SegEvent {
    /// 発話が始まった
    SpeechStart,
    /// 1発話分の音声（16kHz モノラル f32）。`start` は先頭のサンプルの位置（作成か flush してから数えたサンプル数）
    Utterance { samples: Vec<f32>, start: u64 },
}

#[derive(Debug, thiserror::Error)]
pub enum SegmenterError {
    #[error("VAD のモデルがありません: {0}")]
    MissingModel(String),
    #[error("VAD を作成できませんでした")]
    Create,
}

const WINDOW_SIZE: i32 = 512;
const SR: usize = SAMPLE_RATE as usize;

pub struct Segmenter {
    mode: Mode,
    model: PathBuf,
    params: VadConfig,
    vad: Option<VoiceActivityDetector>,
    /// 直近の音声（vad モードで pre_roll を切り出すため）
    history: VecDeque<f32>,
    /// history の先頭のサンプルが、セッションの最初から数えて何番目か
    history_start: u64,
    in_speech: bool,
    /// ptt モードで溜めている音声
    ptt_buf: Vec<f32>,
    /// ptt モードで受け取ったサンプル数（ptt_buf の位置を求めるため）
    ptt_fed: u64,
}

impl Segmenter {
    pub fn new(vad_model: &Path, params: &VadConfig, mode: Mode) -> Result<Self, SegmenterError> {
        if !vad_model.is_file() {
            return Err(SegmenterError::MissingModel(
                vad_model.display().to_string(),
            ));
        }
        let mut s = Self {
            mode,
            model: vad_model.to_path_buf(),
            params: params.clone(),
            vad: None,
            history: VecDeque::new(),
            history_start: 0,
            in_speech: false,
            ptt_buf: Vec::new(),
            ptt_fed: 0,
        };
        if mode == Mode::Vad {
            s.vad = Some(s.create_vad()?);
        }
        Ok(s)
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    fn create_vad(&self) -> Result<VoiceActivityDetector, SegmenterError> {
        let p = &self.params;
        let config = VadModelConfig {
            silero_vad: SileroVadModelConfig {
                model: Some(self.model.to_string_lossy().into_owned()),
                threshold: p.threshold,
                min_silence_duration: p.min_silence_ms as f32 / 1000.0,
                min_speech_duration: p.min_speech_ms as f32 / 1000.0,
                window_size: WINDOW_SIZE,
                max_speech_duration: p.max_utterance_sec as f32,
            },
            sample_rate: SAMPLE_RATE as i32,
            num_threads: 1,
            provider: Some("cpu".into()),
            ..Default::default()
        };
        VoiceActivityDetector::create(&config, p.max_utterance_sec as f32 + 30.0)
            .ok_or(SegmenterError::Create)
    }

    fn pre_roll(&self) -> usize {
        self.params.pre_roll_ms as usize * SR / 1000
    }

    fn max_samples(&self) -> usize {
        self.params.max_utterance_sec as usize * SR
    }

    /// 16kHz モノラル f32 の音声を受け取り、起きたことを返す
    pub fn accept(&mut self, samples: &[f32]) -> Result<Vec<SegEvent>, SegmenterError> {
        match self.mode {
            Mode::Vad => Ok(self.accept_vad(samples)),
            Mode::Ptt => Ok(self.accept_ptt(samples)),
        }
    }

    fn accept_vad(&mut self, samples: &[f32]) -> Vec<SegEvent> {
        self.history.extend(samples.iter().copied());
        // 最長の発話＋pre_roll＋余裕分だけ残す
        let keep = self.max_samples() + self.pre_roll() + 5 * SR;
        if self.history.len() > keep {
            let drop = self.history.len() - keep;
            self.history.drain(..drop);
            self.history_start += drop as u64;
        }
        if self.vad.is_none() {
            return Vec::new();
        }
        let mut events = Vec::new();
        // sherpa-onnx の VAD は大きな塊を一度に渡すと区切りを誤るので、窓の大きさずつ渡す
        for c in samples.chunks(WINDOW_SIZE as usize) {
            if let Some(vad) = &self.vad {
                vad.accept_waveform(c);
            }
            self.drain_segments(&mut events);
            if !self.in_speech && self.vad.as_ref().is_some_and(|v| v.detected()) {
                self.in_speech = true;
                events.push(SegEvent::SpeechStart);
            }
        }
        events
    }

    fn drain_segments(&mut self, events: &mut Vec<SegEvent>) {
        let Some(vad) = &self.vad else { return };
        let pre = self.pre_roll() as u64;
        while let Some(seg) = vad.front() {
            let start = seg.start().max(0) as u64;
            let end = start + seg.n().max(0) as u64;
            let from = start.saturating_sub(pre).max(self.history_start);
            let hist_end = self.history_start + self.history.len() as u64;
            let (audio, at) = if end <= hist_end && from < end {
                let a = (from - self.history_start) as usize;
                let b = (end - self.history_start) as usize;
                (self.history.range(a..b).copied().collect(), from)
            } else {
                // 自前のバッファから外れた場合は、VAD の切り出しをそのまま使う
                (seg.samples().to_vec(), start)
            };
            vad.pop();
            if !self.in_speech {
                events.push(SegEvent::SpeechStart);
            }
            self.in_speech = false;
            events.push(SegEvent::Utterance {
                samples: audio,
                start: at,
            });
        }
    }

    fn accept_ptt(&mut self, samples: &[f32]) -> Vec<SegEvent> {
        let mut events = Vec::new();
        if samples.is_empty() {
            return events;
        }
        if !self.in_speech {
            self.in_speech = true;
            events.push(SegEvent::SpeechStart);
        }
        self.ptt_buf.extend_from_slice(samples);
        self.ptt_fed += samples.len() as u64;
        // 最長を超えたら、その時点で区切る。続きは次の発話として扱う
        let max = self.max_samples();
        while self.ptt_buf.len() >= max {
            let buf_start = self.ptt_fed - self.ptt_buf.len() as u64;
            let rest = self.ptt_buf.split_off(max);
            let chunk = std::mem::replace(&mut self.ptt_buf, rest);
            if let Some((offset, trimmed)) = self.trim_silence(&chunk) {
                events.push(SegEvent::Utterance {
                    samples: trimmed,
                    start: buf_start + offset as u64,
                });
                if !self.ptt_buf.is_empty() {
                    events.push(SegEvent::SpeechStart);
                }
            }
        }
        events
    }

    /// 区切りを確定させる（ptt モードの flush、セッションの終了時）
    pub fn flush(&mut self) -> Result<Vec<SegEvent>, SegmenterError> {
        let mut events = Vec::new();
        match self.mode {
            Mode::Vad => {
                if let Some(vad) = &self.vad {
                    vad.flush();
                }
                self.drain_segments(&mut events);
                // flush 後も検出を続けられるように作り直す
                self.vad = Some(self.create_vad()?);
                self.history.clear();
                self.history_start = 0;
                self.in_speech = false;
            }
            Mode::Ptt => {
                let buf = std::mem::take(&mut self.ptt_buf);
                let buf_start = self.ptt_fed - buf.len() as u64;
                self.in_speech = false;
                if let Some((offset, trimmed)) = self.trim_silence(&buf) {
                    events.push(SegEvent::Utterance {
                        samples: trimmed,
                        start: buf_start + offset as u64,
                    });
                }
            }
        }
        Ok(events)
    }

    /// 前後の無音を削る。(削った後の先頭の位置, 音声) を返す。音声が見つからなければ None
    fn trim_silence(&self, buf: &[f32]) -> Option<(usize, Vec<f32>)> {
        if buf.is_empty() {
            return None;
        }
        let vad = match self.create_vad() {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("無音の削除に失敗しました（そのまま認識します）: {e}");
                return Some((0, buf.to_vec()));
            }
        };
        let (mut first, mut last) = (usize::MAX, 0usize);
        let mut take = |vad: &VoiceActivityDetector| {
            while let Some(seg) = vad.front() {
                let s = seg.start().max(0) as usize;
                first = first.min(s);
                last = last.max(s + seg.n().max(0) as usize);
                vad.pop();
            }
        };
        // 大きな塊を一度に渡すと区切りを誤るので、窓の大きさずつ渡す
        for c in buf.chunks(WINDOW_SIZE as usize) {
            vad.accept_waveform(c);
            take(&vad);
        }
        vad.flush();
        take(&vad);
        if first == usize::MAX {
            return None;
        }
        let pad = self.pre_roll();
        let a = first.saturating_sub(pad);
        let b = (last + pad).min(buf.len());
        (a < b).then(|| (a, buf[a..b].to_vec()))
    }
}
