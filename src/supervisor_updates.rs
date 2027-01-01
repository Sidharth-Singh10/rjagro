//! One immutable APK per build; replacing latest.json publishes a complete release.
use axum::{
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, Path},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::put,
    Json, Router,
};
use sea_orm::DatabaseConnection;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path as Dir, PathBuf};
use subtle::ConstantTimeEq;
use tokio::{
    fs,
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
    sync::Mutex,
};
use tokio_util::io::ReaderStream;

const CHUNK: usize = 512 * 1024;
const LIMIT: usize = 100 * 1024 * 1024;
static UPLOAD: Mutex<()> = Mutex::const_new(());
type Result<T> = std::result::Result<T, StatusCode>;

#[derive(Serialize, Deserialize, PartialEq, Debug)]
struct Release {
    version_code: u32,
    version: String,
    size: usize,
    sha256: String,
    notes: String,
    mandatory: bool,
}

fn root() -> PathBuf {
    PathBuf::from("/var/lib/rjagro-updates")
}

fn io_error(e: std::io::Error) -> StatusCode {
    tracing::error!(%e, "Supervisor release storage error");
    StatusCode::INTERNAL_SERVER_ERROR
}

async fn current(dir: &Dir) -> Result<Option<Release>> {
    match fs::read(dir.join("latest.json")).await {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io_error(e)),
    }
}

pub async fn latest() -> Result<Response> {
    Ok((
        [(header::CACHE_CONTROL, "private, no-store")],
        Json(current(&root()).await?),
    )
        .into_response())
}

pub async fn download(Path(code): Path<u32>) -> Result<Response> {
    let dir = root();
    let release = current(&dir)
        .await?
        .filter(|r| r.version_code == code)
        .ok_or(StatusCode::NOT_FOUND)?;
    let file = fs::File::open(dir.join(format!("{code}.apk")))
        .await
        .map_err(io_error)?;
    Ok((
        [
            (
                header::CONTENT_TYPE,
                "application/vnd.android.package-archive".to_owned(),
            ),
            (header::CONTENT_LENGTH, release.size.to_string()),
            (header::CACHE_CONTROL, "private, no-store".to_owned()),
        ],
        Body::from_stream(ReaderStream::new(file)),
    )
        .into_response())
}

pub fn publish_routes() -> Router<DatabaseConnection> {
    Router::new().route(
        "/updates/supervisor/{code}/{index}",
        put(upload).layer(DefaultBodyLimit::max(CHUNK)),
    )
}

fn authorized(headers: &HeaderMap, expected: &str) -> bool {
    let Some(token) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
    else {
        return false;
    };
    token.len() >= 32
        && bool::from(
            hex::encode(Sha256::digest(token.as_bytes()))
                .as_bytes()
                .ct_eq(expected.as_bytes()),
        )
}

