import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { useEffect, useState, type FormEvent } from "react";
import { desktop } from "../api";

type DriveStatus = {
  configured: boolean;
  client_id_hint: string | null;
  connected: boolean;
  activity: "connecting" | "syncing" | null;
  last_sync_ms: number | null;
  error: string | null;
};

type Action = "save" | "import" | "login" | "logout" | "sync";
const clientIdSuffix = ".apps.googleusercontent.com";

export function GoogleDriveSettings() {
  const [status, setStatus] = useState<DriveStatus | null>(null);
  const [pending, setPending] = useState<Action | null>(null);
  const [error, setError] = useState("");
  const [invalidField, setInvalidField] = useState<"clientId" | "clientSecret" | null>(null);
  const [clientId, setClientId] = useState("");
  const [clientSecret, setClientSecret] = useState("");
  useEffect(() => {
    if (!desktop) return;
    let disposed = false;
    let changed = false;
    const subscription = listen<DriveStatus>("google-drive-status", ({ payload }) => {
      changed = true;
      if (!disposed) setStatus(payload);
    });
    void subscription
      .then(() => invoke<DriveStatus>("google_drive_status"))
      .then(value => { if (!disposed && !changed) setStatus(value); })
      .catch(() => { if (!disposed) setError("Google Drive 연결 상태를 불러오지 못했어요"); });
    return () => {
      disposed = true;
      void subscription.then(unlisten => unlisten()).catch(() => {});
    };
  }, []);

  const run = async (action: Action, args?: { clientId: string; clientSecret: string }) => {
    setPending(action);
    setError("");
    setInvalidField(null);
    try {
      const next = await invoke<DriveStatus>(`google_drive_${action}`, args);
      setStatus(next);
      if (action === "save" && !next.error) {
        setClientId("");
        setClientSecret("");
      }
    } catch (reason) {
      setError(typeof reason === "string" ? reason : "Google Drive 작업을 시작하지 못했어요. 잠시 후 다시 시도해 주세요");
    } finally {
      setPending(null);
    }
  };
  const busy = pending !== null || Boolean(status?.activity);
  const save = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (busy) return;
    const id = clientId.trim();
    const secret = clientSecret.trim();
    const byteLength = (value: string) => new TextEncoder().encode(value).length;
    if (!id.endsWith(clientIdSuffix) || id.length <= clientIdSuffix.length || /\s/u.test(id) || byteLength(id) > 256) {
      setInvalidField("clientId");
      setError("클라이언트 ID는 .apps.googleusercontent.com으로 끝나야 해요.");
      (event.currentTarget.elements.namedItem("clientId") as HTMLInputElement).focus();
      return;
    }
    if (!secret || byteLength(secret) > 256) {
      setInvalidField("clientSecret");
      setError("클라이언트 보안 비밀번호를 256바이트 이내로 입력해 주세요.");
      (event.currentTarget.elements.namedItem("clientSecret") as HTMLInputElement).focus();
      return;
    }
    void run("save", { clientId: id, clientSecret: secret });
  };

  const clearValidation = () => {
    if (invalidField) {
      setInvalidField(null);
      setError("");
    }
  };

  return <section className="space-y-3 px-5 py-5" aria-labelledby="google-drive-settings">
    <h2 id="google-drive-settings" className="text-sm font-medium">Google Drive 동기화</h2>
    {!desktop && <p className="text-xs leading-5 text-muted">Windows 앱에서 Google Drive를 연결할 수 있어요</p>}
    {desktop && <p role="status" aria-live="polite" className="text-xs leading-5 text-muted">
      {status?.activity === "connecting" || pending === "login" && !status?.connected
        ? "브라우저에서 Google 로그인 대기 중"
        : status?.activity === "syncing" || pending === "sync"
          ? "동기화 중"
          : status?.connected ? "Google 계정 연결됨"
            : status ? "미연결" : error ? "연결 상태 확인 실패" : "연결 상태 확인 중"}
      {status?.last_sync_ms != null && <> | 마지막 동기화 {new Date(status.last_sync_ms).toLocaleString("ko-KR")}</>}
    </p>}
    {(error || status?.error) && <p id="google-drive-error" role="alert" className="text-sm text-rose-200">{error || status?.error}</p>}
    {desktop && status && <>
      {status.configured && <p className="break-all text-xs leading-5 text-muted">
        OAuth 설정 저장됨{status.client_id_hint && <> | 클라이언트 ID {status.client_id_hint}</>}
      </p>}
      {status.connected
        ? <div className="flex flex-wrap gap-2">
          <button type="button" className="secondary-button" disabled={busy} onClick={() => void run("sync")}>지금 동기화</button>
          <button type="button" className="secondary-button" disabled={busy} onClick={() => void run("logout")}>Google 로그아웃</button>
        </div>
        : <>
          <p id="google-drive-oauth-help" className="text-xs leading-5 text-muted">
            Google Cloud Console에서 Drive API를 활성화하고 데스크톱 앱 유형으로 만든 OAuth 클라이언트 ID와 보안 비밀번호를 입력해 주세요.
          </p>
          <form noValidate autoComplete="off" className="space-y-3" onSubmit={save}>
            <label className="form-label">
              클라이언트 ID (client_id)
              <input className="field" name="clientId" spellCheck={false} autoCapitalize="none" required disabled={busy} value={clientId}
                aria-invalid={invalidField === "clientId"} aria-describedby={invalidField === "clientId" ? "google-drive-error" : "google-drive-oauth-help"}
                onChange={event => { setClientId(event.target.value); clearValidation(); }} />
            </label>
            <label className="form-label">
              클라이언트 보안 비밀번호 (client_secret)
              <input className="field" name="clientSecret" type="password" required disabled={busy} value={clientSecret}
                aria-invalid={invalidField === "clientSecret"} aria-describedby={invalidField === "clientSecret" ? "google-drive-error" : "google-drive-oauth-help"}
                onChange={event => { setClientSecret(event.target.value); clearValidation(); }} />
            </label>
            <div className="flex flex-wrap gap-2">
              <button type="submit" className="secondary-button" disabled={busy}>{pending === "save" ? "저장 중" : "OAuth 설정 저장"}</button>
              {status.configured && <button type="button" className="secondary-button" disabled={busy} onClick={() => void run("login")}>Google 로그인</button>}
              {status.activity === "connecting" && <button type="button" className="secondary-button" onClick={() => void invoke("google_drive_cancel_login").catch(() => setError("로그인을 취소하지 못했어요"))}>로그인 취소</button>}
            </div>
          </form>
          <details className="text-xs leading-5 text-muted">
            <summary className="w-fit cursor-pointer">고급 옵션</summary>
            <button type="button" className="secondary-button mt-2" disabled={busy} onClick={() => void run("import")}>OAuth 설정 가져오기</button>
          </details>
        </>}
    </>}
  </section>;
}
