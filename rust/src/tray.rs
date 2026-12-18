//! Windows notifications (low battery, etc.). The tray icon itself is managed by Tauri (app.rs);
//! notifications are shown through a separate temporary icon from its own thread.

use parking_lot::Mutex;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Notifications for the notification thread to show (title, text).
static NOTES: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

/// Show a Windows notification (from any thread). Without a window (console) — nothing.
pub fn notify(title: &str, text: &str) {
    NOTES.lock().push((title.into(), text.into()));
}

/// Notification through a separate temporary icon (tray-icon cannot do notifications): for 20 s a
/// warning icon appears, Windows shows the notification on its behalf, then we remove the icon.
struct Balloon {
    hwnd: HWND,
    shown: Option<Instant>,
}

impl Balloon {
    fn new() -> Balloon {
        // invisible message-only window — Shell_NotifyIcon needs an icon owner
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                wide("STATIC").as_ptr(),
                wide("Unwired notifications").as_ptr(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        if hwnd.is_null() {
            log::warn!("notification: failed to create the notification window");
        }
        Balloon { hwnd, shown: None }
    }

    fn data(&self) -> windows_sys::Win32::UI::Shell::NOTIFYICONDATAW {
        let mut d: windows_sys::Win32::UI::Shell::NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
        d.cbSize = std::mem::size_of_val(&d) as u32;
        d.hWnd = self.hwnd;
        d.uID = 0xD55;
        d
    }

    fn show(&mut self, title: &str, text: &str) {
        use windows_sys::Win32::UI::Shell::*;
        if self.hwnd.is_null() {
            return;
        }
        let mut d = self.data();
        d.uFlags = NIF_ICON | NIF_TIP | NIF_INFO;
        d.hIcon = unsafe { LoadIconW(std::ptr::null_mut(), IDI_WARNING) };
        copy_wide(&mut d.szTip, crate::ui::TITLE);
        copy_wide(&mut d.szInfoTitle, title);
        copy_wide(&mut d.szInfo, text);
        d.dwInfoFlags = NIIF_WARNING;
        let op = if self.shown.is_some() { NIM_MODIFY } else { NIM_ADD };
        if unsafe { Shell_NotifyIconW(op, &d) } == 0 {
            log::warn!("notification: notification not shown");
        }
        self.shown = Some(Instant::now());
    }

    fn tick(&mut self) {
        if self.shown.is_some_and(|t| t.elapsed() > Duration::from_secs(20)) {
            unsafe { windows_sys::Win32::UI::Shell::Shell_NotifyIconW(windows_sys::Win32::UI::Shell::NIM_DELETE, &self.data()) };
            self.shown = None;
        }
    }
}

impl Drop for Balloon {
    fn drop(&mut self) {
        if self.shown.is_some() {
            unsafe { windows_sys::Win32::UI::Shell::Shell_NotifyIconW(windows_sys::Win32::UI::Shell::NIM_DELETE, &self.data()) };
        }
    }
}

/// String into a fixed UTF-16 buffer with a trailing zero (truncated if too long).
fn copy_wide(dst: &mut [u16], s: &str) {
    let mut n = 0;
    for u in s.encode_utf16().take(dst.len() - 1) {
        dst[n] = u;
        n += 1;
    }
    dst[n] = 0;
}

/// Notification thread: drains the queue every 250 ms, removes the icon after 20 s.
pub fn start() {
    let _ = std::thread::Builder::new().name("notify".into()).spawn(|| {
        let mut balloon = Balloon::new();
        loop {
            unsafe {
                let mut msg: MSG = std::mem::zeroed();
                while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            let notes = std::mem::take(&mut *NOTES.lock());
            for (title, text) in notes {
                balloon.show(&title, &text);
            }
            balloon.tick();
            std::thread::sleep(Duration::from_millis(250));
        }
    });
}
