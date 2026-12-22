//! Ordered Win32 input packets and direct text replacement.
use anyhow::{bail, Result};

#[derive(Debug, Default, Clone)]
pub struct TextInjector;
impl TextInjector {
    pub fn new() -> Self {
        Self
    }
    pub fn perform_substitution(&self, text: &str, backspace_count: usize) -> Result<()> {
        #[cfg(target_os = "windows")]
        {
            windows_impl::substitute(
                text,
                backspace_count,
                "",
                &[],
                crate::privacy_guard::input_target(),
                &std::sync::atomic::AtomicBool::new(false),
                false,
                None,
                None,
            )?;
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = (text, backspace_count);
            bail!("Windows input is required");
        }
        Ok(())
    }
}

#[cfg(target_os = "windows")]
pub(crate) use windows_impl::*;

#[cfg(target_os = "windows")]
mod windows_impl {
    use super::*;
    use std::mem::size_of;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};
    use windows::core::w;
    use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM, WPARAM};
    use windows::Win32::System::DataExchange::*;
    use windows::Win32::System::Memory::*;
    use windows::Win32::UI::Input::Ime::*;
    use windows::Win32::UI::Input::KeyboardAndMouse::*;
    use windows::Win32::UI::WindowsAndMessaging::*;
    use zeroize::Zeroizing;

    pub(crate) fn pump_clipboard_messages() {
        // Clipboard ownership sends synchronous WM_DESTROYCLIPBOARD/WM_RENDER*
        // messages. An owner thread must pump even while waiting for more work.
        unsafe {
            let mut message = MSG::default();
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }

    pub(crate) const INPUT_TAG: usize = 0x43484C41;
    pub(crate) const REPLAY_TAG: usize = 0x43484C43;
    pub(crate) const MODIFIERS: [VIRTUAL_KEY; 8] = [
        VK_LCONTROL,
        VK_RCONTROL,
        VK_LMENU,
        VK_RMENU,
        VK_LSHIFT,
        VK_RSHIFT,
        VK_LWIN,
        VK_RWIN,
    ];

    pub(crate) fn key_input(
        vk: VIRTUAL_KEY,
        scan: u16,
        mut flags: KEYBD_EVENT_FLAGS,
        tag: usize,
    ) -> INPUT {
        // A hook sees injected Unicode as VK_PACKET with the UTF-16 unit as its scan code.
        let vk = if vk == VK_PACKET {
            flags |= KEYEVENTF_UNICODE;
            VIRTUAL_KEY(0)
        } else {
            vk
        };
        // Match Beeftext/XMiLib: IME key processing also needs real scan codes.
        // A zero scan code can collapse repeated Backspace/letter events in TSF.
        let scan = if scan == 0 && vk.0 != 0 {
            let mapped = unsafe { MapVirtualKeyW(vk.0 as u32, MAPVK_VK_TO_VSC_EX) };
            if mapped & 0xff00 != 0 {
                flags |= KEYEVENTF_EXTENDEDKEY;
            }
            (mapped & 0xff) as u16
        } else {
            scan
        };
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: scan,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: tag,
                },
            },
        }
    }
    fn key_pair(packet: &mut Vec<INPUT>, vk: VIRTUAL_KEY) {
        packet.push(key_input(vk, 0, KEYBD_EVENT_FLAGS(0), INPUT_TAG));
        packet.push(key_input(vk, 0, KEYEVENTF_KEYUP, INPUT_TAG));
    }
    pub(crate) fn send_packet(packet: &[INPUT]) -> Result<()> {
        if packet.is_empty() {
            return Ok(());
        }
        let sent = unsafe { SendInput(packet, size_of::<INPUT>() as i32) } as usize;
        if sent != packet.len() {
            bail!(
                "SendInput accepted {sent}/{} events. Check target integrity level.",
                packet.len()
            );
        }
        Ok(())
    }
    /// Typed secrets must not stay in freed memory. A plain fill may be optimized away.
    fn wipe(packet: &mut [INPUT]) {
        for input in packet {
            // SAFETY: input is a valid, exclusive reference to an INPUT, which has no destructor.
            unsafe { std::ptr::write_volatile(input, INPUT::default()) };
        }
        std::sync::atomic::compiler_fence(Ordering::SeqCst);
    }
    fn unicode_packet(packet: &mut Vec<INPUT>, text: &str, line_break_keys: bool) {
        let normalized = Zeroizing::new(text.replace("\r\n", "\r").replace('\n', "\r"));
        for unit in normalized.encode_utf16() {
            // Browsers, Electron and WinUI ignore a Unicode CR packet. Shift+Enter
            // inserts a line break there without submitting chat or prompt input.
            if line_break_keys && unit == 13 {
                packet.push(key_input(VK_LSHIFT, 0, KEYBD_EVENT_FLAGS(0), INPUT_TAG));
                key_pair(packet, VK_RETURN);
                packet.push(key_input(VK_LSHIFT, 0, KEYEVENTF_KEYUP, INPUT_TAG));
                continue;
            }
            // Vault values keep line breaks and tabs as text, without navigation or submit keys.
            packet.push(key_input(
                VIRTUAL_KEY(0),
                unit,
                KEYEVENTF_UNICODE,
                INPUT_TAG,
            ));
            packet.push(key_input(
                VIRTUAL_KEY(0),
                unit,
                KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                INPUT_TAG,
            ));
        }
    }
    /// How replacement text reaches a control without the native edit contract.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(crate) enum Delivery {
        /// The text is already on the clipboard; one Ctrl+V inserts it.
        Paste,
        /// Unicode key input with Shift+Enter line breaks.
        Keys,
        /// Unicode key input that never sends Enter. Passwords and vault values.
        SecretKeys,
    }

    pub(crate) fn replacement_packet(
        text: &str,
        erase: usize,
        modifiers: &[VIRTUAL_KEY],
        delivery: Delivery,
    ) -> Vec<INPUT> {
        let mut packet = Vec::with_capacity(erase * 2 + text.len() * 2 + 24);
        // Side-specific modifiers only. Generic VK_SHIFT/VK_CONTROL aliases duplicate state.
        for &vk in modifiers {
            packet.push(key_input(vk, 0, KEYEVENTF_KEYUP, INPUT_TAG));
        }
        for _ in 0..erase {
            key_pair(&mut packet, VK_BACK);
        }
        match delivery {
            Delivery::Paste => {
                packet.push(key_input(VK_LCONTROL, 0, KEYBD_EVENT_FLAGS(0), INPUT_TAG));
                key_pair(&mut packet, VIRTUAL_KEY(0x56));
                packet.push(key_input(VK_LCONTROL, 0, KEYEVENTF_KEYUP, INPUT_TAG));
            }
            Delivery::Keys => unicode_packet(&mut packet, text, true),
            Delivery::SecretKeys => unicode_packet(&mut packet, text, false),
        }
        for &vk in modifiers {
            packet.push(key_input(vk, 0, KEYBD_EVENT_FLAGS(0), INPUT_TAG));
        }
        packet
    }

    const CF_UNICODETEXT: u32 = 13;
    struct ClipboardOpen;
    impl ClipboardOpen {
        fn open(owner: HWND) -> Result<Self> {
            let deadline = Instant::now() + Duration::from_millis(60);
            loop {
                pump_clipboard_messages();
                if unsafe { OpenClipboard(Some(owner)) }.is_ok() {
                    return Ok(Self);
                }
                if Instant::now() >= deadline {
                    bail!("Clipboard is busy");
                }
                std::thread::sleep(Duration::from_millis(3));
            }
        }
    }
    impl Drop for ClipboardOpen {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseClipboard();
            }
        }
    }

    // Only independently copyable global-memory formats are admitted. If a bitmap,
    // metafile or owner-drawn format cannot be preserved, the clipboard is left
    // untouched and the substitution falls back to key input.
    unsafe fn snapshot() -> Result<Vec<(u32, Zeroizing<Vec<u8>>)>> {
        // Reject by name first. Reading data can make the owner render a large image
        // that would be thrown away once a later format turns out to be unsupported.
        let mut available = Vec::new();
        let mut format = EnumClipboardFormats(0);
        while format != 0 {
            if [2, 3, 9, 14, 0x80, 0x81, 0x82, 0x83].contains(&format) {
                bail!("Non-memory clipboard format");
            }
            if available.len() >= 128 {
                bail!("Clipboard snapshot exceeds safe bounds");
            }
            available.push(format);
            format = EnumClipboardFormats(format);
        }
        let mut formats = Vec::with_capacity(available.len());
        let mut total = 0;
        for format in available {
            let handle = GetClipboardData(format)?;
            let size = GlobalSize(HGLOBAL(handle.0));
            total += size;
            if size == 0 || total > 16 * 1024 * 1024 {
                bail!("Clipboard snapshot exceeds safe bounds");
            }
            let ptr = GlobalLock(HGLOBAL(handle.0));
            if ptr.is_null() {
                bail!("Clipboard data cannot be locked");
            }
            let bytes = Zeroizing::new(std::slice::from_raw_parts(ptr as *const u8, size).to_vec());
            let _ = GlobalUnlock(HGLOBAL(handle.0));
            formats.push((format, bytes));
        }
        Ok(formats)
    }
    unsafe fn put(format: u32, bytes: &[u8]) -> Result<()> {
        let memory = GlobalAlloc(GMEM_MOVEABLE, bytes.len())?;
        let ptr = GlobalLock(memory);
        if ptr.is_null() {
            let _ = GlobalFree(Some(memory));
            bail!("Clipboard allocation cannot be locked");
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr as *mut u8, bytes.len());
        let _ = GlobalUnlock(memory);
        if let Err(error) = SetClipboardData(format, Some(HANDLE(memory.0))) {
            let _ = GlobalFree(Some(memory));
            return Err(error.into());
        }
        Ok(())
    }

    /// Window of the session that still owes the user their original clipboard. The hook worker and
    /// quick insertion use separate sessions; the second one must not back up the first one's snippet.
    static RESTORE_OWNER: AtomicUsize = AtomicUsize::new(0);

    pub(crate) fn clipboard_restore_pending() -> bool {
        RESTORE_OWNER.load(Ordering::Acquire) != 0
    }

    struct ClipboardBackup {
        formats: Vec<(u32, Zeroizing<Vec<u8>>)>,
        sequence: u32,
        deadline: Instant,
        text: Zeroizing<Vec<u16>>,
    }

    /// Clipboard owner for paste delivery. The owning thread must keep pumping
    /// messages (`pump_clipboard_messages`) and call `restore` once `wait` is zero.
    pub(crate) struct ClipboardSession {
        pub(crate) owner: HWND,
        backup: Option<ClipboardBackup>,
    }
    impl ClipboardSession {
        /// The target reads the clipboard asynchronously after Ctrl+V.
        const RESTORE_DELAY: Duration = Duration::from_secs(1);

        pub(crate) fn new() -> Result<Self> {
            let owner = unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("STATIC"),
                    w!("Challa clipboard"),
                    WINDOW_STYLE(0),
                    0,
                    0,
                    0,
                    0,
                    Some(HWND_MESSAGE),
                    None,
                    None,
                    None,
                )?
            };
            Ok(Self {
                owner,
                backup: None,
            })
        }
        /// Time left before the original clipboard should be restored.
        pub(crate) fn wait(&self) -> Option<Duration> {
            self.backup
                .as_ref()
                .map(|b| b.deadline.saturating_duration_since(Instant::now()))
        }
        fn prepare(&mut self, text: &str) -> Result<()> {
            self.restore();
            // If restoration is temporarily blocked, keep the existing backup and use key input.
            if self.backup.is_some() {
                bail!("Prior clipboard restoration pending");
            }
            let open = ClipboardOpen::open(self.owner)?;
            // Checked while the clipboard is open, so two sessions cannot both pass.
            if RESTORE_OWNER.load(Ordering::Acquire) != 0 {
                bail!("Another clipboard restoration is pending");
            }
            unsafe {
                let formats = snapshot()?;
                EmptyClipboard()?;
                let wide: Zeroizing<Vec<u16>> =
                    Zeroizing::new(crlf(text).encode_utf16().chain(Some(0)).collect());
                let result = (|| -> Result<()> {
                    // Keep snippet text out of Win+V history, cloud sync and clipboard managers.
                    for name in [
                        w!("CanIncludeInClipboardHistory"),
                        w!("CanUploadToCloudClipboard"),
                        w!("ExcludeClipboardContentFromMonitorProcessing"),
                    ] {
                        let format = RegisterClipboardFormatW(name);
                        if format == 0 {
                            bail!("Clipboard privacy format unavailable");
                        }
                        put(format, &0u32.to_ne_bytes())?;
                    }
                    let bytes =
                        std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
                    put(CF_UNICODETEXT, bytes)
                })();
                if result.is_err() {
                    let _ = EmptyClipboard();
                    for (format, bytes) in &formats {
                        put(*format, bytes)?;
                    }
                    return result;
                }
                let sequence = GetClipboardSequenceNumber();
                RESTORE_OWNER.store(self.owner.0 as usize, Ordering::Release);
                drop(open);
                self.backup = Some(ClipboardBackup {
                    formats,
                    sequence,
                    deadline: Instant::now() + Self::RESTORE_DELAY,
                    text: wide,
                });
            }
            Ok(())
        }
        pub(crate) fn restore(&mut self) {
            self.try_restore();
            if self.backup.is_none() {
                let _ = RESTORE_OWNER.compare_exchange(
                    self.owner.0 as usize,
                    0,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
            }
        }
        fn try_restore(&mut self) {
            let Some(backup) = self.backup.as_mut() else {
                return;
            };
            // Closing a clipboard and Windows' synthesized text formats may advance
            // the sequence. Ownership + exact payload distinguishes those changes
            // from a user's newer copy operation, which is never overwritten.
            if unsafe { GetClipboardOwner() }.ok() != Some(self.owner) {
                self.backup = None;
                return;
            }
            let Ok(_open) = ClipboardOpen::open(self.owner) else {
                backup.deadline = Instant::now() + Duration::from_millis(100);
                return;
            };
            if unsafe { GetClipboardOwner() }.ok() != Some(self.owner) {
                self.backup = None;
                return;
            }
            if unsafe { GetClipboardSequenceNumber() } != backup.sequence {
                let still_ours = unsafe {
                    GetClipboardData(CF_UNICODETEXT)
                        .ok()
                        .is_some_and(|handle| {
                            let memory = HGLOBAL(handle.0);
                            let size = GlobalSize(memory);
                            if size < backup.text.len() * 2 || size > 1024 * 1024 {
                                return false;
                            }
                            let ptr = GlobalLock(memory);
                            if ptr.is_null() {
                                return false;
                            }
                            let matches =
                                std::slice::from_raw_parts(ptr as *const u16, backup.text.len())
                                    == backup.text.as_slice();
                            let _ = GlobalUnlock(memory);
                            matches
                        })
                };
                if !still_ours {
                    self.backup = None;
                    return;
                }
            }
            unsafe {
                if EmptyClipboard().is_err() {
                    backup.deadline = Instant::now() + Duration::from_millis(100);
                    return;
                }
                for (format, bytes) in &backup.formats {
                    if let Err(error) = put(*format, bytes) {
                        tracing::error!("Clipboard restoration failed: {error}");
                    }
                }
            }
            self.backup = None;
        }
        /// Blocks this thread until the backup is restored, pumping owner messages.
        pub(crate) fn finish(&mut self, limit: Duration) {
            let deadline = Instant::now() + limit;
            while self.wait().is_some_and(|wait| !wait.is_zero()) && Instant::now() < deadline {
                pump_clipboard_messages();
                std::thread::sleep(Duration::from_millis(5));
            }
            self.restore();
        }
    }
    impl Drop for ClipboardSession {
        fn drop(&mut self) {
            self.restore();
            // A backup that still could not be restored is lost with this session.
            self.backup = None;
            self.restore();
            unsafe {
                let _ = DestroyWindow(self.owner);
            }
        }
    }

    fn crlf(text: &str) -> Zeroizing<String> {
        let mut normalized = Zeroizing::new(String::with_capacity(text.len() * 2));
        let mut chars = text.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '\r' || ch == '\n' {
                if ch == '\r' && chars.peek() == Some(&'\n') {
                    chars.next();
                }
                normalized.push_str("\r\n");
            } else {
                normalized.push(ch);
            }
        }
        normalized
    }

    fn message(window: HWND, msg: u32, wparam: usize, lparam: isize) -> Result<usize> {
        let mut result = 0;
        let sent = unsafe {
            SendMessageTimeoutW(
                window,
                msg,
                WPARAM(wparam),
                LPARAM(lparam),
                SMTO_ABORTIFHUNG | SMTO_BLOCK,
                40,
                Some(&mut result),
            )
        };
        if sent.0 == 0 {
            bail!("The text control did not acknowledge an edit message");
        }
        Ok(result)
    }

    /// Native RichEdit messages form one undoable edit and bypass TSF's
    /// asynchronous Unicode key translation. This includes Windows 11 Notepad.
    /// Only the exact observed ASCII keyword at a collapsed caret is replaced.
    fn replace_native(
        text: &str,
        erase: usize,
        keyword: &str,
        destination: &Destination<'_>,
    ) -> Result<bool> {
        if keyword.is_empty() {
            return Ok(false);
        }
        let focus = HWND(destination.target.1 as *mut _);
        let mut class = [0u16; 128];
        let count = unsafe { GetClassNameW(focus, &mut class) };
        let class = String::from_utf16_lossy(&class[..count.max(0) as usize]).to_ascii_lowercase();
        if class != "edit" && !class.starts_with("richedit") {
            return Ok(false);
        }
        if unsafe { GetWindowLongPtrW(focus, GWL_STYLE) } & 0x20 != 0 {
            return Ok(false);
        }
        const EM_GETSEL: u32 = 0x00b0;
        const EM_SETSEL: u32 = 0x00b1;
        const EM_REPLACESEL: u32 = 0x00c2;
        const EM_LINEFROMCHAR: u32 = 0x00c9;
        const EM_LINEINDEX: u32 = 0x00bb;
        const EM_GETLINE: u32 = 0x00c4;
        let expected: Vec<u16> = keyword.encode_utf16().take(erase).collect();
        let deadline = Instant::now() + Duration::from_millis(90);
        loop {
            destination.check()?;
            let (mut start, mut end) = (0u32, 0u32);
            message(
                focus,
                EM_GETSEL,
                &mut start as *mut u32 as usize,
                &mut end as *mut u32 as isize,
            )?;
            if start != end {
                bail!("Text selection changed during expansion");
            }
            let line = message(focus, EM_LINEFROMCHAR, start as usize, 0)?;
            let line_start = message(focus, EM_LINEINDEX, line, 0)?;
            if line_start > start as usize {
                bail!("Invalid native caret position");
            }
            let column = start as usize - line_start;
            if column > 65534 {
                return Ok(false);
            }
            // Read only the caret's current line. Edit and RichEdit use different
            // CR/LF position rules, so a whole-document text prefix is incorrect.
            let mut prefix = Zeroizing::new(vec![0u16; column.max(1) + 1]);
            prefix[0] = column.max(1) as u16;
            let read = message(focus, EM_GETLINE, line, prefix.as_mut_ptr() as isize)?;
            let prefix = &prefix[..read.min(column)];
            if prefix.ends_with(&expected) {
                let replacement: Zeroizing<Vec<u16>> =
                    Zeroizing::new(crlf(text).encode_utf16().chain(Some(0)).collect());
                destination.submit(|| {
                    message(
                        focus,
                        EM_SETSEL,
                        start as usize - expected.len(),
                        end as isize,
                    )?;
                    message(focus, EM_REPLACESEL, 1, replacement.as_ptr() as isize)
                })?;
                return Ok(true);
            }
            if Instant::now() >= deadline {
                bail!("Typed keyword was not acknowledged by the native text control");
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    trait ImeControl {
        fn mode(&self) -> Result<u32>;
        fn set_mode(&self, mode: u32) -> Result<()>;
    }
    struct WindowIme(HWND);
    impl ImeControl for WindowIme {
        fn mode(&self) -> Result<u32> {
            let mut mode = 0usize;
            let ok = unsafe {
                SendMessageTimeoutW(
                    self.0,
                    WM_IME_CONTROL,
                    WPARAM(1),
                    LPARAM(0),
                    SMTO_ABORTIFHUNG | SMTO_BLOCK,
                    40,
                    Some(&mut mode),
                )
                .0 != 0
            };
            if !ok {
                bail!("Korean input mode could not be verified");
            }
            Ok(mode as u32)
        }
        fn set_mode(&self, mode: u32) -> Result<()> {
            let ok = unsafe {
                SendMessageTimeoutW(
                    self.0,
                    WM_IME_CONTROL,
                    WPARAM(IMC_SETCONVERSIONMODE as usize),
                    LPARAM(mode as isize),
                    SMTO_ABORTIFHUNG | SMTO_BLOCK,
                    40,
                    None,
                )
                .0 != 0
            };
            if !ok {
                bail!("Korean input mode could not be changed");
            }
            Ok(())
        }
    }
    // A foreign HIMC is unavailable in TSF apps. Ask the owning IME window to
    // commit Korean composition by temporarily selecting alphanumeric mode.
    // Restore the full original mode before releasing the queued physical tail.
    struct KoreanInput<C: ImeControl> {
        control: C,
        original: Option<u32>,
        rendered: Option<String>,
    }
    impl<C: ImeControl> KoreanInput<C> {
        fn begin(control: C, expected: &str) -> Result<Self> {
            let mode = control.mode()?;
            let native = mode & IME_CMODE_NATIVE.0 != 0;
            let guard = Self {
                control,
                original: native.then_some(mode),
                rendered: native.then(|| crate::korean::render(expected)),
            };
            if native {
                guard.control.set_mode(mode & !IME_CMODE_NATIVE.0)?;
                if guard.control.mode()? & IME_CMODE_NATIVE.0 != 0 {
                    bail!("Korean composition could not be completed");
                }
            }
            Ok(guard)
        }
        fn restore(&mut self) -> Result<()> {
            if let Some(mode) = self.original {
                self.control.set_mode(mode)?;
                if self.control.mode()? != mode {
                    bail!("Korean input mode could not be restored");
                }
                self.original = None;
            }
            Ok(())
        }
    }
    impl<C: ImeControl> Drop for KoreanInput<C> {
        fn drop(&mut self) {
            if self.restore().is_err() {
                tracing::warn!("Korean input mode restoration failed");
            }
        }
    }
    const KOREAN_INPUT_SETTLE: Duration = Duration::from_millis(24);
    const KOREAN_COMMIT_SETTLE: Duration = Duration::from_millis(32);
    fn korean_input(
        expected: &str,
        target: (usize, usize),
    ) -> Result<Option<KoreanInput<WindowIme>>> {
        if expected.is_empty() || !expected.is_ascii() {
            return Ok(None);
        }
        unsafe {
            let thread = GetWindowThreadProcessId(HWND(target.0 as *mut _), None);
            if GetKeyboardLayout(thread).0 as usize & 0x3ff != 0x12 {
                return Ok(None);
            }
            let ime = ImmGetDefaultIMEWnd(HWND(target.1 as *mut _));
            if ime.is_invalid() {
                bail!("Korean input mode could not be verified");
            }
            let control = WindowIme(ime);
            if control.mode()? & IME_CMODE_NATIVE.0 != 0 {
                // WM_IME_CONTROL is a sent message and overtakes queued input. If the
                // last physical key is still queued, it would be typed in alphanumeric
                // mode and the rendered erase count would leave the keyword prefix.
                std::thread::sleep(KOREAN_INPUT_SETTLE);
            }
            let guard = KoreanInput::begin(control, expected)?;
            if guard.original.is_some() {
                // TSF apps end the composition in a later edit session. A Backspace
                // that arrives first deletes one jamo instead of the committed syllable.
                std::thread::sleep(KOREAN_COMMIT_SETTLE);
            }
            Ok(Some(guard))
        }
    }
    fn restore_ime(guard: &mut Option<KoreanInput<WindowIme>>) {
        if let Some(guard) = guard {
            // Text is already inserted. A restoration error must never replay
            // the withheld key into the completed replacement.
            if guard.restore().is_err() {
                tracing::warn!("Korean input mode restoration failed");
            }
        }
    }

    pub(crate) type VaultInput<'a> = (&'a challa_bitwarden::BitwardenClient, u64);

    struct Destination<'a> {
        target: (usize, usize),
        cancelled: &'a std::sync::atomic::AtomicBool,
        vault: Option<VaultInput<'a>>,
    }

    impl Destination<'_> {
        fn check(&self) -> Result<()> {
            if self.cancelled.load(std::sync::atomic::Ordering::Acquire)
                || self.target == (0, 0)
                || self.target != crate::privacy_guard::input_target()
            {
                bail!("Input focus changed before substitution");
            }
            Ok(())
        }

        fn submit<T>(&self, submit: impl FnOnce() -> Result<T>) -> Result<T> {
            let check_and_submit = || {
                self.check()?;
                submit()
            };
            match self.vault {
                Some((vault, epoch)) => vault.with_current_input(epoch, || {
                    if challa_bitwarden::windows_session_locked() {
                        bail!("Vault is locked");
                    }
                    check_and_submit()
                })?,
                None => check_and_submit(),
            }
        }
    }

    /// `clipboard` selects paste delivery for plain text. `None` keeps key input,
    /// as configured per app. Passwords and vault values never use the clipboard.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn substitute(
        text: &str,
        erase: usize,
        keyword: &str,
        modifiers: &[VIRTUAL_KEY],
        target: (usize, usize),
        cancelled: &std::sync::atomic::AtomicBool,
        password: bool,
        vault: Option<VaultInput<'_>>,
        clipboard: Option<&mut ClipboardSession>,
    ) -> Result<()> {
        if erase > 256 || text.encode_utf16().count() > 16_384 {
            bail!("Substitution exceeds input limit");
        }
        let destination = Destination {
            target,
            cancelled,
            vault,
        };
        // Earlier physical keys must arrive before completing an IME composition.
        std::thread::sleep(Duration::from_millis(12));
        destination.check()?;
        let mut ime = korean_input(keyword, target)?;
        let rendered = ime.as_ref().and_then(|g| g.rendered.as_ref());
        let (keyword, erase) =
            rendered.map_or((keyword, erase), |s| (s.as_str(), s.chars().count()));
        if !password
            && !keyword.contains(['\r', '\n'])
            && replace_native(text, erase, keyword, &destination)?
        {
            restore_ime(&mut ime);
        } else {
            let secret = password || vault.is_some();
            // A clipboard that cannot be preserved (bitmap, busy owner) is left
            // untouched; the snippet is typed as keys instead.
            let paste = match clipboard {
                Some(session) if !secret => match session.prepare(text) {
                    Ok(()) => Some(session),
                    Err(error) => {
                        tracing::info!("Clipboard paste unavailable, using key input: {error}");
                        None
                    }
                },
                _ => None,
            };
            let delivery = match (&paste, secret) {
                (Some(_), _) => Delivery::Paste,
                (None, true) => Delivery::SecretKeys,
                (None, false) => Delivery::Keys,
            };
            let mut packet = replacement_packet(text, erase, modifiers, delivery);
            let result = destination.submit(|| send_packet(&packet));
            wipe(&mut packet);
            if let (Some(session), Err(_)) = (paste, &result) {
                // Nothing was pasted. Put the original clipboard back immediately.
                session.restore();
            }
            if ime.as_ref().is_some_and(|g| g.original.is_some()) && result.is_ok() {
                std::thread::sleep(Duration::from_millis(12));
            }
            restore_ime(&mut ime);
            result?;
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn a_hooked_unicode_packet_replays_as_the_same_character() {
            let input = key_input(VK_PACKET, 0xAC00, KEYEVENTF_KEYUP, REPLAY_TAG);
            // SAFETY: key_input always builds the keyboard member of INPUT.
            let key = unsafe { input.Anonymous.ki };
            assert_eq!(key.wVk, VIRTUAL_KEY(0));
            assert_eq!(key.wScan, 0xAC00);
            assert_eq!(key.dwFlags, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP);
        }
        #[derive(Clone)]
        struct FakeIme {
            mode: std::rc::Rc<std::cell::Cell<u32>>,
            changes: std::rc::Rc<std::cell::RefCell<Vec<u32>>>,
            reject_clear: bool,
        }
        impl FakeIme {
            fn new(mode: u32) -> Self {
                Self {
                    mode: std::rc::Rc::new(std::cell::Cell::new(mode)),
                    changes: Default::default(),
                    reject_clear: false,
                }
            }
        }
        impl ImeControl for FakeIme {
            fn mode(&self) -> Result<u32> {
                Ok(self.mode.get())
            }
            fn set_mode(&self, mode: u32) -> Result<()> {
                self.changes.borrow_mut().push(mode);
                if self.reject_clear && mode & IME_CMODE_NATIVE.0 == 0 {
                    bail!("test transition failure");
                }
                self.mode.set(mode);
                Ok(())
            }
        }
        #[test]
        fn english_mode_needs_no_ime_context_or_mode_change() {
            let ime = FakeIme::new(0);
            let guard = KoreanInput::begin(ime.clone(), "#rks").unwrap();
            assert!(guard.rendered.is_none());
            drop(guard);
            assert!(ime.changes.borrow().is_empty());
        }
        #[test]
        fn korean_mode_commits_and_restores_all_original_flags() {
            let ime = FakeIme::new(9);
            let mut guard = KoreanInput::begin(ime.clone(), "#rks").unwrap();
            assert_eq!(ime.mode.get(), 8);
            assert_eq!(guard.rendered.as_deref(), Some("#간"));
            guard.restore().unwrap();
            drop(guard);
            assert_eq!(ime.mode.get(), 9);
            assert_eq!(*ime.changes.borrow(), vec![8, 9]);
        }
        #[test]
        fn cancelled_expansion_restores_the_korean_mode() {
            let ime = FakeIme::new(9);
            let guard = KoreanInput::begin(ime.clone(), "#rks").unwrap();
            drop(guard);
            assert_eq!(ime.mode.get(), 9);
            assert_eq!(*ime.changes.borrow(), vec![8, 9]);
        }
        #[test]
        fn failed_transition_restores_mode_before_any_text_is_erased() {
            let mut ime = FakeIme::new(9);
            ime.reject_clear = true;
            assert!(KoreanInput::begin(ime.clone(), "#rks").is_err());
            assert_eq!(ime.mode.get(), 9);
            assert_eq!(*ime.changes.borrow(), vec![8, 9]);
        }
        #[test]
        fn password_packet_uses_unicode_without_a_paste_shortcut() {
            let packet = replacement_packet("synthetic", 4, &[VK_LSHIFT], Delivery::SecretKeys);
            let keys: Vec<_> = packet.iter().map(|i| unsafe { i.Anonymous.ki }).collect();
            assert_eq!(keys.iter().filter(|k| k.wVk == VK_BACK).count(), 8);
            assert!(!keys.iter().any(|k| k.wVk == VK_LCONTROL));
            assert_eq!(
                keys.iter()
                    .filter(|k| k.dwFlags.contains(KEYEVENTF_UNICODE))
                    .count(),
                18
            );
        }
        #[test]
        fn plain_text_line_breaks_are_shift_enter_without_a_bare_submit_key() {
            let packet = replacement_packet("a\r\nb\nc", 2, &[VK_RSHIFT], Delivery::Keys);
            let keys: Vec<_> = packet.iter().map(|i| unsafe { i.Anonymous.ki }).collect();
            assert_eq!(keys.iter().filter(|k| k.wVk == VK_RETURN).count(), 4);
            let mut shift = false;
            for key in &keys {
                if key.wVk == VK_LSHIFT {
                    shift = !key.dwFlags.contains(KEYEVENTF_KEYUP);
                }
                if key.wVk == VK_RETURN {
                    assert!(shift, "Enter must be sent while Shift is held");
                }
                assert!(
                    !(key.dwFlags.contains(KEYEVENTF_UNICODE) && key.wScan == 13),
                    "Unicode CR is ignored by browser and Electron inputs"
                );
            }
            assert!(!shift);
            assert_eq!(
                keys.iter()
                    .filter(|k| k.dwFlags.contains(KEYEVENTF_UNICODE))
                    .count(),
                6
            );
            // The held physical modifier is released first and restored last.
            assert_eq!(keys.first().unwrap().wVk, VK_RSHIFT);
            assert_eq!(keys.last().unwrap().wVk, VK_RSHIFT);
        }
        #[test]
        fn vault_newlines_and_tabs_are_text_and_surrogates_are_pairs() {
            let packet = replacement_packet("한\n\t😀", 6, &[VK_LSHIFT], Delivery::SecretKeys);
            let keys: Vec<_> = packet.iter().map(|i| unsafe { i.Anonymous.ki }).collect();
            assert_eq!(keys.iter().filter(|k| k.wVk == VK_BACK).count(), 12);
            assert!(keys
                .iter()
                .filter(|k| k.wVk == VK_BACK)
                .all(|k| k.wScan != 0));
            assert!(!keys.iter().any(|k| k.wVk == VK_RETURN || k.wVk == VK_TAB));
            assert_eq!(
                keys.iter()
                    .filter(|k| k.dwFlags.contains(KEYEVENTF_UNICODE))
                    .count(),
                10
            );
        }
        #[test]
        fn mixed_line_endings_are_normalized() {
            assert_eq!(crlf("a\r\nb\nc\rd").as_str(), "a\r\nb\r\nc\r\nd");
        }
        #[test]
        fn paste_packet_erases_then_sends_one_ctrl_v_without_text_keys() {
            let packet = replacement_packet("first\nsecond", 3, &[VK_LSHIFT], Delivery::Paste);
            let keys: Vec<_> = packet.iter().map(|i| unsafe { i.Anonymous.ki }).collect();
            let order: Vec<_> = keys.iter().map(|k| (k.wVk, k.dwFlags)).collect();
            assert_eq!(order[0], (VK_LSHIFT, KEYEVENTF_KEYUP));
            assert!(order[1..7].iter().all(|(vk, _)| *vk == VK_BACK));
            assert_eq!(
                order[7..11],
                [
                    (VK_LCONTROL, KEYBD_EVENT_FLAGS(0)),
                    (VIRTUAL_KEY(0x56), KEYBD_EVENT_FLAGS(0)),
                    (VIRTUAL_KEY(0x56), KEYEVENTF_KEYUP),
                    (VK_LCONTROL, KEYEVENTF_KEYUP),
                ]
            );
            assert_eq!(order[11], (VK_LSHIFT, KEYBD_EVENT_FLAGS(0)));
            assert_eq!(order.len(), 12);
            assert!(!keys.iter().any(|k| k.dwFlags.contains(KEYEVENTF_UNICODE)));
            assert!(!keys.iter().any(|k| k.wVk == VK_RETURN));
        }

        unsafe fn clipboard_text(owner: HWND) -> Option<Vec<u16>> {
            let _open = ClipboardOpen::open(owner).ok()?;
            let handle = GetClipboardData(CF_UNICODETEXT).ok()?;
            let memory = HGLOBAL(handle.0);
            let ptr = GlobalLock(memory) as *const u16;
            if ptr.is_null() {
                return None;
            }
            let units = GlobalSize(memory) / 2;
            let text = std::slice::from_raw_parts(ptr, units).to_vec();
            let _ = GlobalUnlock(memory);
            Some(text.into_iter().take_while(|&u| u != 0).collect())
        }

        /// Touches the real clipboard and restores it. Run on an unlocked desktop:
        /// `cargo test -p challa-core -- --ignored clipboard_session`
        #[test]
        #[ignore]
        fn clipboard_session_pastes_privately_and_restores_the_original() {
            let mut session = ClipboardSession::new().unwrap();
            let original = unsafe {
                let _open = ClipboardOpen::open(session.owner).unwrap();
                snapshot()
            };
            let Ok(original) = original else {
                eprintln!("Clipboard holds a non-memory format; paste falls back to keys");
                assert!(session.prepare("line one\nline two").is_err());
                return;
            };
            session.prepare("line one\nline two").unwrap();
            assert!(session.wait().is_some());
            // An overlapping session falls back to key input and keeps the first backup intact.
            let mut overlapping = ClipboardSession::new().unwrap();
            assert!(overlapping.prepare("another").is_err());
            drop(overlapping);
            let text = unsafe { clipboard_text(session.owner) }.unwrap();
            assert_eq!(String::from_utf16_lossy(&text), "line one\r\nline two");
            unsafe {
                let _open = ClipboardOpen::open(session.owner).unwrap();
                let history = RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory"));
                assert!(IsClipboardFormatAvailable(history).is_ok());
            }
            session.restore();
            assert!(session.wait().is_none());
            let restored = unsafe {
                let _open = ClipboardOpen::open(session.owner).unwrap();
                snapshot().unwrap()
            };
            for (format, bytes) in &original {
                assert!(
                    restored.iter().any(|(f, b)| f == format && b.as_slice() == bytes.as_slice()),
                    "clipboard format {format} was not restored"
                );
            }
        }
    }
}
