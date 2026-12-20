//! koe：日本語音声入力サーバ（バイナリ）。

mod admin;
mod api;
mod auth;
mod bench;
mod error;
mod files;
mod logging;
mod models;
mod server;
mod service;
mod state;
mod web;

use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use koe_core::{audio, config, download, engine, paths::Home};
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
    Serve {
        /// 待ち受けるアドレス（config.toml の server.bind より優先。コンテナで使う）
        #[arg(long, env = "KOE_BIND")]
        bind: Option<String>,
        /// 待ち受けるポート（config.toml の server.port より優先）
        #[arg(long, env = "KOE_PORT")]
        port: Option<u16>,
    },
    /// 音声ファイル（wav、mp3、flac、ogg、m4a など）を認識して標準出力に出す。長いファイルは発話ごとに区切る
    Transcribe {
        file: PathBuf,
        /// モデル（既定：config.toml の model.active）
        #[arg(long)]
        model: Option<String>,
        /// 推論スレッド数（既定：config.toml の model.num_threads）
        #[arg(long)]
        threads: Option<i32>,
        /// 出力の形式：text（発話ごとに1行）、srt（字幕）、tsv（開始秒・終了秒・テキスト）
        #[arg(long, default_value = "text", value_parser = ["text", "srt", "tsv"])]
        format: String,
        /// 置換ルール（config.toml の postprocess）を適用する
        #[arg(long)]
        postprocess: bool,
        /// 計測用：同じ音声を指定回数認識し、処理時間を標準エラーに出す（短いファイルだけ）
        #[arg(long, default_value_t = 1, hide = true)]
        repeat: u32,
    },
    /// CER と RTF を測定して表で出す（<dir>/*.wav と同じ名前の *.txt）
    Bench {
        dir: PathBuf,
        /// 測るモデル（複数指定可。既定：config.toml の model.active）
        #[arg(long = "model", num_args = 1..)]
        models: Vec<String>,
        #[arg(long)]
        threads: Option<i32>,
    },
    /// モデルを取得するだけ（VAD のモデルも取得する）
    Download { model_id: String },
    /// systemd のユーザーユニットを作る（Linux のみ）
    InstallService,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let home = Home::resolve(cli.home.as_deref()).context("基準ディレクトリを決められません")?;
    // デプロイ対応で変更：bind と port を引数・環境変数で上書きできるようにした（コンテナで config.toml を書き換えずに済むように）
    let command = cli.command.unwrap_or_else(|| Command::Serve {
        bind: std::env::var("KOE_BIND").ok().filter(|v| !v.is_empty()),
        port: std::env::var("KOE_PORT").ok().and_then(|v| v.parse().ok()),
    });
    if let Command::Serve { bind, port } = command {
        return server::serve(home, &cli.log_level, bind, port).await;
    }
    logging::init_stderr(&cli.log_level);

    match command {
        Command::Serve { .. } => unreachable!(),
        Command::Download { model_id } => {
            let preset = koe_core::models::find_preset(&home, &model_id)?;
            ensure_downloaded(&home, &preset, true).await
        }
        Command::Transcribe {
            file,
            model,
            threads,
            format,
            postprocess,
            repeat,
        } => {
            let cfg = config::load_or_create(&home.config_file())?;
            let preset = koe_core::models::find_preset(
                &home,
                model.as_deref().unwrap_or(&cfg.model.active),
            )?;
            let threads = threads.unwrap_or(cfg.model.num_threads);
            let opts = TranscribeOpts {
                threads,
                repeat,
                format,
                postprocess: postprocess.then_some(cfg.postprocess.replacements.clone()),
                vad: cfg.vad.clone(),
            };
            // 長いファイル（または長さが分からないファイル）は VAD で区切るので、VAD のモデルも要る
            let whole = fits_whole(&file);
            ensure_downloaded(&home, &preset, !whole).await?;
            transcribe(&home, &preset, &file, whole, opts).await
        }
        Command::Bench {
            dir,
            models,
            threads,
        } => {
            let cfg = config::load_or_create(&home.config_file())?;
            let models = if models.is_empty() {
                vec![cfg.model.active.clone()]
            } else {
                models
            };
            bench::run(
                &home,
                &dir,
                &models,
                threads.unwrap_or(cfg.model.num_threads),
            )
            .await
        }
        Command::InstallService => service::install(&home),
    }
}

