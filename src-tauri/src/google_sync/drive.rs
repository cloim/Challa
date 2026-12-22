use super::{library::Snapshot, oauth};
use reqwest::{Client, RequestBuilder, Response, StatusCode};
use serde::Deserialize;
use std::collections::HashMap;

const FILES: &str = "https://www.googleapis.com/drive/v3/files";
const UPLOAD: &str = "https://www.googleapis.com/upload/drive/v3/files";
const NAME: &str = "challa-snippets-v1.json";

pub(super) enum DriveError {
    Unauthorized,
    Failed(String),
}

impl DriveError {
    pub fn message(self) -> String {
        match self {
            Self::Unauthorized => "Google 연결이 만료됐어요. 로그인을 다시 진행해 주세요".into(),
            Self::Failed(message) => message,
        }
    }
}

impl From<String> for DriveError {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

async fn send(request: RequestBuilder, error: &str) -> Result<Response, DriveError> {
    let response = request.send().await.map_err(|_| error.to_owned())?;
    if response.status() == StatusCode::UNAUTHORIZED {
        return Err(DriveError::Unauthorized);
    }
    response
        .error_for_status()
        .map_err(|_| error.to_owned().into())
}

pub(super) async fn account(http: &Client, access: &str) -> Result<String, DriveError> {
    #[derive(Deserialize)]
    struct About {
        user: User,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct User {
        permission_id: String,
    }
    let error = "Drive 계정 정보를 확인하지 못했어요. Drive API 설정을 확인해 주세요";
    let response = send(
        http.get("https://www.googleapis.com/drive/v3/about")
            .query(&[("fields", "user(permissionId)")])
            .bearer_auth(access),
        error,
    )
    .await?;
    let about = response
        .json::<About>()
        .await
        .map_err(|_| error.to_owned())?;
    if about.user.permission_id.is_empty() {
        return Err(error.to_owned().into());
    }
    Ok(about.user.permission_id)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FileList {
    #[serde(default)]
    files: Vec<File>,
    next_page_token: Option<String>,
    #[serde(default)]
    incomplete_search: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct File {
    id: String,
    md5_checksum: Option<String>,
}

/// Downloaded files by ID with the checksum Drive reported for them.
pub(super) type Downloads = HashMap<String, (String, Snapshot)>;

pub(super) async fn pull(
    http: &Client,
    access: &str,
    downloads: &mut Downloads,
) -> Result<Vec<(String, Snapshot)>, DriveError> {
    pull_from(http, FILES, access, downloads).await
}

async fn pull_from(
    http: &Client,
    files: &str,
    access: &str,
    downloads: &mut Downloads,
) -> Result<Vec<(String, Snapshot)>, DriveError> {
    let mut snapshots = Vec::new();
    let mut next = None::<String>;
    loop {
        let mut request = http.get(files).bearer_auth(access).query(&[
            ("spaces", "appDataFolder"),
            ("q", "name = 'challa-snippets-v1.json' and trashed = false"),
            (
                "fields",
                "nextPageToken,incompleteSearch,files(id,md5Checksum)",
            ),
        ]);
        if let Some(page) = &next {
            request = request.query(&[("pageToken", page)]);
        }
        let error = "Drive에서 동기화 파일 목록을 불러오지 못했어요";
        let list = send(request, error)
            .await?
            .json::<FileList>()
            .await
            .map_err(|_| error.to_owned())?;
        if list.incomplete_search {
            return Err("Drive 검색이 일부만 완료됐어요".to_owned().into());
        }
        for file in list.files {
            if file.id.is_empty()
                || !file
                    .id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
            {
                return Err("Drive 동기화 파일 ID를 확인할 수 없어요".to_owned().into());
            }
            if let Some((known, snapshot)) = downloads.get(&file.id) {
                if file.md5_checksum.as_ref() == Some(known) {
                    snapshots.push((file.id, snapshot.clone()));
                    continue;
                }
            }
            let error = "Drive에서 동기화 파일을 읽지 못했어요";
            let response = send(
                http.get(format!("{files}/{}", file.id))
                    .query(&[("alt", "media")])
                    .bearer_auth(access),
                error,
            )
            .await?;
            let snapshot = response
                .json::<Snapshot>()
                .await
                .map_err(|_| error.to_owned())?;
            match file.md5_checksum {
                Some(checksum) => {
                    downloads.insert(file.id.clone(), (checksum, snapshot.clone()));
                }
                None => {
                    downloads.remove(&file.id);
                }
            }
            snapshots.push((file.id, snapshot));
        }
        match list.next_page_token {
            Some(page) if Some(&page) != next.as_ref() => next = Some(page),
            Some(_) => {
                return Err("Drive 파일 목록의 다음 페이지를 확인할 수 없어요"
                    .to_owned()
                    .into())
            }
            None => {
                downloads.retain(|id, _| snapshots.iter().any(|(listed, _)| listed == id));
                return Ok(snapshots);
            }
        }
    }
}

pub(super) async fn push(
    http: &Client,
    access: &str,
    snapshot: &Snapshot,
    file: Option<&str>,
) -> Result<(), DriveError> {
    push_to(http, UPLOAD, access, snapshot, file).await
}

async fn push_to(
    http: &Client,
    upload: &str,
    access: &str,
    snapshot: &Snapshot,
    file: Option<&str>,
) -> Result<(), DriveError> {
    let error = "Drive에 스니펫 변경 사항을 저장하지 못했어요";
    let request = if let Some(id) = file {
        http.patch(format!("{upload}/{id}"))
            .query(&[("uploadType", "media")])
            .json(snapshot)
    } else {
        let boundary = oauth::random_string()?;
        let metadata = serde_json::json!({ "name": NAME, "parents": ["appDataFolder"], "mimeType": "application/json" });
        let content = serde_json::to_string(snapshot).map_err(|_| error.to_owned())?;
        let body = format!("--{boundary}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n{metadata}\r\n--{boundary}\r\nContent-Type: application/json\r\n\r\n{content}\r\n--{boundary}--\r\n");
        http.post(upload)
            .query(&[("uploadType", "multipart")])
            .header(
                "Content-Type",
                format!("multipart/related; boundary={boundary}"),
            )
            .body(body)
    };
    send(request.bearer_auth(access), error).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn drive_lists_pages_downloads_and_uses_distinct_create_and_update_uploads(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
        let files = format!("http://{}/files", listener.local_addr()?);
        let expected = [
            (
                "GET /files?",
                "spaces=appDataFolder",
                r#"{"nextPageToken":"next"}"#,
            ),
            (
                "GET /files?",
                "pageToken=next",
                r#"{"files":[{"id":"remote","md5Checksum":"first"}]}"#,
            ),
            (
                "GET /files/remote?alt=media",
                "",
                r#"{"version":1,"device":"remote-device","rows":{}}"#,
            ),
            // The unchanged file is listed again without another download.
            (
                "GET /files?",
                "md5Checksum",
                r#"{"files":[{"id":"remote","md5Checksum":"first"}]}"#,
            ),
            (
                "GET /files?",
                "",
                r#"{"files":[{"id":"remote","md5Checksum":"second"}]}"#,
            ),
            (
                "GET /files/remote?alt=media",
                "",
                r#"{"version":1,"device":"changed-device","rows":{}}"#,
            ),
            (
                "POST /files?uploadType=multipart",
                r#""parents":["appDataFolder"]"#,
                "{}",
            ),
            (
                "PATCH /files/remote?uploadType=media",
                r#""device":"remote-device""#,
                "{}",
            ),
        ];
        let server = tokio::spawn(async move {
            for (method, required, body) in expected {
                let (mut connection, _) = listener.accept().await?;
                let mut request = Vec::new();
                loop {
                    if connection.read_buf(&mut request).await? == 0 {
                        return Err(std::io::Error::other("Incomplete Drive request"));
                    }
                    if let Some(end) = request.windows(4).position(|part| part == b"\r\n\r\n") {
                        let header = String::from_utf8_lossy(&request[..end]);
                        let length = header
                            .lines()
                            .filter_map(|line| line.split_once(':'))
                            .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                            .and_then(|(_, value)| value.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        if request.len() >= end + 4 + length {
                            break;
                        }
                    }
                }
                let request = String::from_utf8_lossy(&request);
                assert!(request.starts_with(method));
                assert!(request.contains(required));
                assert!(request.contains("authorization: Bearer fixture-access"));
                connection.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}", body.len()).as_bytes()).await?;
            }
            Ok(())
        });
        let http = Client::builder()
            .timeout(std::time::Duration::from_secs(4))
            .build()?;
        let mut downloads = Downloads::new();
        let rows = pull_from(&http, &files, "fixture-access", &mut downloads)
            .await
            .map_err(DriveError::message)?;
        let [(id, snapshot)] = rows.as_slice() else {
            return Err("Expected one remote snapshot".into());
        };
        assert_eq!(id, "remote");
        assert_eq!(snapshot.device, "remote-device");
        for expected in ["remote-device", "changed-device"] {
            let rows = pull_from(&http, &files, "fixture-access", &mut downloads)
                .await
                .map_err(DriveError::message)?;
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].1.device, expected);
        }
        push_to(&http, &files, "fixture-access", snapshot, None)
            .await
            .map_err(DriveError::message)?;
        push_to(&http, &files, "fixture-access", snapshot, Some(id))
            .await
            .map_err(DriveError::message)?;
        server.await??;
        Ok(())
    }
}
