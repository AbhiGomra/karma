use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::{self, JoinHandle};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, PostThreadMessageW, SetWindowsHookExW,
    TranslateMessage, UnhookWindowsHookEx, HHOOK, KBDLLHOOKSTRUCT, MSG, WH_KEYBOARD_LL,
    WM_KEYDOWN, WM_QUIT, WM_SYSKEYDOWN,
};

const DOUBLE_ESC_WINDOW_MS: u64 = 1000;

static HOOK_ABORT: AtomicBool = AtomicBool::new(false);
static LAST_ESC_MS: AtomicU64 = AtomicU64::new(0);
static SHARED_ABORT: std::sync::OnceLock<Arc<AtomicBool>> = std::sync::OnceLock::new();

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

unsafe extern "system" fn keyboard_hook_proc(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if code >= 0 {
        let msg = wparam.0 as u32;
        if msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN {
            let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
            if kb.vkCode == VK_ESCAPE.0 as u32 {
                let now = now_ms();
                let prev = LAST_ESC_MS.swap(now, Ordering::SeqCst);
                if prev > 0 && now.saturating_sub(prev) <= DOUBLE_ESC_WINDOW_MS {
                    HOOK_ABORT.store(true, Ordering::SeqCst);
                    if let Some(flag) = SHARED_ABORT.get() {
                        flag.store(true, Ordering::SeqCst);
                    }
                    LAST_ESC_MS.store(0, Ordering::SeqCst);
                }
            }
        }
    }
    CallNextHookEx(HHOOK::default(), code, wparam, lparam)
}

/// Global low-level keyboard hook that listens for double-`Esc` emergency stops.
pub struct KillSwitch {
    abort: Arc<AtomicBool>,
    thread_id: u32,
    thread: Option<JoinHandle<()>>,
}

impl KillSwitch {
    /// Installs the global `WH_KEYBOARD_LL` hook on a dedicated thread.
    pub fn spawn() -> Result<Self> {
        let abort = SHARED_ABORT
            .get_or_init(|| Arc::new(AtomicBool::new(false)))
            .clone();
        HOOK_ABORT.store(false, Ordering::SeqCst);
        abort.store(false, Ordering::SeqCst);
        LAST_ESC_MS.store(0, Ordering::SeqCst);

        let (tx, rx) = mpsc::channel::<Result<u32>>();
        let thread = thread::spawn(move || unsafe {
            let tid = GetCurrentThreadId();
            let hmod = match GetModuleHandleW(None) {
                Ok(h) => h,
                Err(err) => {
                    let _ = tx.send(Err(err).context("GetModuleHandleW failed"));
                    return;
                }
            };

            let hook = match SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook_proc), hmod, 0) {
                Ok(h) => h,
                Err(err) => {
                    let _ = tx.send(Err(err).context("SetWindowsHookExW failed"));
                    return;
                }
            };

            let _ = tx.send(Ok(tid));

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            let _ = UnhookWindowsHookEx(hook);
        });

        let thread_id = rx
            .recv()
            .context("KillSwitch thread exited before installing hook")??;

        Ok(Self {
            abort,
            thread_id,
            thread: Some(thread),
        })
    }

    /// Shared lock-free abort flag checked by input actions.
    pub fn abort_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.abort)
    }

    /// Returns `true` if double-`Esc` has been triggered.
    pub fn is_triggered(&self) -> bool {
        self.abort.load(Ordering::SeqCst) || HOOK_ABORT.load(Ordering::SeqCst)
    }

    /// Clears the triggered state so KARMA can resume after user confirmation.
    pub fn reset(&self) {
        HOOK_ABORT.store(false, Ordering::SeqCst);
        self.abort.store(false, Ordering::SeqCst);
        LAST_ESC_MS.store(0, Ordering::SeqCst);
    }

    /// Unhooks the keyboard listener and joins its thread cleanly.
    pub fn close(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        if self.thread_id != 0 {
            unsafe {
                let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
            }
            self.thread_id = 0;
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for KillSwitch {
    fn drop(&mut self) {
        self.shutdown();
    }
}
