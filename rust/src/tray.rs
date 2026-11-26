//! Іконка в треї: згорнуте вікно ховається в трей; клік — показати, меню — Open / Quit.
//! Окремий потік із власним циклом повідомлень Win32: так трей працює, навіть коли вікно
//! сховане (eframe тоді не малює кадри).

use crate::ui;
use std::time::{Duration, Instant};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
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
