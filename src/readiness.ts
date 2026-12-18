import { invoke } from "@tauri-apps/api/core";
import { desktop } from "./api";

export type DependencyOwner = "end_user" | "operator";
export type ReadinessStatus = "ready" | "missing" | "outdated" | "misconfigured" | "check_failed";
export type PrimaryActionKind = "recheck" | "recover_engine" | "open_download" | "auto_install" | "open_config_folder";

export interface InstallConsentSpec {
  method: string;
  source: string;
  location: string;
  size_hint: string;
  elevation: string;
  command: string;
}

export interface DependencyCheckResult {
  id: string;
  name: string;
  purpose: string;
  required: boolean;
  owner: DependencyOwner;
  check_method: string;
  min_version: string | null;
  prepare_method: string;
  disabled_feature: string | null;
  primary_action: PrimaryActionKind;
  primary_action_label: string;
  download_url: string | null;
  copy_command: string | null;
  supports_path_picker: boolean;
  install_consent: InstallConsentSpec | null;
  status: ReadinessStatus;
  detected_version: string | null;
  detected_path: string | null;
  reason: string | null;
  skipped: boolean;
  elapsed_ms: number;
}

export interface SavedItemResult {
  id: string;
  status: ReadinessStatus;
  detected_version: string | null;
  detected_path: string | null;
  reason: string | null;
}

export interface ReadinessPersistence {
  completed: boolean;
  last_step_id: string | null;
  skipped_optional: string[];
  custom_bw_path: string | null;
  last_checked_at: number | null;
  last_results: SavedItemResult[];
}

export interface ReadinessReport {
  checked_at: number;
  required_ready: boolean;
  overall_ready: boolean;
  needs_onboarding: boolean;
  resume_step_id: string | null;
  launch_setup_requested: boolean;
  persistence: ReadinessPersistence;
  items: DependencyCheckResult[];
}

export interface InstallOutcome {
  success: boolean;
  message: string;
  log: string;
  report: ReadinessReport;
}

export const statusLabels: Record<ReadinessStatus | "checking", string> = {
  checking: "확인 중",
  ready: "준비됨",
  missing: "필요",
  outdated: "업데이트 필요",
  misconfigured: "설정 오류",
  check_failed: "확인 실패",
};

const PREVIEW_PERSISTENCE_KEY = "challa-preview-readiness";

function loadPreviewPersistence(): ReadinessPersistence {
  try {
    const raw = localStorage.getItem(PREVIEW_PERSISTENCE_KEY);
    if (raw) {
      return {
        completed: false,
        last_step_id: null,
        skipped_optional: [],
        custom_bw_path: null,
        last_checked_at: null,
        last_results: [],
        ...JSON.parse(raw),
      };
    }
  } catch {
    // Ignore storage read failure in restricted preview contexts.
  }
  return {
    completed: false,
    last_step_id: null,
    skipped_optional: [],
    custom_bw_path: null,
    last_checked_at: null,
    last_results: [],
  };
}

function savePreviewPersistence(next: ReadinessPersistence): ReadinessPersistence {
  try {
    localStorage.setItem(PREVIEW_PERSISTENCE_KEY, JSON.stringify(next));
  } catch {
    // Ignore storage write failure in restricted preview contexts.
  }
  return next;
}

