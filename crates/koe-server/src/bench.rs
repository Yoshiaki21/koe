//! koe bench：CER（strict / flex）と RTF を測定する。

use std::fmt::Write as _;
use std::path::Path;

use anyhow::{Context, bail};
use koe_core::cer::{cer_counts, normalize_flex, normalize_strict};
use koe_core::paths::Home;
use koe_core::{audio, engine, models};

struct Row {
    model: String,
    file: String,
    audio_ms: u64,
    decode_ms: u64,
    strict: (usize, usize),
    flex: (usize, usize),
    reference: String,
    hypothesis: String,
}

fn rate(c: (usize, usize)) -> f64 {
    c.0 as f64 / c.1.max(1) as f64 * 100.0
}

fn csv_field(s: &str) -> String {
    if s.contains([',', '"', '\n']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

pub async fn run(
    home: &Home,
    dir: &Path,
    model_ids: &[String],
    threads: i32,
) -> anyhow::Result<()> {
    let mut cases = Vec::new();
    for entry in
        std::fs::read_dir(dir).with_context(|| format!("{} を読めません", dir.display()))?
    {
        let p = entry?.path();
        if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("wav")) {
            let txt = p.with_extension("txt");
            if txt.is_file() {
                cases.push((p, std::fs::read_to_string(txt)?.trim().to_string()));
            } else {
                tracing::warn!("正解テキストがないので飛ばします: {}", p.display());
            }
        }
    }
    cases.sort_by(|a, b| a.0.cmp(&b.0));
    if cases.is_empty() {
        bail!("{} に wav と同じ名前の txt の組がありません", dir.display());
    }

    let mut rows = Vec::new();
    for id in model_ids {
        let preset = models::find_preset(home, id)?;
        crate::ensure_downloaded(home, &preset, false).await?;
        let (h, p, c) = (home.clone(), preset.clone(), cases.clone());
        let mut part = tokio::task::spawn_blocking(move || -> anyhow::Result<Vec<Row>> {
            let eng = engine::create_engine(&h, &p, threads)?;
            // 初回は遅いので、計測の前に1回空打ちする
            if let Some((wav, _)) = c.first() {
                eng.transcribe(&audio::read_wav_16k_mono(wav)?)?;
            }
            let mut out = Vec::new();
            for (wav, reference) in &c {
                let samples = audio::read_wav_16k_mono(wav)?;
                let t = eng.transcribe(&samples)?;
                out.push(Row {
                    model: p.id.clone(),
                    file: wav
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned(),
                    audio_ms: samples.len() as u64 * 1000 / audio::SAMPLE_RATE as u64,
                    decode_ms: t.decode_ms,
                    strict: cer_counts(&normalize_strict(reference), &normalize_strict(&t.text)),
                    flex: cer_counts(&normalize_flex(reference), &normalize_flex(&t.text)),
                    reference: reference.clone(),
                    hypothesis: t.text,
                });
            }
            Ok(out)
        })
        .await??;
        rows.append(&mut part);
    }

    // Markdown の表
    let mut md = String::new();
    writeln!(
        md,
        "| モデル | ファイル | 音声(ms) | 処理(ms) | RTF | CER strict | CER flex |"
    )?;
    writeln!(md, "|---|---|---:|---:|---:|---:|---:|")?;
    for r in &rows {
        writeln!(
            md,
            "| {} | {} | {} | {} | {:.4} | {:.2}% | {:.2}% |",
            r.model,
            r.file,
            r.audio_ms,
            r.decode_ms,
            r.decode_ms as f64 / r.audio_ms.max(1) as f64,
            rate(r.strict),
            rate(r.flex)
        )?;
    }
    writeln!(md)?;
    writeln!(
        md,
        "| モデル | 件数 | CER strict | CER flex | RTF 平均 | RTF 中央値 |"
    )?;
    writeln!(md, "|---|---:|---:|---:|---:|---:|")?;
    for id in model_ids {
        let rs: Vec<&Row> = rows.iter().filter(|r| &r.model == id).collect();
        let sum = |f: fn(&Row) -> (usize, usize)| {
            rs.iter().fold((0, 0), |a, r| (a.0 + f(r).0, a.1 + f(r).1))
        };
        let mut rtfs: Vec<f64> = rs
            .iter()
            .map(|r| r.decode_ms as f64 / r.audio_ms.max(1) as f64)
            .collect();
        rtfs.sort_by(f64::total_cmp);
        let mean = rtfs.iter().sum::<f64>() / rtfs.len().max(1) as f64;
        let median = match rtfs.len() {
            0 => 0.0,
            n if n % 2 == 1 => rtfs[n / 2],
            n => (rtfs[n / 2 - 1] + rtfs[n / 2]) / 2.0,
        };
        writeln!(
            md,
            "| {id} | {} | {:.2}% | {:.2}% | {mean:.4} | {median:.4} |",
            rs.len(),
            rate(sum(|r| r.strict)),
            rate(sum(|r| r.flex))
        )?;
    }
    println!("{md}");

    // CSV（data/bench/日時.csv）
    let out_dir = home.data_dir().join("bench");
    std::fs::create_dir_all(&out_dir)?;
    let path = out_dir.join(format!(
        "{}.csv",
        chrono::Local::now().format("%Y%m%d-%H%M%S")
    ));
    let mut csv = String::from(
        "model,file,audio_ms,decode_ms,rtf,cer_strict,cer_flex,reference,hypothesis\n",
    );
    for r in &rows {
        writeln!(
            csv,
            "{},{},{},{},{:.5},{:.4},{:.4},{},{}",
            csv_field(&r.model),
            csv_field(&r.file),
            r.audio_ms,
            r.decode_ms,
            r.decode_ms as f64 / r.audio_ms.max(1) as f64,
            rate(r.strict) / 100.0,
            rate(r.flex) / 100.0,
            csv_field(&r.reference),
            csv_field(&r.hypothesis)
        )?;
    }
    std::fs::write(&path, csv)?;
    eprintln!("CSV を保存しました: {}", path.display());
    Ok(())
}
