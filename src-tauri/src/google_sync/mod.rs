mod drive;
pub(crate) mod library;
mod oauth;

use crate::{storage, AppState};
use drive::DriveError;
use library::Library;
use oauth::{ClientFile, ClientSettings, TokenError, Tokens};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::{Mutex as AsyncMutex, Notify};
use zeroize::Zeroizing;

const BUSY: &str = "Google Drive 작업이 진행 중이에요";
const CREDENTIAL_ERROR: &str =
    "Windows 보호 저장소에서 Google 연결 설정을 읽거나 저장하지 못했어요";

#[derive(Serialize, Deserialize)]
struct Credentials {
    client: ClientSettings,
    tokens: Option<Tokens>,
    #[serde(default)]
    last_sync_ms: Option<u64>,
}

#[derive(Clone, Default, Serialize)]
pub(crate) struct Status {
    configured: bool,
    client_id_hint: Option<String>,
    connected: bool,
    activity: Option<&'static str>,
    last_sync_ms: Option<u64>,
    error: Option<String>,
}

/// What this run already knows about the connected account. Reset when the account may change.
#[derive(Default)]
struct Session {
    account_verified: bool,
    downloads: drive::Downloads,
}

/// The stored time only matters after a restart, so an idle sync does not rewrite the file.
const SAVE_SYNC_TIME_MS: u64 = 10 * 60 * 1000;

pub(crate) struct GoogleSync {
    path: PathBuf,
    enabled: bool,
    status: Mutex<Status>,
    operation: AsyncMutex<Session>,
    pending: Notify,
    cancel_login: Notify,
}

impl GoogleSync {
    fn new(directory: &Path, enabled: bool) -> Self {
        let path = directory.join("google-drive.dpapi");
        let status = if enabled {
            match storage::load_value::<Credentials>(&path) {
                Ok(Some(credentials)) => Status {
                    configured: true,
                    client_id_hint: Some(credentials.client.client_id_hint()),
                    connected: credentials.tokens.is_some(),
                    last_sync_ms: credentials.last_sync_ms,
                    ..Status::default()
                },
                Ok(None) => Status::default(),
                Err(_) => Status {
                    error: Some(CREDENTIAL_ERROR.into()),
                    ..Status::default()
                },
            }
        } else {
            Status::default()
        };
        Self {
            path,
            enabled,
            status: Mutex::new(status),
            operation: AsyncMutex::default(),
            pending: Notify::new(),
            cancel_login: Notify::new(),
        }
    }

    fn read(&self) -> Result<Credentials, String> {
        storage::load_value(&self.path)
            .map_err(|_| CREDENTIAL_ERROR.to_owned())?
            .ok_or_else(|| "Google OAuth 설정을 먼저 저장해 주세요".into())
    }

    fn save(&self, credentials: &Credentials) -> Result<(), String> {
        storage::save_value(&self.path, credentials).map_err(|_| CREDENTIAL_ERROR.to_owned())
    }

    fn save_client(&self, app: &AppHandle, client: ClientSettings) -> Result<(), String> {
        client.validate()?;
        let state = app.state::<AppState>();
        let _change = state
            .changes
            .lock()
            .map_err(|_| "스니펫 저장소를 열지 못했어요")?;
        if Library::load(&state.storage_path)
            .map_err(|_| "스니펫 저장소를 읽지 못했어요")?
            .and_then(|library| library.client_id)
            .is_some_and(|id| id != client.client_id)
        {
            return Err(
                "이 스니펫 라이브러리에 처음 사용한 OAuth 클라이언트를 사용해 주세요".into(),
            );
        }
        let client_id_hint = client.client_id_hint();
        self.save(&Credentials {
            client,
            tokens: None,
            last_sync_ms: None,
        })?;
        self.publish(app, |status| {
            status.configured = true;
            status.client_id_hint = Some(client_id_hint);
            status.last_sync_ms = None;
            status.error = None;
        });
        Ok(())
    }

    fn publish(&self, app: &AppHandle, change: impl FnOnce(&mut Status)) {
        if let Ok(mut status) = self.status.lock() {
            change(&mut status);
            let _ = app.emit("google-drive-status", &*status);
        }
    }

    fn status(&self) -> Result<Status, String> {
        self.status
            .lock()
            .map(|status| status.clone())
            .map_err(|_| "Google 연결 상태를 읽지 못했어요".into())
    }

    fn finish(&self, app: &AppHandle, result: Result<(), String>) -> Result<Status, String> {
        self.publish(app, |status| {
            status.activity = None;
            status.error = result.err();
        });
        self.status()
    }
}

