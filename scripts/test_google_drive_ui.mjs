import assert from "node:assert/strict";
import { chromium } from "playwright";
import { createServer } from "vite";

const server = await createServer({ server: { host: "127.0.0.1", port: 4193, strictPort: true, watch: null } });
let browser;
try {
  await server.listen();
  browser = await chromium.launch({ headless: true });
  const page = await browser.newPage({ viewport: { width: 390, height: 844 } });
  const errors = [];
  page.on("pageerror", error => errors.push(error.message));
  await page.addInitScript(() => {
    let id = 0;
    const callbacks = new Map();
    const listeners = new Map();
    let status = { configured: false, client_id_hint: null, connected: false, activity: null, last_sync_ms: null, error: null };
    let fail = true;
    const publish = patch => {
      status = { ...status, ...patch };
      for (const { event, handler } of listeners.values()) {
        if (event === "google-drive-status") callbacks.get(handler)?.({ event, payload: status });
      }
    };
    window.isTauri = true;
    window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener: (_, key) => listeners.delete(key) };
    window.__TAURI_INTERNALS__ = {
      transformCallback(fn) { callbacks.set(++id, fn); return id; },
      async invoke(command, args) {
        switch (command) {
          case "plugin:event|listen": listeners.set(++id, args); return id;
          case "plugin:event|unlisten": listeners.delete(args.eventId); break;
          case "list_snippets": return [{ id: "local", name: "로컬 스니펫", keyword: ":local", content: { PlainText: "로컬" }, enabled: true, trigger_mode: "Immediate" }];
          case "get_engine_status": return { active: true, paused: false, vault: "Unauthenticated", error: null };
          case "get_productivity_state":
            return { settings: { active_profile: "work", rules: [], key_input_apps: [] }, effective_profile: "work", application: "", readiness: {} };
          case "get_desktop_settings": return { close_to_tray: true, tray_available: true };
          case "get_vault_status": return { status: "Unauthenticated", cli_available: false, cached_fields: 0, missing_fields: 0 };
          case "check_startup_readiness":
            return { items: [], required_ready: true, overall_ready: true, needs_onboarding: false, persistence: { completed: true, skipped_optional: [] } };
          case "google_drive_status": break;
          case "google_drive_save":
            if (!["desktop-example-direct.apps.googleusercontent.com", "desktop-example-update.apps.googleusercontent.com"].includes(args.clientId)
              || args.clientSecret !== "fixture-value") throw new Error("Expected trimmed OAuth inputs");
            publish({ configured: true, client_id_hint: `••••${args.clientId.split(".")[0].slice(-6)}`, error: null });
            break;
          case "google_drive_import": publish({ configured: true, client_id_hint: "••••import" }); break;
          case "google_drive_login":
            publish({ activity: "connecting" });
            await new Promise(resolve => { window.finishLogin = resolve; });
            if (window.loginCancelled) publish({ activity: null });
            else publish({ activity: null, connected: true, last_sync_ms: 1700000000000 });
            break;
          case "google_drive_cancel_login": window.loginCancelled = true; window.finishLogin(); return;
          case "google_drive_sync":
            publish({ activity: "syncing", error: null });
            await new Promise(resolve => setTimeout(resolve, 250));
            if (fail) {
              fail = false;
              publish({ activity: null, error: "Drive에서 동기화 파일 목록을 불러오지 못했어요" });
            } else {
              publish({ activity: null, last_sync_ms: 1700000100000 });
            }
            break;
          case "google_drive_logout": publish({ connected: false, last_sync_ms: null }); break;
        }
        return status;
      },
    };
  });
  await page.goto(`http://127.0.0.1:${server.httpServer.address().port}`, { waitUntil: "domcontentloaded" });
  await page.getByRole("gridcell", { name: "로컬 스니펫 로컬", exact: true }).waitFor();
  await page.getByRole("button", { name: "앱 설정", exact: true }).click();
  const drive = page.getByRole("region", { name: "Google Drive 동기화" });
  await drive.getByText("미연결", { exact: true }).waitFor();
  assert.equal(await drive.getByRole("button", { name: "Google 로그인" }).count(), 0);
  const importButton = drive.getByRole("button", { name: "OAuth 설정 가져오기" });
  assert.equal(await importButton.isVisible(), false);
  const id = drive.getByLabel("클라이언트 ID (client_id)", { exact: true });
  const secret = drive.getByLabel("클라이언트 보안 비밀번호 (client_secret)", { exact: true });
  const save = drive.getByRole("button", { name: "OAuth 설정 저장" });
  assert.equal(await secret.getAttribute("type"), "password");
  await id.fill("invalid.example.com");
  await save.click();
  await drive.getByRole("alert").filter({ hasText: ".apps.googleusercontent.com" }).waitFor();
  assert.equal(await id.getAttribute("aria-invalid"), "true");
  await id.fill("  desktop-example-direct.apps.googleusercontent.com  ");
  await secret.fill("   ");
  await save.click();
  await drive.getByRole("alert").filter({ hasText: "보안 비밀번호" }).waitFor();
  assert.equal(await secret.getAttribute("aria-invalid"), "true");
  assert.equal(await drive.getByRole("button", { name: "Google 로그인" }).count(), 0);
  await secret.fill("  fixture-value  ");
  await save.click();
  await drive.getByText("OAuth 설정 저장됨 | 클라이언트 ID ••••direct", { exact: true }).waitFor();
  assert.equal(await id.inputValue(), "");
  assert.equal(await secret.inputValue(), "");
  assert.equal(await drive.getByText("fixture-value", { exact: false }).count(), 0);
  await drive.getByText("고급 옵션", { exact: true }).click();
  assert.equal(await importButton.isVisible(), true);
  for (const width of [325, 390, 720, 1440]) {
    await page.setViewportSize({ width, height: 844 });
    assert.equal(await drive.evaluate(region => region.scrollWidth <= region.clientWidth), true);
  }
  await drive.getByRole("button", { name: "Google 로그인" }).click();
  await drive.getByRole("status").filter({ hasText: "Google 로그인 대기 중" }).waitFor();
  assert.equal(await importButton.isDisabled(), true);
  assert.equal(await secret.isDisabled(), true);
  await drive.getByRole("button", { name: "로그인 취소" }).click();
  await drive.getByText("미연결", { exact: true }).waitFor();
  assert.equal(await drive.getByRole("alert").count(), 0);
  assert.equal(await drive.getByRole("button", { name: "로그인 취소" }).count(), 0);
  await page.evaluate(() => { window.loginCancelled = false; });
  await drive.getByRole("button", { name: "Google 로그인" }).click();
  await drive.getByRole("button", { name: "로그인 취소" }).waitFor();
  await page.evaluate(() => window.finishLogin());
  await drive.getByRole("status").filter({ hasText: "마지막 동기화" }).waitFor();
  await drive.getByRole("button", { name: "지금 동기화" }).click();
  await drive.getByRole("status").filter({ hasText: "동기화 중" }).waitFor();
  assert.equal(await drive.getByRole("button", { name: "Google 로그아웃" }).isDisabled(), true);
  await drive.getByRole("alert").filter({ hasText: "동기화 파일 목록" }).waitFor();
  const previous = await drive.getByRole("status").textContent();
  await drive.getByRole("button", { name: "지금 동기화" }).click();
  await page.waitForFunction(prior => {
    const text = document.querySelector('[aria-labelledby="google-drive-settings"] [role="status"]')?.textContent;
    return text?.includes("마지막 동기화") && text !== prior;
  }, previous);
  assert.equal(await drive.getByRole("alert").count(), 0);
  for (const width of [325, 390, 720, 1440]) {
    await page.setViewportSize({ width, height: 844 });
    assert.equal(await drive.evaluate(region => region.scrollWidth <= region.clientWidth), true);
  }
  await drive.getByRole("button", { name: "Google 로그아웃" }).click();
  await drive.getByText("미연결", { exact: true }).waitFor();
  await id.fill("desktop-example-update.apps.googleusercontent.com");
  await secret.fill("fixture-value");
  await save.click();
  await drive.getByText("OAuth 설정 저장됨 | 클라이언트 ID ••••update", { exact: true }).waitFor();
  if (!await importButton.isVisible()) await drive.getByText("고급 옵션", { exact: true }).click();
  await importButton.click();
  await drive.getByText("OAuth 설정 저장됨 | 클라이언트 ID ••••import", { exact: true }).waitFor();
  await page.getByRole("button", { name: "모든 스니펫", exact: true }).click();
  await page.getByRole("gridcell", { name: "로컬 스니펫 로컬", exact: true }).waitFor();
  await page.getByRole("button", { name: "앱 설정", exact: true }).click();
  await drive.getByText("OAuth 설정 저장됨 | 클라이언트 ID ••••import", { exact: true }).waitFor();
  assert.equal(await id.inputValue(), "");
  assert.equal(await secret.inputValue(), "");
  assert.deepEqual(errors, []);
  console.log("Google Drive UI: direct input validation, trimmed save, masked status, update, import, login, sync recovery, logout, local access, responsive widths passed");
} finally {
  await browser?.close();
  await server.close();
}
