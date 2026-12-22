import { listen } from "@tauri-apps/api/event";
import { ProfileSettings } from "./components/ProfileSettings";
import { TemplateForm } from "./components/TemplateForm";
import { Modal } from "./components/modal/Modal.jsx";
import { diagnoseSnippet, productivityState, profileLabels, readinessLabels, templateFields, type ProductivityState } from "./productivity";
import { useCallback, useEffect, useMemo, useRef, useState, type FormEvent, type ReactNode } from "react";
import { Check, FileText, Settings, Keyboard, LayoutGrid, LockKeyhole, Pause, Play, Plus, RefreshCw, Search, ShieldCheck, Sparkles, Trash2, X, AlertTriangle } from "lucide-react";
import type { ColDef, ICellRendererParams } from "ag-grid-community";
import { DataGrid } from "./components/DataGrid";
import { SelectControl } from "./components/SelectControl";
import { DesktopSettings } from "./components/DesktopSettings";
import { StartupCheckingScreen, StartupReadinessView } from "./components/StartupReadiness";
import { showMainWindow } from "./desktop";
import { VaultPanel, VaultReferenceEditor } from "./components/VaultPanel";
import challaMark from "./assets/challa-mark.svg";
import { clearBuffer, deleteSnippet, desktop, engineStatus, fieldLabel, listSnippets, pauseEngine, recoverEngine, saveSnippet, syncVault, triggerLabels, checkedVaultInfo, type EngineStatus, type Snippet, type Trigger } from "./api";
import { checkStartupReadiness, setOnboardingActive, type ReadinessReport } from "./readiness";

const initialStatus: EngineStatus = { active: false, paused: false, vault: "Locked", error: null };
const CHECKING_SCREEN_DELAY_MS = 300;
interface Toast { text: string; failed?: boolean; action?: { label: string; run: () => void } }
type Page = "library" | "vault" | "settings" | "readiness";
function pageFromHash(hash: string): Page {
  if (hash === "#/vault") return "vault";
  if (hash === "#/settings") return "settings";
  if (hash === "#/readiness") return "readiness";
  return "library";
}
let launchReadinessCheck: Promise<ReadinessReport> | null = null;
function IconButton({ label, children, onClick, disabled = false }: { label: string; children: ReactNode; onClick: () => void; disabled?: boolean }) {
  return <button className="icon-button" aria-label={label} data-tip={label} onClick={onClick} disabled={disabled}>{children}</button>;
}
const bodyOf = (snippet: Snippet) => "PlainText" in snippet.content ? snippet.content.PlainText : `Bitwarden | ${fieldLabel(snippet.content.BitwardenRef.field)}`;

