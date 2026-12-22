// Startup readiness and interactive onboarding UI verification:
// node scripts/test_readiness_onboarding.mjs [local-vite-url]
// Starts and closes its own disposable Vite server when no URL is passed.
// Isolated mock IPC only. Verifies all status badges, consent denial/approval,
// next-button gating, failure/retry, skip optional, interrupt/resume, runtime loss banner,
// manual re-entry, and 1440/720/390/325 responsive layout without Korean word splits.
import { createServer } from "vite";
import { chromium } from "playwright";
import assert from "node:assert/strict";
import { mkdir, writeFile } from "node:fs/promises";

const directory = new URL("../docs/readiness-ui/", import.meta.url);
await mkdir(directory, { recursive: true });
const server = process.argv[2]
  ? null
  : await createServer({ server: { host: "127.0.0.1", port: 4189, strictPort: false, watch: null } });
let browser;
const errors = [];
const passed = [];
const measurements = [];

function installMockScript(initialConfig) {
  return `(() => {
    const config = ${JSON.stringify(initialConfig)};
    let nextId = 1;
    const callbacks = new Map();
    const listeners = new Map();

    const makeItems = () => config.items.map(item => ({
      ...item,
      skipped: !item.required && config.persistence.skipped_optional.includes(item.id),
    }));

    const buildReport = () => {
      const items = makeItems();
      const required_ready = items.filter(i => i.required).every(i => i.status === "ready");
      const overall_ready = items.every(i => i.status === "ready" || (!i.required && i.skipped));
      const needs_onboarding = !required_ready;
      const savedStillAffected = config.persistence.last_step_id &&
        items.find(i => i.id === config.persistence.last_step_id && i.status !== "ready")?.id;
      const resume_step_id = needs_onboarding
        ? (savedStillAffected || items.find(i => i.required && i.status !== "ready")?.id || null)
        : null;
      return {
        checked_at: 1700000000,
        required_ready,
        overall_ready,
        needs_onboarding,
        resume_step_id,
        launch_setup_requested: !!config.launch_setup_requested,
        persistence: structuredClone(config.persistence),
        items,
      };
    };

    let releaseReadiness = null;
    const readinessGate = config.holdReadinessCheck
      ? new Promise(resolve => { releaseReadiness = resolve; })
      : null;

    const f = window.readinessFixture = {
      config,
      calls: [],
      onboardingActive: false,
      quitCalled: false,
      downloadCalls: [],
      installCalls: [],
      delayMs: config.delayMs || 0,
      failRecoverOnce: !!config.failRecoverOnce,
      releaseReadinessCheck() {
        releaseReadiness?.();
      },
      emit(event, payload) {
        for (const { event: name, handler } of listeners.values()) {
          if (name === event) callbacks.get(handler)?.({ event, payload });
        }
      },
      setItem(id, patch) {
        const target = config.items.find(i => i.id === id);
        if (target) Object.assign(target, patch);
      },
    };

    window.isTauri = true;
    window.__TAURI_EVENT_PLUGIN_INTERNALS__ = {
      unregisterListener(_event, id) { listeners.delete(id); },
    };
    window.__TAURI_INTERNALS__ = {
      transformCallback(fn) { const id = nextId++; callbacks.set(id, fn); return id; },
      unregisterCallback(id) { callbacks.delete(id); },
      async invoke(command, args = {}) {
        f.calls.push({ command, args });
        switch (command) {
          case "plugin:event|listen": {
            const id = nextId++;
            listeners.set(id, args);
            return id;
          }
          case "plugin:event|unlisten":
            listeners.delete(args.eventId);
            return;
          case "list_snippets":
            return [
              { id: "welcome_1", name: "Challa 소개", keyword: ":challa", content: { PlainText: "소개 문구" }, trigger_mode: "Immediate", enabled: true },
            ];
          case "get_engine_status": {
            const hook = config.items.find(i => i.id === "keyboard_hook");
            return {
              active: !hook || hook.status === "ready",
              paused: false,
              vault: "Unauthenticated",
              error: hook && hook.status !== "ready" ? hook.reason : null,
            };
          }
          case "get_productivity_state": {
            const hk = config.items.find(i => i.id === "quick_hotkey");
            return {
              settings: { active_profile: "work", rules: [], key_input_apps: [], remote_input: false },
              effective_profile: "work",
              application: "",
              readiness: { welcome_1: "ready" },
              shortcut_error: hk && hk.status !== "ready" ? hk.reason : null,
            };
          }
          case "get_desktop_settings":
            return { start_with_windows: false, close_to_tray: true, startup_supported: false, tray_available: true, error: null };
          case "get_vault_status":
          case "inspect_vault":
            return { status: "Unauthenticated", cli_available: false, cached_fields: 0, missing_fields: 0 };
          case "show_main_window":
            return;
          case "set_onboarding_active":
            f.onboardingActive = !!args.active;
            return;
          case "quit_app":
            f.quitCalled = true;
            return;
          case "check_startup_readiness":
            if (readinessGate) await readinessGate;
            if (f.delayMs > 0) await new Promise(r => setTimeout(r, f.delayMs));
            return buildReport();
          case "save_onboarding_progress":
            config.persistence.last_step_id = args.lastStepId ?? null;
            if (args.completed !== null && args.completed !== undefined) {
              config.persistence.completed = !!args.completed;
            }
            return structuredClone(config.persistence);
          case "skip_optional_dependency": {
            const item = config.items.find(i => i.id === args.id);
            if (!item || item.required) throw new Error("필수 항목은 건너뛸 수 없어요");
            config.persistence.skipped_optional = config.persistence.skipped_optional.filter(id => id !== args.id);
            if (args.skipped) config.persistence.skipped_optional.push(args.id);
            return structuredClone(config.persistence);
          }
          case "recover_engine":
            if (f.failRecoverOnce) {
              f.failRecoverOnce = false;
              throw new Error("키보드 훅 복구 일시 실패");
            }
            f.setItem("keyboard_hook", { status: "ready", detected_version: "WH_KEYBOARD_LL", reason: null });
            return { active: true, paused: false, vault: "Unauthenticated", error: null };
          case "open_official_download":
            f.downloadCalls.push(args.url);
            return;
          case "install_bitwarden_cli":
            if (!args.consented) throw new Error("설치 전 사용자 동의가 필요해요");
            f.installCalls.push(args);
            f.setItem("bitwarden_cli", {
              status: "ready",
              detected_version: "2026.10.1",
              detected_path: "C:\\\\Users\\\\example\\\\AppData\\\\Local\\\\Microsoft\\\\WinGet\\\\Packages\\\\Bitwarden.CLI\\\\bw.exe",
              reason: null,
            });
            return {
              success: true,
              message: "Bitwarden CLI를 설치하고 확인했어요",
              log: "Found Bitwarden CLI [Bitwarden.CLI] Version 2026.10.1\\nSuccessfully installed",
              report: buildReport(),
            };
          case "open_config_folder":
            return;
          case "retry_quick_hotkey":
            f.setItem("quick_hotkey", { status: "ready", detected_version: "Ctrl+Alt+Space", reason: null });
            return true;
          default:
            throw new Error("Unexpected mock command: " + command);
        }
      },
    };
  })();`;
}

