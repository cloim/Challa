import { useCallback, useEffect, useMemo, useState } from "react";
import {
  AlertCircle,
  AlertTriangle,
  ArrowLeft,
  ArrowRight,
  ArrowUpCircle,
  Check,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Copy,
  Download,
  ExternalLink,
  FolderOpen,
  Loader2,
  RefreshCw,
  ShieldCheck,
  Wrench,
  XCircle,
} from "lucide-react";
import challaMark from "../assets/challa-mark.svg";
import { desktop, recoverEngine } from "../api";
import { Modal } from "./modal/Modal.jsx";
import {
  buildOnboardingSteps,
  checkStartupReadiness,
  disabledOptionalFeatures,
  installBitwardenCli,
  openConfigFolder,
  openOfficialDownload,
  pickBitwardenCliPath,
  quitApp,
  retryQuickHotkey,
  saveOnboardingProgress,
  setCustomBitwardenPath,
  skipOptionalDependency,
  statusLabels,
  type DependencyCheckResult,
  type ReadinessReport,
  type ReadinessStatus,
} from "../readiness";

const CHECKING_PLACEHOLDERS = [
  "암호화 설정 저장소 (DPAPI)",
  "전역 입력 엔진 (Windows 키보드 훅)",
  "Microsoft Edge WebView2 런타임",
  "시스템 트레이 아이콘",
  "빠른 호출 단축키 (Ctrl+Alt+Space)",
  "Bitwarden 공식 CLI (bw)",
];

interface ConsentRequest {
  item: DependencyCheckResult;
  kind: "install" | "download";
  title: string;
  source: string;
  location: string;
  sizeHint: string;
  elevation: string;
  detail: string;
  confirmLabel: string;
}

interface ActionFeedback {
  kind: "success" | "error" | "info";
  message: string;
  log?: string;
}

export function ReadinessStatusBadge({ status }: { status: ReadinessStatus | "checking" }) {
  const styles: Record<ReadinessStatus | "checking", string> = {
    checking: "border-sky-300/40 bg-sky-300/10 text-sky-200",
    ready: "border-[#688b7b] bg-selected text-mint",
    missing: "border-amber-300/45 bg-amber-300/10 text-amber-200",
    outdated: "border-amber-300/45 bg-amber-300/10 text-amber-200",
    misconfigured: "border-rose-300/45 bg-rose-300/10 text-rose-200",
    check_failed: "border-rose-300/45 bg-rose-300/10 text-rose-200",
  };
  const Icon =
    status === "checking"
      ? Loader2
      : status === "ready"
        ? CheckCircle2
        : status === "missing"
          ? AlertCircle
          : status === "outdated"
            ? ArrowUpCircle
            : status === "misconfigured"
              ? AlertTriangle
              : XCircle;
  return (
    <span
      className={`inline-flex h-6 shrink-0 items-center gap-1.5 whitespace-nowrap rounded-md border px-2 text-xs font-medium ${styles[status]}`}
      data-readiness-status={status}
    >
      <Icon size={13} className={status === "checking" ? "animate-spin" : ""} aria-hidden="true" />
      <span>{statusLabels[status]}</span>
    </span>
  );
}

export function StartupCheckingScreen() {
  return (
    <div
      className="flex h-dvh min-h-0 flex-col items-center justify-center overflow-y-auto bg-canvas p-6 text-ink"
      role="status"
      aria-live="polite"
      aria-label="시작 환경 점검 중"
    >
      <div className="w-full max-w-[560px] rounded-2xl border border-line bg-panel p-6">
        <div className="flex items-center gap-3 pb-5 border-b border-line">
          <img className="brand-mark" src={challaMark} alt="" aria-hidden="true" />
          <div className="min-w-0">
            <h1 className="text-lg font-semibold tracking-tight">Challa 시작 환경 점검</h1>
            <p className="mt-1 text-xs text-muted">필수 구성 요소와 권한 상태를 확인하고 있어요</p>
          </div>
        </div>
        <ul className="divide-y divide-line pt-2">
          {CHECKING_PLACEHOLDERS.map(name => (
            <li key={name} className="flex items-center justify-between gap-3 py-3">
              <span className="min-w-0 text-xs text-ink">{name}</span>
              <ReadinessStatusBadge status="checking" />
            </li>
          ))}
        </ul>
      </div>
    </div>
  );
}

function primaryIconFor(item: DependencyCheckResult) {
  switch (item.primary_action) {
    case "auto_install":
      return Download;
    case "open_download":
      return ExternalLink;
    case "recover_engine":
      return Wrench;
    case "open_config_folder":
      return FolderOpen;
    default:
      return RefreshCw;
  }
}

