//! koe：日本語音声入力サーバ（バイナリ）。

use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use koe_core::{audio, download, engine, models, paths::Home};
use tokio_util::sync::CancellationToken;

#[derive(Parser)]
#[command(name = "koe", version, about = "日本語音声入力サーバ")]
struct Cli {
    /// 基準ディレクトリ（既定：実行ファイルのあるディレクトリ）
    #[arg(long, global = true)]
    home: Option<PathBuf>,
    /// ログの詳細度（error, warn, info, debug, trace）
    #[arg(long, global = true, default_value = "info")]
    log_level: String,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// サーバを起動する（既定）
    Serve,
    /// 1ファイルを認識して標準出力に出す
    Transcribe {
        wav: PathBuf,
        #[arg(long, default_value = "kanaria-v1-q8")]
        model: String,
        /// 推論スレッド数
        #[arg(long, default_value_t = 4)]
        threads: i32,
        /// 計測用：同じ音声を指定回数認識し、処理時間を標準エラーに出す
        #[arg(long, default_value_t = 1, hide = true)]
        repeat: u32,
    },
    /// モデルを取得するだけ（VAD のモデルも取得する）
    Download { model_id: String },
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new(&cli.log_level))
        .with_writer(std::io::stderr)
        .init();
    let home = Home::resolve(cli.home.as_deref()).context("基準ディレクトリを決められません")?;

    match cli.command.unwrap_or(Command::Serve) {
        Command::Serve => bail!("serve はフェーズ1で実装します"),
        Command::Download { model_id } => {
            let preset = models::find_preset(&home, &model_id)?;
            ensure_downloaded(&home, &preset, true).await
        }
        Command::Transcribe {
            wav,
            model,
            threads,
            repeat,
        } => {
            let preset = models::find_preset(&home, &model)?;
            ensure_downloaded(&home, &preset, false).await?;
            transcribe(&home, &preset, &wav, threads, repeat).await
        }
    }
}

/// 手元にないファイルを取得する。`with_vad` なら VAD のモデルも取得する。
async fn ensure_downloaded(
    home: &Home,
    preset: &models::ModelPreset,
    with_vad: bool,
) -> Result<()> {
    let mut items = download::missing_items(home, preset);
    if with_vad {
        items.extend(download::vad_item(home));
    }
    if items.is_empty() {
        tracing::info!("{} は取得済みです", preset.id);
        return Ok(());
    }
    let cancel = CancellationToken::new();
    let c = cancel.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            c.cancel();
        }
    });
    let mut last_pct = u64::MAX;
    download::download_all(&items, &cancel, |p| {
        let pct = (p.received * 100).checked_div(p.total).unwrap_or(0);
        if pct != last_pct {
            last_pct = pct;
            eprint!(
                "\r取得中 {:>3}%  {:>7.1} / {:.1} MB  {}        ",
                pct,
                p.received as f64 / 1e6,
                p.total as f64 / 1e6,
                p.file
            );
        }
    })
    .await?;
    eprintln!();
    Ok(())
}

async fn transcribe(
    home: &Home,
    preset: &models::ModelPreset,
    wav: &Path,
    threads: i32,
    repeat: u32,
) -> Result<()> {
    let samples = audio::read_wav_16k_mono(wav)?;
    let audio_ms = samples.len() as u64 * 1000 / audio::SAMPLE_RATE as u64;
    let home = home.clone();
    let preset = preset.clone();
    // 認識は CPU を占有するので、非同期のランタイムの外で実行する
    tokio::task::spawn_blocking(move || -> Result<()> {
        let t = Instant::now();
        let eng = engine::create_engine(&home, &preset, threads)?;
        tracing::info!("モデルを読み込みました（{} ms）", t.elapsed().as_millis());
        for i in 0..repeat.max(1) {
            let tr = eng.transcribe(&samples)?;
            if i == 0 {
                println!("{}", tr.text);
            }
            eprintln!(
                "audio_ms={} decode_ms={} rtf={:.4}",
                audio_ms,
                tr.decode_ms,
                tr.decode_ms as f64 / audio_ms.max(1) as f64
            );
        }
        Ok(())
    })
    .await?
}
