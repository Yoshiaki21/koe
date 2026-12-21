//! 発話の区切り。silero VAD（sherpa-onnx）で、音声の流れを発話ごとに切り出す。
//!
//! - vad モード：VAD が区切った発話を返す。発話の始まりの前に pre_roll 分の音声を足す。
//! - ptt モード：flush されるまでの音声を1発話とし、VAD は前後の無音を削るためだけに使う。
//!
//! sherpa-onnx の VAD は区切りの位置しか調整できないので、pre_roll のために
//! 直近の音声を自前のバッファにも保持し、そこから切り出す。
//!
//! VAD が発話と判定しなかった音も、音量（-40 dBFS 以上）で見つけて発話として返す。
//! silero VAD は声によって判定がしきい値の近くになり、32ms の窓の位置しだいで
//! はっきりした声をまるごと落とすことがあるため（「ハッピーバースデー」を threshold 0.5 で落とした）。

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
    /// 1発話分の音声（16kHz モノラル f32）。`start` は先頭のサンプルの位置（作成か flush してから数えたサンプル数）。
    /// `standalone` は VAD が拾わず音量で見つけた発話で、`SpeechStart` を伴わない
    /// （VAD の発話の途中に来ることがあるので、受け取る側は別の発話として扱う）
    Utterance {
        samples: Vec<f32>,
        start: u64,
        standalone: bool,
    },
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
/// 音量で音を探すときの1枠（32ms）
const FRAME: usize = 512;
/// これ以上の音量（RMS、-40 dBFS）の枠を「音が鳴っている」とみなす
const LOUD_RMS: f32 = 0.01;
/// 音が終わってから VAD の判定を待つ余裕（VAD は音量より少し遅れて発話を閉じるため）
const GRACE_SAMPLES: u64 = (SR * 3 / 10) as u64;
/// VAD の発話を、続いている音の終わりまで伸ばすときに足す余白（200ms。長いと次の発話と重なる）
const TAIL_SAMPLES: u64 = (SR / 5) as u64;

/// 音が鳴っていた区間
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Span {
    /// 最初に鳴った位置
    a: u64,
    /// 最後に鳴り終わった位置
    b: u64,
    /// 鳴っていた長さ
    loud: u64,
}

/// 音量で、音が鳴っている区間を探す。間の静かな部分が min_silence より短ければ1つにまとめ、
/// max を超えたら分ける
struct SoundTracker {
    buf: Vec<f32>,
    /// buf の先頭の位置
    pos: u64,
    span: Option<Span>,
    min_silence: u64,
    max: u64,
}

impl SoundTracker {
    fn new(params: &VadConfig) -> Self {
        Self {
            buf: Vec::new(),
            pos: 0,
            span: None,
            min_silence: (params.min_silence_ms as usize * SR / 1000) as u64,
            max: (params.max_utterance_sec as usize * SR).max(FRAME) as u64,
        }
    }

    /// 音声を受け取り、閉じた区間を返す
    fn push(&mut self, samples: &[f32]) -> Vec<Span> {
        self.buf.extend_from_slice(samples);
        let mut closed = Vec::new();
        let n = self.buf.len() / FRAME * FRAME;
        let frames: Vec<f32> = self.buf.drain(..n).collect();
        for f in frames.chunks(FRAME) {
            self.frame(f, &mut closed);
        }
        closed
    }

    fn frame(&mut self, f: &[f32], closed: &mut Vec<Span>) {
        let at = self.pos;
        let end = at + f.len() as u64;
        self.pos = end;
        let rms = (f.iter().map(|x| x * x).sum::<f32>() / f.len() as f32).sqrt();
        if rms >= LOUD_RMS {
            match &mut self.span {
                Some(s) if at - s.b < self.min_silence && end - s.a <= self.max => {
                    s.b = end;
                    s.loud += f.len() as u64;
                }
                _ => {
                    closed.extend(self.span.take());
                    self.span = Some(Span {
                        a: at,
                        b: end,
                        loud: f.len() as u64,
                    });
                }
            }
        } else if self.span.is_some_and(|s| end - s.b >= self.min_silence) {
            closed.extend(self.span.take());
        }
    }

    /// 残りの音声も調べ、開いている区間を閉じて返す
    fn finish(&mut self) -> Vec<Span> {
        let mut closed = Vec::new();
        let rest = std::mem::take(&mut self.buf);
        if !rest.is_empty() {
            self.frame(&rest, &mut closed);
        }
        closed.extend(self.span.take());
        closed
    }
}

