//! config.toml の読み込みと書き戻し。書き戻しは toml_edit で行い、手で書いたコメントを消さない。

use std::path::Path;

use serde::{Deserialize, Serialize};
use toml_edit::DocumentMut;

use crate::postprocess::{PostProcessor, ReplaceRule};

/// 初回起動時に生成する config.toml（仕様 6.1 の既定値）
pub const DEFAULT_CONFIG_TOML: &str = r#"[server]
bind = "127.0.0.1"       # LAN からも使うなら "0.0.0.0"
port = 18790

[model]
active = "kanaria-v1-q8" # 起動時にロードするモデル（state.json の値を優先）
autoload = true
num_threads = 4          # 推論スレッド数（4 程度で頭打ち）

[vad]
threshold = 0.5
min_silence_ms = 500     # この長さの無音で発話の終わりとみなす
min_speech_ms = 250      # これより短い発話は捨てる
max_utterance_sec = 30   # これを超えたら強制的に区切る（Kanaria の入力上限は約60秒）
pre_roll_ms = 400        # 発話の始まりの前に含める音声（min_silence_ms より短くする）

[postprocess]
replacements = [         # 上から順に適用する。regex = true なら正規表現として扱う
  # { from = "くろーど", to = "Claude", regex = false },
]

[capture]                # サーバ側で録音するときのデバイス（WebUI の設定タブで選ぶ。空なら既定）
mic_device = ""
loopback_device = ""     # 再生中の音声（既定は既定の出力に追従）

[browser_audio]          # WebUI からマイクを取得するときの既定値（WebUI で切り替え可能）
echo_cancellation = false
noise_suppression = true
auto_gain_control = true

[debug]
save_history = false
save_recordings = false
log_transcripts = false