function baseItems() {
  return [
    {
      id: "storage_dpapi",
      name: "암호화 설정 저장소 (DPAPI)",
      purpose: "스니펫과 설정을 현재 Windows 계정으로 암호화해 ~/.config/challa에 저장해요",
      required: true,
      owner: "end_user",
      check_method: "설정 폴더 접근, Windows DPAPI 암복호화 및 저장 파일 무결성 읽기 전용 확인",
      min_version: null,
      prepare_method: "Windows 계정 세션과 ~/.config/challa 폴더 권한을 확인한 뒤 다시 점검하세요",
      disabled_feature: null,
      primary_action: "open_config_folder",
      primary_action_label: "설정 폴더 열기",
      download_url: null,
      copy_command: 'explorer "%USERPROFILE%\\.config\\challa"',
      supports_path_picker: false,
      install_consent: null,
      status: "ready",
      detected_version: "Windows DPAPI",
      detected_path: "C:\\Users\\example\\.config\\challa",
      reason: null,
      skipped: false,
      elapsed_ms: 2,
    },
    {
      id: "keyboard_hook",
      name: "전역 입력 엔진 (Windows 키보드 훅)",
      purpose: "다른 앱에서 입력한 단축어를 감지해 등록된 문구로 자동 치환해요",
      required: true,
      owner: "end_user",
      check_method: "Windows 저수준 키보드 훅(WH_KEYBOARD_LL) 활성 상태와 오류 여부 확인",
      min_version: null,
      prepare_method: "입력 엔진을 복구하거나 보안 프로그램의 키보드 훅 차단을 해제하세요",
      disabled_feature: null,
      primary_action: "recover_engine",
      primary_action_label: "엔진 복구",
      download_url: null,
      copy_command: null,
      supports_path_picker: false,
      install_consent: null,
      status: "ready",
      detected_version: "WH_KEYBOARD_LL",
      detected_path: null,
      reason: null,
      skipped: false,
      elapsed_ms: 1,
    },
    {
      id: "webview2",
      name: "Microsoft Edge WebView2 런타임",
      purpose: "Challa 관리 화면과 빠른 호출창을 표시하는 Windows 기본 런타임이에요",
      required: true,
      owner: "end_user",
      check_method: "Windows WebView2 런타임 설치 여부와 최소 버전(100.0.0.0) 확인",
      min_version: "100.0.0.0",
      prepare_method: "공식 Microsoft WebView2 런타임을 설치하세요",
      disabled_feature: null,
      primary_action: "open_download",
      primary_action_label: "다운로드 페이지 열기",
      download_url: "https://developer.microsoft.com/en-us/microsoft-edge/webview2/",
      copy_command: "winget install --id Microsoft.EdgeWebView2Runtime --exact",
      supports_path_picker: false,
      install_consent: null,
      status: "ready",
      detected_version: "131.0.2903.86",
      detected_path: null,
      reason: null,
      skipped: false,
      elapsed_ms: 3,
    },
    {
      id: "system_tray",
      name: "시스템 트레이 아이콘",
      purpose: "창을 닫아도 백그라운드에서 단축어를 유지하고 트레이 메뉴로 제어해요",
      required: false,
      owner: "end_user",
      check_method: "Windows 작업 표시줄 알림 영역 트레이 아이콘 등록 상태 확인",
      min_version: null,
      prepare_method: "Windows 작업 표시줄(Explorer) 상태를 확인하고 다시 점검하세요",
      disabled_feature: "트레이 백그라운드 실행과 닫기 시 숨기기",
      primary_action: "recheck",
      primary_action_label: "다시 확인",
      download_url: null,
      copy_command: null,
      supports_path_picker: false,
      install_consent: null,
      status: "ready",
      detected_version: null,
      detected_path: null,
      reason: null,
      skipped: false,
      elapsed_ms: 1,
    },
    {
      id: "quick_hotkey",
      name: "빠른 호출 단축키 (Ctrl+Alt+Space)",
      purpose: "어느 앱에서나 Ctrl+Alt+Space로 스니펫 검색과 빈칸 템플릿을 열어요",
      required: false,
      owner: "end_user",
      check_method: "전역 단축키 Ctrl+Alt+Space 등록 충돌 여부 확인",
      min_version: null,
      prepare_method: "Ctrl+Alt+Space를 사용 중인 다른 앱의 단축키를 변경한 뒤 다시 확인하세요",
      disabled_feature: "전역 빠른 호출 단축키 (Ctrl+Alt+Space)",
      primary_action: "recheck",
      primary_action_label: "다시 확인",
      download_url: null,
      copy_command: null,
      supports_path_picker: false,
      install_consent: null,
      status: "ready",
      detected_version: "Ctrl+Alt+Space",
      detected_path: null,
      reason: null,
      skipped: false,
      elapsed_ms: 1,
    },
    {
      id: "bitwarden_cli",
      name: "Bitwarden 공식 CLI (bw)",
      purpose: "Bitwarden 보관함의 비밀번호, 아이디와 TOTP를 단축어로 안전하게 연결해요",
      required: false,
      owner: "end_user",
      check_method: "신뢰된 경로의 공식 bw 실행 파일 검증(ACL)과 bw --version 확인(타임아웃 15초)",
      min_version: "2024.1.0",
      prepare_method: "공식 Bitwarden CLI를 설치하거나 신뢰된 경로를 지정하세요",
      disabled_feature: "Bitwarden 보관함 연동 및 비밀번호 자동 입력",
      primary_action: "auto_install",
      primary_action_label: "자동 설치",
      download_url: "https://bitwarden.com/help/cli/",
      copy_command: "npm install -g @bitwarden/cli",
      supports_path_picker: true,
      install_consent: {
        method: "winget",
        source: "Microsoft Winget 공식 저장소 (Bitwarden.CLI)",
        location: "%LOCALAPPDATA%\\Microsoft\\WinGet\\Packages (현재 사용자)",
        size_hint: "약 35 MB",
        elevation: "권한 상승 불필요 (현재 사용자 권한)",
        command: "winget install --id Bitwarden.CLI --exact --source winget",
      },
      status: "ready",
      detected_version: "2026.10.1",
      detected_path: "C:\\Users\\example\\bw.exe",
      reason: null,
      skipped: false,
      elapsed_ms: 12,
    },
  ];
}

