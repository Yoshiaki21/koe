//! 長い音声ファイルの文字起こし用：ファイルを少しずつ読み、VAD で発話ごとに切り分ける。
//!
//! 認識そのものはしない（CLI はエンジンを直接、サーバは認識キューを使うため）。
//! 切り分けた発話を `on_event` に順に渡すので、呼び出し側が認識して結果を返す。
//!
//! VAD が発話と判定しなかった区間も、音が鳴っていれば発話として渡す（音量で探す）。
//! silero VAD は声によって判定がしきい値の近くになり、はっきりした声をまるごと落とすことがあるため
//! （testdata の「ハッピーバースデー」を threshold 0.5 で落とした）。

use std::collections::VecDeque;
use std::path::Path;

use crate::audio::{self, AudioError, AudioInfo, SAMPLE_RATE};
use crate::config::VadConfig;
use crate::segmenter::{Mode, SegEvent, Segmenter, SegmenterError};

#[derive(Debug, thiserror::Error)]
pub enum LongformError {
    #[error(transparent)]
    Audio(#[from] AudioError),
    #[error(transparent)]
    Vad(#[from] SegmenterError),
}

/// 切り分けた1発話
#[derive(Debug)]
pub struct Piece {
    /// 0 から数えた番号
    pub index: usize,
    pub start_ms: u64,
    pub end_ms: u64,
    /// 16kHz モノラル f32
    pub samples: Vec<f32>,
}

#[derive(Debug)]
pub enum LongformEvent {
    /// 読み始める前に1回
    Info(AudioInfo),
    /// どこまで読んだか（約10秒ごと）
    Progress {
        position_ms: u64,
    },
    Piece(Piece),
}

const PROGRESS_EVERY: u64 = 10 * SAMPLE_RATE as u64;
const SR: usize = SAMPLE_RATE as usize;
/// VAD の外で音を探すときの1枠（32ms）
const FRAME: usize = 512;
/// これ以上の音量（RMS、-40 dBFS）の枠を「音が鳴っている」とみなす
const LOUD_RMS: f32 = 0.01;

fn ms(samples: u64) -> u64 {
    samples * 1000 / SAMPLE_RATE as u64
}

/// VAD の外の区間から、音が鳴っている部分を探す。`(先頭の位置, 音声)` を返す。
/// 間の静かな部分が `min_silence_ms` より短ければ1つにまとめ、前後に `pre_roll_ms` を足す。
/// 鳴っている長さが `min_speech_ms` に満たないものは捨て、`max_utterance_sec` を超えるものは分ける
fn sound_spans(gap: &[f32], offset: u64, vad: &VadConfig) -> Vec<(u64, Vec<f32>)> {
    let min_silence = vad.min_silence_ms as usize * SR / 1000;
    let min_speech = vad.min_speech_ms as usize * SR / 1000;
    let pad = vad.pre_roll_ms as usize * SR / 1000;
    let max = (vad.max_utterance_sec as usize * SR).max(FRAME);
    // (最初に鳴った位置, 最後に鳴り終わった位置, 鳴っていた長さ)
    let mut spans: Vec<(usize, usize, usize)> = Vec::new();
    for (i, f) in gap.chunks(FRAME).enumerate() {
        let rms = (f.iter().map(|x| x * x).sum::<f32>() / f.len() as f32).sqrt();
        if rms < LOUD_RMS {
            continue;
        }
        let (a, b) = (i * FRAME, i * FRAME + f.len());
        match spans.last_mut() {
            Some(s) if a - s.1 < min_silence => {
                s.1 = b;
                s.2 += f.len();
            }
            _ => spans.push((a, b, f.len())),
        }
    }
    let mut out = Vec::new();
    for (a, b, loud) in spans {
        if loud < min_speech.max(1) {
            continue;
        }
        let a = a.saturating_sub(pad);
        let b = (b + pad).min(gap.len());
        let mut s = a;
        while s < b {
            let e = (s + max).min(b);
            out.push((offset + s as u64, gap[s..e].to_vec()));
            s = e;
        }
    }
    out
}

/// VAD の外の区間を拾うために、まだ発話に含まれていない音声を持っておく
struct Gaps {
    /// 音声。先頭は `covered` の位置
    buf: VecDeque<f32>,
    /// ここまでは発話として渡したか、調べ終えた（ファイルの先頭から数えたサンプル数）
    covered: u64,
    /// これより古い音声は、もう VAD の発話に含まれない（VAD の最長の発話＋前に足す分＋余裕）
    horizon: u64,
}

impl Gaps {
    fn new(vad: &VadConfig) -> Self {
        let horizon = (vad.max_utterance_sec as u64 + 5) * SR as u64
            + vad.pre_roll_ms as u64 * SR as u64 / 1000;
        Self {
            buf: VecDeque::new(),
            covered: 0,
            horizon,
        }
    }

    fn push(&mut self, chunk: &[f32]) {
        self.buf.extend(chunk.iter().copied());
    }

    /// `covered` から `until` までを調べて、音が鳴っている部分を返す。`covered` は `until` に進む
    fn take(&mut self, until: u64, vad: &VadConfig) -> Vec<(u64, Vec<f32>)> {
        if until <= self.covered {
            return Vec::new();
        }
        let n = ((until - self.covered) as usize).min(self.buf.len());
        let gap: Vec<f32> = self.buf.drain(..n).collect();
        let spans = sound_spans(&gap, self.covered, vad);
        self.covered += n as u64;
        spans
    }

    /// VAD の発話が来た。その前の区間を調べて返し、発話の終わりまで進める
    fn utterance(&mut self, start: u64, len: u64, vad: &VadConfig) -> Vec<(u64, Vec<f32>)> {
        let spans = self.take(start, vad);
        let end = start + len;
        if end > self.covered {
            let n = ((end - self.covered) as usize).min(self.buf.len());
            self.buf.drain(..n);
            self.covered += n as u64;
        }
        spans
    }

    /// もう VAD の発話に含まれない古い区間が長くなったら、先に調べて返す（メモリを溜めないため）
    fn expired(&mut self, fed: u64, vad: &VadConfig) -> Vec<(u64, Vec<f32>)> {
        let limit = fed.saturating_sub(self.horizon);
        if limit.saturating_sub(self.covered) >= vad.max_utterance_sec as u64 * SR as u64 {
            self.take(limit, vad)
        } else {
            Vec::new()
        }
    }
}

/// 音声ファイルを読み、発話ごとに `on_event` へ渡す。`on_event` が false を返したら中断する。
/// 戻り値は読んだ音声の長さ（ms）
pub fn split_file(
    path: &Path,
    vad_model: &Path,
    vad: &VadConfig,
    mut on_event: impl FnMut(LongformEvent) -> bool,
) -> Result<u64, LongformError> {
    let mut seg = Segmenter::new(vad_model, vad, Mode::Vad)?;
    let file = std::fs::File::open(path).map_err(AudioError::from)?;
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase());
    let mut stream = audio::AudioStream::open(Box::new(file), ext.as_deref())?;
    if !on_event(LongformEvent::Info(stream.info.clone())) {
        return Ok(0);
    }
    let mut fed = 0u64;
    let mut next_progress = PROGRESS_EVERY;
    let mut index = 0usize;
    let mut gaps = Gaps::new(vad);
    while let Some(chunk) = stream.next_chunk()? {
        fed += chunk.len() as u64;
        gaps.push(&chunk);
        let events = seg.accept(&chunk)?;
        let mut pieces = gaps.expired(fed, vad);
        pieces.extend(collect(events, &mut gaps, vad));
        if !emit(pieces, &mut index, &mut on_event) {
            return Ok(ms(fed));
        }
        if fed >= next_progress {
            next_progress += PROGRESS_EVERY;
            if !on_event(LongformEvent::Progress {
                position_ms: ms(fed),
            }) {
                return Ok(ms(fed));
            }
        }
    }
    let events = seg.flush()?;
    let mut pieces = collect(events, &mut gaps, vad);
    pieces.extend(gaps.take(fed, vad));
    emit(pieces, &mut index, &mut on_event);
    Ok(ms(fed))
}

/// VAD の発話と、その前にある VAD の外の音を、時刻の順に並べる
fn collect(events: Vec<SegEvent>, gaps: &mut Gaps, vad: &VadConfig) -> Vec<(u64, Vec<f32>)> {
    let mut out = Vec::new();
    for ev in events {
        if let SegEvent::Utterance { samples, start } = ev {
            out.extend(gaps.utterance(start, samples.len() as u64, vad));
            out.push((start, samples));
        }
    }
    out
}

/// 切り分けた発話を渡す。中断されたら false
fn emit(
    pieces: Vec<(u64, Vec<f32>)>,
    index: &mut usize,
    on_event: &mut impl FnMut(LongformEvent) -> bool,
) -> bool {
    for (start, samples) in pieces {
        let piece = Piece {
            index: *index,
            start_ms: ms(start),
            end_ms: ms(start + samples.len() as u64),
            samples,
        };
        *index += 1;
        if !on_event(LongformEvent::Piece(piece)) {
            return false;
        }
    }
    true
}

/// 秒数を SRT の時刻（00:01:02,345）にする
pub fn srt_time(ms: u64) -> String {
    format!(
        "{:02}:{:02}:{:02},{:03}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

/// SRT の1項目（n は 1 から）
pub fn srt_entry(n: usize, start_ms: u64, end_ms: u64, text: &str) -> String {
    format!(
        "{n}\n{} --> {}\n{}\n\n",
        srt_time(start_ms),
        srt_time(end_ms),
        text.trim()
    )
}

/// (開始 ms, 終了 ms, テキスト) の並びを SRT にする。空のテキストは飛ばす
pub fn to_srt<'a>(items: impl IntoIterator<Item = (u64, u64, &'a str)>) -> String {
    let mut out = String::new();
    let mut n = 0;
    for (start, end, text) in items {
        if text.trim().is_empty() {
            continue;
        }
        n += 1;
        out.push_str(&srt_entry(n, start, end, text));
    }
    out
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

    #[test]
    fn sound_spans_finds_loud_parts() {
        let vad = VadConfig::default();
        // 無音 2 秒、音 1 秒、無音 2 秒、音 0.1 秒（短すぎるので捨てる）、無音 1 秒
        let mut gap = silence(2.0);
        gap.extend(tone(1.0));
        gap.extend(silence(2.0));
        gap.extend(tone(0.1));
        gap.extend(silence(1.0));
        let spans = sound_spans(&gap, 1000, &vad);
        assert_eq!(spans.len(), 1);
        let pad = vad.pre_roll_ms as u64 * SR as u64 / 1000;
        let (start, s) = &spans[0];
        // 枠（512 サンプル）の単位で探すので、1枠分ずれることがある
        let expect = 1000 + 2 * SR as u64 - pad;
        assert!(start.abs_diff(expect) < FRAME as u64, "{start} {expect}");
        assert!(s.len() >= SR + 2 * pad as usize - FRAME);
        // 無音だけなら何も返さない
        assert!(sound_spans(&silence(3.0), 0, &vad).is_empty());
    }

    #[test]
    fn sound_spans_merges_short_pauses_and_splits_long() {
        let vad = VadConfig {
            max_utterance_sec: 2,
            ..VadConfig::default()
        };
        // 短い間（0.2 秒）をはさんだ音はまとめ、最長（2 秒）を超えたら分ける
        let mut gap = tone(1.5);
        gap.extend(silence(0.2));
        gap.extend(tone(1.5));
        let spans = sound_spans(&gap, 0, &vad);
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].1.len(), 2 * SR);
        assert_eq!(spans[0].0 + spans[0].1.len() as u64, spans[1].0);
    }

    #[test]
    fn gaps_returns_sound_before_utterance() {
        let vad = VadConfig::default();
        let mut g = Gaps::new(&vad);
        // 音 1 秒（VAD が落とした）、無音 1 秒、発話 2 秒（VAD が拾った）、無音 1 秒
        let mut all = tone(1.0);
        all.extend(silence(1.0));
        all.extend(tone(2.0));
        all.extend(silence(1.0));
        g.push(&all);
        let before = g.utterance(2 * SR as u64, 2 * SR as u64, &vad);
        assert_eq!(before.len(), 1);
        assert_eq!(before[0].0, 0);
        assert_eq!(g.covered, 4 * SR as u64);
        // 残りは無音だけ
        assert!(g.take(all.len() as u64, &vad).is_empty());
        assert!(g.buf.is_empty());
    }

    #[test]
    fn srt() {
        assert_eq!(srt_time(3_723_045), "01:02:03,045");
        let s = to_srt([
            (0, 1500, "こんにちは"),
            (2000, 2100, " "),
            (3000, 4200, "さようなら"),
        ]);
        assert_eq!(
            s,
            "1\n00:00:00,000 --> 00:00:01,500\nこんにちは\n\n2\n00:00:03,000 --> 00:00:04,200\nさようなら\n\n"
        );
    }
}