export function App() {
  const [product, setProduct] = useState<ProductivityState>({ settings: { active_profile: "work", rules: [], key_input_apps: [], remote_input: false }, effective_profile: "work", application: "", readiness: {} });
  const [profilesOpen, setProfilesOpen] = useState(false);
  const [templateOpen, setTemplateOpen] = useState(false);
  const [warnings, setWarnings] = useState<string[]>([]);
  const [templateError, setTemplateError] = useState("");
  const [page, setPage] = useState<Page>(() => pageFromHash(location.hash));
  const navigate = (next: Page) => {
    location.hash = next === "vault" ? "/vault" : next === "settings" ? "/settings" : next === "readiness" ? "/readiness" : "/snippets";
    setPage(next);
  };
  const [readiness, setReadiness] = useState<ReadinessReport | null>(null);
  const [readinessChecking, setReadinessChecking] = useState(true);
  const [showCheckingScreen, setShowCheckingScreen] = useState(false);
  const [onboardingMode, setOnboardingMode] = useState(false);
  const [onboardingFocusId, setOnboardingFocusId] = useState<string | null>(null);
  const [confirmOnboardingClose, setConfirmOnboardingClose] = useState(false);
  const [snippets, setSnippets] = useState<Snippet[]>([]);
  const [status, setStatus] = useState(initialStatus);
  const [recovering, setRecovering] = useState(false);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState("");
  const [query, setQuery] = useState("");
  const [filter, setFilter] = useState<"all" | "active" | "disabled">("all");
  const [draft, setDraft] = useState<Snippet | null>(null);
  const [original, setOriginal] = useState("");
  const [saving, setSaving] = useState(false);
  const [formError, setFormError] = useState("");
  const [confirmDelete, setConfirmDelete] = useState(false);
  const [toast, showToast] = useState<Toast | null>(null);
  const setToast = useCallback((text: string) => showToast({ text }), []);
  const setFailure = useCallback((error: unknown) => showToast({ text: error instanceof Error ? error.message : String(error), failed: true }), []);
  const [holdToast, setHoldToast] = useState(false);
  const searchRef = useRef<HTMLInputElement>(null);
  const nameRef = useRef<HTMLInputElement>(null);
  const dirty = !!draft && JSON.stringify(draft) !== original;
  const isNew = !!draft && !snippets.some(s => s.id === draft.id);
  const closeEditor = () => { setDraft(null); setOriginal(""); };
  const discardDraft = () => {
    if (draft && dirty && (draft.name || draft.keyword || bodyOf(draft))) {
      showToast({ text: "저장하지 않은 내용을 닫았어요", action: { label: "이어서 편집", run: () => { setDraft(draft); setOriginal(original); setFormError(""); setConfirmDelete(false); navigate("library"); } } });
    }
    closeEditor();
  };
  const enabledCount = snippets.filter(s => s.enabled).length;

  const refresh = useCallback(async () => {
    setError("");
    try {
      const [rows, engine, productivity] = await Promise.all([listSnippets(), engineStatus(), productivityState()]);
      setSnippets(rows); setStatus(engine); setProduct(productivity);
    } catch (error) { setError(String(error)); }
    finally { setLoading(false); }
  }, []);
  useEffect(() => { void refresh(); }, [refresh]);
  // 앱 시작 시 읽기 전용 의존성 점검을 수행한다.
  // 300ms 안에 끝나면 점검 화면을 깜빡이지 않고 바로 메인 화면으로 진입한다.
  useEffect(() => {
    let disposed = false;
    const delay = setTimeout(() => {
      if (!disposed) setShowCheckingScreen(true);
    }, CHECKING_SCREEN_DELAY_MS);
    launchReadinessCheck ??= checkStartupReadiness();
    void launchReadinessCheck
      .then(report => {
        if (disposed) return;
        clearTimeout(delay);
        setReadiness(report);
        setReadinessChecking(false);
        setShowCheckingScreen(false);
        if (report.needs_onboarding) {
          setOnboardingFocusId(report.resume_step_id);
          setOnboardingMode(true);
          if (desktop) void showMainWindow().catch(() => {});
        } else if (report.launch_setup_requested) {
          navigate("readiness");
          if (desktop) void showMainWindow().catch(() => {});
        }
      })
      .catch(() => {
        if (disposed) return;
        clearTimeout(delay);
        setReadinessChecking(false);
        setShowCheckingScreen(false);
      });
    return () => {
      disposed = true;
      clearTimeout(delay);
    };
  }, []);
  useEffect(() => {
    void setOnboardingActive(onboardingMode).catch(() => {});
  }, [onboardingMode]);
  // 시작할 때 로그인은 되어 있지만 잠긴 보관함이면 잠금 해제 화면부터 보여 준다.
  // 부팅 후 트레이로 자동 실행된 경우에도 잠금을 풀어야 보관함 스니펫이 동작하므로 창을 띄운다.
  // 사용자가 확인 중에 다른 화면으로 옮겼다면 그 선택을 존중한다.
  useEffect(() => {
    const start = location.hash;
    if (!desktop || start === "#/vault" || onboardingMode) return;
    let disposed = false;
    void checkedVaultInfo().then(info => {
      if (disposed || info.status !== "Locked" || location.hash !== start) return;
      navigate("vault");
      void showMainWindow().catch(setFailure);
    }).catch(() => {});
    return () => { disposed = true; };
  }, [onboardingMode, setFailure]);
  useEffect(() => { const change = () => setPage(pageFromHash(location.hash)); window.addEventListener("hashchange", change); return () => window.removeEventListener("hashchange", change); }, []);
  useEffect(() => {
    let disposed = false; const off: (() => void)[] = [];
    const subscribe = async () => {
      const listeners = await Promise.all([
        listen<EngineStatus | null>("engine-state", e => { if (e.payload) setStatus(e.payload); }),
        listen<ProductivityState>("productivity-state", e => setProduct(e.payload)),
        listen("library-changed", () => void refresh()),
        listen<string>("operation-error", e => setFailure(e.payload)),
        listen("tauri://focus", () => void refresh()),
        listen("open-environment-check", () => {
          void checkStartupReadiness()
            .then(next => {
              setReadiness(next);
              if (next.needs_onboarding) {
                setOnboardingFocusId(next.resume_step_id);
                setOnboardingMode(true);
              } else {
                setOnboardingMode(false);
                navigate("readiness");
              }
            })
            .catch(() => navigate("readiness"));
        }),
        listen("confirm-onboarding-close", () => setConfirmOnboardingClose(true)),
      ]);
      if (disposed) listeners.forEach(fn => fn()); else off.push(...listeners);
    };
    if (desktop) void subscribe().catch(e => setError(String(e)));
    const visible = () => { if (!document.hidden) void refresh(); };
    document.addEventListener("visibilitychange", visible);
    return () => { disposed = true; off.forEach(fn => fn()); document.removeEventListener("visibilitychange", visible); };
  }, [refresh, setFailure]);
  useEffect(() => {
    if (!draft) { setWarnings([]); setTemplateError(""); return; }
    try { if (draft.template && "PlainText" in draft.content) templateFields(draft.content.PlainText); setTemplateError(""); }
    catch (e) { setTemplateError(e instanceof Error ? e.message : String(e)); }
    let disposed = false;
    const timer = setTimeout(() => { void diagnoseSnippet(draft, snippets).then(w => { if (!disposed) setWarnings(w); }).catch(e => { if (!disposed) setWarnings([String(e)]); }); }, 150);
    return () => { disposed = true; clearTimeout(timer); };
  }, [draft, snippets]);
  // 오류는 창이 트레이에 숨겨진 동안에도 생기므로 사용자가 닫을 때까지 유지한다.
  useEffect(() => {
    if (!toast || toast.failed || holdToast) return;
    const timer = setTimeout(() => showToast(null), toast.action ? 10_000 : 3500);
    return () => clearTimeout(timer);
  }, [toast, holdToast]);
  useEffect(() => { if (!toast) setHoldToast(false); }, [toast]);
  useEffect(() => { if (status.error) setFailure(status.error); }, [status.error, setFailure]);
  useEffect(() => { if (product.shortcut_error) setFailure(product.shortcut_error); }, [product.shortcut_error, setFailure]);
  useEffect(() => { if (product.settings_error) setFailure(product.settings_error); }, [product.settings_error, setFailure]);
  useEffect(() => {
    const key = (event: KeyboardEvent) => {
      if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "k") { event.preventDefault(); searchRef.current?.focus(); }
    };
    window.addEventListener("keydown", key); return () => window.removeEventListener("keydown", key);
  }, []);

  const open = useCallback((snippet: Snippet) => {
    setDraft(structuredClone(snippet)); setOriginal(JSON.stringify(snippet)); setFormError(""); setConfirmDelete(false);
  }, []);
  const create = () => {
    setDraft({ id: crypto.randomUUID(), name: "", keyword: "", content: { PlainText: "" }, trigger_mode: "Immediate", enabled: true, profile: "common" });
    setOriginal(""); setFormError(""); setConfirmDelete(false);
  };
  const visible = useMemo(() => snippets.filter(s => (filter === "all" || s.enabled === (filter === "active")) && `${s.name} ${s.keyword} ${bodyOf(s)}`.toLocaleLowerCase().includes(query.toLocaleLowerCase())), [snippets, filter, query]);
  const readyOf = useCallback((s: Snippet) => product.readiness[s.id] ?? (!s.enabled ? "disabled" : (s.profile ?? "common") !== "common" && s.profile !== product.effective_profile ? "profile" : "BitwardenRef" in s.content ? "vault_locked" : s.template && s.content.PlainText.includes("{{") ? "template" : "ready"), [product]);
  const resolveReadiness = (reason: string) => {
    if (reason === "vault_locked") navigate("vault");
    else if (reason === "field_missing") void syncVault().then(info => {
      if (info.missing_fields) setFailure(`준비하지 못한 보관함 필드가 ${info.missing_fields}개 있어요. 항목이 삭제됐거나 마스터 비밀번호 재확인이 필요한지 확인하고 스니펫에서 필드를 다시 선택해 주세요`);
      return refresh();
    }).catch(setFailure);
    else if (reason === "profile") setProfilesOpen(true);
    else if (reason === "paused") void toggleEngine();
    else if (reason === "engine_error") void refresh();
  };
  const columns = useMemo<ColDef<Snippet>[]>(() => [
    { field: "name", headerName: "스니펫", flex: 1.5, minWidth: 190, cellRenderer: ({ data }: ICellRendererParams<Snippet>) => data && <div className="flex h-full items-center gap-3"><span className="snippet-icon"><FileText size={17} /></span><div className="min-w-0"><span className="block truncate font-medium text-ink">{data.name}</span><span className="block truncate text-xs text-muted">{bodyOf(data).replace(/\r?\n/g, " ↵ ")}</span></div></div> },
    { field: "keyword", headerName: "단축어", width: 135, minWidth: 110, cellRenderer: ({ value }: ICellRendererParams) => <code className="keyword-chip">{value}</code> },
    { field: "trigger_mode", headerName: "실행 방식", width: 120, minWidth: 110, valueFormatter: ({ value }) => triggerLabels[value as Trigger] },
    { field: "enabled", headerName: "준비 상태", width: 145, minWidth: 130, cellRenderer: ({ data }: ICellRendererParams<Snippet>) => data && <button className={`inline-flex items-center gap-2 text-xs ${["ready", "template"].includes(readyOf(data)) ? "text-mint" : "text-muted"}`} aria-label={`${data.name}: ${readinessLabels[readyOf(data)]}`} onClick={e => { e.stopPropagation(); resolveReadiness(readyOf(data)); }}><span className="size-1.5 rounded-full bg-current" />{readinessLabels[readyOf(data)]}</button> },
  ], [readyOf]);

  const save = async (event: FormEvent) => {
    event.preventDefault(); if (!draft) return;
    if (!/^[\x21-\x7e]{1,64}$/.test(draft.keyword)) { setFormError("단축어는 공백 없이 영문, 숫자와 기호 1~64자로 입력해 주세요"); return; }
    if (!draft.name.trim() || !bodyOf(draft).length || bodyOf(draft).length > 16384) { setFormError("이름과 16,384자 이내의 본문을 입력해 주세요"); return; }
    if ("BitwardenRef" in draft.content && !draft.content.BitwardenRef.item_id) { setFormError("Bitwarden 항목과 필드를 선택해 주세요"); return; }
    if (templateError) { setFormError(templateError); return; }
    setSaving(true); setFormError("");
    try {
      const saved = { ...draft, name: draft.name.trim() };
      await saveSnippet(saved);
      closeEditor();
      await refresh(); setToast(desktop ? "스니펫을 암호화해 저장했어요" : "이 브라우저에 미리보기를 저장했어요");
    } catch (error) { setFormError(error instanceof Error ? error.message : String(error)); }
    finally { setSaving(false); }
  };
  const remove = async () => {
    if (!draft) return;
    setSaving(true);
    try { await deleteSnippet(draft.id); setDraft(null); setOriginal(""); setConfirmDelete(false); await refresh(); setToast("스니펫을 삭제했어요"); }
    catch (error) { setFormError(String(error)); }
    finally { setSaving(false); }
  };
  const toggleEngine = async () => {
    try { await pauseEngine(!status.paused); setStatus(await engineStatus()); }
    catch (error) { setFailure(error); }
  };
  const recover = async () => {
    if (recovering) return;
    setRecovering(true);
    try { setStatus(await recoverEngine()); setToast("입력 엔진을 복구했어요. 단축어를 다시 입력해 주세요"); }
    catch (error) { setFailure(error); void engineStatus().then(setStatus).catch(() => {}); }
    finally { setRecovering(false); }
  };

  const editorFields = draft && <>
    <label className="form-label">이름<input ref={nameRef} className="field" value={draft.name} maxLength={120} onChange={e => setDraft({ ...draft, name: e.target.value })} placeholder="예: 업무용 서명" required disabled={saving} /></label>
    <label className="form-label">단축어<span className="relative"><input aria-label="단축어" aria-describedby="keyword-hint" className="field w-full pr-10 font-mono text-mint" value={draft.keyword} onChange={e => setDraft({ ...draft, keyword: e.target.value })} placeholder=":signature" maxLength={64} required disabled={saving} /><Keyboard size={14} className="absolute right-3 top-3 text-muted" /></span><span id="keyword-hint" className="text-[12px] font-normal leading-4 text-muted">영문, 숫자와 기호를 공백 없이 입력하세요</span></label>
    {warnings.length > 0 && <div className="rounded-lg border border-amber-300/30 bg-amber-300/5 p-3 text-xs leading-5 text-amber-200" aria-live="polite">{warnings.map(w => <p key={w}>{w}</p>)}<p className="mt-2">단축어 또는 실행 방식을 바꾸면 충돌을 줄일 수 있어요</p></div>}
    <div className="grid grid-cols-2 gap-3 max-[500px]:grid-cols-1">
      <label className="form-label">스니펫 프로필<SelectControl aria-label="스니펫 프로필" value={draft.profile ?? "common"} disabled={saving} onChange={e => setDraft({ ...draft, profile: e.target.value })}>{Object.entries(profileLabels).map(([p,label]) => <option key={p} value={p}>{label}</option>)}</SelectControl></label>
      <label className="form-label">실행 방식<SelectControl value={draft.trigger_mode} onChange={e => setDraft({ ...draft, trigger_mode: e.target.value as Trigger })} disabled={saving}>{Object.entries(triggerLabels).map(([value, label]) => <option key={value} value={value}>{label}</option>)}</SelectControl></label>
    </div>
    <label className="form-label">내용 유형<SelectControl aria-label="내용 유형" value={"PlainText" in draft.content ? draft.template ? "template" : "text" : "vault"} disabled={saving} onChange={e => setDraft({ ...draft, template: e.target.value === "template", content: e.target.value === "vault" ? ("BitwardenRef" in draft.content ? draft.content : { BitwardenRef: { item_id: "", field: "Password" } }) : ("PlainText" in draft.content ? draft.content : { PlainText: "" }) })}><option value="text">일반 텍스트</option><option value="template">빈칸 템플릿</option><option value="vault">Bitwarden 필드</option></SelectControl></label>
    {"PlainText" in draft.content ? <label className="form-label min-h-[200px] flex-1">치환할 내용<textarea aria-label="치환할 내용" className="field min-h-[170px] flex-1 resize-none py-3 text-[13px] leading-7" value={draft.content.PlainText} onChange={e => setDraft({ ...draft, content: { PlainText: e.target.value } })} placeholder="자주 사용하는 문장을 적어 보세요. {{고객명}}, {{날짜}}로 빈칸을 만들 수 있어요" required maxLength={16384} disabled={saving} /><span className="text-right text-[12px] font-normal text-muted">{draft.content.PlainText.length.toLocaleString()}자</span></label> : <VaultReferenceEditor reference={draft.content.BitwardenRef} unlocked={status.vault === "Unlocked"} disabled={saving} onChange={reference => setDraft({ ...draft, content: { BitwardenRef: reference } })} onManage={() => navigate("vault")} />}
    {draft.template && "PlainText" in draft.content && draft.content.PlainText.includes("{{") && <div className="flex flex-col gap-2"><p className="text-[12px] leading-5 text-muted">실행할 때 빈칸을 채워 문장을 완성해요<br />날짜 빈칸에는 오늘 날짜를 미리 채웁니다</p>{templateError && <p role="alert" className="text-xs text-rose-300">{templateError}</p>}<button type="button" className="secondary-button" disabled={!!templateError} onClick={() => setTemplateOpen(true)}>빈칸 입력 시험</button></div>}
    <div className="flex items-center justify-between border-t border-line pt-4"><div><span className="text-xs">스니펫 사용</span><p className="mt-1 text-[12px] text-muted">단축어 자동 치환을 켜거나 꺼요</p></div><button type="button" role="switch" aria-checked={draft.enabled} aria-label="스니펫 사용" className={`toggle ${draft.enabled ? "on" : ""}`} disabled={saving} onClick={() => setDraft({ ...draft, enabled: !draft.enabled })}><span /></button></div>
    {formError && <p className="rounded-lg border border-rose-400/30 bg-rose-400/5 p-3 text-xs leading-5 text-rose-300" role="alert">{formError}</p>}
    {confirmDelete && !isNew && <div className="rounded-lg border border-rose-400/30 bg-rose-400/5 p-3"><p className="text-xs text-rose-200">이 스니펫을 삭제할까요?</p><div className="mt-3 flex gap-2"><button type="button" className="secondary-button" onClick={() => setConfirmDelete(false)} disabled={saving}>유지</button><button type="button" className="secondary-button text-rose-300" onClick={() => void remove()} disabled={saving}>삭제 확인</button></div></div>}
  </>;

  const bitwardenDep = useMemo(
    () => readiness?.items.find(i => i.id === "bitwarden_cli") ?? null,
    [readiness],
  );
  const openEnvironmentCheck = useCallback((focusId?: string) => {
    void checkStartupReadiness()
      .then(next => {
        setReadiness(next);
        if (focusId) {
          setOnboardingFocusId(focusId);
          setOnboardingMode(true);
        } else {
          setOnboardingMode(false);
          navigate("readiness");
        }
      })
      .catch(() => {
        if (focusId && readiness) {
          setOnboardingFocusId(focusId);
          setOnboardingMode(true);
        } else {
          navigate("readiness");
        }
      });
  }, [readiness]);
  const runtimeLoss = useMemo<{ id: string; message: string } | null>(() => {
    if (!desktop || loading || onboardingMode) return null;
    if (!status.active || status.error) {
      return {
        id: "keyboard_hook",
        message: status.error ? `전역 입력 엔진 오류: ${status.error}` : "전역 입력 엔진 연결이 끊겼어요",
      };
    }
    const skipped = new Set(readiness?.persistence.skipped_optional ?? []);
    if (product.shortcut_error && !skipped.has("quick_hotkey")) {
      return { id: "quick_hotkey", message: product.shortcut_error };
    }
    const failedRequired = readiness?.items.find(i => i.required && i.status !== "ready");
    if (failedRequired) {
      return {
        id: failedRequired.id,
        message: `${failedRequired.name}: ${failedRequired.reason ?? "준비가 필요해요"}`,
      };
    }
    return null;
  }, [loading, onboardingMode, product.shortcut_error, readiness, status.active, status.error]);

  if (readinessChecking && showCheckingScreen) {
    return <StartupCheckingScreen />;
  }
  if (onboardingMode && readiness) {
    return (
      <StartupReadinessView
        mode="onboarding"
        report={readiness}
        initialStepId={onboardingFocusId}
        confirmClose={confirmOnboardingClose}
        onCancelClose={() => setConfirmOnboardingClose(false)}
        onReportChange={next => setReadiness(next)}
        onComplete={next => {
          setReadiness(next);
          setOnboardingMode(false);
          setOnboardingFocusId(null);
          setConfirmOnboardingClose(false);
          void refresh();
        }}
        onToast={(text, failed) => showToast({ text, failed })}
      />
    );
  }

  return <div className="flex h-dvh min-h-0 flex-col bg-canvas text-ink">
    <div className="flex min-h-0 flex-1">
      <aside className="flex min-h-0 w-[210px] shrink-0 flex-col overflow-y-auto border-r border-line bg-sidebar px-4 pb-4 pt-7 max-[900px]:w-[76px] max-[900px]:px-3 max-[600px]:hidden">
        <button className="mb-8 flex items-center gap-3 px-2 text-left" aria-label="전체 스니펫으로 이동" onClick={() => { setFilter("all"); setQuery(""); navigate("library"); }}>
          <img className="brand-mark" src={challaMark} alt="" aria-hidden="true" /><span className="brand-word max-[900px]:hidden">challa<span className="text-mint">.</span></span>
        </button>
        <p className="mb-3 px-3 text-[12px] font-semibold tracking-[.12em] text-muted max-[900px]:hidden">라이브러리</p>
        <nav className="flex flex-col gap-1" aria-label="스니펫 필터">
          {([ ["all", "모든 스니펫", LayoutGrid, snippets.length], ["active", "사용 중", Sparkles, enabledCount], ["disabled", "사용 중지", Pause, snippets.length - enabledCount] ] as const).map(([value, label, Icon, count]) => <button key={value} className={`nav-item ${page === "library" && filter === value ? "active" : ""}`} onClick={() => { setFilter(value); navigate("library"); }} aria-label={label} aria-current={page === "library" && filter === value ? "page" : undefined}><Icon size={16} /><span className="flex-1 max-[900px]:hidden">{label}</span><span className="nav-count max-[900px]:hidden">{count}</span></button>)}
        </nav>
        <div className="mt-8 border-t border-line pt-5"><div className="mb-3 flex items-center justify-between px-3 text-[12px] font-semibold tracking-[.12em] text-muted max-[900px]:hidden"><span>보관함</span><LockKeyhole size={11} /></div><button className={`nav-item w-full ${page === "vault" ? "active" : ""}`} aria-label="Bitwarden 보관함 열기" aria-current={page === "vault" ? "page" : undefined} onClick={() => navigate("vault")}><ShieldCheck size={16} /><span className="max-[900px]:hidden">Bitwarden</span><span className={`ml-auto rounded border border-line px-1.5 py-0.5 text-[11px] max-[900px]:hidden ${status.vault === "Unlocked" ? "text-mint" : ""}`}>{bitwardenDep?.skipped && bitwardenDep.status !== "ready" ? "건너뜀" : desktop && bitwardenDep && bitwardenDep.status !== "ready" ? "미설치" : status.vault === "Unlocked" ? "열림" : "잠김"}</span></button></div>
        <div className="mt-auto pt-6">
          <button className={`nav-item w-full ${page === "settings" ? "active" : ""}`} onClick={() => navigate("settings")} aria-label="앱 설정" aria-current={page === "settings" ? "page" : undefined}><Settings size={16} /><span className="max-[900px]:hidden">설정</span></button>
          <button className="nav-item w-full" onClick={() => setProfilesOpen(true)} aria-label="작업 프로필"><Keyboard size={16} /><span className="max-[900px]:hidden">{profileLabels[product.effective_profile]} 프로필</span></button>
        </div>
      </aside>

      {page === "readiness" && readiness ? (
        <StartupReadinessView
          mode="check"
          report={readiness}
          onReportChange={next => setReadiness(next)}
          onComplete={next => { setReadiness(next); navigate("library"); void refresh(); }}
          onBack={() => navigate("settings")}
          onToast={(text, failed) => showToast({ text, failed })}
        />
      ) : page === "settings" ? (
        <DesktopSettings readiness={readiness} onOpenReadiness={() => openEnvironmentCheck()} />
      ) : page === "vault" ? (
        <VaultPanel
          snippets={snippets}
          bitwardenDep={bitwardenDep}
          onOpenReadiness={focusId => openEnvironmentCheck(focusId)}
          onSaved={count => { void refresh(); setToast(`Bitwarden 스니펫 ${count}개를 암호화해 저장했어요`); }}
          onStatusChange={() => { void engineStatus().then(setStatus).catch(setFailure); }}
        />
      ) : <main className="flex min-h-0 min-w-0 flex-1 flex-col">
        <header className="flex h-[76px] shrink-0 items-center justify-between gap-3 border-b border-line px-8 max-[600px]:h-[76px] max-[600px]:px-4">
          <div className="min-w-0"><h1 className="text-xl font-semibold tracking-[-.04em]" data-ui-audit-context-title>{filter === "active" ? "사용 중" : filter === "disabled" ? "사용 중지" : "모든 스니펫"}<span className="ml-3 align-middle text-xs font-normal tracking-normal text-muted">{snippets.length}</span></h1></div>
          <div className="flex shrink-0 items-center gap-2">
            <IconButton label="목록 새로고침" onClick={() => void refresh()} disabled={loading || saving}><RefreshCw size={16} className={loading ? "animate-spin" : ""} /></IconButton>
            <button className="primary-button" onClick={create} disabled={saving} aria-label="새 스니펫"><Plus size={15} /><span className="max-[450px]:hidden">새 스니펫</span></button>
          </div>
        </header>

        {runtimeLoss && (
          <div
            role="status"
            data-readiness-banner
            className="flex shrink-0 flex-wrap items-center justify-between gap-3 border-b border-amber-300/35 bg-amber-300/10 px-8 py-2.5 text-xs text-amber-100 max-[600px]:px-4"
          >
            <div className="flex min-w-0 items-center gap-2">
              <AlertTriangle size={14} className="shrink-0 text-amber-200" aria-hidden="true" />
              <span className="min-w-0">{runtimeLoss.message}</span>
            </div>
            <button
              type="button"
              className="secondary-button h-8 shrink-0 px-2.5"
              onClick={() => openEnvironmentCheck(runtimeLoss.id)}
            >
              해결하기
            </button>
          </div>
        )}

        {!desktop && <div className="flex shrink-0 items-center gap-2 border-b border-[#3e4330] bg-[#26291d] px-8 py-2 text-xs text-[#d0d6ac] max-[600px]:px-4"><Keyboard size={13} /><span>브라우저 미리보기, 전역 치환은 데스크톱 앱에서 사용할 수 있어요</span></div>}

        <div className="flex min-h-0 flex-1 max-[1100px]:relative">
          <section className="flex min-h-0 min-w-0 flex-1 flex-col" aria-label="스니펫 라이브러리">
            <div className="flex shrink-0 items-center justify-between gap-4 px-7 py-5 max-[600px]:flex-wrap max-[600px]:px-4" data-ui-audit-row>
              <label className="flex h-9 min-w-0 max-w-[310px] flex-1 items-center gap-2 rounded-lg border border-line bg-input px-3 focus-within:border-mint"><Search size={14} className="shrink-0 text-muted" /><input ref={searchRef} value={query} onChange={e => setQuery(e.target.value)} placeholder="이름, 단축어, 본문 검색" aria-label="스니펫 검색" className="h-full w-full min-w-0 bg-transparent text-xs outline-none placeholder:text-muted" /><kbd className="shrink-0 text-[12px] text-muted max-[900px]:hidden">Ctrl K</kbd>{query && <button aria-label="검색 지우기" className="flex h-full w-5 shrink-0 items-center justify-center text-muted" onClick={() => setQuery("")}><X size={12} /></button>}</label>
              <button className="secondary-button shrink-0" aria-label="작업 프로필 설정" onClick={() => setProfilesOpen(true)}>{profileLabels[product.effective_profile]} 프로필</button><span className="shrink-0 text-xs text-muted max-[600px]:hidden">{visible.length}개 스니펫</span>
            </div>
            <DataGrid rows={visible} columns={columns} selectedId={isNew ? undefined : draft?.id} loading={loading} error={error} onSelect={open} />
          </section>
        </div>
      </main>}
    </div>
    <footer className="flex h-9 shrink-0 items-center gap-4 border-t border-line bg-sidebar px-5 text-[12px] text-muted max-[600px]:gap-2 max-[600px]:px-3">
      <span className="flex min-w-0 items-center gap-2" aria-label={status.error ?? undefined}><span className={`size-1.5 shrink-0 rounded-full ${status.active && !status.paused && !status.error ? "bg-mint" : "bg-[#d8bb79]"}`} /><span className="truncate">{!desktop ? "미리보기 모드" : status.error ? status.error : status.active ? status.paused ? "엔진 일시 정지" : "입력 엔진 실행 중" : "엔진 연결 확인"}</span></span>
      {desktop && <button className="flex shrink-0 items-center gap-1.5 hover:text-ink disabled:opacity-40" disabled={!status.active || recovering} onClick={() => void toggleEngine()} aria-label={status.paused ? "엔진 재개" : "엔진 일시 정지"}>{status.paused ? <Play size={10} /> : <Pause size={10} />}<span className="max-[500px]:hidden">{status.paused ? "재개" : "일시 정지"}</span></button>}
      {desktop && <button className="flex shrink-0 items-center gap-1.5 hover:text-ink disabled:opacity-40" disabled={recovering} aria-busy={recovering} aria-label="엔진 복구" data-tip="단축어가 멈추면 입력 엔진을 다시 시작해요" onClick={() => void recover()}><RefreshCw size={12} className={recovering ? "animate-spin" : ""} /><span className="whitespace-nowrap max-[700px]:hidden">{recovering ? "복구 중" : "엔진 복구"}</span></button>}
      <button className="ml-auto flex shrink-0 items-center gap-1.5 hover:text-mint" onClick={() => navigate(page === "vault" ? "library" : "vault")} aria-label={page === "vault" ? "스니펫으로 돌아가기" : "보관함 열기"}><LockKeyhole size={12} />{page === "vault" ? "스니펫" : "보관함"}</button>
      <button className="flex shrink-0 items-center gap-1.5 hover:text-ink" aria-label="버퍼 비우기" onClick={() => void clearBuffer().then(() => setToast(desktop ? "입력 버퍼를 지웠어요" : "데스크톱 앱에서 입력 버퍼를 관리해요")).catch(setFailure)}><ShieldCheck size={12} /><span className="max-[600px]:hidden">버퍼 비우기</span></button>
      <button className="flex shrink-0 items-center gap-1.5 hover:text-mint min-[601px]:hidden" onClick={() => navigate("settings")} aria-label="앱 설정"><Settings size={12} />설정</button>
    </footer>
    {profilesOpen && <ProfileSettings settings={product.settings} recentApplication={product.application} onClose={() => setProfilesOpen(false)} onSaved={() => { void refresh(); setToast("작업 프로필을 저장했어요"); }} />}
    {draft && page === "library" && <Modal isOpen key={draft.id} title={isNew ? "새 스니펫" : "스니펫 편집"} size="md" storageKey="snippet-editor" closeOnOverlayClick={false} initialFocusRef={nameRef} onClose={() => { if (!saving) discardDraft(); }}
      footer={<>{!isNew && <button type="button" className="icon-button mr-auto text-rose-300" aria-label="스니펫 삭제" data-tip="스니펫 삭제" disabled={saving} onClick={() => setConfirmDelete(v => !v)}><Trash2 size={15} /></button>}{!isNew && dirty && <span className="text-[12px] text-muted max-[450px]:hidden">저장하지 않은 변경사항</span>}<button type="button" className="secondary-button" disabled={saving} onClick={discardDraft}>취소</button><button className="primary-button" type="submit" form="snippet-form" disabled={saving || !dirty}><Check size={14} />{saving ? "저장 중" : "저장"}</button></>}>
      <form id="snippet-form" className="flex flex-col gap-5" onSubmit={save} aria-label={isNew ? "새 스니펫 작성" : "스니펫 편집기"}>{editorFields}</form>
    </Modal>}
    {templateOpen && draft && "PlainText" in draft.content && <Modal isOpen onClose={() => setTemplateOpen(false)} title="템플릿 입력 시험" storageKey="template-preview"><TemplateForm text={draft.content.PlainText} onCancel={() => setTemplateOpen(false)} submitLabel="확인" onSubmit={async () => { setTemplateOpen(false); setToast("완성 문구를 확인했어요"); }} /></Modal>}
    {toast && <div className={`toast ${toast.failed ? "failed" : ""}`} role="status" data-ui-audit-overlay onFocus={() => setHoldToast(true)} onBlur={() => setHoldToast(false)} onMouseEnter={() => setHoldToast(true)} onMouseLeave={() => setHoldToast(false)}>
      {toast.failed ? <AlertTriangle size={15} className="shrink-0 text-amber-200" aria-hidden="true" /> : <Check size={15} className="shrink-0 text-mint" aria-hidden="true" />}
      <span className="min-w-0 break-words">{toast.text}</span>
      {toast.action && <button className="shrink-0 font-semibold text-mint" onClick={() => { toast.action?.run(); showToast(null); }}>{toast.action.label}</button>}
      <button className="shrink-0" onClick={() => showToast(null)} aria-label="알림 닫기"><X size={13} /></button>
    </div>}
  </div>;
}
export default App;