async function checkKoreanWordSplits(page) {
  return page.evaluate(() => {
    const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
    let node;
    const splits = [];
    while ((node = walker.nextNode())) {
      if (!node.parentElement?.getClientRects().length || node.parentElement.closest("script, style, pre, code")) {
        continue;
      }
      for (const word of node.textContent.matchAll(/[가-힣]{2,}/gu)) {
        const range = document.createRange();
        range.setStart(node, word.index);
        range.setEnd(node, word.index + word[0].length);
        const tops = new Set([...range.getClientRects()].filter(r => r.width > 0).map(r => Math.round(r.top)));
        if (tops.size > 1) splits.push(word[0]);
      }
    }
    return splits;
  });
}

try {
  if (server) await server.listen();
  const url = process.argv[2] ?? `http://127.0.0.1:${server.httpServer.address().port}`;
  browser = await chromium.launch({ headless: true });

  // Scenario 1: Slow check (> 300ms) shows checking screen then automatically enters main screen when all ready
  {
    const page = await browser.newPage({ viewport: { width: 1280, height: 820 } });
    page.on("pageerror", e => errors.push(`s1: ${e.message}`));
    await page.addInitScript(installMockScript({
      holdReadinessCheck: true,
      items: baseItems(),
      persistence: { completed: true, last_step_id: null, skipped_optional: [], custom_bw_path: null, last_checked_at: null, last_results: [] },
    }));
    await page.goto(url);
    await page.getByLabel("시작 환경 점검 중", { exact: true }).waitFor();
    await page.screenshot({ path: new URL("checking-screen.png", directory).pathname.replace(/^\/(\w:)/, "$1") });
    await page.evaluate(() => window.readinessFixture.releaseReadinessCheck());
    await page.getByRole("gridcell").filter({ hasText: "Challa 소개" }).waitFor();
    assert.equal(await page.getByLabel("Challa 초기 환경 설정").count(), 0);
    passed.push("slow_check_shows_progress_then_auto_enters_main");
    await page.close();
  }

  // Scenario 2: Multi-step onboarding covering misconfigured, outdated, check_failed, missing,
  // failure & retry, consent denial & approval, next-button gating, skip optional, and summary -> main
  {
    const items = baseItems();
    items[1].status = "misconfigured";
    items[1].reason = "전역 키보드 훅이 보안 프로그램에 의해 차단됐어요";
    items[2].status = "outdated";
    items[2].detected_version = "98.0.1108.50";
    items[2].reason = "WebView2 런타임 100.0.0.0 이상이 필요해요";
    items[3].status = "check_failed";
    items[3].reason = "작업 표시줄 트레이 영역 응답이 지연됐어요";
    items[5].status = "missing";
    items[5].detected_version = null;
    items[5].detected_path = null;
    items[5].reason = "신뢰된 경로에서 공식 Bitwarden CLI(bw)를 찾지 못했어요";

    const page = await browser.newPage({ viewport: { width: 1280, height: 820 } });
    page.on("pageerror", e => errors.push(`s2: ${e.message}`));
    await page.addInitScript(installMockScript({
      failRecoverOnce: true,
      items,
      persistence: { completed: false, last_step_id: null, skipped_optional: [], custom_bw_path: null, last_checked_at: null, last_results: [] },
    }));
    await page.goto(url);

    await page.getByLabel("Challa 초기 환경 설정").waitFor();
    assert.equal(await page.evaluate(() => window.readinessFixture.onboardingActive), true);
    await page.getByRole("navigation", { name: "온보딩 단계" }).waitFor();
    await page.getByText("1 / 5단계", { exact: true }).waitFor();
    await page.getByText("설정 오류", { exact: true }).waitFor();

    // Next button must be disabled until required item becomes ready, with nearby explanation.
    const nextBtn = page.getByRole("button", { name: "다음", exact: true });
    assert.equal(await nextBtn.isDisabled(), true);
    await page.getByText("필수 항목이 준비됨 상태가 되면 다음 단계로 이동할 수 있어요", { exact: true }).waitFor();
    await page.screenshot({ path: new URL("onboarding-step1.png", directory).pathname.replace(/^\/(\w:)/, "$1") });

    // Failure & retry: first engine recovery fails, yet user can switch to step 2 while step 1 is failed.
    await page.getByRole("button", { name: "엔진 복구", exact: true }).click();
    await page.getByRole("alert").filter({ hasText: "키보드 훅 복구 일시 실패" }).waitFor();
    await page.getByRole("button", { name: "다시 시도", exact: true }).waitFor();
    assert.equal(await nextBtn.isDisabled(), true);
    passed.push("required_step_failure_keeps_next_disabled_and_offers_retry");

    // Jump to step 2 (webview2 outdated) while step 1 is still failed.
    await page.getByRole("navigation", { name: "온보딩 단계" }).getByRole("button", { name: /WebView2/ }).click();
    await page.getByText("2 / 5단계", { exact: true }).waitFor();
    await page.getByText("업데이트 필요", { exact: true }).waitFor();
    await page.getByText("98.0.1108.50", { exact: true }).waitFor();

    // Consent modal on download: cancel first (denied), then approve.
    await page.getByRole("button", { name: "다운로드 페이지 열기", exact: true }).click();
    const downloadDialog = page.getByRole("dialog", { name: "공식 다운로드 페이지 열기 확인" });
    await downloadDialog.waitFor();
    await downloadDialog.getByRole("button", { name: "취소", exact: true }).click();
    assert.equal(await page.evaluate(() => window.readinessFixture.downloadCalls.length), 0);
    await page.getByRole("button", { name: "다운로드 페이지 열기", exact: true }).click();
    await downloadDialog.waitFor();
    await downloadDialog.getByRole("button", { name: "동의하고 페이지 열기", exact: true }).click();
    assert.equal(await page.evaluate(() => window.readinessFixture.downloadCalls.length), 1);

    // Simulate user finishing WebView2 update and clicking recheck.
    await page.evaluate(() => {
      window.readinessFixture.setItem("webview2", { status: "ready", detected_version: "131.0.2903.86", reason: null });
    });
    await page.getByRole("button", { name: "다시 확인", exact: true }).click();
    await page.getByText("준비됨", { exact: true }).waitFor();
    assert.equal(await nextBtn.isEnabled(), true);
    passed.push("outdated_download_consent_denial_approval_and_recheck");

    // Return to step 1 and succeed recovery.
    await page.getByRole("navigation", { name: "온보딩 단계" }).getByRole("button", { name: /전역 입력 엔진/ }).click();
    await page.getByRole("button", { name: "엔진 복구", exact: true }).click();
    await page.getByText("준비됨", { exact: true }).waitFor();
    assert.equal(await nextBtn.isEnabled(), true);
    await nextBtn.click(); // -> webview2
    await nextBtn.click(); // -> system_tray (check_failed, optional)

    await page.getByText("확인 실패", { exact: true }).waitFor();
    // Skip optional system_tray -> advances to bitwarden_cli (missing)
    await page.getByRole("button", { name: "건너뛰기", exact: true }).first().click();
    await page.getByText("4 / 5단계", { exact: true }).waitFor();
    await page.getByText("필요", { exact: true }).waitFor();

    // Auto-install consent modal: test denial, viewport fit at 325x667, then consent & install with log viewer.
    await page.getByRole("button", { name: "자동 설치", exact: true }).click();
    const installDialog = page.getByRole("dialog", { name: "자동 설치 동의 확인" });
    await installDialog.waitFor();
    await page.screenshot({ path: new URL("consent-modal.png", directory).pathname.replace(/^\/(\w:)/, "$1") });
    await page.setViewportSize({ width: 325, height: 667 });
    const modalBox = await installDialog.boundingBox();
    assert.ok(modalBox && modalBox.x >= 0 && modalBox.x + modalBox.width <= 325 && modalBox.y + modalBox.height <= 667, JSON.stringify(modalBox));
    await page.setViewportSize({ width: 1280, height: 820 });
    await installDialog.getByRole("button", { name: "취소", exact: true }).click();
    assert.equal(await page.evaluate(() => window.readinessFixture.installCalls.length), 0);

    await page.getByRole("button", { name: "자동 설치", exact: true }).click();
    await installDialog.waitFor();
    await installDialog.getByRole("button", { name: "동의하고 설치", exact: true }).click();
    assert.equal(await page.evaluate(() => window.readinessFixture.installCalls.length), 1);
    await page.getByText("Bitwarden CLI를 설치하고 확인했어요", { exact: true }).waitFor();
    await page.getByRole("button", { name: "상세 로그 보기", exact: true }).click();
    await page.getByText(/Successfully installed/).waitFor();
    passed.push("consented_auto_install_with_expandable_log");

    // Advance to summary step -> verifies disabled feature listed and entering main screen.
    await nextBtn.click();
    await page.getByRole("region", { name: "준비 결과 요약" }).waitFor();
    await page.getByText("트레이 백그라운드 실행과 닫기 시 숨기기").waitFor();
    await page.screenshot({ path: new URL("onboarding-summary.png", directory).pathname.replace(/^\/(\w:)/, "$1") });
    await page.getByRole("button", { name: "시작하기", exact: true }).click();
    await page.getByRole("gridcell").filter({ hasText: "Challa 소개" }).waitFor();
    assert.equal(await page.evaluate(() => window.readinessFixture.onboardingActive), false);
    passed.push("summary_shows_disabled_features_and_enters_main");

    // Runtime loss banner -> click 해결하기 -> opens onboarding on affected item
    await page.evaluate(() => {
      window.readinessFixture.setItem("keyboard_hook", { status: "misconfigured", reason: "전역 키보드 훅이 중지됐어요" });
      window.readinessFixture.emit("engine-state", { active: false, paused: false, vault: "Unauthenticated", error: "전역 키보드 훅이 중지됐어요" });
    });
    const banner = page.locator("[data-readiness-banner]");
    await banner.waitFor();
    await banner.getByRole("button", { name: "해결하기", exact: true }).click();
    await page.getByLabel("Challa 초기 환경 설정").waitFor();
    await page.getByRole("button", { name: "엔진 복구", exact: true }).click();
    await page.getByRole("button", { name: "시작하기", exact: true }).click();
    await page.getByRole("gridcell").filter({ hasText: "Challa 소개" }).waitFor();
    passed.push("runtime_loss_banner_and_recovery_reentry");

    // Settings -> 환경 점검 manual re-entry & Tray open-environment-check event
    await page.getByRole("button", { name: "앱 설정", exact: true }).click();
    await page.getByRole("button", { name: "환경 점검", exact: true }).click();
    await page.getByRole("heading", { name: "환경 점검", exact: true }).waitFor();
    for (const width of [1440, 720, 390, 325]) {
      await page.setViewportSize({ width, height: 844 });
      const bounds = await page.evaluate(() => ({
        width: innerWidth,
        overflowX: document.documentElement.scrollWidth > innerWidth,
        overflowY: document.documentElement.scrollHeight > innerHeight,
      }));
      assert.equal(bounds.overflowX, false, JSON.stringify(bounds));
      assert.equal(bounds.overflowY, false, JSON.stringify(bounds));
      if (width === 325) {
        const splits = await checkKoreanWordSplits(page);
        assert.deepEqual(splits, [], `Korean splits on check view 325px: ${splits.join(", ")}`);
      }
      measurements.push({ view: "environment_check", ...bounds });
      await page.screenshot({ path: new URL(`check-${width}.png`, directory).pathname.replace(/^\/(\w:)/, "$1") });
    }
    passed.push("manual_reentry_and_responsive_1440_720_390_325");
    await page.close();
  }

  // Scenario 3: Single-item onboarding omits step indicator, confirms close instead of tray hide,
  // and resumes from saved affected step on restart.
  {
    const items = baseItems();
    items[1].status = "misconfigured";
    items[1].reason = "단일 항목 테스트 오류";

    const page = await browser.newPage({ viewport: { width: 1280, height: 820 } });
    page.on("pageerror", e => errors.push(`s3: ${e.message}`));
    await page.addInitScript(installMockScript({
      items,
      persistence: { completed: false, last_step_id: null, skipped_optional: [], custom_bw_path: null, last_checked_at: null, last_results: [] },
    }));
    await page.goto(url);
    await page.getByLabel("Challa 초기 환경 설정").waitFor();
    assert.equal(await page.getByRole("navigation", { name: "온보딩 단계" }).count(), 0);

    // Responsive check on onboarding view at 325px
    await page.setViewportSize({ width: 325, height: 844 });
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
    const splits = await checkKoreanWordSplits(page);
    assert.deepEqual(splits, [], `Korean splits on onboarding 325px: ${splits.join(", ")}`);
    await page.setViewportSize({ width: 1280, height: 820 });

    // Trigger onboarding close confirmation event (desktop close during onboarding)
    await page.evaluate(() => window.readinessFixture.emit("confirm-onboarding-close", null));
    const closeModal = page.getByRole("dialog", { name: "환경 설정 종료 확인" });
    await closeModal.waitFor();
    await closeModal.getByRole("button", { name: "계속 설정하기", exact: true }).click();
    assert.equal(await page.evaluate(() => window.readinessFixture.quitCalled), false);
    await page.evaluate(() => window.readinessFixture.emit("confirm-onboarding-close", null));
    await closeModal.waitFor();
    await closeModal.getByRole("button", { name: "앱 종료", exact: true }).click();
    assert.equal(await page.evaluate(() => window.readinessFixture.quitCalled), true);
    passed.push("single_item_no_stepper_and_onboarding_close_confirmation");
    await page.close();
  }

  // Scenario 4: Interrupt & resume from saved affected step
  {
    const items = baseItems();
    items[1].status = "misconfigured";
    items[1].reason = "키보드 훅 오류";
    items[2].status = "outdated";
    items[2].detected_version = "99.0.0.0";
    items[2].reason = "구버전 WebView2";

    const page = await browser.newPage({ viewport: { width: 1280, height: 820 } });
    page.on("pageerror", e => errors.push(`s4: ${e.message}`));
    await page.addInitScript(installMockScript({
      items,
      persistence: { completed: false, last_step_id: "webview2", skipped_optional: [], custom_bw_path: null, last_checked_at: null, last_results: [] },
    }));
    await page.goto(url);
    await page.getByLabel("Challa 초기 환경 설정").waitFor();
    await page.getByText("2 / 3단계", { exact: true }).waitFor();
    await page.getByRole("heading", { name: "Microsoft Edge WebView2 런타임", exact: true }).waitFor();
    passed.push("resumes_from_saved_affected_step");
    await page.close();
  }

  assert.deepEqual(errors, []);
  const result = { passed: true, scenarios: passed, measurements, errors };
  await writeFile(new URL("results.json", directory), JSON.stringify(result, null, 2));
  console.log(JSON.stringify(result, null, 2));
} finally {
  await browser?.close();
  server?.httpServer?.closeAllConnections?.();
  await server?.close();
}