export function StartupReadinessView({
  mode,
  report,
  initialStepId,
  confirmClose,
  onCancelClose,
  onReportChange,
  onComplete,
  onBack,
  onToast,
}: {
  mode: "onboarding" | "check";
  report: ReadinessReport;
  initialStepId?: string | null;
  confirmClose?: boolean;
  onCancelClose?: () => void;
  onReportChange: (next: ReadinessReport) => void;
  onComplete: (next: ReadinessReport) => void;
  onBack?: () => void;
  onToast?: (message: string, failed?: boolean) => void;
}) {
  const [stepOrder, setStepOrder] = useState<string[]>(() => {
    const initialSteps = buildOnboardingSteps(report, initialStepId);
    return initialSteps.map(item => item.id);
  });
  const [currentStepKey, setCurrentStepKey] = useState<string>(() => {
    const initialSteps = buildOnboardingSteps(report, initialStepId);
    if (initialStepId && initialSteps.some(i => i.id === initialStepId)) return initialStepId;
    if (report.resume_step_id && initialSteps.some(i => i.id === report.resume_step_id)) {
      return report.resume_step_id;
    }
    return initialSteps[0]?.id ?? "summary";
  });
  const [rechecking, setRechecking] = useState(false);
  const [busyItemId, setBusyItemId] = useState<string | null>(null);
  const [progressLabel, setProgressLabel] = useState("");
  const [feedbackById, setFeedbackById] = useState<Record<string, ActionFeedback>>({});
  const [openLogs, setOpenLogs] = useState<Record<string, boolean>>({});
  const [copiedKey, setCopiedKey] = useState<string | null>(null);
  const [consent, setConsent] = useState<ConsentRequest | null>(null);
  const [pathDraftOpen, setPathDraftOpen] = useState(false);
  const [pathDraft, setPathDraft] = useState(report.persistence.custom_bw_path ?? "");
  const [pathError, setPathError] = useState("");

  // Ensure any newly focused item is present in stepOrder during onboarding.
  useEffect(() => {
    if (mode !== "onboarding") return;
    if (initialStepId && !stepOrder.includes(initialStepId)) {
      const nextSteps = buildOnboardingSteps(report, initialStepId).map(i => i.id);
      setStepOrder(nextSteps);
      setCurrentStepKey(initialStepId);
    }
  }, [initialStepId, mode, report, stepOrder]);

  // Persist current onboarding step so closing and re-opening resumes at the same step.
  useEffect(() => {
    if (mode !== "onboarding") return;
    const stepToSave = currentStepKey === "summary" ? null : currentStepKey;
    void saveOnboardingProgress(stepToSave).catch(() => {});
  }, [currentStepKey, mode]);

  const itemsById = useMemo(() => {
    const map = new Map<string, DependencyCheckResult>();
    for (const item of report.items) map.set(item.id, item);
    return map;
  }, [report.items]);

  const onboardingItems = useMemo(
    () => stepOrder.map(id => itemsById.get(id)).filter((item): item is DependencyCheckResult => !!item),
    [itemsById, stepOrder],
  );

  const singleItemMode = mode === "onboarding" && onboardingItems.length === 1;
  const totalSteps = singleItemMode ? 1 : onboardingItems.length + 1;
  const currentStepIndex =
    currentStepKey === "summary"
      ? onboardingItems.length
      : Math.max(
          0,
          onboardingItems.findIndex(item => item.id === currentStepKey),
        );
  const currentItem =
    currentStepKey === "summary" ? null : (onboardingItems[currentStepIndex] ?? onboardingItems[0] ?? null);

  const copyText = useCallback(
    async (key: string, text: string) => {
      try {
        await navigator.clipboard.writeText(text);
        setCopiedKey(key);
        onToast?.("명령을 클립보드에 복사했어요");
        setTimeout(() => setCopiedKey(prev => (prev === key ? null : prev)), 2000);
      } catch {
        onToast?.("클립보드에 복사하지 못했어요. 텍스트를 직접 선택해 복사해 주세요", true);
      }
    },
    [onToast],
  );

  const runRecheck = useCallback(
    async (focusId?: string) => {
      setRechecking(true);
      if (focusId) {
        setBusyItemId(focusId);
        setProgressLabel("상태를 다시 확인하고 있어요");
      }
      try {
        const next = await checkStartupReadiness();
        onReportChange(next);
        if (focusId) {
          const updated = next.items.find(i => i.id === focusId);
          if (updated?.status === "ready") {
            setFeedbackById(prev => ({
              ...prev,
              [focusId]: { kind: "success", message: "준비 상태를 확인했어요" },
            }));
          } else if (updated) {
            setFeedbackById(prev => ({
              ...prev,
              [focusId]: {
                kind: "error",
                message: updated.reason ?? "아직 준비되지 않았어요. 해결 방법을 확인한 뒤 다시 시도해 주세요",
              },
            }));
          }
        }
        return next;
      } catch (error) {
        const message = error instanceof Error ? error.message : String(error);
        if (focusId) {
          setFeedbackById(prev => ({ ...prev, [focusId]: { kind: "error", message } }));
        }
        onToast?.(message, true);
        return null;
      } finally {
        setRechecking(false);
        setBusyItemId(null);
        setProgressLabel("");
      }
    },
    [onReportChange, onToast],
  );

  const executeConsentedAction = useCallback(
    async (req: ConsentRequest) => {
      setConsent(null);
      setBusyItemId(req.item.id);
      if (req.kind === "download" && req.item.download_url) {
        setProgressLabel("공식 다운로드 페이지를 열고 있어요");
        try {
          await openOfficialDownload(req.item.download_url);
          setFeedbackById(prev => ({
            ...prev,
            [req.item.id]: {
              kind: "info",
              message: "공식 다운로드 페이지를 열었어요. 설치를 마친 뒤 '다시 확인'을 눌러 주세요",
            },
          }));
        } catch (error) {
          setFeedbackById(prev => ({
            ...prev,
            [req.item.id]: {
              kind: "error",
              message: error instanceof Error ? error.message : String(error),
            },
          }));
        } finally {
          setBusyItemId(null);
          setProgressLabel("");
        }
        return;
      }

      if (req.kind === "install" && req.item.install_consent) {
        setProgressLabel("공식 패키지 관리자로 설치하고 있어요 (최대 3분 소요)");
        try {
          const outcome = await installBitwardenCli(req.item.install_consent.method, true);
          onReportChange(outcome.report);
          setFeedbackById(prev => ({
            ...prev,
            [req.item.id]: {
              kind: outcome.success ? "success" : "error",
              message: outcome.message,
              log: outcome.log || undefined,
            },
          }));
        } catch (error) {
          const message = error instanceof Error ? error.message : String(error);
          setFeedbackById(prev => ({
            ...prev,
            [req.item.id]: { kind: "error", message, log: message },
          }));
        } finally {
          setBusyItemId(null);
          setProgressLabel("");
        }
      }
    },
    [onReportChange],
  );

  const requestConsentForDownload = (item: DependencyCheckResult) => {
    if (!item.download_url) return;
    setConsent({
      item,
      kind: "download",
      title: "공식 다운로드 페이지 열기 확인",
      source: item.download_url,
      location: "기본 웹 브라우저에서 공식 안내 페이지 열기",
      sizeHint: item.id === "webview2" ? "약 150 MB (Microsoft 공식 설치 프로그램)" : "약 35 MB (공식 CLI)",
      elevation: item.id === "webview2" ? "설치 프로그램 실행 시 Windows 관리자 권한(UAC)이 필요할 수 있어요" : "사용자 권한으로 설치할 수 있어요",
      detail: item.download_url,
      confirmLabel: "동의하고 페이지 열기",
    });
  };

  const requestConsentForInstall = (item: DependencyCheckResult) => {
    const spec = item.install_consent;
    if (!spec) {
      requestConsentForDownload(item);
      return;
    }
    setConsent({
      item,
      kind: "install",
      title: "자동 설치 동의 확인",
      source: spec.source,
      location: spec.location,
      sizeHint: spec.size_hint,
      elevation: spec.elevation,
      detail: spec.command,
      confirmLabel: "동의하고 설치",
    });
  };

  const handlePrimaryAction = async (item: DependencyCheckResult) => {
    if (busyItemId) return;
    if (item.primary_action === "auto_install") {
      requestConsentForInstall(item);
      return;
    }
    if (item.primary_action === "open_download") {
      requestConsentForDownload(item);
      return;
    }
    if (item.primary_action === "recover_engine") {
      setBusyItemId(item.id);
      setProgressLabel("전역 입력 엔진을 복구하고 있어요");
      try {
        await recoverEngine();
        const next = await checkStartupReadiness();
        onReportChange(next);
        const updated = next.items.find(i => i.id === item.id);
        setFeedbackById(prev => ({
          ...prev,
          [item.id]: {
            kind: updated?.status === "ready" ? "success" : "error",
            message:
              updated?.status === "ready"
                ? "입력 엔진을 복구하고 상태를 확인했어요"
                : (updated?.reason ?? "엔진 복구 후에도 활성 상태를 확인하지 못했어요"),
          },
        }));
      } catch (error) {
        setFeedbackById(prev => ({
          ...prev,
          [item.id]: { kind: "error", message: error instanceof Error ? error.message : String(error) },
        }));
        await runRecheck();
      } finally {
        setBusyItemId(null);
        setProgressLabel("");
      }
      return;
    }
    if (item.primary_action === "open_config_folder") {
      setBusyItemId(item.id);
      setProgressLabel("설정 폴더를 열고 있어요");
      try {
        await openConfigFolder();
        setFeedbackById(prev => ({
          ...prev,
          [item.id]: {
            kind: "info",
            message: "설정 폴더를 열었어요. 파일과 권한을 확인한 뒤 '다시 확인'을 눌러 주세요",
          },
        }));
      } catch (error) {
        setFeedbackById(prev => ({
          ...prev,
          [item.id]: { kind: "error", message: error instanceof Error ? error.message : String(error) },
        }));
      } finally {
        setBusyItemId(null);
        setProgressLabel("");
      }
      return;
    }
    if (item.id === "quick_hotkey" && desktop) {
      setBusyItemId(item.id);
      setProgressLabel("빠른 호출 단축키 등록을 다시 시도하고 있어요");
      try {
        await retryQuickHotkey();
      } catch {
        // Check result below reports the exact status.
      }
      await runRecheck(item.id);
      return;
    }
    await runRecheck(item.id);
  };

  const handlePickPath = async (item: DependencyCheckResult) => {
    setPathError("");
    if (desktop) {
      try {
        const picked = await pickBitwardenCliPath();
        if (picked) {
          setBusyItemId(item.id);
          setProgressLabel("선택한 경로의 신뢰성과 버전을 확인하고 있어요");
          const next = await setCustomBitwardenPath(picked);
          setPathDraft(picked);
          onReportChange(next);
          const updated = next.items.find(i => i.id === item.id);
          setFeedbackById(prev => ({
            ...prev,
            [item.id]: {
              kind: updated?.status === "ready" ? "success" : "error",
              message:
                updated?.status === "ready"
                  ? "지정한 경로에서 공식 Bitwarden CLI를 확인했어요"
                  : (updated?.reason ?? "선택한 경로의 CLI를 확인하지 못했어요"),
            },
          }));
          setBusyItemId(null);
          setProgressLabel("");
          return;
        }
      } catch (error) {
        setPathError(error instanceof Error ? error.message : String(error));
        setBusyItemId(null);
        setProgressLabel("");
      }
    }
    setPathDraftOpen(v => !v);
  };

  const submitManualPath = async (item: DependencyCheckResult) => {
    setPathError("");
    setBusyItemId(item.id);
    setProgressLabel("입력한 경로의 신뢰성과 버전을 확인하고 있어요");
    try {
      const next = await setCustomBitwardenPath(pathDraft.trim());
      onReportChange(next);
      setPathDraftOpen(false);
      const updated = next.items.find(i => i.id === item.id);
      setFeedbackById(prev => ({
        ...prev,
        [item.id]: {
          kind: updated?.status === "ready" ? "success" : "error",
          message:
            updated?.status === "ready"
              ? "지정한 경로에서 공식 Bitwarden CLI를 확인했어요"
              : (updated?.reason ?? "입력한 경로의 CLI를 확인하지 못했어요"),
        },
      }));
    } catch (error) {
      setPathError(error instanceof Error ? error.message : String(error));
    } finally {
      setBusyItemId(null);
      setProgressLabel("");
    }
  };

  const handleSkipOptional = async (item: DependencyCheckResult, skipped: boolean) => {
    if (item.required) return;
    setBusyItemId(item.id);
    setProgressLabel(skipped ? "선택 항목을 건너뛰는 중이에요" : "건너뛰기를 해제하는 중이에요");
    try {
      await skipOptionalDependency(item.id, skipped);
      const next = await checkStartupReadiness();
      onReportChange(next);
      if (mode === "onboarding" && skipped) {
        advanceStep(item.id);
      }
    } catch (error) {
      setFeedbackById(prev => ({
        ...prev,
        [item.id]: { kind: "error", message: error instanceof Error ? error.message : String(error) },
      }));
    } finally {
      setBusyItemId(null);
      setProgressLabel("");
    }
  };

  const advanceStep = (fromId: string) => {
    const idx = onboardingItems.findIndex(i => i.id === fromId);
    if (idx < 0 || idx + 1 >= onboardingItems.length) {
      setCurrentStepKey("summary");
    } else {
      setCurrentStepKey(onboardingItems[idx + 1].id);
    }
  };

  const finishOnboarding = async () => {
    await saveOnboardingProgress(null, true).catch(() => {});
    onComplete(report);
  };

  const renderItemCard = (item: DependencyCheckResult, compact: boolean) => {
    const isBusy = busyItemId === item.id;
    const PrimaryIcon = primaryIconFor(item);
    const feedback = feedbackById[item.id];
    const showSecondaryRecheck = item.primary_action !== "recheck";
    const showSecondaryDownload = item.primary_action === "auto_install" && !!item.download_url;
    const isLogOpen = !!openLogs[item.id];

    return (
      <section
        key={item.id}
        className={`rounded-xl border border-line bg-panel ${compact ? "p-5" : "p-6"}`}
        aria-label={item.name}
        data-dependency-id={item.id}
      >
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div className="flex min-w-0 flex-wrap items-center gap-2">
            <h2 className="text-sm font-semibold text-ink">{item.name}</h2>
            <span
              className={`inline-flex h-6 shrink-0 items-center rounded-md border px-2 text-xs font-medium ${
                item.required
                  ? "border-line bg-elevated text-ink"
                  : "border-line bg-input text-muted"
              }`}
            >
              {item.required ? "필수" : "선택"}
            </span>
            {item.skipped && item.status !== "ready" && (
              <span className="inline-flex h-6 shrink-0 items-center rounded-md border border-line bg-input px-2 text-xs text-muted">
                건너뜀
              </span>
            )}
          </div>
          <ReadinessStatusBadge status={isBusy ? "checking" : item.status} />
        </div>

        <p className="mt-3 text-xs leading-5 text-muted">{item.purpose}</p>

        <dl className="mt-4 grid grid-cols-1 gap-2 rounded-lg border border-line bg-input p-3 text-xs">
          <div className="flex flex-wrap items-baseline justify-between gap-2">
            <dt className="text-muted">점검 방식</dt>
            <dd className="text-right text-ink">{item.check_method}</dd>
          </div>
          {item.min_version && (
            <div className="flex flex-wrap items-baseline justify-between gap-2">
              <dt className="text-muted">최소 버전</dt>
              <dd className="font-mono text-ink">{item.min_version}</dd>
            </div>
          )}
          {item.detected_version && (
            <div className="flex flex-wrap items-baseline justify-between gap-2">
              <dt className="text-muted">감지된 버전</dt>
              <dd className="font-mono text-mint">{item.detected_version}</dd>
            </div>
          )}
          {item.detected_path && (
            <div className="flex flex-wrap items-baseline justify-between gap-2">
              <dt className="shrink-0 text-muted">감지된 경로</dt>
              <dd className="min-w-0 break-all font-mono text-ink [overflow-wrap:anywhere]">
                {item.detected_path}
              </dd>
            </div>
          )}
          {!item.required && item.disabled_feature && (
            <div className="flex flex-wrap items-baseline justify-between gap-2">
              <dt className="shrink-0 text-muted">건너뛸 때 비활성화</dt>
              <dd className="text-right text-muted">{item.disabled_feature}</dd>
            </div>
          )}
        </dl>

        {item.status !== "ready" && (
          <div
            role="alert"
            className="mt-4 rounded-lg border border-rose-300/35 bg-rose-300/10 p-3 text-xs leading-5 text-rose-200"
          >
            <p className="font-medium">원인: {item.reason ?? "준비 상태를 확인하지 못했어요"}</p>
            <p className="mt-1 text-ink">해결 방법: {item.prepare_method}</p>
          </div>
        )}

        {item.copy_command && item.status !== "ready" && (
          <div className="mt-3 flex flex-wrap items-center justify-between gap-2 rounded-lg border border-line bg-input px-3 py-2">
            <code className="min-w-0 flex-1 select-text font-mono text-xs text-mint [overflow-wrap:anywhere]">
              {item.copy_command}
            </code>
          </div>
        )}

        {isBusy && (
          <div className="mt-4 space-y-2" aria-live="polite">
            <div className="flex items-center justify-between text-xs text-muted">
              <span>{progressLabel || "처리 중이에요"}</span>
              <span>진행 중</span>
            </div>
            <div
              role="progressbar"
              aria-label={`${item.name} 진행 중`}
              className="h-1.5 w-full overflow-hidden rounded-full bg-elevated"
            >
              <div className="h-full w-1/2 animate-pulse rounded-full bg-mint" />
            </div>
          </div>
        )}

        {feedback && (
          <div
            role={feedback.kind === "error" ? "alert" : "status"}
            className={`mt-4 rounded-lg border p-3 text-xs leading-5 ${
              feedback.kind === "success"
                ? "border-[#688b7b] bg-selected text-mint"
                : feedback.kind === "error"
                  ? "border-rose-300/35 bg-rose-300/10 text-rose-200"
                  : "border-line bg-elevated text-ink"
            }`}
          >
            <p>{feedback.message}</p>
            {feedback.log && (
              <div className="mt-2 border-t border-line pt-2">
                <div className="flex items-center justify-between gap-2">
                  <button
                    type="button"
                    className="inline-flex items-center gap-1 text-xs text-muted hover:text-ink"
                    onClick={() => setOpenLogs(prev => ({ ...prev, [item.id]: !prev[item.id] }))}
                  >
                    {isLogOpen ? <ChevronDown size={13} /> : <ChevronRight size={13} />}
                    <span>상세 로그 {isLogOpen ? "접기" : "보기"}</span>
                  </button>
                  <button
                    type="button"
                    className="inline-flex items-center gap-1 text-xs text-muted hover:text-ink"
                    onClick={() => void copyText(`log-${item.id}`, feedback.log ?? "")}
                  >
                    <Copy size={12} />
                    <span>{copiedKey === `log-${item.id}` ? "복사됨" : "로그 복사"}</span>
                  </button>
                </div>
                {isLogOpen && (
                  <pre className="mt-2 max-h-40 overflow-auto rounded border border-line bg-input p-2 font-mono text-[11px] leading-4 text-ink whitespace-pre-wrap [overflow-wrap:anywhere]">
                    {feedback.log}
                  </pre>
                )}
              </div>
            )}
          </div>
        )}

        <div className="mt-4 flex flex-wrap items-center gap-2">
          {item.status !== "ready" ? (
            <button
              type="button"
              className="primary-button"
              disabled={!!busyItemId || rechecking}
              aria-busy={isBusy}
              onClick={() => void handlePrimaryAction(item)}
            >
              {isBusy ? (
                <Loader2 size={14} className="animate-spin" />
              ) : (
                <PrimaryIcon size={14} />
              )}
              <span>{isBusy ? "진행 중" : item.primary_action_label}</span>
            </button>
          ) : (
            <button
              type="button"
              className="secondary-button"
              disabled={!!busyItemId || rechecking}
              onClick={() => void runRecheck(item.id)}
            >
              <RefreshCw size={14} className={isBusy ? "animate-spin" : ""} />
              <span>다시 확인</span>
            </button>
          )}

          {item.status !== "ready" && showSecondaryRecheck && (
            <button
              type="button"
              className="secondary-button"
              disabled={!!busyItemId || rechecking}
              onClick={() => void runRecheck(item.id)}
            >
              <RefreshCw size={14} className={isBusy ? "animate-spin" : ""} />
              <span>{feedback?.kind === "error" ? "다시 시도" : "다시 확인"}</span>
            </button>
          )}

          {item.copy_command && item.status !== "ready" && (
            <button
              type="button"
              className="secondary-button"
              disabled={!!busyItemId}
              onClick={() => void copyText(`cmd-${item.id}`, item.copy_command ?? "")}
            >
              {copiedKey === `cmd-${item.id}` ? <Check size={14} /> : <Copy size={14} />}
              <span>{copiedKey === `cmd-${item.id}` ? "복사됨" : "명령 복사"}</span>
            </button>
          )}

          {item.status !== "ready" && showSecondaryDownload && (
            <button
              type="button"
              className="secondary-button"
              disabled={!!busyItemId}
              onClick={() => requestConsentForDownload(item)}
            >
              <ExternalLink size={14} />
              <span>다운로드 페이지 열기</span>
            </button>
          )}

          {item.supports_path_picker && item.status !== "ready" && (
            <button
              type="button"
              className="secondary-button"
              disabled={!!busyItemId}
              onClick={() => void handlePickPath(item)}
            >
              <FolderOpen size={14} />
              <span>경로 선택</span>
            </button>
          )}

          {!item.required && item.status !== "ready" && (
            <button
              type="button"
              className="secondary-button"
              disabled={!!busyItemId || rechecking}
              onClick={() => void handleSkipOptional(item, !item.skipped)}
            >
              <span>{item.skipped ? "건너뛰기 해제" : "건너뛰기"}</span>
            </button>
          )}
        </div>

        {item.supports_path_picker && pathDraftOpen && item.status !== "ready" && (
          <div className="mt-4 rounded-lg border border-line bg-input p-3">
            <label className="form-label">
              <span>Bitwarden CLI 실행 파일 절대 경로 (bw.exe 또는 bw.js)</span>
              <div className="flex flex-wrap items-center gap-2">
                <input
                  className="field min-w-0 flex-1 font-mono"
                  value={pathDraft}
                  onChange={e => setPathDraft(e.target.value)}
                  placeholder="C:\Users\...\bw.exe"
                  aria-label="Bitwarden CLI 경로"
                />
                <button
                  type="button"
                  className="primary-button"
                  disabled={!!busyItemId}
                  onClick={() => void submitManualPath(item)}
                >
                  적용
                </button>
              </div>
            </label>
            {pathError && (
              <p role="alert" className="mt-2 text-xs text-rose-200">
                {pathError}
              </p>
            )}
          </div>
        )}
      </section>
    );
  };

  const renderSummaryCard = () => {
    const readyItems = report.items.filter(i => i.status === "ready");
    const disabledItems = disabledOptionalFeatures(report);
    const missingRequired = report.items.filter(i => i.required && i.status !== "ready");

    return (
      <section className="rounded-xl border border-line bg-panel p-6" aria-label="준비 결과 요약">
        <div className="flex items-center gap-3">
          <span className="snippet-icon text-mint">
            <ShieldCheck size={18} />
          </span>
          <div>
            <h2 className="text-sm font-semibold text-ink">
              {missingRequired.length === 0 ? "Challa를 시작할 준비가 끝났어요" : "필수 항목 준비가 남아 있어요"}
            </h2>
            <p className="mt-1 text-xs text-muted">
              전체 {report.items.length}개 중 {readyItems.length}개 준비됨
            </p>
          </div>
        </div>

        <ul className="mt-4 divide-y divide-line rounded-lg border border-line bg-input px-4">
          {report.items.map(item => (
            <li key={item.id} className="flex flex-wrap items-center justify-between gap-2 py-3 text-xs">
              <div className="min-w-0">
                <span className="font-medium text-ink">{item.name}</span>
                {item.detected_version && (
                  <span className="ml-2 font-mono text-muted">{item.detected_version}</span>
                )}
              </div>
              <ReadinessStatusBadge status={item.status} />
            </li>
          ))}
        </ul>

        {disabledItems.length > 0 && (
          <div className="mt-4 rounded-lg border border-amber-300/35 bg-amber-300/10 p-4 text-xs leading-5 text-amber-100">
            <p className="font-semibold">비활성화되는 선택 기능</p>
            <ul className="mt-2 list-disc space-y-1 pl-4">
              {disabledItems.map(item => (
                <li key={item.id}>
                  <span className="font-medium">{item.name}</span>: {item.disabled_feature}
                </li>
              ))}
            </ul>
            <p className="mt-2 text-muted">나중에 설정 또는 트레이 메뉴의 환경 점검에서 언제든 활성화할 수 있어요</p>
          </div>
        )}
      </section>
    );
  };

  const modals = (
    <>
      {consent && (
        <Modal
          isOpen
          title={consent.title}
          size="md"
          storageKey="readiness-consent"
          closeOnOverlayClick={false}
          onClose={() => setConsent(null)}
          footer={
            <>
              <button type="button" className="secondary-button" onClick={() => setConsent(null)}>
                취소
              </button>
              <button
                type="button"
                className="primary-button"
                onClick={() => void executeConsentedAction(consent)}
              >
                {consent.confirmLabel}
              </button>
            </>
          }
        >
          <div className="flex flex-col gap-4 text-xs leading-5">
            <p className="text-muted">
              아래 내용을 확인하고 동의하면 작업을 진행해요. 취소하면 시스템에 어떤 변경도 하지 않아요.
            </p>
            <dl className="grid grid-cols-1 gap-2 rounded-lg border border-line bg-input p-3">
              <div className="flex flex-wrap justify-between gap-2">
                <dt className="text-muted">출처</dt>
                <dd className="text-right font-medium text-ink [overflow-wrap:anywhere]">{consent.source}</dd>
              </div>
              <div className="flex flex-wrap justify-between gap-2">
                <dt className="text-muted">설치 위치</dt>
                <dd className="text-right text-ink">{consent.location}</dd>
              </div>
              <div className="flex flex-wrap justify-between gap-2">
                <dt className="text-muted">예상 크기</dt>
                <dd className="text-right text-ink">{consent.sizeHint}</dd>
              </div>
              <div className="flex flex-wrap justify-between gap-2">
                <dt className="text-muted">권한 상승 여부</dt>
                <dd className="text-right text-ink">{consent.elevation}</dd>
              </div>
              <div className="flex flex-col gap-1 border-t border-line pt-2">
                <dt className="text-muted">실행 내용</dt>
                <dd className="rounded bg-canvas px-2 py-1.5 font-mono text-mint [overflow-wrap:anywhere]">
                  {consent.detail}
                </dd>
              </div>
            </dl>
          </div>
        </Modal>
      )}

      {confirmClose && (
        <Modal
          isOpen
          title="환경 설정 종료 확인"
          size="sm"
          storageKey="readiness-close-confirm"
          closeOnOverlayClick={false}
          onClose={() => onCancelClose?.()}
          footer={
            <>
              <button type="button" className="secondary-button" onClick={() => onCancelClose?.()}>
                계속 설정하기
              </button>
              <button
                type="button"
                className="primary-button"
                onClick={() => void quitApp()}
              >
                앱 종료
              </button>
            </>
          }
        >
          <p className="text-xs leading-6 text-muted">
            필수 환경 설정이 끝나지 않았어요. 지금 창을 닫으면 트레이로 숨기지 않고 Challa를 종료해요.
            현재 진행 단계는 저장되어 다음 실행 시 이어서 시작해요.
          </p>
        </Modal>
      )}
    </>
  );

  if (mode === "check") {
    const requiredTotal = report.items.filter(i => i.required).length;
    const requiredOk = report.items.filter(i => i.required && i.status === "ready").length;
    const optionalTotal = report.items.filter(i => !i.required).length;
    const optionalOk = report.items.filter(i => !i.required && i.status === "ready").length;

    return (
      <main className="flex min-h-0 min-w-0 flex-1 flex-col" aria-label="환경 점검">
        <header className="flex h-[76px] shrink-0 items-center justify-between gap-3 border-b border-line px-8 max-[600px]:px-4">
          <div className="flex min-w-0 items-center gap-3">
            {onBack && (
              <button
                type="button"
                className="icon-button"
                aria-label="이전 화면으로 돌아가기"
                onClick={onBack}
              >
                <ArrowLeft size={16} />
              </button>
            )}
            <h1 className="truncate text-xl font-semibold" data-ui-audit-context-title>
              환경 점검
            </h1>
          </div>
          <div className="flex shrink-0 items-center gap-2">
            <button
              type="button"
              className="secondary-button"
              disabled={rechecking || !!busyItemId}
              aria-busy={rechecking}
              onClick={() => void runRecheck()}
            >
              <RefreshCw size={14} className={rechecking ? "animate-spin" : ""} />
              <span>전체 다시 확인</span>
            </button>
          </div>
        </header>

        <div className="min-h-0 flex-1 overflow-y-auto px-8 py-6 max-[600px]:px-4">
          <div className="mx-auto flex max-w-3xl flex-col gap-5">
            <div className="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-line bg-panel px-5 py-4 text-xs">
              <div className="flex flex-wrap items-center gap-3">
                <ReadinessStatusBadge status={report.required_ready ? "ready" : "misconfigured"} />
                <span className="text-ink">
                  필수 {requiredOk}/{requiredTotal} 준비됨 · 선택 {optionalOk}/{optionalTotal} 준비됨
                </span>
              </div>
              <span className="text-muted">모든 점검은 읽기 전용으로 실행돼요</span>
            </div>

            {report.items.map(item => renderItemCard(item, true))}
          </div>
        </div>
        {modals}
      </main>
    );
  }

  // Onboarding mode (in-place inside main window)
  const canAdvance =
    currentItem === null
      ? report.required_ready
      : currentItem.required
        ? currentItem.status === "ready"
        : true;
  const blockedHint =
    currentItem && currentItem.required && currentItem.status !== "ready"
      ? "필수 항목이 준비됨 상태가 되면 다음 단계로 이동할 수 있어요"
      : !report.required_ready && currentItem === null
        ? "모든 필수 항목이 준비됨 상태가 되어야 시작할 수 있어요"
        : "";

  return (
    <div className="flex h-dvh min-h-0 flex-col bg-canvas text-ink" aria-label="Challa 초기 환경 설정">
      <header className="flex h-[76px] shrink-0 items-center justify-between gap-3 border-b border-line bg-sidebar px-8 max-[600px]:px-4">
        <div className="flex min-w-0 items-center gap-3">
          <img className="brand-mark" src={challaMark} alt="" aria-hidden="true" />
          <div className="min-w-0">
            <h1 className="truncate text-lg font-semibold" data-ui-audit-context-title>
              Challa 환경 설정
            </h1>
          </div>
        </div>
        <button
          type="button"
          className="secondary-button"
          disabled={rechecking || !!busyItemId}
          aria-busy={rechecking}
          onClick={() => void runRecheck()}
        >
          <RefreshCw size={14} className={rechecking ? "animate-spin" : ""} />
          <span>전체 다시 확인</span>
        </button>
      </header>

      {!singleItemMode && onboardingItems.length > 0 && (
        <nav
          aria-label="온보딩 단계"
          className="shrink-0 border-b border-line bg-sidebar/60 px-8 py-4 max-[600px]:px-4"
        >
          <div className="mx-auto flex max-w-3xl flex-wrap items-center gap-2">
            <span className="mr-2 text-xs font-medium text-muted">
              {Math.min(currentStepIndex + 1, totalSteps)} / {totalSteps}단계
            </span>
            {onboardingItems.map((step, index) => {
              const isCurrent = currentStepKey === step.id;
              const isDone = step.status === "ready" || (!step.required && step.skipped);
              return (
                <button
                  key={step.id}
                  type="button"
                  aria-current={isCurrent ? "step" : undefined}
                  onClick={() => setCurrentStepKey(step.id)}
                  className={`inline-flex h-8 items-center gap-1.5 rounded-lg border px-2.5 text-xs transition-colors ${
                    isCurrent
                      ? "border-[#688b7b] bg-selected text-mint"
                      : isDone
                        ? "border-line bg-panel text-ink hover:bg-elevated"
                        : "border-line bg-input text-muted hover:bg-elevated hover:text-ink"
                  }`}
                >
                  {isDone ? (
                    <Check size={12} className="text-mint" aria-hidden="true" />
                  ) : (
                    <span>{index + 1}.</span>
                  )}
                  <span className="max-w-[140px] truncate">{step.name}</span>
                  {!step.required && (
                    <span className="rounded bg-elevated px-1 py-0.5 text-[11px] text-muted">선택</span>
                  )}
                </button>
              );
            })}
            <button
              type="button"
              aria-current={currentStepKey === "summary" ? "step" : undefined}
              onClick={() => setCurrentStepKey("summary")}
              className={`inline-flex h-8 items-center gap-1.5 rounded-lg border px-2.5 text-xs transition-colors ${
                currentStepKey === "summary"
                  ? "border-[#688b7b] bg-selected text-mint"
                  : "border-line bg-input text-muted hover:bg-elevated hover:text-ink"
              }`}
            >
              <span>완료 요약</span>
            </button>
          </div>
        </nav>
      )}

      <div className="min-h-0 flex-1 overflow-y-auto px-8 py-6 max-[600px]:px-4">
        <div className="mx-auto flex max-w-3xl flex-col gap-5">
          {currentItem ? renderItemCard(currentItem, false) : renderSummaryCard()}
          {singleItemMode && currentItem?.status === "ready" && renderSummaryCard()}
        </div>
      </div>

      <footer className="flex shrink-0 flex-wrap items-center justify-between gap-3 border-t border-line bg-sidebar px-8 py-4 max-[600px]:px-4">
        <div className="flex min-w-0 items-center gap-2">
          {!singleItemMode && currentStepIndex > 0 && (
            <button
              type="button"
              className="secondary-button"
              disabled={!!busyItemId}
              onClick={() => setCurrentStepKey(onboardingItems[currentStepIndex - 1].id)}
            >
              <ArrowLeft size={14} />
              <span>이전</span>
            </button>
          )}
          {blockedHint && (
            <span className="text-xs text-amber-200" role="status">
              {blockedHint}
            </span>
          )}
        </div>

        <div className="flex shrink-0 items-center gap-2">
          {currentItem && !currentItem.required && !singleItemMode && (
            <button
              type="button"
              className="secondary-button"
              disabled={!!busyItemId}
              onClick={() => void handleSkipOptional(currentItem, true)}
            >
              <span>건너뛰기</span>
            </button>
          )}

          {singleItemMode || currentStepKey === "summary" ? (
            <button
              type="button"
              className="primary-button"
              disabled={!report.required_ready || !!busyItemId}
              onClick={() => void finishOnboarding()}
            >
              <span>시작하기</span>
              <ArrowRight size={14} />
            </button>
          ) : (
            <button
              type="button"
              className="primary-button"
              disabled={!canAdvance || !!busyItemId}
              onClick={() => currentItem && advanceStep(currentItem.id)}
            >
              <span>다음</span>
              <ArrowRight size={14} />
            </button>
          )}
        </div>
      </footer>

      {modals}
    </div>
  );
}
