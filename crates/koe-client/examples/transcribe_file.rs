//! koe-client でファイルを文字起こしする例。結果を「開始秒 テキスト」で標準出力に出す。
//!
//! cargo run -p koe-client --example transcribe_file -- 音声.mp3 [--url …] [--token …] [--model …]

use clap::Parser;
use koe_client::{Client, FileEvent};

#[derive(Parser)]
struct Args {
    file: std::path::PathBuf,
    #[arg(long, default_value = "http://127.0.0.1:18790")]
    url: String,
    #[arg(long, env = "KOE_TOKEN")]
    token: Option<String>,
    /// ロード済みのモデル（省略でメインモデル）
    #[arg(long)]
    model: Option<String>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let client = Client::new(&args.url, args.token)?;
    let data = tokio::fs::read(&args.file).await?;
    let name = args
        .file
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut job = client
        .transcribe_file(data, &name, args.model.as_deref())
        .await?;
    while let Some(ev) = job.next_event().await {
        match ev? {
            FileEvent::Start {
                model, duration_ms, ..
            } => {
                eprintln!("{model} で文字起こしします（{:?} ms）", duration_ms)
            }
            FileEvent::Progress { position_ms } => eprintln!("  {} 秒まで", position_ms / 1000),
            FileEvent::Segment { start_ms, text, .. } => {
                println!("{:>8.2}  {text}", start_ms as f64 / 1000.0)
            }
            FileEvent::Done {
                segments,
                elapsed_ms,
                ..
            } => {
                eprintln!(
                    "{segments} 発話、{:.1} 秒で終わりました",
                    elapsed_ms as f64 / 1000.0
                )
            }
            FileEvent::Error { code, message } => eprintln!("エラー：{message}（{code}）"),
            FileEvent::Other => {}
        }
    }
    Ok(())
}
