//! 認証：クライアントトークン、管理者のパスワードとセッション、localhost の判定。
//!
//! トークンの形式は FusenRust に合わせる：`Authorization: Bearer <token>`、
//! トークンは「接頭辞 + 32 バイトの乱数の 16 進表記」、保存するのは SHA-256 の 16 進表記だけ。
//! 接頭辞は FusenRust の `fsn_` に対して `koe_` とする。

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use argon2::Argon2;
use argon2::password_hash::{PasswordHasher, PasswordVerifier};
use axum::http::{HeaderMap, header};
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const TOKEN_PREFIX: &str = "koe_";
pub const SESSION_COOKIE: &str = "koe_session";
const SESSION_TTL: Duration = Duration::from_secs(12 * 60 * 60);
pub const MIN_PASSWORD_LEN: usize = 8;
/// 環境変数で渡す管理用パスワードの最短の長さ（インターネットに公開する構成で使うため長めにする）
pub const MIN_ENV_PASSWORD_LEN: usize = 12;

fn random_hex(bytes: usize) -> anyhow::Result<String> {
    let mut b = vec![0u8; bytes];
    getrandom::fill(&mut b).map_err(|e| anyhow::anyhow!("乱数を作れません: {e}"))?;
    Ok(hex::encode(b))
}

pub fn token_hash(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

/// 長さが同じなら、内容によらず同じ時間で比較する
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn write_json_atomic<T: Serialize>(path: &std::path::Path, value: &T) -> anyhow::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(value)?)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

// ----------------------------------------------------------------------
// クライアントトークン（data/tokens.json）
// ----------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenEntry {
    pub id: String,
    pub name: String,
    /// SHA-256 の 16 進表記（平文は保存しない）
    pub hash: String,
    pub created_at: DateTime<Local>,
    pub last_used_at: Option<DateTime<Local>>,
}

/// 一覧で返す情報（ハッシュは返さない）
#[derive(Debug, Clone, Serialize)]
pub struct TokenInfo {
    pub id: String,
    pub name: String,
    pub created_at: DateTime<Local>,
    pub last_used_at: Option<DateTime<Local>>,
}

pub struct TokenStore {
    path: PathBuf,
    entries: Mutex<Vec<TokenEntry>>,
}