[auth]
allow_localhost_without_login = true
"#;

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("config.toml を読み書きできません: {0}")]
    Io(#[from] std::io::Error),
    #[error("config.toml の形式が正しくありません: {0}")]
    Parse(String),
    #[error("設定値が正しくありません: {0}")]
    Invalid(String),
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Config {
    pub server: ServerConfig,
    pub model: ModelConfig,
    pub vad: VadConfig,
    pub postprocess: PostprocessConfig,
    pub capture: CaptureConfig,
    pub browser_audio: BrowserAudioConfig,
    pub debug: DebugConfig,
    pub auth: AuthConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ServerConfig {
    pub bind: String,
    pub port: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ModelConfig {
    pub active: String,
    pub autoload: bool,
    pub num_threads: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct VadConfig {
    pub threshold: f32,
    pub min_silence_ms: u32,
    pub min_speech_ms: u32,
    pub max_utterance_sec: u32,
    pub pre_roll_ms: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct PostprocessConfig {
    pub replacements: Vec<ReplaceRule>,
}

/// サーバ側で録音するデバイス（cpal のデバイス ID。空なら既定）
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct CaptureConfig {
    pub mic_device: String,
    pub loopback_device: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct BrowserAudioConfig {
    pub echo_cancellation: bool,
    pub noise_suppression: bool,
    pub auto_gain_control: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct DebugConfig {
    pub save_history: bool,
    pub save_recordings: bool,
    pub log_transcripts: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AuthConfig {
    pub allow_localhost_without_login: bool,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            bind: "127.0.0.1".into(),
            port: 18790,
        }
    }
}
impl Default for ModelConfig {
    fn default() -> Self {
        Self {
            active: "kanaria-v1-q8".into(),
            autoload: true,
            num_threads: 4,
        }
    }
}
impl Default for VadConfig {
    fn default() -> Self {
        Self {
            threshold: 0.5,
            min_silence_ms: 500,
            min_speech_ms: 250,
            max_utterance_sec: 30,
            // VAD の調整で 200 から変更：小さい声や柔らかい語頭で頭が欠けていたため（testdata での計測）
            pre_roll_ms: 400,
        }
    }
}
impl Default for BrowserAudioConfig {
    fn default() -> Self {
        Self {
            echo_cancellation: false,
            noise_suppression: true,
            auto_gain_control: true,
        }
    }
}
impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            allow_localhost_without_login: true,
        }
    }
}
impl Config {
    /// 値の範囲と置換ルールを確かめる
    pub fn validate(&self) -> Result<(), ConfigError> {
        let inv = |m: &str| Err(ConfigError::Invalid(m.to_string()));
        if self.server.bind.parse::<std::net::IpAddr>().is_err() {
            return inv("server.bind は IP アドレスで指定してください");
        }
        if self.server.port == 0 {
            return inv("server.port が 0 です");
        }
        if !(1..=64).contains(&self.model.num_threads) {
            return inv("model.num_threads は 1〜64 で指定してください");
        }
        if !(0.01..=0.99).contains(&self.vad.threshold) {
            return inv("vad.threshold は 0.01〜0.99 で指定してください");
        }
        if !(1..=55).contains(&self.vad.max_utterance_sec) {
            return inv("vad.max_utterance_sec は 1〜55 で指定してください");
        }
        if self.vad.min_silence_ms > 10_000 || self.vad.min_speech_ms > 10_000 {
            return inv("vad の時間は 10000ms 以下で指定してください");
        }
        if self.vad.pre_roll_ms > 2000 {
            return inv("vad.pre_roll_ms は 2000 以下で指定してください");
        }
        PostProcessor::new(&self.postprocess.replacements)
            .map_err(|e| ConfigError::Invalid(e.to_string()))?;
        Ok(())
    }
}

/// config.toml を読む。なければ既定値で生成する。
pub fn load_or_create(path: &Path) -> Result<Config, ConfigError> {
    if !path.is_file() {
        std::fs::write(path, DEFAULT_CONFIG_TOML)?;
        tracing::info!("config.toml を生成しました: {}", path.display());
    }
    let text = std::fs::read_to_string(path)?;
    let cfg: Config = toml::from_str(&text).map_err(|e| ConfigError::Parse(e.to_string()))?;
    cfg.validate()?;
    Ok(cfg)
}

/// `old` から `new` へ変わった値だけを、config.toml に書き戻す（コメントや並びは残す）
pub fn save_changes(path: &Path, old: &Config, new: &Config) -> Result<(), ConfigError> {
    let text = if path.is_file() {
        std::fs::read_to_string(path)?
    } else {
        DEFAULT_CONFIG_TOML.to_string()
    };
    let updated = apply_changes(&text, old, new)?;
    // 途中で壊れたファイルを残さないよう、一時ファイルに書いてから置き換える
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, updated)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// 文書のテキストに変更を適用したものを返す
pub fn apply_changes(text: &str, old: &Config, new: &Config) -> Result<String, ConfigError> {
    let mut doc: DocumentMut = text
        .parse()
        .map_err(|e: toml_edit::TomlError| ConfigError::Parse(e.to_string()))?;
    let to_table = |c: &Config| -> Result<toml::Table, ConfigError> {
        toml::Table::try_from(c).map_err(|e| ConfigError::Parse(e.to_string()))
    };
    let (old_t, new_t) = (to_table(old)?, to_table(new)?);

    for (section, new_sec) in &new_t {
        let Some(new_sec) = new_sec.as_table() else {
            continue;
        };
        let old_sec = old_t.get(section).and_then(|v| v.as_table());
        for (key, new_val) in new_sec {
            if old_sec.and_then(|s| s.get(key)) == Some(new_val) {
                continue;
            }
            set_value(&mut doc, section, key, new_val);
        }
    }
    Ok(doc.to_string())
}

/// 既存の値の前後の装飾（空白・行末コメント）を残したまま値を差し替える
fn set_value(doc: &mut DocumentMut, section: &str, key: &str, val: &toml::Value) {
    let root = doc.as_table_mut();
    if !root.contains_key(section) {
        root.insert(section, toml_edit::table());
    }
    let Some(table) = root.get_mut(section).and_then(|t| t.as_table_like_mut()) else {
        return;
    };
    let mut new_val = to_edit_value(val);
    if let toml_edit::Value::Array(arr) = &mut new_val
        && arr.iter().any(|v| v.is_inline_table())
    {
        // 表の配列は1行に1つずつ並べる
        for v in arr.iter_mut() {
            v.decor_mut().set_prefix("\n  ");
            v.decor_mut().set_suffix("");
        }
        arr.set_trailing_comma(true);
        arr.set_trailing("\n");
    }
    match table.get_mut(key).and_then(|i| i.as_value_mut()) {
        Some(existing) => {
            // 配列の `[` の直後にある同じ行のコメントは配列の中身として保持されているので、引き継ぐ
            if let (toml_edit::Value::Array(old_arr), toml_edit::Value::Array(new_arr)) =
                (&*existing, &mut new_val)
            {
                carry_array_head_comment(old_arr, new_arr);
            }
            let decor = existing.decor().clone();
            *existing = new_val;
            *existing.decor_mut() = decor;
        }
        None => {
            table.insert(key, toml_edit::Item::Value(new_val));
        }
    }
}

fn carry_array_head_comment(old: &toml_edit::Array, new: &mut toml_edit::Array) {
    let raw = if old.is_empty() {
        old.trailing().as_str()
    } else {
        old.get(0)
            .and_then(|v| v.decor().prefix())
            .and_then(|p| p.as_str())
    };
    let Some(raw) = raw else { return };
    let head = raw.split('\n').next().unwrap_or("");
    if !head.contains('#') {
        return;
    }
    if new.is_empty() {
        new.set_trailing(format!("{head}\n"));
    } else if let Some(first) = new.get_mut(0) {
        let prefix = first
            .decor()
            .prefix()
            .and_then(|p| p.as_str())
            .unwrap_or("")
            .to_string();
        first.decor_mut().set_prefix(format!("{head}{prefix}"));
    }
}

fn to_edit_value(v: &toml::Value) -> toml_edit::Value {
    match v {
        toml::Value::String(s) => s.as_str().into(),
        toml::Value::Integer(i) => (*i).into(),
        toml::Value::Float(f) => {
            // f32 由来の誤差（0.6000000238 など）を丸めて書く
            let rounded: f64 = format!("{:.6}", f).parse().unwrap_or(*f);
            rounded.into()
        }
        toml::Value::Boolean(b) => (*b).into(),
        toml::Value::Datetime(d) => d.to_string().into(),
        toml::Value::Array(a) => {
            let mut arr = toml_edit::Array::new();
            for x in a {
                arr.push(to_edit_value(x));
            }
            toml_edit::Value::Array(arr)
        }
        toml::Value::Table(t) => {
            let mut it = toml_edit::InlineTable::new();
            for (k, x) in t {
                it.insert(k, to_edit_value(x));
            }
            it.fmt();
            toml_edit::Value::InlineTable(it)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_text_matches_default_struct() {
        let cfg: Config = toml::from_str(DEFAULT_CONFIG_TOML).unwrap();
        assert_eq!(cfg, Config::default());
        cfg.validate().unwrap();
    }

    #[test]
    fn save_keeps_comments() {
        let old = Config::default();
        let mut new = old.clone();
        new.vad.min_silence_ms = 800;
        new.vad.threshold = 0.6;
        new.postprocess.replacements = vec![ReplaceRule {
            from: "くろーど".into(),
            to: "Claude".into(),
            regex: false,
        }];
        let out = apply_changes(DEFAULT_CONFIG_TOML, &old, &new).unwrap();
        assert!(out.contains("min_silence_ms = 800     # この長さの無音で発話の終わりとみなす"));
        assert!(out.contains("threshold = 0.6\n"));
        assert!(out.contains("# LAN からも使うなら"));
        assert!(out.contains("replacements = [         # 上から順に適用する"));
        let back: Config = toml::from_str(&out).unwrap();
        assert_eq!(back, new);
    }
}