pub(super) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_millis().min(u64::MAX as u128) as u64)
}

fn http() -> Result<Client, String> {
    Client::builder()
        .timeout(Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| "Google 연결을 초기화하지 못했어요".into())
}

pub(crate) fn setup(app: &AppHandle, directory: &Path, enabled: bool) {
    app.manage(GoogleSync::new(directory, enabled));
    if !enabled {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut periodic = tokio::time::interval(Duration::from_secs(60));
        periodic.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            let service = app.state::<GoogleSync>();
            tokio::select! {
                _ = periodic.tick() => {}
                _ = service.pending.notified() => {
                    tokio::time::sleep(Duration::from_millis(400)).await;
                }
            }
            if service.status().is_ok_and(|status| status.connected) {
                let _ = run_sync(&app, &service).await;
            }
        }
    });
}

pub(crate) fn schedule(app: &AppHandle) {
    app.state::<GoogleSync>().pending.notify_one();
}

#[tauri::command]
pub(crate) fn google_drive_status(app: AppHandle) -> Result<Status, String> {
    app.state::<GoogleSync>().status()
}

#[tauri::command]
pub(crate) async fn google_drive_save(
    app: AppHandle,
    client_id: String,
    client_secret: String,
) -> Result<Status, String> {
    let client = ClientSettings::new(client_id, client_secret);
    let service = app.state::<GoogleSync>();
    if !service.enabled {
        return Err("Google 연결을 사용할 수 없는 실행 환경이에요".into());
    }
    let _operation = service.operation.try_lock().map_err(|_| BUSY)?;
    if service.status()?.connected {
        return Err("연결 설정을 바꾸려면 먼저 로그아웃해 주세요".into());
    }
    service.finish(&app, service.save_client(&app, client))
}

#[tauri::command]
pub(crate) async fn google_drive_import(app: AppHandle) -> Result<Status, String> {
    use tauri_plugin_dialog::DialogExt;
    let service = app.state::<GoogleSync>();
    if !service.enabled {
        return Err("Google 연결을 사용할 수 없는 실행 환경이에요".into());
    }
    let _operation = service.operation.try_lock().map_err(|_| BUSY)?;
    if service.status()?.connected {
        return Err("연결 설정을 바꾸려면 먼저 로그아웃해 주세요".into());
    }
    let (sender, receiver) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .add_filter("Google OAuth JSON", &["json"])
        .pick_file(move |file| {
            let _ = sender.send(file);
        });
    let Some(file) = receiver.await.map_err(|_| "파일 선택 창을 열지 못했어요")? else {
        return service.status();
    };
    let path = file
        .into_path()
        .map_err(|_| "이 PC의 OAuth JSON 파일을 선택해 주세요")?;
    let result = async {
        let file = tokio::fs::File::open(path)
            .await
            .map_err(|_| "OAuth JSON 파일을 열지 못했어요")?;
        use tokio::io::AsyncReadExt;
        let mut content = Zeroizing::new(Vec::new());
        file.take(32_769)
            .read_to_end(&mut content)
            .await
            .map_err(|_| "OAuth JSON 파일을 읽지 못했어요")?;
        if content.len() > 32_768 {
            return Err("Google Cloud의 데스크톱 앱용 OAuth JSON을 선택해 주세요".into());
        }
        let config: ClientFile = serde_json::from_slice(&content)
            .map_err(|_| "Google Cloud의 데스크톱 앱용 OAuth JSON을 선택해 주세요")?;
        service.save_client(&app, config.installed)
    }
    .await;
    service.finish(&app, result)
}

#[tauri::command]
pub(crate) async fn google_drive_login(app: AppHandle) -> Result<Status, String> {
    let service = app.state::<GoogleSync>();
    if !service.enabled {
        return Err("Google 연결을 사용할 수 없는 실행 환경이에요".into());
    }
    let mut session = service.operation.try_lock().map_err(|_| BUSY)?;
    if service.status()?.connected {
        return service.status();
    }
    *session = Session::default();
    service.publish(&app, |status| {
        status.activity = Some("connecting");
        status.error = None;
    });
    let result = async {
        let mut credentials = service.read()?;
        let http = http()?;
        let tokens = tokio::select! {
            tokens = oauth::login(&http, &credentials.client) => tokens?,
            _ = service.cancel_login.notified() => return Ok(()),
        };
        let account = drive::account(&http, &tokens.access)
            .await
            .map_err(DriveError::message)?;
        bind_library(&app, &account, &credentials.client.client_id)?;
        credentials.tokens = Some(tokens);
        service.save(&credentials)?;
        service.publish(&app, |status| {
            status.connected = true;
            status.activity = Some("syncing");
        });
        sync(&app, &service, &http, &mut credentials, &mut session).await
    }
    .await;
    service.finish(&app, result)
}