pub struct Segmenter {
    mode: Mode,
    model: PathBuf,
    params: VadConfig,
    vad: Option<VoiceActivityDetector>,
    /// 直近の音声（vad モードで pre_roll と音量で見つけた発話を切り出すため）
    history: VecDeque<f32>,
    /// history の先頭のサンプルが、セッションの最初から数えて何番目か
    history_start: u64,
    in_speech: bool,
    /// 音量で音を探す（vad モード）
    sound: SoundTracker,
    /// 閉じた音の区間のうち、VAD が拾ったかどうかの判定を待っているもの
    pending: Vec<Span>,
    /// VAD が返した発話の範囲（音量で見つけた音と重なっていないか調べるため）
    vad_ranges: VecDeque<(u64, u64)>,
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
            sound: SoundTracker::new(params),
            pending: Vec::new(),
            vad_ranges: VecDeque::new(),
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

    fn min_speech(&self) -> u64 {
        (self.params.min_speech_ms as usize * SR / 1000).max(1) as u64
    }

    fn max_samples(&self) -> usize {
        self.params.max_utterance_sec as usize * SR
    }

    /// 受け取ったサンプル数
    fn fed(&self) -> u64 {
        self.history_start + self.history.len() as u64
    }

    /// 16kHz モノラル f32 の音声を受け取り、起きたことを返す
    pub fn accept(&mut self, samples: &[f32]) -> Result<Vec<SegEvent>, SegmenterError> {
        match self.mode {
            Mode::Vad => Ok(self.accept_vad(samples)),
            Mode::Ptt => Ok(self.accept_ptt(samples)),
        }
    }

    fn accept_vad(&mut self, samples: &[f32]) -> Vec<SegEvent> {
        if self.vad.is_none() {
            return Vec::new();
        }
        let mut events = Vec::new();
        // sherpa-onnx の VAD は大きな塊を一度に渡すと区切りを誤るので、窓の大きさずつ渡す
        for c in samples.chunks(WINDOW_SIZE as usize) {
            self.remember(c);
            if let Some(vad) = &self.vad {
                vad.accept_waveform(c);
            }
            self.drain_segments(&mut events);
            if !self.in_speech && self.vad.as_ref().is_some_and(|v| v.detected()) {
                self.in_speech = true;
                events.push(SegEvent::SpeechStart);
            }
            let closed = self.sound.push(c);
            self.pending.extend(closed);
            // VAD が発話の途中なら、その発話が確定するまで待つ（重なりを調べ、順序を保つため）
            if !self.in_speech {
                let fed = self.sound.pos;
                let wait = self.sound.min_silence + GRACE_SAMPLES;
                self.release_pending(|s| s.b + wait <= fed, &mut events);
            }
        }
        events
    }

    /// 直近の音声として持っておく
    fn remember(&mut self, c: &[f32]) {
        self.history.extend(c.iter().copied());
        // 最長の発話2つ分（音量で見つけた音は、VAD の発話が終わるまで待つことがある）＋pre_roll＋余裕分だけ残す
        let keep = 2 * self.max_samples() + self.pre_roll() + 5 * SR;
        if self.history.len() > keep {
            let drop = self.history.len() - keep;
            self.history.drain(..drop);
            self.history_start += drop as u64;
        }
        while self
            .vad_ranges
            .front()
            .is_some_and(|r| r.1 < self.history_start)
        {
            self.vad_ranges.pop_front();
        }
    }

    fn drain_segments(&mut self, events: &mut Vec<SegEvent>) {
        let pre = self.pre_roll() as u64;
        while let Some(seg) = self.vad.as_ref().and_then(|v| v.front()) {
            let start = seg.start().max(0) as u64;
            let vad_end = start + seg.n().max(0) as u64;
            let hist_end = self.fed();
            // VAD は語尾を早めに切ることがある（「ハッピーバース」で切れた）。重なる音が続いていれば、
            // その終わり（＋少しの余白）まで伸ばす
            let tail = self
                .pending
                .iter()
                .chain(self.sound.span.as_ref())
                .filter(|s| s.a < vad_end && start < s.b)
                .map(|s| s.b + TAIL_SAMPLES)
                .max()
                .unwrap_or(0);
            let end = vad_end.max(tail.min(hist_end));
            let from = start.saturating_sub(pre).max(self.history_start);
            let (audio, at) = if end <= hist_end && from < end {
                let a = (from - self.history_start) as usize;
                let b = (end - self.history_start) as usize;
                (self.history.range(a..b).copied().collect(), from)
            } else {
                // 自前のバッファから外れた場合は、VAD の切り出しをそのまま使う
                (seg.samples().to_vec(), start)
            };
            if let Some(vad) = &self.vad {
                vad.pop();
            }
            // この発話と重なる音は VAD が拾ったので捨て、それより前の音は先に返す
            self.pending.retain(|s| !(s.a < end && start < s.b));
            self.release_pending(|s| s.b <= start, events);
            self.vad_ranges.push_back((start, end));
            if !self.in_speech {
                events.push(SegEvent::SpeechStart);
            }
            self.in_speech = false;
            events.push(SegEvent::Utterance {
                samples: audio,
                start: at,
                standalone: false,
            });
        }
    }

