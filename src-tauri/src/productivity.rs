use crate::{get_engine_status, storage, AppState, EngineStatus, Snippet};
use challa_core::{
    interactive, profiles::ProfileSettings, EngineEvent, PrivacyChecker, SnippetContent,
    TriggerMode,
};
use serde::Serialize;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::Path,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::Receiver,
        Arc,
    },
    time::{Duration, Instant},
};
use tauri::{Emitter, Manager, State, Wry};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
use tauri_plugin_updater::UpdaterExt;

static NEXT_REQUEST: AtomicU64 = AtomicU64::new(1);
const TRAY_ID: &str = "challa-tray";
static HOTKEY_REGISTERED: AtomicBool = AtomicBool::new(false);

pub struct TrayProfileMenu {
    pub work: tauri::menu::CheckMenuItem<Wry>,
    pub personal: tauri::menu::CheckMenuItem<Wry>,
}

pub fn update_tray_profile_checked(app: &tauri::AppHandle, active_profile: &str) {
    if let Some(menu) = app.try_state::<TrayProfileMenu>() {
        let _ = menu.work.set_checked(active_profile == "work");
        let _ = menu.personal.set_checked(active_profile == "personal");
    }
}

/// The only status visible while the app stays in the tray.
fn tray_tooltip(engine: Option<&EngineStatus>) -> &'static str {
    match engine {
        Some(engine) if !engine.active => "Challa | 입력 엔진 확인 필요",
        Some(engine) if engine.paused => "Challa | 일시 정지됨",
        Some(engine) if engine.error.is_some() => "Challa | 최근 치환을 확인해 주세요",
        Some(_) => "Challa",
        None => "Challa | 상태 확인 필요",
    }
}
fn update_tray_tooltip(app: &tauri::AppHandle, engine: Option<&EngineStatus>) {
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        let _ = tray.set_tooltip(Some(tray_tooltip(engine)));
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateStatus {
    Idle,
    Checking,
    UpToDate,
    Failed,
    Available { version: String },
    Downloading { version: String },
    Installing { version: String },
}

impl UpdateStatus {
    pub fn menu_text_and_enabled(&self, current_version: &str) -> (String, bool) {
        match self {
            UpdateStatus::Idle => ("업데이트 확인".to_string(), true),
            UpdateStatus::Checking => ("업데이트 확인 중...".to_string(), false),
            UpdateStatus::UpToDate => (format!("최신 버전 (v{current_version})"), false),
            UpdateStatus::Failed => (format!("업데이트 확인 실패 (v{current_version})"), true),
            UpdateStatus::Available { version } => (format!("업데이트 하기 (v{version})"), true),
            UpdateStatus::Downloading { version } => {
                (format!("업데이트 다운로드 중 (v{version})"), false)
            }
            UpdateStatus::Installing { version } => {
                (format!("업데이트 설치 중 (v{version})"), false)
            }
        }
    }
}

pub fn apply_update_status(
    item: &tauri::menu::MenuItem<Wry>,
    status: &UpdateStatus,
    current_version: &str,
) {
    let (text, enabled) = status.menu_text_and_enabled(current_version);
    let _ = item.set_text(text);
    let _ = item.set_enabled(enabled);
}

async fn perform_update_check(
    app: &tauri::AppHandle,
    item: &tauri::menu::MenuItem<Wry>,
    status_lock: &tokio::sync::Mutex<UpdateStatus>,
    pending_update: &tokio::sync::Mutex<Option<tauri_plugin_updater::Update>>,
) {
    let current_version = app.package_info().version.to_string();
    set_update_status(item, status_lock, UpdateStatus::Checking, &current_version).await;
    let result = match app.updater() {
        Ok(updater) => updater.check().await,
        Err(error) => Err(error),
    };
    let (next, failure) = match result {
        Ok(Some(update)) => {
            let version = update.version.clone();
            *pending_update.lock().await = Some(update);
            (UpdateStatus::Available { version }, None)
        }
        Ok(None) => {
            *pending_update.lock().await = None;
            (UpdateStatus::UpToDate, None)
        }
        Err(error) => (UpdateStatus::Failed, Some(error)),
    };
    set_update_status(item, status_lock, next, &current_version).await;
    // The status lock is released first, so the tray keeps working while the dialog is open.
    if let Some(error) = failure {
        show_update_error(app, format!("업데이트 확인에 실패했어요: {error}"));
    }
}

async fn set_update_status(
    item: &tauri::menu::MenuItem<Wry>,
    status_lock: &tokio::sync::Mutex<UpdateStatus>,
    next: UpdateStatus,
    current_version: &str,
) {
    let mut status = status_lock.lock().await;
    *status = next;
    apply_update_status(item, &status, current_version);
}

fn show_update_error(app: &tauri::AppHandle, message: String) {
    app.dialog()
        .message(message)
        .title("Challa 업데이트")
        .kind(MessageDialogKind::Error)
        .blocking_show();
}

/// 장시간 실행 중에도 새 릴리스를 찾도록 주기적으로 다시 확인한다.
const UPDATE_RECHECK_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
/// 트레이 메뉴를 열 때마다 확인하지 않도록 최소 간격을 둔다.
const UPDATE_CHECK_COOLDOWN: Duration = Duration::from_secs(60);

/// 자동 확인이 결과를 덮어써도 되는 상태인지 판단한다. 새 버전을 찾았거나 확인, 다운로드,
/// 설치가 진행 중이면 사용자 동작을 우선한다.
fn allows_background_check(status: &UpdateStatus) -> bool {
    matches!(
        status,
        UpdateStatus::Idle | UpdateStatus::UpToDate | UpdateStatus::Failed
    )
}

fn claim_update_check(last_check: &std::sync::Mutex<Option<Instant>>, force: bool) -> bool {
    let Ok(mut last) = last_check.lock() else {
        return false;
    };
    if !force && last.is_some_and(|at| at.elapsed() < UPDATE_CHECK_COOLDOWN) {
        return false;
    }
    *last = Some(Instant::now());
    true
}

/// 시작 시, 주기적으로, 트레이 메뉴를 열 때 실행하는 조용한 확인이다. 실패하면 대화상자 없이
/// 기존 라벨을 유지하고, 다음 확인이나 수동 확인에서 다시 시도한다.
async fn background_update_check(
    app: &tauri::AppHandle,
    item: &tauri::menu::MenuItem<Wry>,
    status_lock: &tokio::sync::Mutex<UpdateStatus>,
    pending_update: &tokio::sync::Mutex<Option<tauri_plugin_updater::Update>>,
    last_check: &std::sync::Mutex<Option<Instant>>,
    force: bool,
) {
    if !claim_update_check(last_check, force)
        || !allows_background_check(&*status_lock.lock().await)
    {
        return;
    }
    let Ok(updater) = app.updater() else {
        return;
    };
    let Ok(result) = updater.check().await else {
        return;
    };
    // perform_update_check와 같은 순서로 잠가 교착을 막는다.
    let mut pending = pending_update.lock().await;
    let mut st = status_lock.lock().await;
    if !allows_background_check(&st) {
        return;
    }
    match result {
        Some(update) => {
            let version = update.version.clone();
            *pending = Some(update);
            *st = UpdateStatus::Available { version };
        }
        None => {
            *pending = None;
            *st = UpdateStatus::UpToDate;
        }
    }
    apply_update_status(item, &st, &app.package_info().version.to_string());
}

async fn handle_update_action(
    app: &tauri::AppHandle,
    item: &tauri::menu::MenuItem<Wry>,
    status_lock: Arc<tokio::sync::Mutex<UpdateStatus>>,
    pending_update: Arc<tokio::sync::Mutex<Option<tauri_plugin_updater::Update>>>,
) {
    let current_version = app.package_info().version.to_string();
    let current = {
        let st = status_lock.lock().await;
        st.clone()
    };

    match current {
        UpdateStatus::Idle | UpdateStatus::Failed => {
            perform_update_check(app, item, &status_lock, &pending_update).await;
        }
        UpdateStatus::Available { version } => {
            let pending = pending_update.lock().await.take();
            let Some(update) = pending else {
                // Nothing is left to install, so look again and report the result.
                perform_update_check(app, item, &status_lock, &pending_update).await;
                return;
            };
            let downloading = UpdateStatus::Downloading {
                version: version.clone(),
            };
            set_update_status(item, &status_lock, downloading, &current_version).await;
            let result = match update.download(|_, _| {}, || {}).await {
                Ok(installer) => {
                    let installing = UpdateStatus::Installing {
                        version: version.clone(),
                    };
                    set_update_status(item, &status_lock, installing, &current_version).await;
                    // Installing ends this process. Until here a failure leaves the vault and
                    // the keyboard engine untouched.
                    let closing = app.clone();
                    let _ = tauri::async_runtime::spawn_blocking(move || {
                        crate::desktop::release_input(&closing);
                    })
                    .await;
                    let installed = update.install(installer);
                    if installed.is_err() {
                        if let Err(error) = crate::recover_engine(app.clone()).await {
                            let _ = app.emit("operation-error", error);
                        }
                    }
                    installed
                }
                Err(error) => Err(error),
            };
            match result {
                Ok(()) => app.request_restart(),
                Err(e) => {
                    // Keep the verified release information for another attempt.
                    *pending_update.lock().await = Some(update);
                    let available = UpdateStatus::Available {
                        version: version.clone(),
                    };
                    set_update_status(item, &status_lock, available, &current_version).await;
                    let fail_msg = format!(
                        "업데이트 다운로드 및 설치에 실패했습니다.\n\n{e}\n\nGitHub 릴리스 페이지를 브라우저로 여시겠습니까?"
                    );
                    let confirmed = app
                        .dialog()
                        .message(fail_msg)
                        .title("Challa 업데이트")
                        .kind(MessageDialogKind::Error)
                        .buttons(MessageDialogButtons::YesNo)
                        .blocking_show();
                    if confirmed {
                        let url = format!("https://github.com/cloim/Challa/releases/tag/v{version}");
                        if let Err(error) = crate::desktop::open_external(url.as_ref()) {
                            show_update_error(app, error);
                        }
                    }
                }
            }
        }
        _ => {}
    }
}
#[derive(Clone)]
pub struct QuickRequest {
    token: u64,
    target: (usize, usize),
    pid: u32,
    expected: String,
    snippet_id: Option<String>,
    profile: String,
    created: Instant,
    vault_generation: u64,
}
#[derive(Serialize, PartialEq, Eq)]
pub struct ProductivityState {
    settings: ProfileSettings,
    effective_profile: String,
    application: String,
    readiness: HashMap<String, String>,
    shortcut_error: Option<String>,
    settings_error: Option<String>,
}
fn snapshot(state: &AppState) -> Result<ProductivityState, String> {
    let settings = state.settings.lock().map_err(|e| e.to_string())?.clone();
    let profile = state.profiles.get();
    let ready: HashSet<_> = state.bitwarden.prepared_references().into_iter().collect();
    let unlocked = state.bitwarden.status() == challa_bitwarden::VaultStatus::Unlocked;
    let engine = get_engine_status_from(state);
    let matcher = state.matcher.lock().map_err(|e| e.to_string())?.clone();
    let mut readiness = HashMap::new();
    for snippet in matcher.list_snippets() {
        let reason = if !snippet.enabled {
            "disabled"
        } else if engine.1 {
            "paused"
        } else if !engine.0 {
            "engine_error"
        } else if snippet.profile != "common" && snippet.profile != profile {
            "profile"
        } else {
            match &snippet.content {
                SnippetContent::BitwardenRef { item_id, field } => {
                    if !unlocked {
                        "vault_locked"
                    } else if !ready.contains(&challa_bitwarden::VaultReference {
                        item_id: item_id.clone(),
                        field: field.clone(),
                    }) {
                        "field_missing"
                    } else {
                        "ready"
                    }
                }
                SnippetContent::PlainText(text)
                    if snippet.template
                        && text.contains("{{")
                        && challa_core::template::fields(text).is_ok_and(|f| !f.is_empty()) =>
                {
                    "template"
                }
                _ => "ready",
            }
        };
        readiness.insert(snippet.id.clone(), reason.into());
    }
    Ok(ProductivityState {
        settings,
        effective_profile: profile.into(),
        application: interactive::application(interactive::current_target()),
        readiness,
        shortcut_error: state.shortcut_error.lock().ok().and_then(|e| e.clone()),
        settings_error: state.settings_error.lock().ok().and_then(|e| e.clone()),
    })
}
fn get_engine_status_from(state: &AppState) -> (bool, bool) {
    state
        .hook
        .lock()
        .ok()
        .and_then(|h| h.as_ref().map(|h| (h.is_active(), h.is_paused())))
        .unwrap_or((false, false))
}
#[tauri::command]
pub fn get_productivity_state(state: State<'_, AppState>) -> Result<ProductivityState, String> {
    snapshot(&state)
}
/// A damaged settings file must not keep the app from starting. The file is kept for inspection.
pub fn load_settings(path: &Path) -> (ProfileSettings, Option<String>) {
    let loaded = storage::load_value::<ProfileSettings>(path).and_then(|saved| {
        let settings = saved.unwrap_or_default();
        settings.validate()?;
        Ok(settings)
    });
    match loaded {
        Ok(settings) => (settings, None),
        Err(error) => {
            tracing::warn!("Profile settings could not be loaded: {error}");
            if let Err(error) = std::fs::copy(path, path.with_extension("damaged.dpapi")) {
                tracing::warn!("Damaged profile settings could not be kept: {error}");
            }
            (
                ProfileSettings::default(),
                Some("작업 프로필 설정을 읽지 못해 기본값으로 시작했어요. 프로필 설정을 확인하고 다시 저장해 주세요".into()),
            )
        }
    }
}
/// The settings lock covers the short file write. The library lock is not used here because a
/// vault operation can hold it for a minute, which would freeze the tray menu.
fn change_settings(
    app: &tauri::AppHandle,
    change: impl FnOnce(&mut ProfileSettings),
) -> Result<(), String> {
    let state = app.state::<AppState>();
    let active_profile = {
        let mut settings = state.settings.lock().map_err(|e| e.to_string())?;
        let mut next = settings.clone();
        change(&mut next);
        next.validate()?;
        storage::save_value(&state.storage_path.with_file_name("settings.dpapi"), &next)?;
        state.profiles.set_key_input_apps(&next.key_input_apps);
        state.profiles.set_remote_input(next.remote_input);
        // Common snippets only, until the state loop applies the new profile.
        state.profiles.set_target(0, "common");
        *settings = next;
        settings.active_profile.clone()
    };
    if let Ok(mut error) = state.settings_error.lock() {
        *error = None;
    }
    update_tray_profile_checked(app, &active_profile);
    let _ = app.emit("library-changed", ());
    Ok(())
}
#[tauri::command]
pub async fn save_profiles(app: tauri::AppHandle, settings: ProfileSettings) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        change_settings(&app, |current| *current = settings)
    })
    .await
    .map_err(|e| e.to_string())?
}
// Runs while the user types. Keep it off the main thread, which also paints the window.
#[tauri::command(async)]
pub fn diagnose_snippet(
    state: State<'_, AppState>,
    snippet: Snippet,
) -> Result<Vec<String>, String> {
    let matcher = state.matcher.lock().map_err(|e| e.to_string())?.clone();
    Ok(conflicts(&snippet, matcher.list_snippets()))
}
pub fn conflicts<'a>(
    draft: &'a Snippet,
    rows: impl IntoIterator<Item = &'a Snippet>,
) -> Vec<String> {
    let mut messages = Vec::new();
    let draft_matcher = challa_core::SnippetMatcher::from_snippets([draft.clone()]);
    for other in rows.into_iter().filter(|s| {
        s.id != draft.id
            && (s.profile == draft.profile || s.profile == "common" || draft.profile == "common")
    }) {
        if other.keyword == draft.keyword
            && (other.trigger_mode == draft.trigger_mode
                || other.trigger_mode == TriggerMode::Delimiter
                || draft.trigger_mode == TriggerMode::Delimiter)
        {
            messages.push(format!("「{}」와 단축어 및 실행 조건이 겹쳐요", other.name));
            continue;
        }
        if !other.enabled || !draft.enabled {
            continue;
        }
        let other_matcher = challa_core::SnippetMatcher::from_snippets([other.clone()]);
        for (matcher, first, second) in [
            (&other_matcher, other, draft),
            (&draft_matcher, draft, other),
        ] {
            let mut typed = String::new();
            for ch in second.keyword.chars() {
                typed.push(ch);
                if matcher
                    .find_match_in_profile(&typed, &first.profile)
                    .is_some()
                {
                    messages.push(format!(
                        "「{}」 입력 중 「{}」가 먼저 실행될 수 있어요",
                        second.name, first.name
                    ));
                    break;
                }
            }
        }
    }
    messages.sort();
    messages.dedup();
    messages
}
#[derive(Serialize)]
pub struct QuickContext {
    token: u64,
    snippet_id: Option<String>,
    application: String,
    profile: String,
}
#[tauri::command]
pub fn get_quick_context(state: State<'_, AppState>) -> Result<QuickContext, String> {
    let request = state.quick.lock().map_err(|e| e.to_string())?;
    let request = request
        .as_ref()
        .ok_or("입력할 앱에서 Ctrl+Alt+Space를 눌러 주세요")?;
    Ok(QuickContext {
        token: request.token,
        snippet_id: request.snippet_id.clone(),
        application: interactive::application(request.target),
        profile: request.profile.clone(),
    })
}
/// The management window is usually hidden in the tray, so a failure is shown where the user is.
fn open_or_explain(
    app: &tauri::AppHandle,
    target: (usize, usize),
    snippet_id: Option<String>,
    expected: String,
) {
    let Err(error) = open(app, target, snippet_id, expected) else {
        return;
    };
    let _ = app.emit("operation-error", &error);
    if interactive::process_id(target) == std::process::id() {
        return;
    }
    if let Some(window) = app.get_webview_window("quick") {
        if window.show().is_ok() {
            let _ = window.set_focus();
            let _ = window.emit("quick-error", error);
        }
    }
}
fn open(
    app: &tauri::AppHandle,
    target: (usize, usize),
    snippet_id: Option<String>,
    expected: String,
) -> Result<(), String> {
    let state = app.state::<AppState>();
    let pid = interactive::process_id(target);
    let privacy = state.privacy.lock().map_err(|e| e.to_string())?.clone();
    // Right after a focus change the input field is still being checked.
    let deadline = Instant::now() + Duration::from_millis(200);
    while privacy.is_input_blocked()
        && interactive::current_target() == target
        && Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    if pid == 0 || pid == std::process::id() || target.1 == 0 || privacy.is_input_blocked() {
        return Err("입력할 앱의 일반 입력창에서 실행해 주세요".into());
    }
    if !get_engine_status_from(&state).0 || get_engine_status_from(&state).1 {
        return Err("입력 엔진을 재개한 뒤 실행해 주세요".into());
    }
    let profile = state
        .settings
        .lock()
        .map_err(|e| e.to_string())?
        .effective(&interactive::application(target))
        .to_string();
    *state.quick.lock().map_err(|e| e.to_string())? = Some(QuickRequest {
        token: NEXT_REQUEST.fetch_add(1, Ordering::Relaxed),
        target,
        pid,
        expected,
        snippet_id,
        profile,
        created: Instant::now(),
        vault_generation: state.bitwarden.generation(),
    });
    let window = app
        .get_webview_window("quick")
        .ok_or("빠른 호출창을 열 수 없어요")?;
    window.show().map_err(|e| e.to_string())?;
    window.set_focus().map_err(|e| e.to_string())?;
    let _ = window.emit("quick-open", ());
    Ok(())
}
pub fn dismiss(app: &tauri::AppHandle, restore: bool) {
    let state = app.state::<AppState>();
    let request = state.quick.lock().ok().and_then(|mut r| r.take());
    if let Some(window) = app.get_webview_window("quick") {
        if request.is_some() {
            let _ = window.emit("quick-close", ());
        }
        let _ = window.hide();
    }
    if restore {
        if let Some(request) = request {
            let _ = interactive::restore(request.target, request.pid);
        }
    }
}
#[tauri::command]
pub fn cancel_quick(app: tauri::AppHandle) {
    dismiss(&app, true);
}
#[tauri::command]
pub async fn submit_quick(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    token: u64,
    snippet_id: String,
    values: BTreeMap<String, String>,
) -> Result<(), String> {
    let snippet = state
        .matcher
        .lock()
        .map_err(|e| e.to_string())?
        .get(&snippet_id)
        .cloned()
        .ok_or("스니펫을 다시 선택해 주세요")?;
    let request = {
        let guard = state.quick.lock().map_err(|e| e.to_string())?;
        let request = guard.as_ref().ok_or("빠른 호출을 다시 실행해 주세요")?;
        if request.token != token
            || request.created.elapsed() > Duration::from_secs(300)
            || request
                .snippet_id
                .as_ref()
                .is_some_and(|id| id != &snippet_id)
            || !snippet.enabled
            || (snippet.profile != "common" && snippet.profile != request.profile)
        {
            return Err("입력 요청 또는 프로필이 바뀌었어요. 다시 실행해 주세요".into());
        }
        request.clone()
    };
    let vault = state.bitwarden.clone();
    let privacy = state.privacy.lock().map_err(|e| e.to_string())?.clone();
    let paused = get_engine_status_from(&state).1;
    if paused {
        return Err("입력 엔진을 재개해 주세요".into());
    }
    if state
        .settings
        .lock()
        .map_err(|e| e.to_string())?
        .effective(&interactive::application(request.target))
        != request.profile
    {
        return Err("작업 프로필이 바뀌었어요. 다시 실행해 주세요".into());
    }
    let window = app
        .get_webview_window("quick")
        .ok_or("빠른 호출창을 다시 열어 주세요")?;
    let generation = request.vault_generation;
    let text = match &snippet.content {
        SnippetContent::PlainText(text) => zeroize::Zeroizing::new(if snippet.template {
            challa_core::template::render(text, &values)?
        } else {
            text.clone()
        }),
        SnippetContent::BitwardenRef { item_id, field } => {
            if !vault.is_current(generation) {
                return Err("보관함 잠금을 해제한 뒤 빠른 호출을 다시 실행해 주세요".into());
            }
            vault
                .get_field(item_id, field)
                .map_err(|e| e.to_string())?
                .into_secret()
        }
    };
    if !window.is_focused().unwrap_or(false) {
        return Err("빠른 호출창이 닫혔어요. 다시 실행해 주세요".into());
    }
    {
        let mut current = state.quick.lock().map_err(|e| e.to_string())?;
        if current.as_ref().map(|r| r.token) != Some(token) {
            return Err("입력 요청이 취소됐어요".into());
        }
        current.take();
    }
    let _ = window.emit("quick-close", ());
    window.hide().map_err(|e| e.to_string())?;
    let injection_app = app.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        interactive::restore(request.target, request.pid).map_err(|e| e.to_string())?;
        let paste = !injection_app
            .state::<AppState>()
            .profiles
            .uses_key_input(&interactive::application(request.target));
        let is_vault_field = matches!(snippet.content, SnippetContent::BitwardenRef { .. });
        if is_vault_field && !vault.is_current(generation) {
            return Err("보관함이 잠겼어요".into());
        }
        let cancelled = std::sync::Arc::new(AtomicBool::new(false));
        let done = std::sync::Arc::new(AtomicBool::new(false));
        let guard_cancelled = cancelled.clone();
        let guard_done = done.clone();
        let target = request.target;
        let guard = std::thread::spawn(move || {
            while !guard_done.load(Ordering::Acquire) {
                let state = injection_app.state::<AppState>();
                if interactive::current_target() != target
                    || !get_engine_status_from(&state).0
                    || get_engine_status_from(&state).1
                {
                    guard_cancelled.store(true, Ordering::Release);
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        let result = interactive::insert(
            &text,
            &request.expected,
            request.target,
            privacy.as_ref(),
            &cancelled,
            is_vault_field.then_some((vault.as_ref(), generation)),
            paste,
        )
        .map_err(|e| e.to_string());
        done.store(true, Ordering::Release);
        let _ = guard.join();
        result
    })
    .await
    .map_err(|e| e.to_string())?;
    if let Err(error) = &result {
        let _ = app.emit("operation-error", error);
        if let Some(main) = app.get_webview_window("main") {
            let _ = main.show();
        }
    }
    result
}
pub fn setup(app: tauri::AppHandle, receiver: Receiver<EngineEvent>) -> anyhow::Result<()> {
    tauri::WebviewWindowBuilder::new(
        &app,
        "quick",
        tauri::WebviewUrl::App("index.html#/quick".into()),
    )
    .title("Challa 빠른 호출")
    .inner_size(600.0, 520.0)
    .min_inner_size(360.0, 380.0)
    .visible(false)
    .always_on_top(true)
    .skip_taskbar(true)
    .build()?;
    let tray = setup_tray(&app)
        .map_err(|_| "트레이 아이콘을 만들지 못했어요. 창을 닫으면 앱을 종료합니다".to_owned());
    crate::desktop::set_tray_result(&app, tray);
    spawn_hotkey_listener(app.clone());
    let events_app = app.clone();
    std::thread::spawn(move || {
        while let Ok(event) = receiver.recv() {
            if let EngineEvent::InteractiveExpansion {
                snippet_id,
                target,
                expected,
                revision,
            } = event
            {
                std::thread::sleep(Duration::from_millis(60));
                let state = events_app.state::<AppState>();
                let unchanged = state
                    .hook
                    .lock()
                    .ok()
                    .and_then(|h| h.as_ref().map(|h| h.input_revision() == revision))
                    .unwrap_or(false);
                if unchanged && interactive::current_target() == target {
                    open_or_explain(&events_app, target, Some(snippet_id), expected);
                }
            }
            let _ = events_app.emit(
                "engine-state",
                get_engine_status(events_app.state::<AppState>()).ok(),
            );
        }
    });
    std::thread::spawn(move || {
        let mut previous = None;
        let mut last_pid = 0;
        let mut application = String::new();
        let mut previous_library = 0;
        loop {
            let state = app.state::<AppState>();
            let target = interactive::current_target();
            let pid = interactive::process_id(target);
            if pid != 0 && pid != std::process::id() && pid != last_pid {
                application = interactive::application(target);
                last_pid = pid;
            }
            if let Ok(settings) = state.settings.lock() {
                state
                    .profiles
                    .set_target(last_pid, settings.effective(&application));
            }
            let engine = get_engine_status(app.state::<AppState>()).ok();
            let revision = state
                .matcher
                .lock()
                .map(|m| m.revision())
                .unwrap_or_default();
            let settings = state.settings.lock().ok().map(|s| s.clone());
            let shortcut_error = state.shortcut_error.lock().ok().and_then(|e| e.clone());
            // Compared about seven times a second. The readiness of every snippet is only rebuilt
            // when one of these inputs changed.
            let current = Some((
                engine.clone(),
                revision,
                state.bitwarden.fields_revision(),
                settings,
                state.profiles.get(),
                application.clone(),
                shortcut_error,
            ));
            if current != previous {
                if let Ok(mut product) = snapshot(&state) {
                    product.application = application.clone();
                    update_tray_profile_checked(&app, &product.settings.active_profile);
                    update_tray_tooltip(&app, engine.as_ref());
                    previous = current;
                    let _ = app.emit("engine-state", &engine);
                    let _ = app.emit("productivity-state", &product);
                    if revision != previous_library {
                        previous_library = revision;
                        let _ = app.emit("library-changed", ());
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(150));
        }
    });
    Ok(())
}
fn spawn_hotkey_listener(shortcut_app: tauri::AppHandle) -> bool {
    if HOTKEY_REGISTERED.load(Ordering::Acquire) {
        return true;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        #[cfg(windows)]
        // SAFETY: Registers global Ctrl+Alt+Space hotkey on this dedicated message-loop thread
        // and unregisters it before exit.
        unsafe {
            use windows::Win32::UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*};
            if RegisterHotKey(
                None,
                1,
                MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
                VK_SPACE.0 as u32,
            )
            .is_err()
            {
                if let Ok(mut error) = shortcut_app.state::<AppState>().shortcut_error.lock() {
                    *error = Some("Ctrl+Alt+Space가 다른 앱에서 사용 중이에요".into());
                }
                let _ = shortcut_app.emit(
                    "operation-error",
                    "Ctrl+Alt+Space가 다른 앱에서 사용 중이에요",
                );
                let _ = tx.send(false);
                return;
            }
            HOTKEY_REGISTERED.store(true, Ordering::Release);
            if let Ok(mut error) = shortcut_app.state::<AppState>().shortcut_error.lock() {
                *error = None;
            }
            let _ = tx.send(true);
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                if msg.message == WM_HOTKEY {
                    open_or_explain(
                        &shortcut_app,
                        interactive::current_target(),
                        None,
                        String::new(),
                    );
                }
            }
            let _ = UnregisterHotKey(None, 1);
            HOTKEY_REGISTERED.store(false, Ordering::Release);
        }
        #[cfg(not(windows))]
        {
            let _ = tx.send(false);
        }
    });
    rx.recv_timeout(Duration::from_millis(500)).unwrap_or(false)
}

#[tauri::command]
pub async fn retry_quick_hotkey(app: tauri::AppHandle) -> Result<bool, String> {
    let worker = app.clone();
    tauri::async_runtime::spawn_blocking(move || spawn_hotkey_listener(worker))
        .await
        .map_err(|e| e.to_string())
}

fn setup_tray(app: &tauri::AppHandle) -> anyhow::Result<()> {
    use tauri::{
        menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu},
        tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    };
    let initial_profile = app
        .state::<AppState>()
        .settings
        .lock()
        .map(|s| s.active_profile.clone())
        .unwrap_or_else(|_| "work".into());

    let update = MenuItem::with_id(app, "update", "업데이트 확인", true, None::<&str>)?;
    let sep1 = PredefinedMenuItem::separator(app)?;
    let show = MenuItem::with_id(app, "show", "열기", true, None::<&str>)?;
    let sep2 = PredefinedMenuItem::separator(app)?;
    let work = CheckMenuItem::with_id(
        app,
        "work",
        "업무",
        true,
        initial_profile == "work",
        None::<&str>,
    )?;
    let personal = CheckMenuItem::with_id(
        app,
        "personal",
        "개인",
        true,
        initial_profile == "personal",
        None::<&str>,
    )?;
    let profile = Submenu::with_items(app, "프로필", true, &[&work, &personal])?;
    let pause = MenuItem::with_id(app, "pause", "일시 정지 / 재개", true, None::<&str>)?;
    let recover = MenuItem::with_id(app, "recover", "엔진 복구", true, None::<&str>)?;
    let lock = MenuItem::with_id(app, "lock", "보관함 잠금", true, None::<&str>)?;
    let environment_check =
        MenuItem::with_id(app, "environment_check", "환경 점검", true, None::<&str>)?;
    let sep3 = PredefinedMenuItem::separator(app)?;
    let quit = MenuItem::with_id(app, "quit", "종료", true, None::<&str>)?;
    let menu = Menu::with_items(
        app,
        &[
            &update,
            &sep1,
            &show,
            &sep2,
            &profile,
            &pause,
            &recover,
            &lock,
            &environment_check,
            &sep3,
            &quit,
        ],
    )?;

    let update_status: Arc<tokio::sync::Mutex<UpdateStatus>> =
        Arc::new(tokio::sync::Mutex::new(UpdateStatus::Idle));
    let pending_update: Arc<tokio::sync::Mutex<Option<tauri_plugin_updater::Update>>> =
        Arc::new(tokio::sync::Mutex::new(None));

    let last_update_check: Arc<std::sync::Mutex<Option<Instant>>> =
        Arc::new(std::sync::Mutex::new(None));

    let app_auto = app.clone();
    let update_auto = update.clone();
    let status_auto = update_status.clone();
    let pending_auto = pending_update.clone();
    let last_auto = last_update_check.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(3)).await;
        loop {
            background_update_check(
                &app_auto,
                &update_auto,
                &status_auto,
                &pending_auto,
                &last_auto,
                true,
            )
            .await;
            tokio::time::sleep(UPDATE_RECHECK_INTERVAL).await;
        }
    });

    let update_open = update.clone();
    let status_open = update_status.clone();
    let pending_open = pending_update.clone();
    let last_open = last_update_check.clone();

    app.manage(TrayProfileMenu {
        work: work.clone(),
        personal: personal.clone(),
    });

    let update_click = update.clone();
    let status_click = update_status.clone();
    let pending_click = pending_update.clone();

    TrayIconBuilder::with_id(TRAY_ID)
        .icon(tauri::include_image!("icons/icon.png"))
        .tooltip("Challa")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_tray_icon_event(move |tray, event| {
            if matches!(
                event,
                TrayIconEvent::Click {
                    button: MouseButton::Right,
                    button_state: MouseButtonState::Down,
                    ..
                }
            ) {
                let app = tray.app_handle().clone();
                let item = update_open.clone();
                let st = status_open.clone();
                let pu = pending_open.clone();
                let last = last_open.clone();
                tauri::async_runtime::spawn(async move {
                    background_update_check(&app, &item, &st, &pu, &last, false).await;
                });
            }
            if matches!(
                event,
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                } | TrayIconEvent::DoubleClick {
                    button: MouseButton::Left,
                    ..
                }
            ) {
                crate::desktop::show_main(tray.app_handle());
            }
        })
        .on_menu_event(move |app, event| {
            let state = app.state::<AppState>();
            match event.id.as_ref() {
                "update" => {
                    let app_handle = app.clone();
                    let item = update_click.clone();
                    let st = status_click.clone();
                    let pu = pending_click.clone();
                    tauri::async_runtime::spawn(async move {
                        handle_update_action(&app_handle, &item, st, pu).await;
                    });
                }
                "show" => {
                    crate::desktop::show_main(app);
                }
                "work" | "personal" => {
                    if let Err(error) =
                        change_settings(app, |next| next.active_profile = event.id.as_ref().into())
                    {
                        // Windows already toggled the clicked item. Show the profile in use again.
                        if let Ok(settings) = state.settings.lock() {
                            update_tray_profile_checked(app, &settings.active_profile);
                        }
                        let _ = app.emit("operation-error", error);
                    }
                }
                "pause" => {
                    if let Ok(hook) = state.hook.lock() {
                        if let Some(hook) = hook.as_ref() {
                            hook.set_paused(!hook.is_paused());
                            if let Ok(mut b) = hook.buffer().lock() {
                                b.clear();
                            }
                        }
                    }
                }
                "recover" => {
                    let app = app.clone();
                    tauri::async_runtime::spawn(async move {
                        match crate::recover_engine(app.clone()).await {
                            Ok(status) => {
                                let _ = app.emit("engine-state", status);
                            }
                            Err(error) => {
                                let _ = app.emit("operation-error", error);
                            }
                        }
                    });
                }
                "lock" => state.bitwarden.lock(),
                "environment_check" => crate::readiness::open_environment_check(app),
                "quit" => {
                    crate::desktop::quit(app);
                }
                _ => (),
            }
        })
        .build(app)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn damaged_settings_start_with_defaults_and_are_kept() {
        let path =
            std::env::temp_dir().join(format!("challa-settings-{}.dpapi", std::process::id()));
        let kept = path.with_extension("damaged.dpapi");
        assert_eq!(load_settings(&path), (ProfileSettings::default(), None));
        let saved = ProfileSettings {
            active_profile: "personal".into(),
            ..Default::default()
        };
        storage::save_value(&path, &saved).unwrap();
        assert_eq!(load_settings(&path), (saved, None));
        std::fs::write(&path, b"damaged").unwrap();
        let (settings, error) = load_settings(&path);
        assert_eq!(settings, ProfileSettings::default());
        assert!(error.is_some());
        assert_eq!(std::fs::read(&kept).unwrap(), b"damaged");
        std::fs::remove_file(path).unwrap();
        std::fs::remove_file(kept).unwrap();
    }

    #[test]
    fn the_tray_tooltip_names_the_state_that_stops_expansion() {
        let mut engine = EngineStatus {
            active: true,
            paused: false,
            vault: "Locked".into(),
            error: None,
        };
        assert_eq!(tray_tooltip(Some(&engine)), "Challa");
        engine.error = Some("오류".into());
        assert!(tray_tooltip(Some(&engine)).contains("최근 치환"));
        engine.paused = true;
        assert!(tray_tooltip(Some(&engine)).contains("일시 정지"));
        engine.active = false;
        assert!(tray_tooltip(Some(&engine)).contains("엔진"));
    }

    #[test]
    fn conflicts_in_a_large_library_are_found_quickly() {
        let rows: Vec<_> = (0..10_000)
            .map(|i| Snippet::plain_text(i.to_string(), "이름", format!(":key{i}"), "본문"))
            .collect();
        let draft = Snippet::plain_text("draft", "새 항목", ":key", "본문");
        let started = Instant::now();
        assert!(!conflicts(&draft, &rows).is_empty());
        eprintln!("conflicts with 10,000 snippets: {:?}", started.elapsed());
    }

    #[test]
    fn background_update_check_keeps_user_driven_states() {
        assert!(allows_background_check(&UpdateStatus::Idle));
        assert!(allows_background_check(&UpdateStatus::UpToDate));
        assert!(allows_background_check(&UpdateStatus::Failed));
        assert!(!allows_background_check(&UpdateStatus::Checking));
        let version = "0.2.3".to_string();
        assert!(!allows_background_check(&UpdateStatus::Available { version: version.clone() }));
        assert!(!allows_background_check(&UpdateStatus::Downloading { version: version.clone() }));
        assert!(!allows_background_check(&UpdateStatus::Installing { version }));
    }

    #[test]
    fn tray_open_update_check_respects_cooldown() {
        let last = std::sync::Mutex::new(None);
        assert!(claim_update_check(&last, false));
        assert!(!claim_update_check(&last, false));
        assert!(claim_update_check(&last, true));
        *last.lock().unwrap() = Some(Instant::now() - UPDATE_CHECK_COOLDOWN - Duration::from_secs(1));
        assert!(claim_update_check(&last, false));
    }

    #[test]
    fn update_status_labels_follow_balance_guidelines() {
        let v = "0.2.1";
        assert_eq!(
            UpdateStatus::Idle.menu_text_and_enabled(v),
            ("업데이트 확인".to_string(), true)
        );
        assert_eq!(
            UpdateStatus::Checking.menu_text_and_enabled(v),
            ("업데이트 확인 중...".to_string(), false)
        );
        assert_eq!(
            UpdateStatus::UpToDate.menu_text_and_enabled(v),
            ("최신 버전 (v0.2.1)".to_string(), false)
        );
        assert_eq!(
            UpdateStatus::Failed.menu_text_and_enabled(v),
            ("업데이트 확인 실패 (v0.2.1)".to_string(), true)
        );
        assert_eq!(
            UpdateStatus::Available {
                version: "0.2.2".into()
            }
            .menu_text_and_enabled(v),
            ("업데이트 하기 (v0.2.2)".to_string(), true)
        );
        assert_eq!(
            UpdateStatus::Downloading {
                version: "0.2.2".into()
            }
            .menu_text_and_enabled(v),
            ("업데이트 다운로드 중 (v0.2.2)".to_string(), false)
        );
        assert_eq!(
            UpdateStatus::Installing {
                version: "0.2.2".into()
            }
            .menu_text_and_enabled(v),
            ("업데이트 설치 중 (v0.2.2)".to_string(), false)
        );
    }

    #[test]
    fn conflicts_include_prefix_suffix_and_overlapping_delimiters() {
        let short = Snippet::plain_text("1", "짧은 서명", ":sig", "a");
        let long = Snippet::plain_text("2", "긴 서명", ":signature", "b");
        assert!(!conflicts(&long, [&short]).is_empty());
        assert!(!conflicts(&short, [&long]).is_empty());
        let mut isolated = long.clone();
        isolated.profile = "personal".into();
        let mut work = short.clone();
        work.profile = "work".into();
        assert!(conflicts(&isolated, [&work]).is_empty());
        let delimiter =
            Snippet::plain_text_with_trigger("3", "구분", ":sig", "c", TriggerMode::Delimiter);
        let space = Snippet::plain_text_with_trigger("4", "공백", ":sig", "d", TriggerMode::Space);
        assert!(!conflicts(&space, [&delimiter]).is_empty());
    }
}
