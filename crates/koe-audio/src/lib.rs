//! 音声デバイス（マイク・再生中の音声）の列挙と録音。koe-server と koe-client で共用する。
//!
//! - デバイスの既定の形式のまま開き、チャンネルの平均でモノラルの f32 にして渡す（16kHz への変換は受け取る側で行う）。
//! - Linux は PipeWire（出力デバイスを入力として開くとループバック）、Windows は WASAPI（同じく出力デバイスを入力として開く）。
//! - cpal のストリームは OS によってスレッドをまたげないため、専用のスレッドで持つ。

use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc as std_mpsc;
use std::thread::JoinHandle;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample};

#[derive(Debug, thiserror::Error)]
pub enum AudioError {
    #[error("デバイスが見つかりません: {0}")]
    NotFound(String),
    #[error("このデバイスの形式には対応していません: {0}")]
    Unsupported(String),
    #[error("デバイスを開けません: {0}")]
    Open(String),
}

/// 何を録音するか
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// マイク
    Mic,
    /// 再生中の音声（ループバック）
    Loopback,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Source::Mic => "mic",
            Source::Loopback => "loopback",
        }
    }
}

impl FromStr for Source {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "mic" => Ok(Source::Mic),
            "loopback" => Ok(Source::Loopback),
            other => Err(format!("source は mic か loopback です: {other}")),
        }
    }
}

#[derive(Debug, Clone)]
pub struct DeviceInfo {
    /// cpal のデバイス ID（例：`pipewire:alsa_input.usb-…`）。設定にはこれを保存する
    pub id: String,
    pub name: String,
    /// 既定のデバイスか
    pub is_default: bool,
}

#[derive(Debug, Clone)]
pub struct DeviceList {
    /// 使っている音声のバックエンド（例：PipeWire、WASAPI）
    pub backend: String,
    pub mic: Vec<DeviceInfo>,
    pub loopback: Vec<DeviceInfo>,
}

/// 録音中に届くもの
#[derive(Debug)]
pub enum CaptureEvent {
    /// モノラルの f32（`Capture::sample_rate` のレート）
    Samples(Vec<f32>),
    /// デバイスが切れたなど。この後は音声が届かないことがある（音の途切れなど、録音が続くものは届かない）
    Error(String),
}

fn host() -> cpal::Host {
    cpal::default_host()
}

fn device_id(d: &cpal::Device) -> Option<String> {
    d.id().ok().map(|id| id.to_string())
}

fn device_name(d: &cpal::Device) -> String {
    d.description()
        .map(|x| x.name().to_string())
        .unwrap_or_else(|_| device_id(d).unwrap_or_default())
}

/// ループバックとして開けるか（入力の形式が取れる出力デバイス。WASAPI は出力の形式で開く）
fn loopback_config(d: &cpal::Device) -> Option<cpal::SupportedStreamConfig> {
    d.default_input_config().ok().or_else(|| {
        cfg!(windows)
            .then(|| d.default_output_config().ok())
            .flatten()
    })
}

/// 既定のループバックのデバイス。PipeWire は既定の出力に追従する `sink_default` を使う
fn default_loopback(host: &cpal::Host) -> Option<cpal::Device> {
    let outputs: Vec<_> = host.output_devices().ok()?.collect();
    if let Some(d) = outputs
        .iter()
        .find(|d| d.id().map(|id| id.id() == "sink_default").unwrap_or(false))
    {
        return Some(d.clone());
    }
    host.default_output_device()
        .filter(|d| loopback_config(d).is_some())
}

/// マイクとループバックに使えるデバイスの一覧
pub fn list_devices() -> Result<DeviceList, AudioError> {
    let host = host();
    let outputs: Vec<cpal::Device> = host
        .output_devices()
        .map_err(|e| AudioError::Open(e.to_string()))?
        .collect();
    let output_ids: Vec<String> = outputs.iter().filter_map(device_id).collect();

    let default_mic = host.default_input_device().and_then(|d| device_id(&d));
    let mut mic = Vec::new();
    for d in host
        .input_devices()
        .map_err(|e| AudioError::Open(e.to_string()))?
    {
        let Some(id) = device_id(&d) else { continue };
        // PipeWire は出力デバイス（のモニター）も入力に並ぶので、マイクの一覧からは外す
        if output_ids.contains(&id) || d.default_input_config().is_err() {
            continue;
        }
        mic.push(DeviceInfo {
            is_default: default_mic.as_deref() == Some(id.as_str()),
            name: device_name(&d),
            id,
        });
    }

    let default_lb = default_loopback(&host).and_then(|d| device_id(&d));
    let loopback = outputs
        .iter()
        .filter(|d| loopback_config(d).is_some())
        .filter_map(|d| {
            let id = device_id(d)?;
            Some(DeviceInfo {
                is_default: default_lb.as_deref() == Some(id.as_str()),
                name: device_name(d),
                id,
            })
        })
        .collect();
    Ok(DeviceList {
        backend: host.id().name().to_string(),
        mic,
        loopback,
    })
}

fn find_device(source: Source, device: Option<&str>) -> Result<cpal::Device, AudioError> {
    let host = host();
    match device.filter(|d| !d.is_empty()) {
        Some(id) => {
            let parsed = cpal::DeviceId::from_str(id)
                .map_err(|e| AudioError::NotFound(format!("{id}（{e}）")))?;
            host.device_by_id(&parsed)
                .ok_or_else(|| AudioError::NotFound(id.to_string()))
        }
        None => match source {
            Source::Mic => host
                .default_input_device()
                .ok_or_else(|| AudioError::NotFound("既定のマイク".into())),
            Source::Loopback => default_loopback(&host)
                .ok_or_else(|| AudioError::NotFound("既定の出力（ループバック）".into())),
        },
    }
}

