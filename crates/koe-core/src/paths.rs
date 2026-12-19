//! ポータブル構成の基準ディレクトリ。実行時に読み書きするファイルはすべてこの配下に置く。

use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct Home {
    root: PathBuf,
}

impl Home {
    /// `override_dir` が指定されていればそれを、なければ実行ファイルの親ディレクトリを基準にする。
    pub fn resolve(override_dir: Option<&Path>) -> std::io::Result<Self> {
        let root = match override_dir {
            Some(dir) => dir.to_path_buf(),
            None => {
                let exe = std::env::current_exe()?;
                exe.parent().map(Path::to_path_buf).ok_or_else(|| {
                    std::io::Error::other("実行ファイルの親ディレクトリが不明です")
                })?
            }
        };
        Ok(Self { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn models_dir(&self) -> PathBuf {
        self.root.join("models")
    }
    pub fn data_dir(&self) -> PathBuf {
        self.root.join("data")
    }
    pub fn logs_dir(&self) -> PathBuf {
        self.root.join("logs")
    }
    pub fn config_file(&self) -> PathBuf {
        self.root.join("config.toml")
    }
    /// モデルのプリセットの上書きファイル
    pub fn models_override_file(&self) -> PathBuf {
        self.root.join("models.toml")
    }
}