function previewReadinessReport(): ReadinessReport {
  const persistence = loadPreviewPersistence();
  let storageReady = false;
  try {
    const probe = "__challa_probe__";
    localStorage.setItem(probe, "1");
    storageReady = localStorage.getItem(probe) === "1";
    localStorage.removeItem(probe);
  } catch {
    storageReady = false;
  }
  const hasCrypto = typeof crypto !== "undefined" && typeof crypto.randomUUID === "function";
  const hasClipboard = typeof navigator !== "undefined" && typeof navigator.clipboard?.writeText === "function";

  const items: DependencyCheckResult[] = [
    {
      id: "browser_storage",
      name: "브라우저 로컬 저장소",
      purpose: "미리보기 스니펫과 설정을 현재 브라우저에 임시 보관해요",
      required: true,
      owner: "end_user",
      check_method: "localStorage 읽기/쓰기 기능 탐지",
      min_version: null,
      prepare_method: "브라우저 쿠키 및 사이트 데이터 차단을 해제한 뒤 다시 확인하세요",
      disabled_feature: null,
      primary_action: "recheck",
      primary_action_label: "다시 확인",
      download_url: null,
      copy_command: null,
      supports_path_picker: false,
      install_consent: null,
      status: storageReady ? "ready" : "misconfigured",
      detected_version: storageReady ? "localStorage" : null,
      detected_path: null,
      reason: storageReady ? null : "브라우저 저장소에 접근할 수 없어요",
      skipped: false,
      elapsed_ms: 1,
    },
    {
      id: "web_crypto",
      name: "브라우저 Web Crypto API",
      purpose: "스니펫 식별자 생성에 필요한 표준 브라우저 기능이에요",
      required: true,
      owner: "end_user",
      check_method: "crypto.randomUUID 기능 탐지",
      min_version: null,
      prepare_method: "최신 표준 브라우저를 사용해 주세요",
      disabled_feature: null,
      primary_action: "recheck",
      primary_action_label: "다시 확인",
      download_url: null,
      copy_command: null,
      supports_path_picker: false,
      install_consent: null,
      status: hasCrypto ? "ready" : "missing",
      detected_version: hasCrypto ? "Web Crypto" : null,
      detected_path: null,
      reason: hasCrypto ? null : "crypto.randomUUID 기능을 지원하지 않는 브라우저예요",
      skipped: false,
      elapsed_ms: 1,
    },
    {
      id: "desktop_runtime",
      name: "Challa Windows 데스크톱 런타임",
      purpose: "전역 단축어 치환, 시스템 트레이와 Bitwarden 보관함은 Windows 앱에서 동작해요",
      required: false,
      owner: "end_user",
      check_method: "Tauri 데스크톱 호스트 탐지",
      min_version: null,
      prepare_method: "Windows용 Challa 설치판을 실행해 주세요",
      disabled_feature: "전역 단축어 치환, 트레이 백그라운드 실행, Bitwarden 보관함 연동",
      primary_action: "recheck",
      primary_action_label: "다시 확인",
      download_url: null,
      copy_command: null,
      supports_path_picker: false,
      install_consent: null,
      status: "missing",
      detected_version: hasClipboard ? "브라우저 미리보기" : "제한된 브라우저",
      detected_path: null,
      reason: "브라우저 미리보기 모드에서는 데스크톱 전용 기능을 비활성화해요",
      skipped: persistence.skipped_optional.includes("desktop_runtime"),
      elapsed_ms: 1,
    },
  ];

  const required_ready = items.filter(i => i.required).every(i => i.status === "ready");
  const overall_ready = items.every(i => i.status === "ready" || (!i.required && i.skipped));
  const checked_at = Math.floor(Date.now() / 1000);
  const nextPersistence: ReadinessPersistence = {
    ...persistence,
    last_checked_at: checked_at,
    last_results: items.map(i => ({
      id: i.id,
      status: i.status,
      detected_version: i.detected_version,
      detected_path: i.detected_path,
      reason: i.reason,
    })),
  };
  savePreviewPersistence(nextPersistence);

  return {
    checked_at,
    required_ready,
    overall_ready,
    needs_onboarding: !required_ready,
    resume_step_id: !required_ready ? (items.find(i => i.required && i.status !== "ready")?.id ?? null) : null,
    launch_setup_requested: false,
    persistence: nextPersistence,
    items,
  };
}

export async function checkStartupReadiness(): Promise<ReadinessReport> {
  return desktop ? invoke("check_startup_readiness") : previewReadinessReport();
}

export async function saveOnboardingProgress(
  lastStepId: string | null,
  completed?: boolean,
): Promise<ReadinessPersistence> {
  if (desktop) {
    return invoke("save_onboarding_progress", { lastStepId, completed: completed ?? null });
  }
  const current = loadPreviewPersistence();
  return savePreviewPersistence({
    ...current,
    last_step_id: lastStepId,
    completed: completed ?? current.completed,
  });
}

export async function skipOptionalDependency(id: string, skipped: boolean): Promise<ReadinessPersistence> {
  if (desktop) {
    return invoke("skip_optional_dependency", { id, skipped });
  }
  const current = loadPreviewPersistence();
  const nextSkipped = current.skipped_optional.filter(existing => existing !== id);
  if (skipped) nextSkipped.push(id);
  return savePreviewPersistence({ ...current, skipped_optional: nextSkipped });
}

export async function setOnboardingActive(active: boolean): Promise<void> {
  if (desktop) {
    await invoke("set_onboarding_active", { active });
  }
}

export async function setCustomBitwardenPath(path: string): Promise<ReadinessReport> {
  return invoke("set_custom_bitwarden_path", { path });
}

export async function installBitwardenCli(method: string, consented: boolean): Promise<InstallOutcome> {
  return invoke("install_bitwarden_cli", { method, consented });
}

export async function openOfficialDownload(url: string): Promise<void> {
  if (desktop) {
    await invoke("open_official_download", { url });
  } else {
    window.open(url, "_blank", "noopener,noreferrer");
  }
}

export async function openConfigFolder(): Promise<void> {
  if (desktop) {
    await invoke("open_config_folder");
  }
}

export async function pickBitwardenCliPath(): Promise<string | null> {
  if (!desktop) return null;
  return invoke("pick_bitwarden_cli_path");
}

export async function retryQuickHotkey(): Promise<boolean> {
  if (!desktop) return false;
  return invoke("retry_quick_hotkey");
}

export async function quitApp(): Promise<void> {
  if (desktop) {
    await invoke("quit_app");
  }
}

export function buildOnboardingSteps(report: ReadinessReport, focusStepId?: string | null): DependencyCheckResult[] {
  const actionable = report.items.filter(item => {
    if (item.required) return item.status !== "ready";
    if (focusStepId && item.id === focusStepId) return true;
    return item.status !== "ready" && !item.skipped;
  });
  // Preserve required-first order from the manifest.
  return actionable.sort((a, b) => Number(b.required) - Number(a.required));
}

export function disabledOptionalFeatures(report: ReadinessReport | null): DependencyCheckResult[] {
  if (!report) return [];
  return report.items.filter(item => !item.required && item.status !== "ready" && item.disabled_feature);
}