/// Ends the wait for the browser. Without a waiting login this does nothing.
#[tauri::command]
pub(crate) fn google_drive_cancel_login(app: AppHandle) {
    app.state::<GoogleSync>().cancel_login.notify_waiters();
}

#[tauri::command]
pub(crate) async fn google_drive_logout(app: AppHandle) -> Result<Status, String> {
    let service = app.state::<GoogleSync>();
    let mut session = service.operation.try_lock().map_err(|_| BUSY)?;
    *session = Session::default();
    let mut credentials = service.read()?;
    credentials.tokens = None;
    credentials.last_sync_ms = None;
    service.save(&credentials)?;
    service.publish(&app, |status| {
        status.connected = false;
        status.last_sync_ms = None;
        status.error = None;
    });
    service.status()
}

#[tauri::command]
pub(crate) async fn google_drive_sync(app: AppHandle) -> Result<Status, String> {
    let service = app.state::<GoogleSync>();
    run_sync(&app, &service).await
}

async fn run_sync(app: &AppHandle, service: &GoogleSync) -> Result<Status, String> {
    let mut session = service.operation.try_lock().map_err(|_| BUSY)?;
    if !service.status()?.connected {
        return service.status();
    }
    service.publish(app, |status| {
        status.activity = Some("syncing");
        status.error = None;
    });
    let result = async {
        let mut credentials = service.read()?;
        sync(app, service, &http()?, &mut credentials, &mut session).await
    }
    .await;
    service.finish(app, result)
}

fn load_library(state: &AppState) -> Result<Library, String> {
    if state.startup_error.is_some() {
        return Err("스니펫 저장소를 복구한 뒤 다시 동기화해 주세요".into());
    }
    let library =
        Library::load(&state.storage_path).map_err(|_| "스니펫 저장소를 읽지 못했어요")?;
    let defaults = state
        .matcher
        .lock()
        .map_err(|_| "스니펫 목록을 읽지 못했어요")?
        .list_snippets()
        .into_iter()
        .cloned()
        .collect();
    let mut library = Library::or_default(library, defaults);
    library.prepare_device()?;
    Ok(library)
}

fn bind_library(app: &AppHandle, account: &str, client_id: &str) -> Result<(), String> {
    let state = app.state::<AppState>();
    let _change = state
        .changes
        .lock()
        .map_err(|_| "스니펫 저장소를 열지 못했어요")?;
    let mut library = load_library(&state)?;
    match (&library.account, &library.client_id) {
        (None, None) => {
            library.account = Some(account.into());
            library.client_id = Some(client_id.into());
            storage::save_value(&state.storage_path, &library)
                .map_err(|_| "스니펫 라이브러리 연결을 저장하지 못했어요".into())
        }
        (Some(bound), Some(client)) if bound == account && client == client_id => Ok(()),
        _ => Err("이 라이브러리에 처음 연결한 Google 계정과 OAuth 설정으로 로그인해 주세요".into()),
    }
}

async fn refresh_credentials(
    app: &AppHandle,
    service: &GoogleSync,
    http: &Client,
    credentials: &mut Credentials,
) -> Result<(), String> {
    let tokens = credentials
        .tokens
        .as_ref()
        .ok_or("Google 로그인이 필요해요")?;
    match oauth::refresh(http, &credentials.client, tokens).await {
        Ok(next) => {
            credentials.tokens = Some(next);
            service.save(credentials)
        }
        Err(error) => {
            if matches!(error, TokenError::Reconnect) {
                credentials.tokens = None;
                service.save(credentials)?;
                service.publish(app, |status| status.connected = false);
            }
            Err(error.message())
        }
    }
}

async fn sync(
    app: &AppHandle,
    service: &GoogleSync,
    http: &Client,
    credentials: &mut Credentials,
    session: &mut Session,
) -> Result<(), String> {
    if credentials
        .tokens
        .as_ref()
        .is_some_and(|tokens| tokens.expiring(now_ms()))
    {
        refresh_credentials(app, service, http, credentials).await?;
    }
    match sync_once(app, http, credentials, session).await {
        Err(DriveError::Unauthorized) => {
            refresh_credentials(app, service, http, credentials).await?;
            sync_once(app, http, credentials, session)
                .await
                .map_err(DriveError::message)?;
        }
        result => result.map_err(DriveError::message)?,
    }
    let completed = now_ms();
    if credentials
        .last_sync_ms
        .is_none_or(|saved| completed.abs_diff(saved) >= SAVE_SYNC_TIME_MS)
    {
        credentials.last_sync_ms = Some(completed);
        service.save(credentials)?;
    }
    service.publish(app, |status| status.last_sync_ms = Some(completed));
    Ok(())
}

