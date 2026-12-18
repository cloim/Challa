import { useEffect, useState } from "react";
import { Minimize2, ShieldCheck } from "lucide-react";
import { desktop } from "../api";
import { desktopSettings, hideToTray, saveDesktopSettings, type DesktopStatus } from "../desktop";
import { productivityState, saveProfiles } from "../productivity";
import { GoogleDriveSettings } from "./GoogleDriveSettings";
import type { ReadinessReport } from "../readiness";

export function DesktopSettings({
  readiness,
  onOpenReadiness,
}: {
  readiness?: ReadinessReport | null;
  onOpenReadiness?: () => void;
}) {
  const [settings, setSettings] = useState<DesktopStatus | null>(null);
  const [error, setError] = useState("");
  const [saving, setSaving] = useState(false);
  const [saved, setSaved] = useState(false);
  const [remoteInput, setRemoteInput] = useState<boolean | null>(null);
  useEffect(() => {
    void desktopSettings().then(setSettings).catch(e => setError(String(e)));
    void productivityState().then(state => setRemoteInput(state.settings.remote_input ?? false)).catch(e => setError(String(e)));
  }, []);
  const changeRemoteInput = async (value: boolean) => {
    setSaving(true); setSaved(false); setError("");
    // The option is stored with the profile settings. Read them fresh so profile edits are kept.
    try { const { settings: current } = await productivityState(); await saveProfiles({ ...current, remote_input: value }); setRemoteInput(value); setSaved(true); }
    catch (e) { setError(String(e)); }
    finally { setSaving(false); }
  };
  const change = async (key: "start_with_windows" | "close_to_tray", value: boolean) => {
    if (!settings) return;
    setSaving(true); setSaved(false); setError("");
    try { setSettings(await saveDesktopSettings({ start_with_windows: settings.start_with_windows, close_to_tray: settings.close_to_tray, [key]: value })); setSaved(true); }
    catch (e) { setError(String(e)); }
    finally { setSaving(false); }
  };
  return <main className="flex min-h-0 min-w-0 flex-1 flex-col" aria-label="앱 설정">
    <header className="flex h-[76px] shrink-0 items-center justify-between border-b border-line px-8 max-[600px]:px-4">
      <h1 className="text-xl font-semibold" data-ui-audit-context-title>설정</h1>
      <button className="secondary-button" aria-label="트레이로 숨기기" disabled={!settings?.tray_available || saving} onClick={() => void hideToTray().catch(e => setError(String(e)))}><Minimize2 size={15} />트레이로 숨기기</button>
    </header>
    <div className="min-h-0 flex-1 overflow-y-auto px-8 py-6 max-[600px]:px-4">
      {!settings && !error && <div className="max-w-2xl space-y-5" aria-label="설정을 불러오는 중">{[0, 1].map(i => <div key={i} className="h-20 animate-pulse rounded-xl bg-elevated" />)}</div>}
      {settings && <div className="max-w-2xl divide-y divide-line rounded-xl border border-line bg-panel">
        {([
          ["start_with_windows", "Windows 시작 시 자동 실행", !settings.startup_supported],
          ["close_to_tray", "닫기 버튼으로 트레이에 숨기기", false],
        ] as const).map(([key, label, disabled]) => <div key={key} className="flex min-h-24 items-center justify-between gap-5 px-5 py-5">
          <div><span className="text-sm font-medium" id={`${key}-label`}>{label}</span>{key === "start_with_windows" && <p className="mt-1 text-xs text-muted">{settings.startup_supported ? "트레이에서 시작" : "Windows 배포용 앱에서 설정"}</p>}{key === "close_to_tray" && desktop && !settings.tray_available && <p className="mt-1 text-xs text-amber-200">시스템 트레이를 사용할 수 없어 창을 닫으면 앱이 종료돼요</p>}</div>
          <button type="button" role="switch" aria-checked={settings[key]} aria-labelledby={`${key}-label`} className={`toggle shrink-0 ${settings[key] ? "on" : ""}`} disabled={disabled || saving} onClick={() => void change(key, !settings[key])}><span /></button>
        </div>)}
        {remoteInput !== null && <div className="flex min-h-24 items-center justify-between gap-5 px-5 py-5">
          <div><span className="text-sm font-medium" id="remote_input-label">원격 입력 허용</span><p className="mt-1 text-xs leading-5 text-muted">Parsec, Chrome 원격 데스크톱처럼 원격 앱이 보낸 키 입력도 단축어로 인식<br />다른 앱이 합성한 입력도 함께 인식해요. 보관함 단축어는 이 PC의 키보드로만 실행해요</p></div>
          <button type="button" role="switch" aria-checked={remoteInput} aria-labelledby="remote_input-label" className={`toggle shrink-0 ${remoteInput ? "on" : ""}`} disabled={saving} onClick={() => void changeRemoteInput(!remoteInput)}><span /></button>
        </div>}
        <GoogleDriveSettings />
        {onOpenReadiness && <div className="flex min-h-24 items-center justify-between gap-5 px-5 py-5">
          <div>
            <span className="text-sm font-medium" id="environment_check-label">환경 점검</span>
            <p className="mt-1 text-xs leading-5 text-muted">
              {readiness
                ? `필수 ${readiness.items.filter(i => i.required && i.status === "ready").length}/${readiness.items.filter(i => i.required).length} 준비됨 · 선택 ${readiness.items.filter(i => !i.required && i.status === "ready").length}/${readiness.items.filter(i => !i.required).length} 준비됨`
                : "시작 의존성과 실행 환경을 다시 점검하고 설정해요"}
            </p>
          </div>
          <button type="button" className="secondary-button shrink-0" aria-label="환경 점검" aria-describedby="environment_check-label" onClick={onOpenReadiness}><ShieldCheck size={15} />환경 점검 열기</button>
        </div>}
      </div>}
      {(error || settings?.error) && <p role="alert" className="mt-5 max-w-2xl rounded-lg border border-rose-300/50 bg-rose-300/10 p-4 text-sm text-rose-200">{error || settings?.error}</p>}
      <p role="status" aria-live="polite" className="mt-4 text-xs text-muted">{saving ? "저장 중" : saved ? "설정을 저장했어요" : ""}</p>
    </div>
  </main>;
}
