//! Single-source dependency manifest, parallel read-only startup checks, persistence,
//! consented preparation actions, and non-interactive `doctor` CLI mode for Challa.

use crate::{desktop, storage, AppState};
use challa_bitwarden::CliProbeStatus;
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tauri::{Emitter, Manager, State};

pub const WEBVIEW2_MIN_VERSION: &str = "100.0.0.0";
pub const BITWARDEN_CLI_MIN_VERSION: &str = "2024.1.0";
pub const WEBVIEW2_DOWNLOAD_URL: &str =
    "https://developer.microsoft.com/en-us/microsoft-edge/webview2/";
pub const BITWARDEN_CLI_DOWNLOAD_URL: &str = "https://bitwarden.com/help/cli/";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DependencyOwner {
    EndUser,
    Operator,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadinessStatus {
    Ready,
    Missing,
    Outdated,
    Misconfigured,
    CheckFailed,
}

impl ReadinessStatus {
    pub fn cli_tag(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Missing => "missing",
            Self::Outdated => "outdated",
            Self::Misconfigured => "misconfigured",
            Self::CheckFailed => "check failed",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrimaryActionKind {
    Recheck,
    RecoverEngine,
    OpenDownload,
    AutoInstall,
    OpenConfigFolder,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InstallConsentSpec {
    pub method: String,
    pub source: String,
    pub location: String,
    pub size_hint: String,
    pub elevation: String,
    pub command: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DependencySpec {
    pub id: String,
    pub name: String,
    pub purpose: String,
    pub required: bool,
    pub owner: DependencyOwner,
    pub check_method: String,
    pub min_version: Option<String>,
    pub prepare_method: String,
    pub disabled_feature: Option<String>,
    pub primary_action: PrimaryActionKind,
    pub primary_action_label: String,
    pub download_url: Option<String>,
    pub copy_command: Option<String>,
    pub supports_path_picker: bool,
    pub timeout_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DependencyCheckResult {
    pub id: String,
    pub name: String,
    pub purpose: String,
    pub required: bool,
    pub owner: DependencyOwner,
    pub check_method: String,
    pub min_version: Option<String>,
    pub prepare_method: String,
    pub disabled_feature: Option<String>,
    pub primary_action: PrimaryActionKind,
    pub primary_action_label: String,
    pub download_url: Option<String>,
    pub copy_command: Option<String>,
    pub supports_path_picker: bool,
    pub install_consent: Option<InstallConsentSpec>,
    pub status: ReadinessStatus,
    pub detected_version: Option<String>,
    pub detected_path: Option<String>,
    pub reason: Option<String>,
    pub skipped: bool,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SavedItemResult {
    pub id: String,
    pub status: ReadinessStatus,
    pub detected_version: Option<String>,
    pub detected_path: Option<String>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default)]
pub struct ReadinessPersistence {
    pub completed: bool,
    pub last_step_id: Option<String>,
    pub skipped_optional: Vec<String>,
    pub custom_bw_path: Option<String>,
    pub last_checked_at: Option<u64>,
    pub last_results: Vec<SavedItemResult>,
    pub bw_cli: Option<challa_bitwarden::CliStamp>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReadinessReport {
    pub checked_at: u64,
    pub required_ready: bool,
    pub overall_ready: bool,
    pub needs_onboarding: bool,
    pub resume_step_id: Option<String>,
    pub launch_setup_requested: bool,
    pub persistence: ReadinessPersistence,
    pub items: Vec<DependencyCheckResult>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InstallOutcome {
    pub success: bool,
    pub message: String,
    pub log: String,
    pub report: ReadinessReport,
}

pub struct ReadinessState {
    path: PathBuf,
    data_directory: PathBuf,
    persistence: Mutex<ReadinessPersistence>,
    onboarding_active: AtomicBool,
    launch_setup_requested: AtomicBool,
}

impl ReadinessState {
    pub fn load(data_directory: &Path, launch_setup_requested: bool) -> Self {
        let path = data_directory.join("readiness.json");
        let persistence = load_persistence(&path).unwrap_or_default();
        Self {
            path,
            data_directory: data_directory.to_path_buf(),
            persistence: Mutex::new(persistence),
            onboarding_active: AtomicBool::new(false),
            launch_setup_requested: AtomicBool::new(launch_setup_requested),
        }
    }

    pub fn custom_bw_path(&self) -> Option<PathBuf> {
        self.persistence
            .lock()
            .ok()
            .and_then(|p| p.custom_bw_path.as_ref().map(PathBuf::from))
    }

    pub fn is_onboarding_active(&self) -> bool {
        self.onboarding_active.load(Ordering::Acquire)
    }

    pub fn set_onboarding_active(&self, active: bool) {
        self.onboarding_active.store(active, Ordering::Release);
    }

    pub fn take_launch_setup_requested(&self) -> bool {
        self.launch_setup_requested.swap(false, Ordering::AcqRel)
    }
}

/// Single manifest of every Challa startup dependency.
/// Required items appear first; optional items appear after them.
pub fn dependency_manifest() -> Vec<DependencySpec> {
    vec![
        DependencySpec {
            id: "storage_dpapi".into(),
            name: "암호화 설정 저장소 (DPAPI)".into(),
            purpose: "스니펫과 설정을 현재 Windows 계정으로 암호화해 ~/.config/challa에 저장해요"
                .into(),
            required: true,
            owner: DependencyOwner::EndUser,
            check_method: "설정 폴더 접근, Windows DPAPI 암복호화 및 저장 파일 무결성 읽기 전용 확인"
                .into(),
            min_version: None,
            prepare_method: "Windows 계정 세션과 ~/.config/challa 폴더 권한을 확인한 뒤 다시 점검하세요"
                .into(),
            disabled_feature: None,
            primary_action: PrimaryActionKind::OpenConfigFolder,
            primary_action_label: "설정 폴더 열기".into(),
            download_url: None,
            copy_command: Some("explorer \"%USERPROFILE%\\.config\\challa\"".into()),
            supports_path_picker: false,
            timeout_ms: 2_000,
        },
        DependencySpec {
            id: "keyboard_hook".into(),
            name: "전역 입력 엔진 (Windows 키보드 훅)".into(),
            purpose: "다른 앱에서 입력한 단축어를 감지해 등록된 문구로 자동 치환해요".into(),
            required: true,
            owner: DependencyOwner::EndUser,
            check_method: "Windows 저수준 키보드 훅(WH_KEYBOARD_LL) 활성 상태와 오류 여부 확인"
                .into(),
            min_version: None,
            prepare_method: "입력 엔진을 복구하거나 보안 프로그램의 키보드 훅 차단을 해제하세요"
                .into(),
            disabled_feature: None,
            primary_action: PrimaryActionKind::RecoverEngine,
            primary_action_label: "엔진 복구".into(),
            download_url: None,
            copy_command: None,
            supports_path_picker: false,
            timeout_ms: 2_000,
        },
        DependencySpec {
            id: "webview2".into(),
            name: "Microsoft Edge WebView2 런타임".into(),
            purpose: "Challa 관리 화면과 빠른 호출창을 표시하는 Windows 기본 런타임이에요".into(),
            required: true,
            owner: DependencyOwner::EndUser,
            check_method: "Windows WebView2 런타임 설치 여부와 최소 버전(100.0.0.0) 확인".into(),
            min_version: Some(WEBVIEW2_MIN_VERSION.into()),
            prepare_method:
                "공식 Microsoft WebView2 런타임을 설치하거나 winget install --id Microsoft.EdgeWebView2Runtime --exact 명령을 실행하세요"
                    .into(),
            disabled_feature: None,
            primary_action: PrimaryActionKind::OpenDownload,
            primary_action_label: "다운로드 페이지 열기".into(),
            download_url: Some(WEBVIEW2_DOWNLOAD_URL.into()),
            copy_command: Some(
                "winget install --id Microsoft.EdgeWebView2Runtime --exact".into(),
            ),
            supports_path_picker: false,
            timeout_ms: 2_000,
        },
        DependencySpec {
            id: "system_tray".into(),
            name: "시스템 트레이 아이콘".into(),
            purpose: "창을 닫아도 백그라운드에서 단축어를 유지하고 트레이 메뉴로 제어해요".into(),
            required: false,
            owner: DependencyOwner::EndUser,
            check_method: "Windows 작업 표시줄 알림 영역 트레이 아이콘 등록 상태 확인".into(),
            min_version: None,
            prepare_method: "Windows 작업 표시줄(Explorer) 상태를 확인하고 다시 점검하세요".into(),
            disabled_feature: Some("트레이 백그라운드 실행과 닫기 시 숨기기".into()),
            primary_action: PrimaryActionKind::Recheck,
            primary_action_label: "다시 확인".into(),
            download_url: None,
            copy_command: None,
            supports_path_picker: false,
            timeout_ms: 2_000,
        },
        DependencySpec {
            id: "quick_hotkey".into(),
            name: "빠른 호출 단축키 (Ctrl+Alt+Space)".into(),
            purpose: "어느 앱에서나 Ctrl+Alt+Space로 스니펫 검색과 빈칸 템플릿을 열어요".into(),
            required: false,
            owner: DependencyOwner::EndUser,
            check_method: "전역 단축키 Ctrl+Alt+Space 등록 충돌 여부 확인".into(),
            min_version: None,
            prepare_method: "Ctrl+Alt+Space를 사용 중인 다른 앱의 단축키를 변경한 뒤 다시 확인하세요"
                .into(),
            disabled_feature: Some("전역 빠른 호출 단축키 (Ctrl+Alt+Space)".into()),
            primary_action: PrimaryActionKind::Recheck,
            primary_action_label: "다시 확인".into(),
            download_url: None,
            copy_command: None,
            supports_path_picker: false,
            timeout_ms: 2_000,
        },
        DependencySpec {
            id: "bitwarden_cli".into(),
            name: "Bitwarden 공식 CLI (bw)".into(),
            purpose: "Bitwarden 보관함의 비밀번호, 아이디와 TOTP를 단축어로 안전하게 연결해요"
                .into(),
            required: false,
            owner: DependencyOwner::EndUser,
            check_method: "신뢰된 경로의 공식 bw 실행 파일 검증(ACL)과 bw --version 확인(타임아웃 15초)"
                .into(),
            min_version: Some(BITWARDEN_CLI_MIN_VERSION.into()),
            prepare_method:
                "공식 Bitwarden CLI를 설치(winget install --id Bitwarden.CLI --exact 또는 npm install -g @bitwarden/cli)하거나 신뢰된 경로를 지정하세요"
                    .into(),
            disabled_feature: Some("Bitwarden 보관함 연동 및 비밀번호 자동 입력".into()),
            primary_action: PrimaryActionKind::AutoInstall,
            primary_action_label: "자동 설치".into(),
            download_url: Some(BITWARDEN_CLI_DOWNLOAD_URL.into()),
            copy_command: Some("npm install -g @bitwarden/cli".into()),
            supports_path_picker: true,
            timeout_ms: 15_000,
        },
    ]
}

#[derive(Debug, Clone)]
pub struct ProbeOutcome {
    pub status: ReadinessStatus,
    pub detected_version: Option<String>,
    pub detected_path: Option<String>,
    pub reason: Option<String>,
    pub install_consent: Option<InstallConsentSpec>,
}

/// Runtime observations captured before running read-only probes.
#[derive(Debug, Clone)]
pub struct RuntimeContext {
    pub data_directory: PathBuf,
    pub startup_error: Option<String>,
    pub desktop_error: Option<String>,
    pub hook_active: Option<bool>,
    pub engine_error: Option<String>,
    pub tray_available: Option<bool>,
    pub shortcut_error: Option<String>,
    pub custom_bw_path: Option<PathBuf>,
    /// Version of the CLI file seen by an earlier check. Shared with the probe thread.
    pub bw_cli: Arc<Mutex<Option<challa_bitwarden::CliStamp>>>,
}

pub fn parse_version(raw: &str) -> Option<Vec<u64>> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    let core = trimmed.split(['-', '+', ' ']).next()?;
    if core.is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    for segment in core.split('.') {
        if segment.is_empty() || !segment.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        parts.push(segment.parse::<u64>().ok()?);
    }
    (!parts.is_empty()).then_some(parts)
}

pub fn version_meets_minimum(detected: &str, minimum: &str) -> Option<bool> {
    let actual = parse_version(detected)?;
    let required = parse_version(minimum)?;
    let len = actual.len().max(required.len());
    for i in 0..len {
        let a = *actual.get(i).unwrap_or(&0);
        let r = *required.get(i).unwrap_or(&0);
        if a != r {
            return Some(a > r);
        }
    }
    Some(true)
}

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn detect_available_bw_installer() -> Option<InstallConsentSpec> {
    if let Some(winget) = find_trusted_in_path(&["winget.exe"]) {
        let _ = winget;
        return Some(InstallConsentSpec {
            method: "winget".into(),
            source: "Microsoft Winget 공식 저장소 (Bitwarden.CLI)".into(),
            location: "%LOCALAPPDATA%\\Microsoft\\WinGet\\Packages (현재 사용자)".into(),
            size_hint: "약 35 MB".into(),
            elevation: "권한 상승 불필요 (현재 사용자 권한)".into(),
            command: "winget install --id Bitwarden.CLI --exact --source winget".into(),
        });
    }
    if find_trusted_in_path(&["npm.cmd", "node.exe"]).is_some() {
        return Some(InstallConsentSpec {
            method: "npm".into(),
            source: "npm 공식 레지스트리 (@bitwarden/cli)".into(),
            location: "전역 npm 패키지 폴더 (현재 사용자)".into(),
            size_hint: "약 40 MB".into(),
            elevation: "권한 상승 불필요 (현재 사용자 권한)".into(),
            command: "npm install -g @bitwarden/cli".into(),
        });
    }
    None
}

fn find_trusted_in_path(names: &[&str]) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&paths) {
        for name in names {
            let candidate = dir.join(name);
            if challa_bitwarden::is_trusted_executable(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

fn check_storage_dpapi(ctx: &RuntimeContext) -> ProbeOutcome {
    let display_path = ctx.data_directory.display().to_string();
    if !ctx.data_directory.is_absolute() {
        return ProbeOutcome {
            status: ReadinessStatus::Misconfigured,
            detected_version: None,
            detected_path: Some(display_path),
            reason: Some("설정 폴더 경로가 절대 경로가 아니에요".into()),
            install_consent: None,
        };
    }
    if ctx.data_directory.exists() && !ctx.data_directory.is_dir() {
        return ProbeOutcome {
            status: ReadinessStatus::Misconfigured,
            detected_version: None,
            detected_path: Some(display_path),
            reason: Some("설정 경로에 폴더 대신 일반 파일이 있어요".into()),
            install_consent: None,
        };
    }
    if !ctx.data_directory.exists() {
        let ancestor_ok = ctx
            .data_directory
            .ancestors()
            .find(|a| a.exists())
            .is_some_and(Path::is_dir);
        if !ancestor_ok {
            return ProbeOutcome {
                status: ReadinessStatus::Misconfigured,
                detected_version: None,
                detected_path: Some(display_path),
                reason: Some("설정 폴더를 만들 상위 경로에 접근할 수 없어요".into()),
                install_consent: None,
            };
        }
    }
    if let Err(error) = storage::verify_dpapi_readonly() {
        return ProbeOutcome {
            status: ReadinessStatus::CheckFailed,
            detected_version: None,
            detected_path: Some(display_path),
            reason: Some(error),
            install_consent: None,
        };
    }
    if let Some(error) = ctx.startup_error.as_ref().or(ctx.desktop_error.as_ref()) {
        return ProbeOutcome {
            status: ReadinessStatus::Misconfigured,
            detected_version: Some("Windows DPAPI".into()),
            detected_path: Some(display_path),
            reason: Some(error.clone()),
            install_consent: None,
        };
    }
    ProbeOutcome {
        status: ReadinessStatus::Ready,
        detected_version: Some("Windows DPAPI".into()),
        detected_path: Some(display_path),
        reason: None,
        install_consent: None,
    }
}

fn check_keyboard_hook(ctx: &RuntimeContext) -> ProbeOutcome {
    if let Some(active) = ctx.hook_active {
        if active && ctx.engine_error.is_none() {
            return ProbeOutcome {
                status: ReadinessStatus::Ready,
                detected_version: Some("WH_KEYBOARD_LL".into()),
                detected_path: None,
                reason: None,
                install_consent: None,
            };
        }
        return ProbeOutcome {
            status: ReadinessStatus::Misconfigured,
            detected_version: Some("WH_KEYBOARD_LL".into()),
            detected_path: None,
            reason: Some(
                ctx.engine_error
                    .clone()
                    .unwrap_or_else(|| "전역 키보드 훅이 비활성 상태예요".into()),
            ),
            install_consent: None,
        };
    }
    // Non-interactive CLI doctor probe: verify Windows allows WH_KEYBOARD_LL hook installation.
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{
            CallNextHookEx, SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL,
        };
        unsafe extern "system" fn noop_hook(
            code: i32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            // SAFETY: Forwarding to the next hook in the chain with unchanged parameters.
            unsafe { CallNextHookEx(None, code, wparam, lparam) }
        }
        // SAFETY: Installs a no-op low-level hook and unhooks it immediately in the same thread.
        let result = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(noop_hook), None, 0) };
        match result {
            Ok(hook) => {
                // SAFETY: `hook` was just returned by SetWindowsHookExW.
                let _ = unsafe { UnhookWindowsHookEx(hook) };
                ProbeOutcome {
                    status: ReadinessStatus::Ready,
                    detected_version: Some("WH_KEYBOARD_LL".into()),
                    detected_path: None,
                    reason: None,
                    install_consent: None,
                }
            }
            Err(_) => ProbeOutcome {
                status: ReadinessStatus::Misconfigured,
                detected_version: None,
                detected_path: None,
                reason: Some("Windows 저수준 키보드 훅을 등록하지 못했어요".into()),
                install_consent: None,
            },
        }
    }
    #[cfg(not(windows))]
    {
        ProbeOutcome {
            status: ReadinessStatus::Missing,
            detected_version: None,
            detected_path: None,
            reason: Some("Windows 환경에서만 전역 입력 엔진을 사용할 수 있어요".into()),
            install_consent: None,
        }
    }
}

fn check_webview2() -> ProbeOutcome {
    match tauri::webview_version() {
        Ok(version) if !version.trim().is_empty() => {
            let clean = version.trim().to_owned();
            match version_meets_minimum(&clean, WEBVIEW2_MIN_VERSION) {
                Some(true) => ProbeOutcome {
                    status: ReadinessStatus::Ready,
                    detected_version: Some(clean),
                    detected_path: None,
                    reason: None,
                    install_consent: None,
                },
                Some(false) => ProbeOutcome {
                    status: ReadinessStatus::Outdated,
                    detected_version: Some(clean),
                    detected_path: None,
                    reason: Some(format!(
                        "WebView2 런타임 {WEBVIEW2_MIN_VERSION} 이상이 필요해요"
                    )),
                    install_consent: None,
                },
                None => ProbeOutcome {
                    status: ReadinessStatus::CheckFailed,
                    detected_version: Some(clean),
                    detected_path: None,
                    reason: Some("WebView2 버전 형식을 확인하지 못했어요".into()),
                    install_consent: None,
                },
            }
        }
        Ok(_) => ProbeOutcome {
            status: ReadinessStatus::Missing,
            detected_version: None,
            detected_path: None,
            reason: Some("Microsoft Edge WebView2 런타임이 설치되어 있지 않아요".into()),
            install_consent: None,
        },
        Err(_) => ProbeOutcome {
            status: ReadinessStatus::Missing,
            detected_version: None,
            detected_path: None,
            reason: Some("Microsoft Edge WebView2 런타임을 찾지 못했어요".into()),
            install_consent: None,
        },
    }
}

fn check_system_tray(ctx: &RuntimeContext) -> ProbeOutcome {
    if let Some(available) = ctx.tray_available {
        return if available {
            ProbeOutcome {
                status: ReadinessStatus::Ready,
                detected_version: None,
                detected_path: None,
                reason: None,
                install_consent: None,
            }
        } else {
            ProbeOutcome {
                status: ReadinessStatus::Misconfigured,
                detected_version: None,
                detected_path: None,
                reason: Some("트레이 아이콘을 만들지 못했어요. 창을 닫으면 앱이 종료돼요".into()),
                install_consent: None,
            }
        };
    }
    #[cfg(windows)]
    {
        use windows::core::w;
        use windows::Win32::UI::WindowsAndMessaging::FindWindowW;
        // SAFETY: Passing a static NUL-terminated UTF-16 class name to FindWindowW.
        let found = unsafe { FindWindowW(w!("Shell_TrayWnd"), None) }
            .is_ok_and(|hwnd| !hwnd.0.is_null());
        if found {
            ProbeOutcome {
                status: ReadinessStatus::Ready,
                detected_version: None,
                detected_path: None,
                reason: None,
                install_consent: None,
            }
        } else {
            ProbeOutcome {
                status: ReadinessStatus::Missing,
                detected_version: None,
                detected_path: None,
                reason: Some("Windows 작업 표시줄(트레이 영역)을 확인하지 못했어요".into()),
                install_consent: None,
            }
        }
    }
    #[cfg(not(windows))]
    {
        ProbeOutcome {
            status: ReadinessStatus::Missing,
            detected_version: None,
            detected_path: None,
            reason: Some("Windows 작업 표시줄 트레이가 필요해요".into()),
            install_consent: None,
        }
    }
}

fn check_quick_hotkey(ctx: &RuntimeContext) -> ProbeOutcome {
    if let Some(error) = &ctx.shortcut_error {
        return ProbeOutcome {
            status: ReadinessStatus::Misconfigured,
            detected_version: Some("Ctrl+Alt+Space".into()),
            detected_path: None,
            reason: Some(error.clone()),
            install_consent: None,
        };
    }
    if ctx.tray_available.is_some() {
        // GUI process already attempted registration in productivity::setup.
        return ProbeOutcome {
            status: ReadinessStatus::Ready,
            detected_version: Some("Ctrl+Alt+Space".into()),
            detected_path: None,
            reason: None,
            install_consent: None,
        };
    }
    #[cfg(windows)]
    {
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, VK_SPACE,
        };
        const PROBE_ID: i32 = 0x4348;
        // SAFETY: Registers and immediately unregisters a probe hotkey on the current thread.
        let ok = unsafe {
            RegisterHotKey(
                None,
                PROBE_ID,
                MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
                VK_SPACE.0 as u32,
            )
        }
        .is_ok();
        if ok {
            // SAFETY: PROBE_ID was just registered on this thread.
            let _ = unsafe { UnregisterHotKey(None, PROBE_ID) };
            ProbeOutcome {
                status: ReadinessStatus::Ready,
                detected_version: Some("Ctrl+Alt+Space".into()),
                detected_path: None,
                reason: None,
                install_consent: None,
            }
        } else {
            ProbeOutcome {
                status: ReadinessStatus::Misconfigured,
                detected_version: Some("Ctrl+Alt+Space".into()),
                detected_path: None,
                reason: Some("Ctrl+Alt+Space가 다른 앱에서 사용 중이에요".into()),
                install_consent: None,
            }
        }
    }
    #[cfg(not(windows))]
    {
        ProbeOutcome {
            status: ReadinessStatus::Missing,
            detected_version: None,
            detected_path: None,
            reason: Some("Windows 전역 단축키를 지원하지 않는 환경이에요".into()),
            install_consent: None,
        }
    }
}

fn display_clean_path(path: &Path) -> String {
    let raw = path.display().to_string();
    raw.strip_prefix(r"\\?\").unwrap_or(&raw).to_owned()
}

fn check_bitwarden_cli(ctx: &RuntimeContext, timeout: Duration) -> ProbeOutcome {
    let install_consent = detect_available_bw_installer();
    let mut stamp = ctx.bw_cli.lock().ok().and_then(|stamp| stamp.clone());
    let probe = challa_bitwarden::probe_cli(ctx.custom_bw_path.as_deref(), timeout, &mut stamp);
    if let Ok(mut known) = ctx.bw_cli.lock() {
        *known = stamp;
    }
    match probe {
        CliProbeStatus::Found {
            path,
            version: Some(version),
            ..
        } => {
            let detected_path = Some(display_clean_path(&path));
            match version_meets_minimum(&version, BITWARDEN_CLI_MIN_VERSION) {
                Some(true) => ProbeOutcome {
                    status: ReadinessStatus::Ready,
                    detected_version: Some(version),
                    detected_path,
                    reason: None,
                    install_consent,
                },
                Some(false) => ProbeOutcome {
                    status: ReadinessStatus::Outdated,
                    detected_version: Some(version),
                    detected_path,
                    reason: Some(format!(
                        "Bitwarden CLI {BITWARDEN_CLI_MIN_VERSION} 이상으로 업데이트가 필요해요"
                    )),
                    install_consent,
                },
                None => ProbeOutcome {
                    status: ReadinessStatus::CheckFailed,
                    detected_version: Some(version),
                    detected_path,
                    reason: Some("Bitwarden CLI 버전 형식을 확인하지 못했어요".into()),
                    install_consent,
                },
            }
        }
        CliProbeStatus::Found {
            path,
            version: None,
            version_error,
        } => ProbeOutcome {
            status: ReadinessStatus::CheckFailed,
            detected_version: None,
            detected_path: Some(display_clean_path(&path)),
            reason: Some(
                version_error
                    .unwrap_or_else(|| "Bitwarden CLI 버전을 확인하지 못했어요".into()),
            ),
            install_consent,
        },
        CliProbeStatus::UntrustedPath { path } => ProbeOutcome {
            status: ReadinessStatus::Misconfigured,
            detected_version: None,
            detected_path: Some(display_clean_path(&path)),
            reason: Some(
                "다른 사용자가 수정할 수 있는 경로의 CLI는 보안상 사용할 수 없어요. 현재 사용자 전용 경로에 설치해 주세요"
                    .into(),
            ),
            install_consent,
        },
        CliProbeStatus::Missing => ProbeOutcome {
            status: ReadinessStatus::Missing,
            detected_version: None,
            detected_path: None,
            reason: Some("신뢰된 경로에서 공식 Bitwarden CLI(bw)를 찾지 못했어요".into()),
            install_consent,
        },
    }
}

fn evaluate_spec(spec: &DependencySpec, ctx: &RuntimeContext) -> ProbeOutcome {
    let timeout = Duration::from_millis(spec.timeout_ms);
    match spec.id.as_str() {
        "storage_dpapi" => check_storage_dpapi(ctx),
        "keyboard_hook" => check_keyboard_hook(ctx),
        "webview2" => check_webview2(),
        "system_tray" => check_system_tray(ctx),
        "quick_hotkey" => check_quick_hotkey(ctx),
        "bitwarden_cli" => check_bitwarden_cli(ctx, timeout),
        _ => ProbeOutcome {
            status: ReadinessStatus::CheckFailed,
            detected_version: None,
            detected_path: None,
            reason: Some("알 수 없는 의존성 항목이에요".into()),
            install_consent: None,
        },
    }
}

/// Runs independent dependency checks in parallel with per-item timeout enforcement.
pub fn run_checks_with<F>(
    specs: &[DependencySpec],
    persistence: &ReadinessPersistence,
    launch_setup_requested: bool,
    probe: F,
) -> ReadinessReport
where
    F: Fn(&DependencySpec) -> ProbeOutcome + Send + Sync + 'static,
{
    let probe = Arc::new(probe);
    let mut receivers = Vec::with_capacity(specs.len());

    for spec in specs {
        let (tx, rx) = mpsc::channel();
        let spec_owned = spec.clone();
        let probe_ref = Arc::clone(&probe);
        let started = Instant::now();
        std::thread::spawn(move || {
            let outcome = probe_ref(&spec_owned);
            let _ = tx.send((outcome, started.elapsed().as_millis() as u64));
        });
        receivers.push((spec, rx, started));
    }

    let mut items = Vec::with_capacity(specs.len());
    for (spec, rx, started) in receivers {
        let deadline = Duration::from_millis(spec.timeout_ms);
        let remaining = deadline.saturating_sub(started.elapsed());
        let (outcome, elapsed_ms) = match rx.recv_timeout(remaining) {
            Ok(pair) => pair,
            Err(_) => (
                ProbeOutcome {
                    status: ReadinessStatus::CheckFailed,
                    detected_version: None,
                    detected_path: None,
                    reason: Some(format!(
                        "점검 응답 시간({}초)이 초과됐어요",
                        spec.timeout_ms.div_ceil(1000)
                    )),
                    install_consent: None,
                },
                started.elapsed().as_millis() as u64,
            ),
        };
        let skipped =
            !spec.required && persistence.skipped_optional.iter().any(|id| id == &spec.id);
        let primary_action = if spec.id == "bitwarden_cli" && outcome.install_consent.is_none() {
            PrimaryActionKind::OpenDownload
        } else {
            spec.primary_action
        };
        let primary_action_label = if spec.id == "bitwarden_cli" && outcome.install_consent.is_none()
        {
            "다운로드 페이지 열기".into()
        } else {
            spec.primary_action_label.clone()
        };

        items.push(DependencyCheckResult {
            id: spec.id.clone(),
            name: spec.name.clone(),
            purpose: spec.purpose.clone(),
            required: spec.required,
            owner: spec.owner,
            check_method: spec.check_method.clone(),
            min_version: spec.min_version.clone(),
            prepare_method: spec.prepare_method.clone(),
            disabled_feature: spec.disabled_feature.clone(),
            primary_action,
            primary_action_label,
            download_url: spec.download_url.clone(),
            copy_command: spec.copy_command.clone(),
            supports_path_picker: spec.supports_path_picker,
            install_consent: outcome.install_consent,
            status: outcome.status,
            detected_version: outcome.detected_version,
            detected_path: outcome.detected_path,
            reason: outcome.reason,
            skipped,
            elapsed_ms,
        });
    }

    build_report(items, persistence.clone(), launch_setup_requested)
}

pub fn build_report(
    items: Vec<DependencyCheckResult>,
    mut persistence: ReadinessPersistence,
    launch_setup_requested: bool,
) -> ReadinessReport {
    let checked_at = now_epoch_secs();
    let required_ready = items
        .iter()
        .filter(|item| item.required)
        .all(|item| item.status == ReadinessStatus::Ready);
    let overall_ready = items
        .iter()
        .all(|item| item.status == ReadinessStatus::Ready || (!item.required && item.skipped));

    // Only open onboarding automatically when at least one required end-user item is not ready
    // (or when launched explicitly via `challa setup`).
    let needs_onboarding = !required_ready;

    let resume_step_id = if needs_onboarding {
        let saved_still_affected = persistence.last_step_id.as_ref().and_then(|saved| {
            items
                .iter()
                .find(|item| &item.id == saved && item.status != ReadinessStatus::Ready)
                .map(|item| item.id.clone())
        });
        saved_still_affected.or_else(|| {
            items
                .iter()
                .find(|item| item.required && item.status != ReadinessStatus::Ready)
                .map(|item| item.id.clone())
        })
    } else {
        None
    };

    persistence.last_checked_at = Some(checked_at);
    persistence.last_results = items
        .iter()
        .map(|item| SavedItemResult {
            id: item.id.clone(),
            status: item.status,
            detected_version: item.detected_version.clone(),
            detected_path: item.detected_path.clone(),
            reason: item.reason.clone(),
        })
        .collect();

    ReadinessReport {
        checked_at,
        required_ready,
        overall_ready,
        needs_onboarding,
        resume_step_id,
        launch_setup_requested,
        persistence,
        items,
    }
}

pub fn load_persistence(path: &Path) -> Result<ReadinessPersistence, String> {
    if !path.exists() {
        return Ok(ReadinessPersistence::default());
    }
    let content = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    serde_json::from_str(&content).map_err(|e| e.to_string())
}

pub fn save_persistence(path: &Path, value: &ReadinessPersistence) -> Result<(), String> {
    let parent = path.parent().ok_or("상태 저장 경로를 확인해 주세요")?;
    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let json = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    let temp = path.with_extension("json.pending");
    std::fs::write(&temp, json.as_bytes()).map_err(|e| e.to_string())?;
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::core::PCWSTR;
        use windows::Win32::Storage::FileSystem::{
            MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
        };
        let from: Vec<u16> = temp.as_os_str().encode_wide().chain(Some(0)).collect();
        let to: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        // SAFETY: Both `from` and `to` are NUL-terminated UTF-16 paths valid for this call.
        unsafe {
            MoveFileExW(
                PCWSTR(from.as_ptr()),
                PCWSTR(to.as_ptr()),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        }
        .map_err(|e| e.to_string())?;
    }
    #[cfg(not(windows))]
    {
        std::fs::rename(&temp, path).map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub fn run_runtime_checks(
    ctx: RuntimeContext,
    persistence: &ReadinessPersistence,
    launch_setup_requested: bool,
) -> ReadinessReport {
    let specs = dependency_manifest();
    let bw_cli = Arc::clone(&ctx.bw_cli);
    if let Ok(mut known) = bw_cli.lock() {
        known.clone_from(&persistence.bw_cli);
    }
    let ctx = Arc::new(ctx);
    let mut report = run_checks_with(&specs, persistence, launch_setup_requested, move |spec| {
        evaluate_spec(spec, &ctx)
    });
    if let Ok(known) = bw_cli.lock() {
        report.persistence.bw_cli.clone_from(&known);
    }
    report
}

fn capture_app_context(app: &tauri::AppHandle) -> RuntimeContext {
    let app_state = app.state::<AppState>();
    let readiness_state = app.state::<ReadinessState>();
    let desktop_state = app.state::<desktop::DesktopState>();

    let hook_active = app_state
        .hook
        .lock()
        .ok()
        .map(|slot| slot.as_ref().is_some_and(|h| h.is_active()));
    let engine_error = app_state
        .engine_error
        .lock()
        .ok()
        .and_then(|e| e.clone());
    let shortcut_error = app_state
        .shortcut_error
        .lock()
        .ok()
        .and_then(|e| e.clone());

    RuntimeContext {
        data_directory: readiness_state.data_directory.clone(),
        startup_error: app_state.startup_error.clone(),
        desktop_error: desktop_state.current_error(),
        hook_active,
        engine_error,
        tray_available: Some(desktop_state.is_tray_available()),
        shortcut_error,
        custom_bw_path: readiness_state.custom_bw_path(),
        bw_cli: Default::default(),
    }
}

pub fn validate_official_url(url: &str) -> Result<&'static str, String> {
    match url.trim() {
        WEBVIEW2_DOWNLOAD_URL => Ok(WEBVIEW2_DOWNLOAD_URL),
        BITWARDEN_CLI_DOWNLOAD_URL => Ok(BITWARDEN_CLI_DOWNLOAD_URL),
        _ => Err("허용된 공식 다운로드 주소만 열 수 있어요".into()),
    }
}

fn sanitize_install_log(raw: &[u8]) -> String {
    let text = String::from_utf8_lossy(raw);
    let mut lines = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        // Strip ANSI escape sequences and control characters; cap line count.
        let clean: String = trimmed
            .chars()
            .filter(|c| !c.is_control() || *c == '\t')
            .take(240)
            .collect();
        if !clean.is_empty() {
            lines.push(clean);
        }
        if lines.len() >= 40 {
            break;
        }
    }
    lines.join("\n")
}

fn execute_bw_install(method: &str, consented: bool) -> Result<String, String> {
    if !consented {
        return Err("설치 전 사용자 동의가 필요해요".into());
    }
    let mut command = match method {
        "winget" => {
            let winget = find_trusted_in_path(&["winget.exe"])
                .ok_or("신뢰된 경로에서 winget.exe를 찾지 못했어요")?;
            let mut cmd = Command::new(winget);
            cmd.args([
                "install",
                "--id",
                "Bitwarden.CLI",
                "--exact",
                "--source",
                "winget",
                "--accept-source-agreements",
                "--accept-package-agreements",
            ]);
            cmd
        }
        "npm" => {
            let npm = find_trusted_in_path(&["npm.cmd"])
                .ok_or("신뢰된 경로에서 npm.cmd를 찾지 못했어요")?;
            let mut cmd = Command::new(npm);
            cmd.args(["install", "-g", "@bitwarden/cli"]);
            cmd
        }
        _ => return Err("지원하지 않는 설치 방식이에요".into()),
    };

    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for key in [
        "BW_SESSION",
        "BW_PASSWORD",
        "BW_CLIENTID",
        "BW_CLIENTSECRET",
        "CHALLA_BW_PASSWORD",
    ] {
        command.env_remove(key);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }

    let mut child = command
        .spawn()
        .map_err(|_| "설치 도구를 실행하지 못했어요".to_owned())?;
    let started = Instant::now();
    let timeout = Duration::from_secs(180);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < timeout => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("설치 응답 시간이 초과됐어요(3분). 수동 설치를 시도해 주세요".into());
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("설치 진행 상태를 확인하지 못했어요".into());
            }
        }
    };
    let output = child
        .wait_with_output()
        .map_err(|_| "설치 로그를 읽지 못했어요".to_owned())?;
    let mut combined = Vec::new();
    combined.extend_from_slice(&output.stdout);
    if !output.stderr.is_empty() {
        combined.push(b'\n');
        combined.extend_from_slice(&output.stderr);
    }
    let log = sanitize_install_log(&combined);
    if status.success() {
        Ok(log)
    } else {
        Err(if log.is_empty() {
            "설치 명령이 비정상 종료됐어요. 수동 명령으로 설치해 주세요".into()
        } else {
            format!("설치 명령이 실패했어요\n{log}")
        })
    }
}

#[tauri::command]
pub async fn check_startup_readiness(app: tauri::AppHandle) -> Result<ReadinessReport, String> {
    let worker = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let state = worker.state::<ReadinessState>();
        let custom_bw = state.custom_bw_path();
        worker
            .state::<AppState>()
            .bitwarden
            .refresh_cli(custom_bw.as_deref());
        let ctx = capture_app_context(&worker);
        let persistence = state
            .persistence
            .lock()
            .map_err(|e| e.to_string())?
            .clone();
        let launch_setup = state.take_launch_setup_requested();
        let report = run_runtime_checks(ctx, &persistence, launch_setup);
        if let Ok(mut guard) = state.persistence.lock() {
            *guard = report.persistence.clone();
        }
        let _ = save_persistence(&state.path, &report.persistence);
        Ok(report)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub fn save_onboarding_progress(
    state: State<'_, ReadinessState>,
    last_step_id: Option<String>,
    completed: Option<bool>,
) -> Result<ReadinessPersistence, String> {
    let mut guard = state.persistence.lock().map_err(|e| e.to_string())?;
    guard.last_step_id = last_step_id;
    if let Some(done) = completed {
        guard.completed = done;
    }
    save_persistence(&state.path, &guard)?;
    Ok(guard.clone())
}

#[tauri::command]
pub fn skip_optional_dependency(
    state: State<'_, ReadinessState>,
    id: String,
    skipped: bool,
) -> Result<ReadinessPersistence, String> {
    let manifest = dependency_manifest();
    let spec = manifest
        .iter()
        .find(|item| item.id == id)
        .ok_or("존재하지 않는 의존성 항목이에요")?;
    if spec.required {
        return Err("필수 항목은 건너뛸 수 없어요".into());
    }
    let mut guard = state.persistence.lock().map_err(|e| e.to_string())?;
    guard.skipped_optional.retain(|existing| existing != &id);
    if skipped {
        guard.skipped_optional.push(id);
    }
    save_persistence(&state.path, &guard)?;
    Ok(guard.clone())
}

#[tauri::command]
pub fn set_onboarding_active(state: State<'_, ReadinessState>, active: bool) {
    state.set_onboarding_active(active);
}

#[tauri::command]
pub async fn set_custom_bitwarden_path(
    app: tauri::AppHandle,
    path: String,
) -> Result<ReadinessReport, String> {
    let worker = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let trimmed = path.trim();
        let state = worker.state::<ReadinessState>();
        if trimmed.is_empty() {
            let mut guard = state.persistence.lock().map_err(|e| e.to_string())?;
            guard.custom_bw_path = None;
            save_persistence(&state.path, &guard)?;
        } else {
            let candidate = PathBuf::from(trimmed);
            if !candidate.is_absolute() || !candidate.is_file() {
                return Err("실제 존재하는 절대 파일 경로를 선택해 주세요".into());
            }
            if !challa_bitwarden::is_trusted_executable(&candidate) {
                return Err(
                    "현재 사용자나 Windows 관리자만 수정할 수 있는 신뢰된 경로의 실행 파일만 지정할 수 있어요"
                        .into(),
                );
            }
            let mut guard = state.persistence.lock().map_err(|e| e.to_string())?;
            guard.custom_bw_path = Some(candidate.display().to_string());
            guard
                .skipped_optional
                .retain(|existing| existing != "bitwarden_cli");
            save_persistence(&state.path, &guard)?;
        }
        let custom_bw = state.custom_bw_path();
        worker
            .state::<AppState>()
            .bitwarden
            .refresh_cli(custom_bw.as_deref());
        let ctx = capture_app_context(&worker);
        let persistence = state
            .persistence
            .lock()
            .map_err(|e| e.to_string())?
            .clone();
        let report = run_runtime_checks(ctx, &persistence, false);
        if let Ok(mut guard) = state.persistence.lock() {
            *guard = report.persistence.clone();
        }
        let _ = save_persistence(&state.path, &report.persistence);
        Ok(report)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn install_bitwarden_cli(
    app: tauri::AppHandle,
    method: String,
    consented: bool,
) -> Result<InstallOutcome, String> {
    let worker = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let install_result = execute_bw_install(&method, consented);
        let state = worker.state::<ReadinessState>();
        let custom_bw = state.custom_bw_path();
        worker
            .state::<AppState>()
            .bitwarden
            .refresh_cli(custom_bw.as_deref());
        let ctx = capture_app_context(&worker);
        let persistence = state
            .persistence
            .lock()
            .map_err(|e| e.to_string())?
            .clone();
        let report = run_runtime_checks(ctx, &persistence, false);
        if let Ok(mut guard) = state.persistence.lock() {
            *guard = report.persistence.clone();
        }
        let _ = save_persistence(&state.path, &report.persistence);

        match install_result {
            Ok(log) => {
                let bw_ready = report
                    .items
                    .iter()
                    .find(|i| i.id == "bitwarden_cli")
                    .is_some_and(|i| i.status == ReadinessStatus::Ready);
                Ok(InstallOutcome {
                    success: bw_ready,
                    message: if bw_ready {
                        "Bitwarden CLI를 설치하고 확인했어요".into()
                    } else {
                        "설치 명령은 완료됐지만 새 경로를 아직 찾지 못했어요. 경로를 직접 지정하거나 다시 확인해 주세요".into()
                    },
                    log,
                    report,
                })
            }
            Err(err) => Ok(InstallOutcome {
                success: false,
                message: err
                    .lines()
                    .next()
                    .unwrap_or("설치에 실패했어요")
                    .to_owned(),
                log: err,
                report,
            }),
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub fn open_official_download(url: String) -> Result<(), String> {
    let allowed = validate_official_url(&url)?;
    #[cfg(windows)]
    desktop::open_external(allowed.as_ref())
        .map_err(|_| "브라우저에서 다운로드 페이지를 열지 못했어요".to_owned())?;
    #[cfg(not(windows))]
    {
        let _ = allowed;
    }
    Ok(())
}

#[tauri::command]
pub fn open_config_folder(state: State<'_, ReadinessState>) -> Result<(), String> {
    let target = if state.data_directory.exists() {
        state.data_directory.as_path()
    } else {
        state
            .data_directory
            .parent()
            .unwrap_or(state.data_directory.as_path())
    };
    #[cfg(windows)]
    desktop::open_external(target.as_os_str())
        .map_err(|_| "설정 폴더를 열지 못했어요".to_owned())?;
    #[cfg(not(windows))]
    {
        let _ = target;
    }
    Ok(())
}

#[tauri::command]
pub fn pick_bitwarden_cli_path(app: tauri::AppHandle) -> Result<Option<String>, String> {
    use tauri_plugin_dialog::DialogExt;
    let picked = app
        .dialog()
        .file()
        .set_title("Bitwarden CLI 실행 파일 선택 (bw.exe 또는 bw.js)")
        .add_filter("Bitwarden CLI", &["exe", "js"])
        .blocking_pick_file();
    Ok(picked.and_then(|file| file.into_path().ok()).map(|p| p.display().to_string()))
}

pub fn open_environment_check(app: &tauri::AppHandle) {
    desktop::show_main(app);
    let _ = app.emit("open-environment-check", ());
}

#[tauri::command]
pub fn request_environment_check(app: tauri::AppHandle) {
    open_environment_check(&app);
}

/// Format check results as a readable CLI checklist with preparation commands.
pub fn format_cli_checklist(report: &ReadinessReport) -> String {
    let mut out = String::new();
    out.push_str("Challa Startup Readiness Check\n");
    out.push_str("==============================\n");
    for item in &report.items {
        let tier = if item.required { "required" } else { "optional" };
        let mark = match item.status {
            ReadinessStatus::Ready => "[OK]",
            ReadinessStatus::Missing => "[MISSING]",
            ReadinessStatus::Outdated => "[OUTDATED]",
            ReadinessStatus::Misconfigured => "[MISCONFIGURED]",
            ReadinessStatus::CheckFailed => "[CHECK FAILED]",
        };
        let skipped_note = if item.skipped { " (skipped)" } else { "" };
        out.push_str(&format!(
            "{mark} {name} ({id}, {tier}){skipped_note} — {state}\n",
            name = item.name,
            id = item.id,
            state = item.status.cli_tag(),
        ));
        if let Some(version) = &item.detected_version {
            out.push_str(&format!("    version: {version}\n"));
        }
        if let Some(path) = &item.detected_path {
            out.push_str(&format!("    path:    {path}\n"));
        }
        if let Some(reason) = &item.reason {
            out.push_str(&format!("    reason:  {reason}\n"));
        }
        if item.status != ReadinessStatus::Ready {
            out.push_str(&format!("    prepare: {}\n", item.prepare_method));
            if let Some(cmd) = &item.copy_command {
                out.push_str(&format!("    command: {cmd}\n"));
            }
            if let Some(url) = &item.download_url {
                out.push_str(&format!("    url:     {url}\n"));
            }
        }
    }
    out.push_str("------------------------------\n");
    out.push_str(&format!(
        "Result: required_ready={}, overall_ready={}\n",
        report.required_ready, report.overall_ready
    ));
    out
}

pub fn doctor_exit_code(report: &ReadinessReport) -> i32 {
    if report.required_ready {
        0
    } else {
        1
    }
}

fn default_data_directory() -> PathBuf {
    if cfg!(debug_assertions) {
        if let Some(test_dir) = std::env::var_os("CHALLA_TEST_DATA_DIR") {
            return PathBuf::from(test_dir);
        }
    }
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(|home| PathBuf::from(home).join(".config").join("challa"))
        .unwrap_or_else(|| PathBuf::from(".config").join("challa"))
}

/// Handle `challa doctor [--json]` before starting Tauri GUI.
/// Returns `Some(exit_code)` if CLI mode handled the invocation, `None` to continue GUI launch.
pub fn maybe_run_cli_doctor(args: &[String]) -> Option<i32> {
    let is_doctor = args
        .iter()
        .skip(1)
        .any(|arg| matches!(arg.as_str(), "doctor" | "--doctor" | "--check-readiness"));
    if !is_doctor {
        return None;
    }

    #[cfg(all(windows, not(debug_assertions)))]
    {
        use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
        // SAFETY: Attaching to parent console in Windows GUI subsystem so stdout is visible in terminal.
        let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    }

    let as_json = args.iter().skip(1).any(|arg| arg == "--json");
    let data_dir = default_data_directory();
    let persistence_path = data_dir.join("readiness.json");
    let persistence = load_persistence(&persistence_path).unwrap_or_default();

    // Check existing encrypted stores read-only without mutating anything.
    let startup_error = crate::Library::load(&data_dir.join("snippets.dpapi")).err();
    let desktop_error =
        storage::load_value::<desktop::DesktopPreferences>(&data_dir.join("desktop.dpapi")).err();

    let ctx = RuntimeContext {
        data_directory: data_dir,
        startup_error,
        desktop_error,
        hook_active: None,
        engine_error: None,
        tray_available: None,
        shortcut_error: None,
        custom_bw_path: persistence.custom_bw_path.as_ref().map(PathBuf::from),
        bw_cli: Default::default(),
    };

    let report = run_runtime_checks(ctx, &persistence, false);
    if as_json {
        match serde_json::to_string_pretty(&report) {
            Ok(json) => println!("{json}"),
            Err(error) => {
                eprintln!("Failed to serialize readiness report: {error}");
                return Some(1);
            }
        }
    } else {
        print!("{}", format_cli_checklist(&report));
    }
    Some(doctor_exit_code(&report))
}

pub fn has_setup_flag(args: &[String]) -> bool {
    args.iter()
        .skip(1)
        .any(|arg| matches!(arg.as_str(), "setup" | "--setup"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn probe_ok(version: Option<&str>) -> ProbeOutcome {
        ProbeOutcome {
            status: ReadinessStatus::Ready,
            detected_version: version.map(str::to_owned),
            detected_path: None,
            reason: None,
            install_consent: None,
        }
    }

    #[test]
    fn manifest_lists_required_items_before_optional_and_has_unique_ids() {
        let specs = dependency_manifest();
        assert!(!specs.is_empty());
        let mut seen_optional = false;
        let mut ids = std::collections::HashSet::new();
        for spec in &specs {
            assert!(ids.insert(spec.id.clone()), "duplicate id {}", spec.id);
            assert!(!spec.name.trim().is_empty());
            assert!(!spec.purpose.trim().is_empty());
            assert!(!spec.check_method.trim().is_empty());
            assert!(!spec.prepare_method.trim().is_empty());
            assert!(spec.timeout_ms >= 1000);
            if !spec.required {
                seen_optional = true;
                assert!(
                    spec.disabled_feature.is_some(),
                    "optional item {} must explain disabled feature",
                    spec.id
                );
            } else {
                assert!(
                    !seen_optional,
                    "required item {} must appear before optional items",
                    spec.id
                );
            }
        }
    }

    #[test]
    fn version_comparison_handles_three_and_four_part_versions() {
        assert_eq!(version_meets_minimum("131.0.2903.86", "100.0.0.0"), Some(true));
        assert_eq!(version_meets_minimum("100.0.0.0", "100.0.0.0"), Some(true));
        assert_eq!(version_meets_minimum("99.9.9999.1", "100.0.0.0"), Some(false));
        assert_eq!(version_meets_minimum("2026.10.1", "2024.1.0"), Some(true));
        assert_eq!(version_meets_minimum("2023.12.0", "2024.1.0"), Some(false));
        assert_eq!(version_meets_minimum("v2024.1.0-beta", "2024.1.0"), Some(true));
        assert_eq!(version_meets_minimum("not-a-version", "2024.1.0"), None);
    }

    #[test]
    fn simulated_states_cover_ready_missing_outdated_misconfigured_and_check_failed() {
        let specs = dependency_manifest();
        let persistence = ReadinessPersistence::default();
        let report = run_checks_with(&specs, &persistence, false, |spec| match spec.id.as_str() {
            "storage_dpapi" => probe_ok(Some("Windows DPAPI")),
            "keyboard_hook" => ProbeOutcome {
                status: ReadinessStatus::Misconfigured,
                detected_version: Some("WH_KEYBOARD_LL".into()),
                detected_path: None,
                reason: Some("키보드 훅이 차단됐어요".into()),
                install_consent: None,
            },
            "webview2" => ProbeOutcome {
                status: ReadinessStatus::Outdated,
                detected_version: Some("98.0.1108.50".into()),
                detected_path: None,
                reason: Some("WebView2 100.0.0.0 이상이 필요해요".into()),
                install_consent: None,
            },
            "system_tray" => ProbeOutcome {
                status: ReadinessStatus::CheckFailed,
                detected_version: None,
                detected_path: None,
                reason: Some("점검 오류".into()),
                install_consent: None,
            },
            "quick_hotkey" => probe_ok(Some("Ctrl+Alt+Space")),
            "bitwarden_cli" => ProbeOutcome {
                status: ReadinessStatus::Missing,
                detected_version: None,
                detected_path: None,
                reason: Some("CLI를 찾지 못했어요".into()),
                install_consent: None,
            },
            _ => probe_ok(None),
        });

        assert!(!report.required_ready);
        assert!(!report.overall_ready);
        assert!(report.needs_onboarding);
        assert_eq!(report.resume_step_id.as_deref(), Some("keyboard_hook"));
        assert_eq!(doctor_exit_code(&report), 1);

        let by_id = |id: &str| report.items.iter().find(|i| i.id == id).unwrap();
        assert_eq!(by_id("storage_dpapi").status, ReadinessStatus::Ready);
        assert_eq!(by_id("keyboard_hook").status, ReadinessStatus::Misconfigured);
        assert_eq!(by_id("webview2").status, ReadinessStatus::Outdated);
        assert_eq!(by_id("system_tray").status, ReadinessStatus::CheckFailed);
        assert_eq!(by_id("bitwarden_cli").status, ReadinessStatus::Missing);

        let checklist = format_cli_checklist(&report);
        assert!(checklist.contains("[MISCONFIGURED]"));
        assert!(checklist.contains("[OUTDATED]"));
        assert!(checklist.contains("[CHECK FAILED]"));
        assert!(checklist.contains("[MISSING]"));
        assert!(checklist.contains("winget install --id Microsoft.EdgeWebView2Runtime"));
    }

    #[test]
    fn optional_missing_items_do_not_trigger_blocking_onboarding_or_nonzero_doctor_exit() {
        let specs = dependency_manifest();
        let persistence = ReadinessPersistence {
            skipped_optional: vec!["bitwarden_cli".into()],
            ..Default::default()
        };
        let report = run_checks_with(&specs, &persistence, false, |spec| {
            if spec.required {
                probe_ok(Some("131.0.0.0"))
            } else {
                ProbeOutcome {
                    status: ReadinessStatus::Missing,
                    detected_version: None,
                    detected_path: None,
                    reason: Some("선택 항목 미설치".into()),
                    install_consent: None,
                }
            }
        });

        assert!(report.required_ready);
        assert!(!report.needs_onboarding);
        assert!(report.resume_step_id.is_none());
        assert_eq!(doctor_exit_code(&report), 0);
        let bw = report
            .items
            .iter()
            .find(|i| i.id == "bitwarden_cli")
            .unwrap();
        assert!(bw.skipped);
    }

    #[test]
    fn resumes_from_saved_affected_step_on_reentry() {
        let specs = dependency_manifest();
        let persistence = ReadinessPersistence {
            completed: false,
            last_step_id: Some("webview2".into()),
            ..Default::default()
        };
        let report = run_checks_with(&specs, &persistence, false, |spec| match spec.id.as_str() {
            "keyboard_hook" | "webview2" => ProbeOutcome {
                status: ReadinessStatus::Missing,
                detected_version: None,
                detected_path: None,
                reason: Some("미준비".into()),
                install_consent: None,
            },
            _ => probe_ok(None),
        });
        assert!(report.needs_onboarding);
        assert_eq!(report.resume_step_id.as_deref(), Some("webview2"));
    }

    #[test]
    fn slow_probe_is_bounded_by_timeout_and_does_not_block_fast_parallel_checks() {
        let mut specs = dependency_manifest().into_iter().take(2).collect::<Vec<_>>();
        specs[0].timeout_ms = 150;
        specs[1].timeout_ms = 150;
        let started = Instant::now();
        let report = run_checks_with(
            &specs,
            &ReadinessPersistence::default(),
            false,
            |spec| {
                if spec.id == "storage_dpapi" {
                    std::thread::sleep(Duration::from_millis(600));
                }
                probe_ok(None)
            },
        );
        assert!(started.elapsed() < Duration::from_millis(450));
        assert_eq!(report.items[0].status, ReadinessStatus::CheckFailed);
        assert_eq!(report.items[1].status, ReadinessStatus::Ready);
    }

    #[test]
    fn persistence_roundtrip_and_consent_and_url_guard_work() {
        let path = std::env::temp_dir().join(format!(
            "challa-readiness-test-{}.json",
            std::process::id()
        ));
        let original = ReadinessPersistence {
            completed: true,
            last_step_id: Some("bitwarden_cli".into()),
            skipped_optional: vec!["bitwarden_cli".into()],
            custom_bw_path: Some(r"C:\Users\example\bw.exe".into()),
            last_checked_at: Some(1_700_000_000),
            last_results: vec![SavedItemResult {
                id: "webview2".into(),
                status: ReadinessStatus::Ready,
                detected_version: Some("131.0.0.0".into()),
                detected_path: None,
                reason: None,
            }],
            bw_cli: None,
        };
        save_persistence(&path, &original).unwrap();
        let loaded = load_persistence(&path).unwrap();
        assert_eq!(loaded, original);
        let _ = std::fs::remove_file(&path);

        assert!(execute_bw_install("winget", false).is_err());
        assert!(validate_official_url(WEBVIEW2_DOWNLOAD_URL).is_ok());
        assert!(validate_official_url(BITWARDEN_CLI_DOWNLOAD_URL).is_ok());
        assert!(validate_official_url("https://example.com/evil.exe").is_err());
    }
}