/// 録音中のデバイス。drop すると止まる
pub struct Capture {
    sample_rate: u32,
    device_name: String,
    /// 止める途中か（PipeWire はストリームを閉じると「切断」のエラーを出すので、それを伝えないため）
    stopping: Arc<AtomicBool>,
    stop_tx: Option<std_mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Capture {
    /// 届く音声のサンプリングレート
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }
    pub fn device_name(&self) -> &str {
        &self.device_name
    }
    pub fn stop(mut self) {
        self.shutdown();
    }
    fn shutdown(&mut self) {
        self.stopping.store(true, Ordering::Relaxed);
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.shutdown();
    }
}

type Sink = Arc<dyn Fn(CaptureEvent) + Send + Sync>;

/// 録音を始める。`device` が None か空なら既定のデバイス。`sink` は音声のスレッドから呼ばれる
pub fn start(
    source: Source,
    device: Option<&str>,
    sink: impl Fn(CaptureEvent) + Send + Sync + 'static,
) -> Result<Capture, AudioError> {
    let stopping = Arc::new(AtomicBool::new(false));
    let flag = stopping.clone();
    let sink: Sink = Arc::new(move |ev| {
        if matches!(ev, CaptureEvent::Error(_)) && flag.load(Ordering::Relaxed) {
            return;
        }
        sink(ev)
    });
    let device = device.map(str::to_string);
    let (ready_tx, ready_rx) = std_mpsc::channel::<Result<(u32, String), AudioError>>();
    let (stop_tx, stop_rx) = std_mpsc::channel::<()>();
    let thread = std::thread::Builder::new()
        .name("koe-capture".into())
        .spawn(move || {
            let opened = open_stream(source, device.as_deref(), sink);
            match opened {
                Ok((stream, rate, name)) => {
                    let _ = ready_tx.send(Ok((rate, name)));
                    // 止める指示（または Capture の drop）まで、ストリームをこのスレッドで持つ
                    let _ = stop_rx.recv();
                    drop(stream);
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                }
            }
        })
        .map_err(|e| AudioError::Open(e.to_string()))?;
    match ready_rx.recv() {
        Ok(Ok((sample_rate, device_name))) => Ok(Capture {
            sample_rate,
            device_name,
            stopping,
            stop_tx: Some(stop_tx),
            thread: Some(thread),
        }),
        Ok(Err(e)) => {
            let _ = thread.join();
            Err(e)
        }
        Err(_) => {
            let _ = thread.join();
            Err(AudioError::Open("録音のスレッドが終了しました".into()))
        }
    }
}

fn open_stream(
    source: Source,
    device: Option<&str>,
    sink: Sink,
) -> Result<(cpal::Stream, u32, String), AudioError> {
    let dev = find_device(source, device)?;
    let supported = match source {
        Source::Mic => dev
            .default_input_config()
            .map_err(|e| AudioError::Open(e.to_string()))?,
        Source::Loopback => loopback_config(&dev).ok_or_else(|| {
            AudioError::Open(format!(
                "{} は再生中の音声の録音に使えません",
                device_name(&dev)
            ))
        })?,
    };
    let rate = supported.sample_rate();
    let channels = supported.channels().max(1) as usize;
    let config = supported.config();
    let stream = match supported.sample_format() {
        SampleFormat::F32 => build::<f32>(&dev, config, channels, sink),
        SampleFormat::F64 => build::<f64>(&dev, config, channels, sink),
        SampleFormat::I16 => build::<i16>(&dev, config, channels, sink),
        SampleFormat::I32 => build::<i32>(&dev, config, channels, sink),
        SampleFormat::I8 => build::<i8>(&dev, config, channels, sink),
        SampleFormat::U8 => build::<u8>(&dev, config, channels, sink),
        SampleFormat::U16 => build::<u16>(&dev, config, channels, sink),
        other => return Err(AudioError::Unsupported(format!("{other:?}"))),
    }?;
    stream.play().map_err(|e| AudioError::Open(e.to_string()))?;
    let name = device_name(&dev);
    tracing::info!(
        "録音を開始しました: {name}（{}、{rate}Hz、{channels}ch）",
        source.as_str()
    );
    Ok((stream, rate, name))
}

fn build<T>(
    dev: &cpal::Device,
    config: cpal::StreamConfig,
    channels: usize,
    sink: Sink,
) -> Result<cpal::Stream, AudioError>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let err_sink = sink.clone();
    dev.build_input_stream::<T, _, _>(
        config,
        move |data: &[T], _| {
            let mono: Vec<f32> = data
                .chunks(channels)
                .map(|c| c.iter().map(|s| s.to_sample::<f32>()).sum::<f32>() / c.len() as f32)
                .collect();
            sink(CaptureEvent::Samples(mono));
        },
        move |e: cpal::Error| {
            // 録音が続くもの（音の途切れ・経路の切り替え）は伝えない。WASAPI のループバックは
            // 再生の開始・停止のたびに途切れ（Xrun）を出すので、伝えるとすぐ止まってしまう
            if matches!(
                e.kind(),
                cpal::ErrorKind::Xrun
                    | cpal::ErrorKind::DeviceChanged
                    | cpal::ErrorKind::RealtimeDenied
            ) {
                tracing::debug!("録音中の警告（続けます）: {e}");
                return;
            }
            err_sink(CaptureEvent::Error(e.to_string()))
        },
        None,
    )
    .map_err(|e| AudioError::Open(e.to_string()))
}
