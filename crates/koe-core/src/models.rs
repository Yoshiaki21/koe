//! モデルのプリセット（models.toml）と、手元のファイルの状態。

use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::paths::Home;

const DEFAULT_MODELS_TOML: &str = include_str!("../models.toml");

/// silero VAD の取得元（sherpa-onnx 公式の配布先）
pub const VAD_URL: &str =
    "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/silero_vad.onnx";

#[derive(Debug, thiserror::Error)]
pub enum ModelError {
    #[error("models.toml を読めません: {0}")]
    Io(#[from] std::io::Error),
    #[error("models.toml の形式が正しくありません: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("モデル {0} はプリセットにありません")]
    Unknown(String),
}

#[derive(Debug, Clone, Deserialize)]
pub struct ModelPreset {
    pub id: String,
    pub name: String,
    pub engine: String,
    pub repo: String,
    pub revision: String,
    pub files: Vec<String>,
    pub encoder: String,
}

#[derive(Debug, Deserialize)]
struct ModelsFile {
    model: Vec<ModelPreset>,
}

impl ModelPreset {
    /// このモデルのファイルを置くディレクトリ：models/{repo}/{revision}
    pub fn dir(&self, home: &Home) -> PathBuf {
        home.models_dir().join(&self.repo).join(&self.revision)
    }

    pub fn file_path(&self, home: &Home, rel: &str) -> PathBuf {
        self.dir(home).join(rel)
    }

    pub fn url(&self, rel: &str) -> String {
        format!(
            "https://huggingface.co/{}/resolve/{}/{}",
            self.repo, self.revision, rel
        )
    }

    /// 同じディレクトリにある指定名のファイル（encoder と同じ階層の decoder.onnx など）
    pub fn sibling(&self, home: &Home, name: &str) -> PathBuf {
        let enc = self.file_path(home, &self.encoder);
        enc.parent().unwrap_or(Path::new(".")).join(name)
    }

    /// 必要なファイルがすべて手元にあるか
    pub fn is_downloaded(&self, home: &Home) -> bool {
        self.files.iter().all(|f| self.file_path(home, f).is_file())
    }
}

/// プリセットの一覧を読む（上書きファイルがあればそちらを優先）
pub fn load_presets(home: &Home) -> Result<Vec<ModelPreset>, ModelError> {
    let path = home.models_override_file();
    let text = if path.is_file() {
        std::fs::read_to_string(path)?
    } else {
        DEFAULT_MODELS_TOML.to_string()
    };
    Ok(toml::from_str::<ModelsFile>(&text)?.model)
}

pub fn find_preset(home: &Home, id: &str) -> Result<ModelPreset, ModelError> {
    load_presets(home)?
        .into_iter()
        .find(|m| m.id == id)
        .ok_or_else(|| ModelError::Unknown(id.to_string()))
}

pub fn vad_model_path(home: &Home) -> PathBuf {
    home.models_dir().join("vad").join("silero_vad.onnx")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_presets_parse() {
        let m: ModelsFile = toml::from_str(DEFAULT_MODELS_TOML).unwrap();
        assert_eq!(m.model.len(), 2);
        assert_eq!(m.model[0].id, "kanaria-v1-q8");
    }
}