async fn sync_once(
    app: &AppHandle,
    http: &Client,
    credentials: &Credentials,
    session: &mut Session,
) -> Result<(), DriveError> {
    let access = &credentials
        .tokens
        .as_ref()
        .ok_or_else(|| "Google 로그인이 필요해요".to_owned())?
        .access;
    // Refreshed tokens always belong to the account that logged in.
    if !session.account_verified {
        let account = drive::account(http, access).await?;
        bind_library(app, &account, &credentials.client.client_id)?;
        session.account_verified = true;
    }
    let snapshots = drive::pull(http, access, &mut session.downloads).await?;
    let merge_app = app.clone();
    let (authored, current_file) = tauri::async_runtime::spawn_blocking(move || {
        let state = merge_app.state::<AppState>();
        let _change = state
            .changes
            .lock()
            .map_err(|_| "스니펫 저장소를 열지 못했어요".to_owned())?;
        let library = load_library(&state)?;
        let mut merged = library.clone();
        if !snapshots.is_empty() {
            merged.clear_untouched_examples();
        }
        for (_, snapshot) in &snapshots {
            merged.merge(snapshot)?;
        }
        let snippets = merged.snippets();
        let changed = {
            let matcher = state
                .matcher
                .lock()
                .map_err(|_| "스니펫 목록을 열지 못했어요".to_owned())?;
            let mut current: Vec<_> = matcher.list_snippets().into_iter().collect();
            current.sort_by(|a, b| a.id.cmp(&b.id));
            let mut next: Vec<_> = snippets.iter().collect();
            next.sort_by(|a, b| a.id.cmp(&b.id));
            current != next
        };
        if merged != library {
            storage::save_value(&state.storage_path, &merged)
                .map_err(|_| "병합한 스니펫을 저장하지 못했어요".to_owned())?;
        }
        if changed {
            let refs = crate::references(&snippets);
            let replacement = challa_core::SnippetMatcher::from_snippets(snippets);
            *state
                .matcher
                .lock()
                .map_err(|_| "스니펫 목록을 열지 못했어요".to_owned())? = replacement;
            let vault = &state.bitwarden;
            vault.retain_references(&refs);
            if vault.status() == challa_bitwarden::VaultStatus::Unlocked {
                let prepared = vault.prepared_references();
                if refs.iter().any(|reference| !prepared.contains(reference)) {
                    // The vault UI already reports references that require preparation.
                    let _ = vault.prepare(&refs);
                }
            }
            let _ = merge_app.emit("library-changed", ());
        }
        let authored = merged.authored();
        let current_file = snapshots
            .into_iter()
            .filter(|(_, document)| document.device == authored.device)
            .min_by(|a, b| a.0.cmp(&b.0));
        Ok::<_, String>((authored, current_file))
    })
    .await
    .map_err(|_| "Drive 스니펫 병합을 완료하지 못했어요".to_owned())??;
    if !current_file
        .as_ref()
        .is_some_and(|(_, previous)| previous == &authored)
    {
        drive::push(
            http,
            access,
            &authored,
            current_file.as_ref().map(|(id, _)| id.as_str()),
        )
        .await?;
    }
    Ok(())
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn restores_only_a_masked_client_id_from_dpapi() -> Result<(), Box<dyn std::error::Error>> {
        let directory =
            std::env::temp_dir().join(format!("challa-drive-{}", oauth::random_string()?));
        let service = GoogleSync::new(&directory, true);
        let id = "desktop-example-direct.apps.googleusercontent.com";
        let input = "fixture-value";
        service.save(&Credentials {
            client: ClientSettings::new(id.into(), input.into()),
            tokens: None,
            last_sync_ms: None,
        })?;
        let encrypted = std::fs::read(&service.path);
        let restored = GoogleSync::new(&directory, true).status();
        std::fs::remove_file(&service.path)?;
        std::fs::remove_dir(directory)?;
        assert!(!encrypted?
            .windows(input.len())
            .any(|bytes| bytes == input.as_bytes()));
        let status = restored?;
        assert!(status.configured);
        assert_eq!(status.client_id_hint.as_deref(), Some("••••direct"));
        let payload = serde_json::to_string(&status)?;
        assert!(!payload.contains(id));
        assert!(!payload.contains(input));
        assert!(!payload.contains("client_secret"));
        Ok(())
    }
}