impl TokenStore {
    pub fn load(path: PathBuf) -> anyhow::Result<Self> {
        let entries = if path.is_file() {
            serde_json::from_slice(&std::fs::read(&path)?)?
        } else {
            Vec::new()
        };
        Ok(Self {
            path,
            entries: Mutex::new(entries),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<TokenEntry>> {
        self.entries.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 発行して `(ID, 平文のトークン)` を返す。平文はここでしか得られない
    pub fn create(&self, name: &str) -> anyhow::Result<(TokenInfo, String)> {
        let token = format!("{TOKEN_PREFIX}{}", random_hex(32)?);
        let entry = TokenEntry {
            id: uuid::Uuid::now_v7().to_string(),
            name: name.to_string(),
            hash: token_hash(&token),
            created_at: Local::now(),
            last_used_at: None,
        };
        let info = TokenInfo {
            id: entry.id.clone(),
            name: entry.name.clone(),
            created_at: entry.created_at,
            last_used_at: None,
        };
        let mut l = self.lock();
        l.push(entry);
        write_json_atomic(&self.path, &*l)?;
        Ok((info, token))
    }

    pub fn list(&self) -> Vec<TokenInfo> {
        self.lock()
            .iter()
            .map(|e| TokenInfo {
                id: e.id.clone(),
                name: e.name.clone(),
                created_at: e.created_at,
                last_used_at: e.last_used_at,
            })
            .collect()
    }

    /// 無効化する（一覧から削除する）。見つかれば true
    pub fn revoke(&self, id: &str) -> anyhow::Result<bool> {
        let mut l = self.lock();
        let before = l.len();
        l.retain(|e| e.id != id);
        if l.len() == before {
            return Ok(false);
        }
        write_json_atomic(&self.path, &*l)?;
        Ok(true)
    }

    /// トークンを確かめ、正しければ ID を返す。最終使用日時も更新する
    pub fn verify(&self, token: &str) -> Option<String> {
        let h = token_hash(token);
        let mut l = self.lock();
        // すべてのエントリと定数時間で比較する（一致した位置で早く抜けない）
        let mut found = None;
        for (i, e) in l.iter().enumerate() {
            if constant_time_eq(e.hash.as_bytes(), h.as_bytes()) {
                found = Some(i);
            }
        }
        let i = found?;
        l[i].last_used_at = Some(Local::now());
        let id = l[i].id.clone();
        if let Err(e) = write_json_atomic(&self.path, &*l) {
            tracing::warn!("tokens.json を更新できません: {e}");
        }
        Some(id)
    }
}

// ----------------------------------------------------------------------
// 管理者（data/admin.json）とセッション（メモリ上）
// ----------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct AdminFile {
    /// argon2 の PHC 文字列
    password_hash: Option<String>,
}

pub struct AdminAuth {
    path: PathBuf,
    file: Mutex<AdminFile>,
    /// 環境変数 KOE_ADMIN_PASSWORD のパスワード（argon2 のハッシュ。メモリ上だけ）。あれば admin.json より優先
    env_hash: Option<String>,
    /// true なら admin.json のパスワードを使わない（管理はパスワード必須のモードで、環境変数だけを使う）
    env_only: bool,
    sessions: Mutex<HashMap<String, Instant>>,
    /// ログインの照合を1つずつにする（失敗時の待ち時間の間も持ち続ける）
    pub login_lock: tokio::sync::Mutex<()>,
}

impl AdminAuth {
    pub fn load(path: PathBuf) -> anyhow::Result<Self> {
        let file = if path.is_file() {
            serde_json::from_slice(&std::fs::read(&path)?)?
        } else {
            AdminFile::default()
        };
        Ok(Self {
            path,
            file: Mutex::new(file),
            env_hash: None,
            env_only: false,
            sessions: Mutex::new(HashMap::new()),
            login_lock: tokio::sync::Mutex::new(()),
        })
    }

    /// デプロイ対応で追加：環境変数のパスワードを使う（`env_only` なら admin.json のパスワードは無視する）
    pub fn use_env_password(
        &mut self,
        password: Option<&str>,
        env_only: bool,
    ) -> anyhow::Result<()> {
        self.env_only = env_only;
        if let Some(pw) = password {
            if pw.chars().count() < MIN_ENV_PASSWORD_LEN {
                anyhow::bail!(
                    "KOE_ADMIN_PASSWORD は {MIN_ENV_PASSWORD_LEN} 文字以上にしてください（インターネットに公開することがあるため）"
                );
            }
            let hash = Argon2::default()
                .hash_password(pw.as_bytes())
                .map_err(|e| anyhow::anyhow!("パスワードをハッシュ化できません: {e}"))?
                .to_string();
            self.env_hash = Some(hash);
        }
        Ok(())
    }

    /// パスワードが環境変数で決まっているか（WebUI から変えられない）
    pub fn password_fixed(&self) -> bool {
        self.env_hash.is_some() || self.env_only
    }

    /// 今使うパスワードのハッシュ
    fn current_hash(&self) -> Option<String> {
        if let Some(h) = &self.env_hash {
            return Some(h.clone());
        }
        if self.env_only {
            return None;
        }
        self.file
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .password_hash
            .clone()
    }

    pub fn password_set(&self) -> bool {
        self.current_hash().is_some()
    }

    /// パスワードを確かめる（CPU を使うので spawn_blocking から呼ぶ）
    pub fn verify_password(&self, password: &str) -> bool {
        let Some(hash) = self.current_hash() else {
            return false;
        };
        Argon2::default()
            .verify_password(password.as_bytes(), hash.as_str())
            .is_ok()
    }

    /// パスワードを設定する（CPU を使うので spawn_blocking から呼ぶ）。既存のセッションは消す
    pub fn set_password(&self, password: &str) -> anyhow::Result<()> {
        let hash = Argon2::default()
            .hash_password(password.as_bytes())
            .map_err(|e| anyhow::anyhow!("パスワードをハッシュ化できません: {e}"))?
            .to_string();
        let mut f = self.file.lock().unwrap_or_else(|e| e.into_inner());
        f.password_hash = Some(hash);
        write_json_atomic(&self.path, &*f)?;
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        Ok(())
    }

    pub fn create_session(&self) -> anyhow::Result<String> {
        let sid = random_hex(32)?;
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(sid.clone(), Instant::now() + SESSION_TTL);
        Ok(sid)
    }

    pub fn remove_session(&self, sid: &str) {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(sid);
    }

    /// Cookie のセッションが有効か。有効なら期限を延ばす
    pub fn session_valid(&self, headers: &HeaderMap) -> bool {
        let Some(sid) = cookie_value(headers, SESSION_COOKIE) else {
            return false;
        };
        let mut s = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        s.retain(|_, exp| *exp > now);
        match s.get_mut(&sid) {
            Some(exp) => {
                *exp = now + SESSION_TTL;
                true
            }
            None => false,
        }
    }
}

pub fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.to_string())
}

/// `secure` なら https でだけ送る Cookie にする（https の中継の後ろで動くとき）
pub fn session_cookie(sid: &str, secure: bool) -> String {
    format!(
        "{SESSION_COOKIE}={sid}; HttpOnly; SameSite=Strict; Path=/; Max-Age={}{}",
        SESSION_TTL.as_secs(),
        if secure { "; Secure" } else { "" }
    )
}

/// https の中継（Caddy など）を通ったリクエストか（X-Forwarded-Proto: https）
pub fn via_https(headers: &HeaderMap) -> bool {
    headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("https"))
}

pub fn clear_session_cookie() -> String {
    format!("{SESSION_COOKIE}=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0")
}

// ----------------------------------------------------------------------
// リクエストの判定
// ----------------------------------------------------------------------