    /// 判定を待っている音の区間のうち `ready` なものを、VAD の発話と重ならなければ発話として返す
    fn release_pending(&mut self, ready: impl Fn(&Span) -> bool, events: &mut Vec<SegEvent>) {
        let (now, later): (Vec<Span>, Vec<Span>) = std::mem::take(&mut self.pending)
            .into_iter()
            .partition(ready);
        self.pending = later;
        let pad = self.pre_roll() as u64;
        let fed = self.fed();
        for s in now {
            if s.loud < self.min_speech() || self.vad_ranges.iter().any(|r| s.a < r.1 && r.0 < s.b)
            {
                continue;
            }
            let a = s.a.saturating_sub(pad).max(self.history_start);
            let b = (s.b + pad).min(fed);
            if a >= b {
                continue;
            }
            let samples = self
                .history
                .range((a - self.history_start) as usize..(b - self.history_start) as usize)
                .copied()
                .collect();
            events.push(SegEvent::Utterance {
                samples,
                start: a,
                standalone: true,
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
                    standalone: false,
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
                let closed = self.sound.finish();
                self.pending.extend(closed);
                self.release_pending(|_| true, &mut events);
                // flush 後も検出を続けられるように作り直す
                self.vad = Some(self.create_vad()?);
                self.history.clear();
                self.history_start = 0;
                self.in_speech = false;
                self.sound = SoundTracker::new(&self.params);
                self.vad_ranges.clear();
            }
            Mode::Ptt => {
                let buf = std::mem::take(&mut self.ptt_buf);
                let buf_start = self.ptt_fed - buf.len() as u64;
                self.in_speech = false;
                if let Some((offset, trimmed)) = self.trim_silence(&buf) {
                    events.push(SegEvent::Utterance {
                        samples: trimmed,
                        start: buf_start + offset as u64,
                        standalone: false,
                    });
                }
            }
        }
        Ok(events)
    }

    /// 前後の無音を削る。(削った後の先頭の位置, 音声) を返す。音声が見つからなければ None。
    /// VAD が拾わなかった音も、音量で見つけたら残す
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
        let mut sound = SoundTracker::new(&self.params);
        let mut spans = sound.push(buf);
        spans.extend(sound.finish());
        for s in spans.iter().filter(|s| s.loud >= self.min_speech()) {
            first = first.min(s.a as usize);
            last = last.max(s.b as usize);
        }
        if first == usize::MAX {
            return None;
        }
        let pad = self.pre_roll();
        let a = first.saturating_sub(pad);
        let b = (last + pad).min(buf.len());
        (a < b).then(|| (a, buf[a..b].to_vec()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(sec: f32) -> Vec<f32> {
        (0..(sec * SR as f32) as usize)
            .map(|i| 0.2 * (i as f32 * 0.05).sin())
            .collect()
    }

    fn silence(sec: f32) -> Vec<f32> {
        vec![0.0; (sec * SR as f32) as usize]
    }

    fn spans(params: &VadConfig, audio: &[f32], step: usize) -> Vec<Span> {
        let mut t = SoundTracker::new(params);
        let mut out = Vec::new();
        for c in audio.chunks(step) {
            out.extend(t.push(c));
        }
        out.extend(t.finish());
        out
    }

    #[test]
    fn sound_tracker_finds_loud_parts() {
        let p = VadConfig::default();
        // 無音 2 秒、音 1 秒、無音 2 秒、音 0.1 秒、無音 1 秒
        let mut audio = silence(2.0);
        audio.extend(tone(1.0));
        audio.extend(silence(2.0));
        audio.extend(tone(0.1));
        audio.extend(silence(1.0));
        let a = spans(&p, &audio, 777);
        // 受け取る塊の大きさに関わらず同じ結果になる
        assert_eq!(a, spans(&p, &audio, 16000));
        assert_eq!(a.len(), 2);
        // 枠（512 サンプル）の単位で探すので、1枠分ずれることがある
        assert!(a[0].a.abs_diff(2 * SR as u64) < FRAME as u64);
        assert!(a[0].b.abs_diff(3 * SR as u64) <= FRAME as u64);
        // 短い音は鳴っていた長さが min_speech に満たない（Segmenter が捨てる）
        assert!(a[1].loud < p.min_speech_ms as u64 * 16);
        // 無音だけなら何もない
        assert!(spans(&p, &silence(3.0), 1000).is_empty());
    }

    #[test]
    fn sound_tracker_merges_short_pauses_and_splits_long() {
        let p = VadConfig {
            max_utterance_sec: 2,
            ..VadConfig::default()
        };
        // 短い間（0.2 秒）をはさんだ音はまとめ、最長（2 秒）を超えたら分ける
        let mut audio = tone(1.5);
        audio.extend(silence(0.2));
        audio.extend(tone(1.5));
        let a = spans(&p, &audio, 512);
        assert_eq!(a.len(), 2);
        assert!(a[0].b - a[0].a <= 2 * SR as u64);
        assert_eq!(a[0].b, a[1].a);
    }
}
