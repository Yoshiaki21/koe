//! koe install-service：systemd のユーザーユニットを作る（Linux のみ。唯一の例外的な書き込み先）。

use koe_core::paths::Home;

#[cfg(target_os = "linux")]
pub fn install(home: &Home) -> anyhow::Result<()> {
    use anyhow::Context;
    let exe = std::env::current_exe()?;
    let config_home = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".config")))
        .context("ユーザーの設定ディレクトリが分かりません")?;
    let dir = config_home.join("systemd/user");
    std::fs::create_dir_all(&dir)?;
    let unit = format!(
        "[Unit]\nDescription=koe 日本語音声入力サーバ\nAfter=network.target sound.target\n\n\
         [Service]\nExecStart=\"{}\" serve --home \"{}\"\nRestart=on-failure\n\n\
         [Install]\nWantedBy=default.target\n",
        exe.display(),
        home.root().display()
    );
    let path = dir.join("koe.service");
    std::fs::write(&path, unit)?;
    println!("ユニットを作成しました: {}", path.display());
    println!("有効にするには: systemctl --user daemon-reload && systemctl --user enable --now koe");
    Ok(())
}

#[cfg(not(target_os = "linux"))]
pub fn install(_home: &Home) -> anyhow::Result<()> {
    anyhow::bail!("install-service は Linux でのみ使えます")
}