async fn upload(
    Path((code, index)): Path<(u32, usize)>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<StatusCode> {
    let expected =
        std::env::var("SUPERVISOR_UPLOAD_SHA256").map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    if !authorized(&headers, &expected) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let bad = StatusCode::BAD_REQUEST;
    let get = |key: &str| headers.get(key).and_then(|v| v.to_str().ok()).ok_or(bad);
    let release = Release {
        version_code: code,
        version: get("x-version")?.into(),
        size: get("x-size")?.parse().map_err(|_| bad)?,
        sha256: get("x-sha256")?.into(),
        notes: String::from_utf8(hex::decode(get("x-notes-hex")?).map_err(|_| bad)?)
            .map_err(|_| bad)?,
        mandatory: get("x-mandatory")?.parse().map_err(|_| bad)?,
    };
    if code == 0
        || code > 2_100_000_000
        || release.version.is_empty()
        || release.version.len() > 64
        || release.notes.len() > 1000
        || release.sha256.len() != 64
        || hex::decode(&release.sha256).is_err()
    {
        return Err(bad);
    }
    let _guard = UPLOAD.lock().await;
    store(&root(), &release, index, &body).await
}

async fn store(dir: &Dir, release: &Release, index: usize, body: &[u8]) -> Result<StatusCode> {
    let code = release.version_code;
    let size = release.size;
    let offset = index.checked_mul(CHUNK).ok_or(StatusCode::BAD_REQUEST)?;
    if size > LIMIT
        || offset >= size
        || body.len() != CHUNK.min(size - offset)
        || (index == 0 && !body.starts_with(b"PK\x03\x04"))
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let old = current(dir).await?;
    if let Some(prev) = &old {
        if prev == release {
            return Ok(StatusCode::OK);
        }
        if prev.version_code >= code {
            return Err(StatusCode::CONFLICT);
        }
    }
    let partial = dir.join("upload.part");
    let state = dir.join("upload.json");
    let metadata = serde_json::to_vec(release).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    if index == 0 {
        fs::write(&partial, []).await.map_err(io_error)?;
        fs::write(&state, &metadata).await.map_err(io_error)?;
    } else if fs::read(&state).await.ok().as_ref() != Some(&metadata) {
        return Err(StatusCode::CONFLICT);
    }
    let mut file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&partial)
        .await
        .map_err(io_error)?;
    let len = file.metadata().await.map_err(io_error)?.len() as usize;
    // Retry of the most recent chunk is safe if the HTTP response was lost.
    if len < offset || len > offset + body.len() {
        return Err(StatusCode::CONFLICT);
    }
    file.seek(std::io::SeekFrom::Start(offset as u64))
        .await
        .map_err(io_error)?;
    file.write_all(body).await.map_err(io_error)?;
    if offset + body.len() < size {
        return Ok(StatusCode::ACCEPTED);
    }
    file.sync_all().await.map_err(io_error)?;
    file.rewind().await.map_err(io_error)?;
    let mut digest = Sha256::new();
    let mut buf = vec![0; 65536];
    loop {
        let n = file.read(&mut buf).await.map_err(io_error)?;
        if n == 0 {
            break;
        }
        digest.update(&buf[..n]);
    }
    if hex::encode(digest.finalize()) != release.sha256 {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    fs::rename(partial, dir.join(format!("{code}.apk")))
        .await
        .map_err(io_error)?;
    fs::rename(state, dir.join("latest.json"))
        .await
        .map_err(io_error)?;
    if let Some(prev) = old {
        if let Err(e) = fs::remove_file(dir.join(format!("{}.apk", prev.version_code))).await {
            tracing::warn!(%e, "Could not remove previous Supervisor APK");
        }
    }
    Ok(StatusCode::CREATED)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_ci_token_is_accepted() {
        let token = "a".repeat(64);
        let hash = hex::encode(Sha256::digest(token.as_bytes()));
        let mut h = HeaderMap::new();
        assert!(!authorized(&h, &hash));
        h.insert(
            header::AUTHORIZATION,
            format!("Bearer {token}").parse().unwrap(),
        );
        assert!(authorized(&h, &hash));
        assert!(!authorized(&h, ""));
    }

    #[tokio::test]
    async fn publish_only_verified_complete_newer_builds() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        fs::create_dir(&dir).await.unwrap();
        let mut apk = vec![0; CHUNK + 1];
        apk[..4].copy_from_slice(b"PK\x03\x04");
        let mut r = Release {
            version_code: 1003,
            version: "0.1.0".into(),
            size: apk.len(),
            sha256: hex::encode(Sha256::digest(&apk)),
            notes: String::new(),
            mandatory: false,
        };
        assert_eq!(store(&dir, &r, 1, &[0]).await, Err(StatusCode::CONFLICT));
        assert_eq!(
            store(&dir, &r, 0, &apk[..CHUNK]).await,
            Ok(StatusCode::ACCEPTED)
        );
        assert_eq!(
            store(&dir, &r, 1, &[1]).await,
            Err(StatusCode::UNPROCESSABLE_ENTITY)
        );
        assert!(current(&dir).await.unwrap().is_none());
        assert_eq!(store(&dir, &r, 1, &[0]).await, Ok(StatusCode::CREATED));
        assert_eq!(store(&dir, &r, 1, &[0]).await, Ok(StatusCode::OK));
        r.version_code -= 1;
        assert_eq!(
            store(&dir, &r, 0, &apk[..CHUNK]).await,
            Err(StatusCode::CONFLICT)
        );
        r.version_code += 2;
        store(&dir, &r, 0, &apk[..CHUNK]).await.unwrap();
        assert_eq!(current(&dir).await.unwrap().unwrap().version_code, 1003);
        store(&dir, &r, 1, &[0]).await.unwrap();
        assert_eq!(fs::read(dir.join("1004.apk")).await.unwrap(), apk);
        assert!(!dir.join("1003.apk").exists());
        fs::remove_dir_all(dir).await.unwrap();
    }
}
