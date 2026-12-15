import { useState } from "react";
import { Plus, Trash2 } from "lucide-react";
import { Modal } from "./modal/Modal.jsx";
import { SelectControl } from "./SelectControl";
import { profileLabels, saveProfiles, type ProfileSettings as Settings } from "../productivity";

export function ProfileSettings({ settings, recentApplication, onClose, onSaved }: { settings: Settings; recentApplication?: string; onClose: () => void; onSaved: () => void }) {
  const [draft, setDraft] = useState<Settings>({ ...structuredClone(settings), key_input_apps: [...(settings.key_input_apps ?? [])], remote_input: settings.remote_input ?? false });
  const keyApps = draft.key_input_apps;
  const setKeyApps = (key_input_apps: string[]) => setDraft({ ...draft, key_input_apps });
  const recent = recentApplication?.toLowerCase().endsWith(".exe") && !keyApps.some(app => app.toLowerCase() === recentApplication.toLowerCase()) ? recentApplication : "";
  const [error, setError] = useState(""); const [saving, setSaving] = useState(false);
  const save = async () => {
    setSaving(true); setError("");
    try { await saveProfiles(draft); onSaved(); onClose(); }
    catch (error) { setError(String(error)); }
    finally { setSaving(false); }
  };
  return <Modal isOpen onClose={() => { if (!saving) onClose(); }} title="작업 프로필" storageKey="profiles" footer={<button className="primary-button" disabled={saving} onClick={() => void save()}>{saving ? "저장 중" : "프로필 저장"}</button>}>
    <div className="flex flex-col gap-5 text-xs">
      <label className="form-label">기본 프로필<SelectControl aria-label="기본 프로필" value={draft.active_profile} disabled={saving} onChange={e => setDraft({ ...draft, active_profile: e.target.value })}><option value="work">업무</option><option value="personal">개인</option></SelectControl></label>
      <p className="leading-6 text-muted">공통 스니펫은 모든 프로필에서 사용해요<br />등록한 앱에서는 앱 규칙이 기본 프로필보다 먼저 적용됩니다</p>
      <div className="flex items-center justify-between"><h3>앱별 자동 선택</h3><button className="secondary-button" disabled={saving || draft.rules.length >= 100} onClick={() => setDraft({ ...draft, rules: [...draft.rules, { application: "", profile: draft.active_profile }] })}><Plus size={13} />앱 추가</button></div>
      {draft.rules.length === 0 && <p className="py-5 text-center text-muted">앱 규칙을 추가하면 프로필을 자동으로 선택해요</p>}
      {draft.rules.map((rule, i) => <div key={i} className="flex flex-wrap items-center gap-2" data-ui-audit-row>
        <input className="field min-w-0 flex-1" aria-label={`앱 실행 파일 ${i + 1}`} placeholder="예: outlook.exe" value={rule.application} disabled={saving} onChange={e => setDraft({ ...draft, rules: draft.rules.map((r, n) => n === i ? { ...r, application: e.target.value.trim() } : r) })} />
        <SelectControl aria-label={`앱 프로필 ${i + 1}`} value={rule.profile} disabled={saving} onChange={e => setDraft({ ...draft, rules: draft.rules.map((r, n) => n === i ? { ...r, profile: e.target.value } : r) })}>{["work", "personal"].map(p => <option key={p} value={p}>{profileLabels[p]}</option>)}</SelectControl>
        <button className="icon-button h-10 w-10 text-rose-300" disabled={saving} aria-label={`앱 규칙 삭제 ${i + 1}`} onClick={() => setDraft({ ...draft, rules: draft.rules.filter((_, n) => n !== i) })}><Trash2 size={14} /></button>
      </div>)}
      <p className="leading-6 text-muted">앱 규칙은 실행 파일 이름을 기준으로 적용해요<br />브라우저의 웹사이트별 권한과는 별도로 사용합니다</p>
      <div className="flex flex-wrap items-center justify-between gap-2"><h3>키 입력으로 치환할 앱</h3><div className="flex flex-wrap gap-2">
        {recent && <button className="secondary-button" disabled={saving || keyApps.length >= 100} onClick={() => setKeyApps([...keyApps, recent])}><Plus size={13} />{recent}</button>}
        <button className="secondary-button" disabled={saving || keyApps.length >= 100} onClick={() => setKeyApps([...keyApps, ""])}><Plus size={13} />앱 추가</button>
      </div></div>
      <p className="leading-6 text-muted">스니펫은 기본적으로 클립보드에 잠시 넣어 한 번에 붙여넣고, 원래 클립보드는 1초 뒤 되돌려요<br />붙여넣기가 맞지 않는 앱은 여기에 추가하면 한 글자씩 입력하고 줄 바꿈은 Shift+Enter로 보내요</p>
      {keyApps.length === 0 && <p className="py-3 text-center text-muted">모든 앱에서 붙여넣기로 치환해요</p>}
      {keyApps.map((app, i) => <div key={i} className="flex items-center gap-2" data-ui-audit-row>
        <input className="field min-w-0 flex-1" aria-label={`키 입력 앱 실행 파일 ${i + 1}`} placeholder="예: windowsterminal.exe" value={app} disabled={saving} onChange={e => setKeyApps(keyApps.map((a, n) => n === i ? e.target.value.trim() : a))} />
        <button className="icon-button h-10 w-10 text-rose-300" disabled={saving} aria-label={`키 입력 앱 삭제 ${i + 1}`} onClick={() => setKeyApps(keyApps.filter((_, n) => n !== i))}><Trash2 size={14} /></button>
      </div>)}
      <p className="leading-6 text-muted">비밀번호 입력창과 보관함 값은 앱과 관계없이 클립보드를 쓰지 않아요</p>
      <h3>원격 입력</h3>
      <label className="flex cursor-pointer items-start gap-3"><input type="checkbox" className="mt-0.5 size-4 shrink-0 accent-[#abeacd]" checked={draft.remote_input} disabled={saving} onChange={e => setDraft({ ...draft, remote_input: e.target.checked })} /><span className="leading-6">Parsec, Chrome 원격 데스크톱처럼 원격 앱이 보낸 키 입력도 단축어로 인식<br /><span className="text-muted">다른 앱이 합성한 키 입력에 단축어가 들어 있으면 함께 치환돼요. 보관함 단축어는 이 PC의 키보드로만 실행해요</span></span></label>
      {error &&<p role="alert" className="text-rose-300">{error}</p>}
    </div>
  </Modal>;
}
