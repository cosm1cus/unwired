//! Іконка в треї: згорнуте вікно ховається в трей; клік — показати, меню — Open / Quit.
//! Окремий потік із власним циклом повідомлень Win32: так трей працює, навіть коли вікно
//! сховане (eframe тоді не малює кадри).

use crate::ui;
use parking_lot::Mutex;
use std::time::{Duration, Instant};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Сповіщення, які покаже потік трею (заголовок, текст).
static NOTES: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

/// Показати сповіщення Windows (з будь-якого потоку). Без трею — нічого.
pub fn notify(title: &str, text: &str) {
    NOTES.lock().push((title.into(), text.into()));
}

/// Сповіщення через окрему тимчасову іконку (tray-icon сповіщень не вміє): на 20 с з'являється
/// значок-попередження, Windows показує сповіщення від його імені, потім значок прибираємо.
struct Balloon {
    hwnd: HWND,
    shown: Option<Instant>,
}

impl Balloon {
    fn new() -> Balloon {
        // невидиме вікно лише для повідомлень — Shell_NotifyIcon потрібен власник іконки
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                wide("STATIC").as_ptr(),
                wide("DS5 Bridge notifications").as_ptr(),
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
            log::warn!("трей: не вдалося створити вікно для сповіщень");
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
        copy_wide(&mut d.szTip, ui::TITLE);
        copy_wide(&mut d.szInfoTitle, title);
        copy_wide(&mut d.szInfo, text);
        d.dwInfoFlags = NIIF_WARNING;
        let op = if self.shown.is_some() { NIM_MODIFY } else { NIM_ADD };
        if unsafe { Shell_NotifyIconW(op, &d) } == 0 {
            log::warn!("трей: сповіщення не показано");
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

/// Рядок у фіксований буфер UTF-16 з нулем у кінці (обрізаємо, якщо задовгий).
fn copy_wide(dst: &mut [u16], s: &str) {
    let mut n = 0;
    for u in s.encode_utf16().take(dst.len() - 1) {
        dst[n] = u;
        n += 1;
    }
    dst[n] = 0;
}

/// Вікно моста (за заголовком; клас створює winit).
fn window() -> HWND {
    unsafe { FindWindowW(std::ptr::null(), wide(ui::TITLE).as_ptr()) }
}

pub fn show_window() {
    let w = window();
    if w.is_null() {
        return;
    }
    unsafe {
        if IsIconic(w) != 0 {
            ShowWindow(w, SW_RESTORE);
        } else {
            ShowWindow(w, SW_SHOW);
        }
        SetForegroundWindow(w);
    }
    ui::request_repaint();
}

fn hide_window() {
    let w = window();
    if !w.is_null() {
        unsafe {
            ShowWindow(w, SW_HIDE);
        }
    }
}

fn quit() {
    // WM_CLOSE доходить і до схованого вікна → eframe завершується як від хрестика
    let w = window();
    if !w.is_null() {
        unsafe {
            PostMessageW(w, WM_CLOSE, 0, 0);
        }
    }
}

pub fn start(rgba: Vec<u8>, size: u32) {
    let _ = std::thread::Builder::new().name("tray".into()).spawn(move || {
        let menu = Menu::new();
        let open = MenuItem::new("Open DS5 Bridge", true, None);
        let exit = MenuItem::new("Quit", true, None);
        let _ = menu.append(&open);
        let _ = menu.append(&PredefinedMenuItem::separator());
        let _ = menu.append(&exit);
        let (open_id, exit_id) = (open.id().clone(), exit.id().clone());
        MenuEvent::set_event_handler(Some(move |e: MenuEvent| {
            if e.id == open_id {
                show_window();
            } else if e.id == exit_id {
                quit();
            }
        }));
        TrayIconEvent::set_event_handler(Some(|e: TrayIconEvent| match e {
            TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. }
            | TrayIconEvent::DoubleClick { button: MouseButton::Left, .. } => {
                let w = window();
                if !w.is_null() && unsafe { IsWindowVisible(w) } != 0 && unsafe { IsIconic(w) } == 0 {
                    hide_window();
                } else {
                    show_window();
                }
            }
            _ => {}
        }));
        let icon = match Icon::from_rgba(rgba, size, size) {
            Ok(i) => i,
            Err(e) => {
                log::warn!("трей: іконка {e}");
                return;
            }
        };
        let tray = match TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .with_tooltip(ui::TITLE)
            .with_icon(icon)
            .build()
        {
            Ok(t) => t,
            Err(e) => {
                log::warn!("трей недоступний: {e}");
                return;
            }
        };
        let mut tip = String::new();
        let mut balloon = Balloon::new();
        let mut last_check = Instant::now() - Duration::from_secs(1);
        loop {
            // повідомлення (кліки по іконці, меню) + раз на 250 мс: згорнуте вікно → у трей, підказка
            unsafe {
                MsgWaitForMultipleObjects(0, std::ptr::null(), 0, 250, QS_ALLINPUT);
                let mut msg: MSG = std::mem::zeroed();
                while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                    if msg.message == WM_QUIT {
                        return;
                    }
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            if last_check.elapsed() < Duration::from_millis(200) {
                continue;
            }
            last_check = Instant::now();
            let notes = std::mem::take(&mut *NOTES.lock());
            for (title, text) in notes {
                balloon.show(&title, &text);
            }
            balloon.tick();
            if ui::minimize_to_tray() {
                let w = window();
                if !w.is_null() && unsafe { IsIconic(w) != 0 && IsWindowVisible(w) != 0 } {
                    hide_window();
                }
            }
            let t = ui::tray_tooltip();
            if t != tip {
                let _ = tray.set_tooltip(Some(&t));
                tip = t;
            }
        }
    });
}
