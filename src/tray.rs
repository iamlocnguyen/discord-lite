use tao::event_loop::EventLoopProxy;
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

/// Events forwarded from the Windows System Tray into the `tao` main event loop.
#[derive(Debug, Clone)]
pub enum UserEvent {
    ToggleWindow,
    ParkNow,
    ToggleLiteMode,
    ToggleKeepAlive,
    ReloadPage,
    QuitApp,
}

/// Holds the active Windows System Tray icon and stateful check menu items.
///
/// Must stay alive for the entire lifetime of the application; dropping `TrayIcon`
/// removes the icon from the Windows notification area.
pub struct AppTray {
    _tray_icon: TrayIcon,
    pub lite_mode_item: CheckMenuItem,
    pub keep_alive_item: CheckMenuItem,
}

impl AppTray {
    /// Creates the System Tray icon, builds its context menu, and wires tray/menu
    /// event handlers to `proxy`.
    ///
    /// # Arguments
    /// - `proxy`: Event loop proxy to deliver tray actions to the UI thread.
    /// - `lite_mode`: Initial checked state of "Chế độ Siêu Nhẹ".
    /// - `keep_alive_in_tray`: Initial checked state of "Giữ chạy nền khi ẩn (Voice/Thông báo)".
    ///
    /// # Errors
    /// Returns an error string if the icon or Windows tray handle fails to initialize.
    pub fn build(
        proxy: EventLoopProxy<UserEvent>,
        lite_mode: bool,
        keep_alive_in_tray: bool,
    ) -> Result<Self, String> {
        let toggle_item = MenuItem::new("Mở / Ẩn Discord Lite", true, None);
        let park_item = MenuItem::new("Ngủ sâu ngay (~5 MB RAM)", true, None);
        let lite_mode_item = CheckMenuItem::new(
            "Chế độ Siêu Nhẹ (tắt hiệu ứng & telemetry)",
            true,
            lite_mode,
            None,
        );
        let keep_alive_item = CheckMenuItem::new(
            "Giữ chạy nền khi ẩn (Voice/Thông báo)",
            true,
            keep_alive_in_tray,
            None,
        );
        let reload_item = MenuItem::new("Tải lại Discord", true, None);
        let quit_item = MenuItem::new("Thoát hẳn", true, None);

        let toggle_id: MenuId = toggle_item.id().clone();
        let park_id: MenuId = park_item.id().clone();
        let lite_id: MenuId = lite_mode_item.id().clone();
        let keep_alive_id: MenuId = keep_alive_item.id().clone();
        let reload_id: MenuId = reload_item.id().clone();
        let quit_id: MenuId = quit_item.id().clone();

        let menu = Menu::new();
        menu.append(&toggle_item).map_err(|e| e.to_string())?;
        menu.append(&park_item).map_err(|e| e.to_string())?;
        menu.append(&PredefinedMenuItem::separator())
            .map_err(|e| e.to_string())?;
        menu.append(&lite_mode_item).map_err(|e| e.to_string())?;
        menu.append(&keep_alive_item).map_err(|e| e.to_string())?;
        menu.append(&reload_item).map_err(|e| e.to_string())?;
        menu.append(&PredefinedMenuItem::separator())
            .map_err(|e| e.to_string())?;
        menu.append(&quit_item).map_err(|e| e.to_string())?;

        let icon = build_blurple_icon()?;
        let tray_icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip("Discord Lite (Rust)")
            .with_icon(icon)
            .build()
            .map_err(|e| e.to_string())?;

        // Forward right-click menu selections into the tao EventLoop.
        let menu_proxy = proxy.clone();
        MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |event: MenuEvent| {
            let user_ev = if event.id == toggle_id {
                UserEvent::ToggleWindow
            } else if event.id == park_id {
                UserEvent::ParkNow
            } else if event.id == lite_id {
                UserEvent::ToggleLiteMode
            } else if event.id == keep_alive_id {
                UserEvent::ToggleKeepAlive
            } else if event.id == reload_id {
                UserEvent::ReloadPage
            } else if event.id == quit_id {
                UserEvent::QuitApp
            } else {
                return;
            };
            let _ = menu_proxy.send_event(user_ev);
        })));

        // Left-clicking the tray icon toggles window visibility.
        TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                let _ = proxy.send_event(UserEvent::ToggleWindow);
            }
        }));

        Ok(Self {
            _tray_icon: tray_icon,
            lite_mode_item,
            keep_alive_item,
        })
    }
}

/// Synthesizes a crisp 32x32 Discord-blurple rounded badge icon in memory
/// so the binary stays self-contained without external `.ico` files.
fn build_blurple_icon() -> Result<Icon, String> {
    const SIZE: usize = 32;
    let mut rgba = vec![0u8; SIZE * SIZE * 4];
    let center = (SIZE as f32 - 1.0) / 2.0;

    for y in 0..SIZE {
        for x in 0..SIZE {
            let dx = x as f32 - center;
            let dy = y as f32 - center;
            let dist = (dx * dx + dy * dy).sqrt();
            let idx = (y * SIZE + x) * 4;

            if dist <= 14.5 {
                // Draw a minimal white "D" glyph inside the blurple circle.
                let in_stem = (10..=13).contains(&x) && (8..=23).contains(&y);
                let in_top = (10..=19).contains(&x) && (8..=10).contains(&y);
                let in_bot = (10..=19).contains(&x) && (21..=23).contains(&y);
                let in_arc = (19..=22).contains(&x) && (10..=21).contains(&y);

                if in_stem || in_top || in_bot || in_arc {
                    rgba[idx..idx + 4].copy_from_slice(&[255, 255, 255, 255]);
                } else {
                    // Discord Blurple (#5865F2)
                    rgba[idx..idx + 4].copy_from_slice(&[88, 101, 242, 255]);
                }
            }
        }
    }

    Icon::from_rgba(rgba, SIZE as u32, SIZE as u32).map_err(|e| e.to_string())
}
