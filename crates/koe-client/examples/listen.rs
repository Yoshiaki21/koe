//! koe-client の使い方の例：録音して、認識結果を標準出力に出す。
//!
//! cargo run -p koe-client --example listen -- --source server-mic
//! cargo run -p koe-client --example listen -- --url http://192.168.1.10:18790 --token koe_… --source local-mic
//! ptt モードでは Enter キーで押す・離すを切り替える。Ctrl+D（入力の終わり）で止める。

use clap::{Parser, ValueEnum};
use koe_client::{CaptureSource, Client, Event, Mode};
use tokio::io::{AsyncBufReadExt, BufReader};

#[derive(Clone, Copy, ValueEnum)]
enum Source {
    /// サーバの PC のマイク
    ServerMic,
    /// サーバの PC で再生中の音声
    ServerLoopback,
    /// この PC のマイク（音声を /stream に送る）
    LocalMic,
}

#[derive(Parser)]
struct Args {
    #[arg(long, default_value = "http://127.0.0.1:18790")]
    url: String,
    /// クライアントトークン（環境変数 KOE_TOKEN でも可）
    #[arg(long, env = "KOE_TOKEN")]
    token: Option<String>,
    #[arg(long, value_enum, default_value = "server-mic")]
    source: Source,
    #[arg(long, default_value = "vad", value_parser = ["vad", "ptt"])]
    mode: String,
    /// local-mic のデバイス ID（省略で既定のマイク）
    #[arg(long)]
    device: Option<String>,
    /// 音量も表示する
    #[arg(long)]
    levels: bool,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let mode = if args.mode == "ptt" {
        Mode::Ptt
    } else {
        Mode::Vad
    };
    let client = Client::new(&args.url, args.token.clone())?;
    let status = client.status().await?;
    eprintln!("koe {}（メインモデル: {:?}）", status.version, status.model);

    let mut session = match args.source {
        Source::ServerMic => client.server_capture(CaptureSource::Mic, mode).await?,
        Source::ServerLoopback => client.server_capture(CaptureSource::Loopback, mode).await?,
        Source::LocalMic => client.local_mic(args.device.as_deref(), mode).await?,
    };
    if mode == Mode::Ptt {
        eprintln!("Enter で録音開始／認識。Ctrl+D で終了");
    } else {
        eprintln!("話してください。Ctrl+D で終了");
    }

    let mut stdin = BufReader::new(tokio::io::stdin()).lines();
    let mut pressed = false;
    let mut stdin_open = true;
    loop {
        tokio::select! {
            line = stdin.next_line(), if stdin_open => match line {
                Ok(Some(_)) if mode == Mode::Ptt => {
                    pressed = !pressed;
                    if pressed { session.begin()?; eprintln!("● 録音中（Enter で認識）"); }
                    else { session.flush()?; eprintln!("認識します"); }
                }
                Ok(Some(_)) => {}
                _ => { stdin_open = false; session.stop()?; eprintln!("停止します"); }
            },
            ev = session.next_event() => match ev {
                None => break,
                Some(Event::Final { text, decode_ms, audio_ms, .. }) => {
                    println!("{text}");
                    eprintln!("  （{:.1}秒の音声を {decode_ms}ms で認識）", audio_ms as f64 / 1000.0);
                }
                Some(Event::Level { rms }) if args.levels => eprintln!("  音量 {rms:.3}"),
                Some(Event::Ready { model, device, .. }) => eprintln!("準備完了：{model}（{}）", device.unwrap_or_else(|| "この PC".into())),
                Some(Event::Error { code, message }) => eprintln!("エラー：{message}（{code}）"),
                Some(Event::CaptureStopped { .. }) => eprintln!("管理者が録音を止めました"),
                Some(Event::ModelNotLoaded) => eprintln!("モデルがロードされていません"),
                Some(_) => {}
            },
        }
    }
    Ok(())
}
