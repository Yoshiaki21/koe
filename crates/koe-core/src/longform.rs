//! 長い音声ファイルの文字起こし用：ファイルを少しずつ読み、VAD で発話ごとに切り分ける。
//!
//! 認識そのものはしない（CLI はエンジンを直接、サーバは認識キューを使うため）。
//! 切り分けた発話を `on_event` に順に渡すので、呼び出し側が認識して結果を返す。
//! 区切り方は音声入力と同じ（`Segmenter`。VAD が拾わなかった音も音量で見つけて渡す）。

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

fn ms(samples: u64) -> u64 {
    samples * 1000 / SAMPLE_RATE as u64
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
    while let Some(chunk) = stream.next_chunk()? {
        fed += chunk.len() as u64;
        let events = seg.accept(&chunk)?;
        if !emit(events, &mut index, &mut on_event) {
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
    emit(events, &mut index, &mut on_event);
    Ok(ms(fed))
}

/// 切り分けた発話を渡す。中断されたら false
fn emit(
    events: Vec<SegEvent>,
    index: &mut usize,
    on_event: &mut impl FnMut(LongformEvent) -> bool,
) -> bool {
    for ev in events {
        if let SegEvent::Utterance { samples, start, .. } = ev {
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