/// `Authorization: Bearer <token>` または `?token=` のトークン
pub fn presented_token(headers: &HeaderMap, query: Option<&str>) -> Option<String> {
    let from_header = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string);
    from_header.or_else(|| {
        query?
            .split('&')
            .filter_map(|kv| kv.split_once('='))
            .find(|(k, _)| *k == "token")
            .map(|(_, v)| v.to_string())
            .filter(|t| !t.is_empty())
    })
}

fn host_name(hostport: &str) -> &str {
    if let Some(rest) = hostport.strip_prefix('[') {
        // [::1]:18790
        return rest.split(']').next().unwrap_or("");
    }
    hostport.split(':').next().unwrap_or("")
}

fn is_loopback_name(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n == "localhost" || n == "::1" || n.starts_with("127.")
}

fn origin_hostport(headers: &HeaderMap) -> Option<Option<String>> {
    let origin = headers.get(header::ORIGIN)?;
    let s = origin.to_str().ok()?;
    Some(s.split_once("://").map(|(_, hp)| hp.to_ascii_lowercase()))
}

/// Origin がない、または Host と同じなら true（他のサイトからのリクエストを拒むため）
pub fn same_origin(headers: &HeaderMap) -> bool {
    match origin_hostport(headers) {
        None => true,
        Some(None) => false,
        Some(Some(o)) => headers
            .get(header::HOST)
            .and_then(|h| h.to_str().ok())
            .is_some_and(|h| h.eq_ignore_ascii_case(&o)),
    }
}

/// localhost からのアクセスか。接続元だけでなく Host と Origin も確かめる
/// （DNS リバインディングや、ブラウザで開いた他のサイトからの操作を防ぐため）
pub fn is_local_request(addr: &SocketAddr, headers: &HeaderMap) -> bool {
    if !addr.ip().to_canonical().is_loopback() {
        return false;
    }
    let host_ok = headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .is_some_and(|h| is_loopback_name(host_name(h)));
    let origin_ok = match origin_hostport(headers) {
        None => true,
        Some(None) => false,
        Some(Some(o)) => is_loopback_name(host_name(&o)),
    };
    host_ok && origin_ok && same_origin(headers)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn headers(host: &str, origin: Option<&str>) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(header::HOST, HeaderValue::from_str(host).unwrap());
        if let Some(o) = origin {
            h.insert(header::ORIGIN, HeaderValue::from_str(o).unwrap());
        }
        h
    }

    #[test]
    fn env_password() {
        let dir = std::env::temp_dir().join(format!("koe-auth-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // admin.json のパスワードは、パスワード必須のモードでは使わない
        let mut a = AdminAuth::load(dir.join("admin.json")).unwrap();
        a.set_password("file-password").unwrap();
        a.use_env_password(None, true).unwrap();
        assert!(!a.password_set() && a.password_fixed());
        // 短い環境変数のパスワードは断る
        assert!(a.use_env_password(Some("short-pw"), true).is_err());
        a.use_env_password(Some("long-enough-password"), true)
            .unwrap();
        assert!(a.verify_password("long-enough-password"));
        assert!(!a.verify_password("file-password"));
        // 通常のモードで環境変数がなければ admin.json を使う
        let mut b = AdminAuth::load(dir.join("admin.json")).unwrap();
        b.use_env_password(None, false).unwrap();
        assert!(b.verify_password("file-password") && !b.password_fixed());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn local_detection() {
        let lo: SocketAddr = "127.0.0.1:5000".parse().unwrap();
        let lan: SocketAddr = "192.168.1.5:5000".parse().unwrap();
        assert!(is_local_request(&lo, &headers("127.0.0.1:18790", None)));
        assert!(is_local_request(
            &lo,
            &headers("localhost:18790", Some("http://localhost:18790"))
        ));
        assert!(!is_local_request(&lan, &headers("127.0.0.1:18790", None)));
        // 他のサイトからの操作
        assert!(!is_local_request(
            &lo,
            &headers("127.0.0.1:18790", Some("https://evil.example"))
        ));
        // DNS リバインディング
        assert!(!is_local_request(&lo, &headers("evil.example:18790", None)));
    }

    #[test]
    fn token_from_header_or_query() {
        let mut h = HeaderMap::new();
        assert_eq!(
            presented_token(&h, Some("a=1&token=koe_x")).unwrap(),
            "koe_x"
        );
        h.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer koe_y"),
        );
        assert_eq!(presented_token(&h, None).unwrap(), "koe_y");
    }

    #[test]
    fn token_store_roundtrip() {
        let dir = std::env::temp_dir().join(format!("koe-test-{}", uuid::Uuid::now_v7()));
        let store = TokenStore::load(dir.join("tokens.json")).unwrap();
        let (info, token) = store.create("test").unwrap();
        assert!(token.starts_with("koe_") && token.len() == 4 + 64);
        assert_eq!(store.verify(&token).as_deref(), Some(info.id.as_str()));
        assert!(store.verify("koe_wrong").is_none());
        let text = std::fs::read_to_string(dir.join("tokens.json")).unwrap();
        assert!(!text.contains(&token));
        assert!(store.revoke(&info.id).unwrap());
        assert!(store.verify(&token).is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