/// 手元にないファイルを取得する。`with_vad` なら VAD のモデルも取得する。
pub(crate) async fn ensure_downloaded(
    home: &Home,
    preset: &koe_core::models::ModelPreset,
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

/// 一度に認識する長さの上限（Kanaria の入力上限 約60秒より短く）
const WHOLE_MAX_MS: u64 = 55_000;

/// ファイル全体を一度に認識できるか（短いファイル）。フェーズ0の確認と同じ経路を保つため、短いものは区切らない
fn fits_whole(path: &Path) -> bool {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase());
    std::fs::File::open(path)
        .ok()
        .and_then(|f| audio::AudioStream::open(Box::new(f), ext.as_deref()).ok())
        .and_then(|s| s.info.duration_ms)
        .is_some_and(|ms| ms <= WHOLE_MAX_MS)
}

struct TranscribeOpts {
    threads: i32,
    repeat: u32,
    format: String,
    postprocess: Option<Vec<koe_core::postprocess::ReplaceRule>>,
    vad: config::VadConfig,
}

// 音声ファイル対応で変更：wav 以外の形式と、VAD で区切った長いファイルの認識、出力の形式を足した
async fn transcribe(
    home: &Home,
    preset: &koe_core::models::ModelPreset,
    path: &Path,
    whole: bool,
    opts: TranscribeOpts,
) -> Result<()> {
    let home = home.clone();
    let preset = preset.clone();
    let path = path.to_path_buf();
    // 認識は CPU を占有するので、非同期のランタイムの外で実行する
    tokio::task::spawn_blocking(move || -> Result<()> {
        let pp =
            koe_core::postprocess::PostProcessor::new(opts.postprocess.as_deref().unwrap_or(&[]))?;
        let t = Instant::now();
        let eng = engine::create_engine(&home, &preset, opts.threads)?;
        tracing::info!("モデルを読み込みました（{} ms）", t.elapsed().as_millis());
        let mut out = Output::new(&opts.format);
        if whole {
            let samples = audio::read_audio_16k_mono(&path)?;
            let audio_ms = samples.len() as u64 * 1000 / audio::SAMPLE_RATE as u64;
            for i in 0..opts.repeat.max(1) {
                let tr = eng.transcribe(&samples)?;
                if i == 0 {
                    out.push(0, audio_ms, &pp.apply(&tr.text));
                }
                eprintln!(
                    "audio_ms={} decode_ms={} rtf={:.4}",
                    audio_ms,
                    tr.decode_ms,
                    tr.decode_ms as f64 / audio_ms.max(1) as f64
                );
            }
        } else {
            let vad_model = koe_core::models::vad_model_path(&home);
            let started = Instant::now();
            let mut decode_ms = 0u64;
            let mut failed = None;
            let total = koe_core::longform::split_file(&path, &vad_model, &opts.vad, |ev| {
                match ev {
                    koe_core::longform::LongformEvent::Info(i) => {
                        if let Some(d) = i.duration_ms {
                            eprintln!("長さ {}。発話ごとに区切って認識します", fmt_dur(d));
                        }
                    }
                    koe_core::longform::LongformEvent::Progress { position_ms } => {
                        eprint!("\r{} まで処理しました   ", fmt_dur(position_ms));
                    }
                    koe_core::longform::LongformEvent::Piece(p) => match eng.transcribe(&p.samples)
                    {
                        Ok(tr) => {
                            decode_ms += tr.decode_ms;
                            out.push(p.start_ms, p.end_ms, &pp.apply(&tr.text));
                        }
                        Err(e) => {
                            failed = Some(e);
                            return false;
                        }
                    },
                }
                true
            })?;
            eprintln!();
            if let Some(e) = failed {
                return Err(e.into());
            }
            let elapsed = started.elapsed().as_millis() as u64;
            eprintln!(
                "audio_ms={total} segments={} decode_ms={decode_ms} elapsed_ms={elapsed} rtf={:.4}",
                out.count,
                elapsed as f64 / total.max(1) as f64
            );
        }
        out.finish();
        Ok(())
    })
    .await?
}

fn fmt_dur(ms: u64) -> String {
    let s = ms / 1000;
    format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

/// 結果を形式に合わせて標準出力に出す（届いた順にすぐ出す）
struct Output {
    format: String,
    count: usize,
}

impl Output {
    fn new(format: &str) -> Self {
        Self {
            format: format.to_string(),
            count: 0,
        }
    }

    fn push(&mut self, start_ms: u64, end_ms: u64, text: &str) {
        if text.trim().is_empty() {
            return;
        }
        self.count += 1;
        match self.format.as_str() {
            "srt" => print!(
                "{}",
                koe_core::longform::srt_entry(self.count, start_ms, end_ms, text)
            ),
            "tsv" => println!(
                "{:.2}\t{:.2}\t{text}",
                start_ms as f64 / 1000.0,
                end_ms as f64 / 1000.0
            ),
            _ => println!("{text}"),
        }
    }

    fn finish(&self) {
        if self.count == 0 {
            eprintln!("認識できた発話はありませんでした");
        }
    }
}
