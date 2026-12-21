//! Pure Win32 system tray icon, dynamic tooltip, context menu, and Windows logon
//! startup registry helper for AirBridge.
//!
//! All code is clean-room and uses only Win32 APIs (`Shell_NotifyIconW`,
//! `CreatePopupMenu`, `CreateIconIndirect`, `Reg*`).

use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

/// Visual state represented by the programmatic 16x16 tray icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayIconState {
    /// Connected to AirPods and Windows currently owns audio.
    WindowsActive,
    /// Connected to AirPods and a peer device (e.g. iPhone) currently owns audio.
    PeerActive,
    /// Connected to AirPods and idle.
    Idle,
    /// L2CAP transport disconnected or AirPods unavailable.
    Disconnected,
}

impl Default for TrayIconState {
    fn default() -> Self {
        Self::Disconnected
    }
}

/// Snapshot of AirBridge runtime state rendered in the tray icon, tooltip, and menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayStatus {
    pub connected: bool,
    pub owner_label: String,
    pub battery_summary: String,
    pub auto_switch: bool,
    pub auto_return: bool,
    pub ignore_windows_notifications: bool,
    pub notifications_enabled: bool,
    pub run_at_logon: bool,
    pub icon_state: TrayIconState,
}

impl Default for TrayStatus {
    fn default() -> Self {
        Self {
            connected: false,
            owner_label: "Disconnected".to_string(),
            battery_summary: "L -- | R -- | Case --".to_string(),
            auto_switch: true,
            auto_return: true,
            ignore_windows_notifications: true,
            notifications_enabled: true,
            run_at_logon: false,
            icon_state: TrayIconState::Disconnected,
        }
    }
}

/// User actions emitted from the tray context menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    ClaimNow,
    ReleaseNow,
    ToggleAutoSwitch,
    ToggleAutoReturn,
    ToggleIgnoreWindowsNotifications,
    ToggleNotifications,
    ToggleRunAtLogon,
    Quit,
}

/// Formats a device-switch notification `(title, body)` respecting Win32 `szInfoTitle` (63)
/// and `szInfo` (255) UTF-16 limits.
pub fn format_switch_notification(new_owner_label: &str) -> (String, String) {
    let title = truncate_utf16_chars("AirBridge", 63);
    let body = truncate_utf16_chars(&format!("Switched audio to {}", new_owner_label), 255);
    (title, body)
}

/// Formats the tray hover tooltip (truncated to fit Win32 `szTip` 127-char limit).
pub fn format_tooltip(status: &TrayStatus) -> String {
    let conn = if status.connected {
        format!("Connected ({})", status.owner_label)
    } else {
        "Disconnected".to_string()
    };
    let full = format!("AirBridge - {}\n{}", conn, status.battery_summary);
    truncate_utf16_chars(&full, 127)
}

/// Formats the disabled status header line in the right-click context menu.
pub fn format_status_line(status: &TrayStatus) -> String {
    if status.connected {
        format!("AirBridge: Connected - {}", status.owner_label)
    } else {
        format!("AirBridge: {}", status.owner_label)
    }
}

/// Formats the disabled battery summary line in the right-click context menu.
pub fn format_battery_line(status: &TrayStatus) -> String {
    format!("Battery: {}", status.battery_summary)
}

fn truncate_utf16_chars(input: &str, max_u16: usize) -> String {
    let mut out = String::new();
    let mut count = 0usize;
    for ch in input.chars() {
        let len = ch.len_utf16();
        if count + len > max_u16 {
            break;
        }
        out.push(ch);
        count += len;
    }
    out
}

/// Returns the `(R, G, B)` fill color for a given tray icon state.
pub fn icon_rgb_for_state(state: TrayIconState) -> (u8, u8, u8) {
    match state {
        // Emerald green when Windows actively owns the AirPods
        TrayIconState::WindowsActive => (0x10, 0xB9, 0x81),
        // Warm amber when iPhone / peer device owns the AirPods
        TrayIconState::PeerActive => (0xF5, 0x9E, 0x0B),
        // Calm Windows blue when connected and idle
        TrayIconState::Idle => (0x3B, 0x82, 0xF6),
        // Neutral slate gray when disconnected
        TrayIconState::Disconnected => (0x6B, 0x72, 0x80),
    }
}

/// Generates a 16x16 top-down BGRA pixel buffer for a crisp AirPods-themed tray icon.
pub fn render_icon_bgra(state: TrayIconState) -> [u8; 16 * 16 * 4] {
    let (r, g, b) = icon_rgb_for_state(state);
    let mut pixels = [0u8; 16 * 16 * 4];

    for y in 0..16usize {
        for x in 0..16usize {
            let fx = x as f32 + 0.5;
            let fy = y as f32 + 0.5;
            let dx = fx - 8.0;
            let dy = fy - 8.0;
            let dist = (dx * dx + dy * dy).sqrt();

            // Outer badge circle (radius 7.2) with crisp dark outline for light/dark taskbar contrast.
            let (pr, pg, pb, pa) = if dist > 7.5 {
                (0u8, 0u8, 0u8, 0u8)
            } else if dist > 6.5 {
                // Dark border ring with slight edge antialiasing
                let alpha = ((7.5 - dist).clamp(0.0, 1.0) * 230.0) as u8;
                (0x18, 0x18, 0x1B, alpha)
            } else {
                // Inside circle: draw a simple crisp white pair-of-earbuds glyph
                let left_bud = ((fx - 5.3).powi(2) + (fy - 6.0).powi(2)).sqrt() <= 1.8;
                let left_stem = (5.0..=6.5).contains(&fx) && (6.5..=11.5).contains(&fy);
                let right_bud = ((fx - 10.7).powi(2) + (fy - 6.0).powi(2)).sqrt() <= 1.8;
                let right_stem = (9.5..=11.0).contains(&fx) && (6.5..=11.5).contains(&fy);

                if left_bud || left_stem || right_bud || right_stem {
                    (0xFF, 0xFF, 0xFF, 0xFF)
                } else {
                    (r, g, b, 0xFF)
                }
            };

            let idx = (y * 16 + x) * 4;
            pixels[idx] = pb;
            pixels[idx + 1] = pg;
            pixels[idx + 2] = pr;
            pixels[idx + 3] = pa;
        }
    }

    pixels
}

/// Thread-safe handle used by worker threads to update the tray UI or request exit.
#[derive(Clone)]
pub struct TrayHandle {
    status: Arc<Mutex<TrayStatus>>,
    pending_notification: Arc<Mutex<Option<(String, String)>>>,
    hwnd_raw: isize,
}

impl TrayHandle {
    /// Stores the latest `TrayStatus` and signals the UI thread (`WM_APP + 1`) to refresh.
    pub fn update_status(&self, new_status: TrayStatus) {
        if let Ok(mut guard) = self.status.lock() {
            if *guard == new_status {
                return;
            }
            *guard = new_status;
        }
        #[cfg(windows)]
        {
            win_impl::post_update(self.hwnd_raw);
        }
    }

    /// Shows a quiet balloon notification if `notifications_enabled` is true.
    pub fn show_notification(&self, title: &str, message: &str) {
        let enabled = self
            .status
            .lock()
            .map(|g| g.notifications_enabled)
            .unwrap_or(false);
        if !enabled {
            return;
        }
        if let Ok(mut guard) = self.pending_notification.lock() {
            *guard = Some((
                truncate_utf16_chars(title, 63),
                truncate_utf16_chars(message, 255),
            ));
        }
        #[cfg(windows)]
        {
            win_impl::post_notify(self.hwnd_raw);
        }
    }

    /// Signals the tray window to remove its icon and terminate its message pump.
    pub fn shutdown(&self) {
        #[cfg(windows)]
        {
            win_impl::post_shutdown(self.hwnd_raw);
        }
    }
}

/// Entry point for spawning the system tray UI thread.
pub struct TrayApp;

impl TrayApp {
    /// Spawns a dedicated Win32 GUI message loop thread hosting the hidden window and tray icon.
    pub fn spawn(
        initial_status: TrayStatus,
    ) -> Result<(TrayHandle, mpsc::Receiver<TrayCommand>, JoinHandle<()>), String> {
        #[cfg(windows)]
        {
            win_impl::spawn_tray(initial_status)
        }
        #[cfg(not(windows))]
        {
            let status = Arc::new(Mutex::new(initial_status));
            let pending_notification = Arc::new(Mutex::new(None));
            let (_tx, rx) = mpsc::channel();
            let handle = TrayHandle {
                status,
                pending_notification,
                hwnd_raw: 0,
            };
            let thread = std::thread::spawn(|| {});
            Ok((handle, rx, thread))
        }
    }
}

/// Checks whether ignoring Windows notification sounds is enabled in
/// `HKCU\Software\AirBridge`. Defaults to `true` when the setting has not been saved yet.
pub fn is_ignore_windows_notifications_enabled() -> bool {
    #[cfg(windows)]
    {
        win_impl::reg_get_bool_default_true(win_impl::IGNORE_WIN_NOTIFS_VALUE_NAME)
    }
    #[cfg(not(windows))]
    {
        true
    }
}

/// Persists whether Windows notification sounds should be ignored when auto-switching.
pub fn set_ignore_windows_notifications(enabled: bool) -> Result<(), String> {
    #[cfg(windows)]
    {
        win_impl::reg_set_bool(win_impl::IGNORE_WIN_NOTIFS_VALUE_NAME, enabled)
    }
    #[cfg(not(windows))]
    {
        let _ = enabled;
        Err("Windows registry settings are only supported on Windows".to_string())
    }
}

/// Checks whether device-switch notifications are enabled in `HKCU\Software\AirBridge`.
/// Defaults to `true` when the setting has not been saved yet.
pub fn is_notifications_enabled() -> bool {
    #[cfg(windows)]
    {
        win_impl::reg_is_notifications_enabled()
    }
    #[cfg(not(windows))]
    {
        true
    }
}

/// Persists device-switch notification preference under `HKCU\Software\AirBridge`.
pub fn set_notifications_enabled(enabled: bool) -> Result<(), String> {
    #[cfg(windows)]
    {
        win_impl::reg_set_notifications_enabled(enabled)
    }
    #[cfg(not(windows))]
    {
        let _ = enabled;
        Err("Windows registry settings are only supported on Windows".to_string())
    }
}

/// Checks whether `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\AirBridge` is present.
pub fn is_run_at_logon_enabled() -> bool {
    #[cfg(windows)]
    {
        win_impl::reg_is_run_at_logon_enabled()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Adds or removes `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\AirBridge`
/// pointing at the current executable path.
pub fn set_run_at_logon(enabled: bool) -> Result<(), String> {
    #[cfg(windows)]
    {
        win_impl::reg_set_run_at_logon(enabled)
    }
    #[cfg(not(windows))]
    {
        let _ = enabled;
        Err("Windows logon registry is only supported on Windows".to_string())
    }
}

#[cfg(windows)]
mod win_impl {
    use super::*;
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::ptr::null_mut;

    use windows::Win32::Foundation::{
        ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM,
    };
    use windows::Win32::Graphics::Gdi::{
        CreateBitmap, CreateDIBSection, DeleteObject, GetDC, ReleaseDC, BITMAPINFO,
        BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HGDIOBJ,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
        RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_DWORD,
        REG_OPTION_NON_VOLATILE, REG_SZ,
    };
    use windows::Win32::UI::Shell::{
        Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIIF_NOSOUND,
        NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
        DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW,
        GetWindowLongPtrW, PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW,
        SetForegroundWindow, SetWindowLongPtrW, TrackPopupMenu, TranslateMessage, CREATESTRUCTW,
        GWLP_USERDATA, HICON, ICONINFO, MF_CHECKED, MF_GRAYED, MF_SEPARATOR, MF_STRING,
        MF_UNCHECKED, MSG, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RIGHTBUTTON, WINDOW_EX_STYLE,
        WINDOW_STYLE, WM_APP, WM_COMMAND, WM_CONTEXTMENU, WM_CREATE, WM_DESTROY, WM_LBUTTONUP,
        WM_RBUTTONUP, WNDCLASSW,
    };
    use windows_core::PCWSTR;

    const WM_TRAY_CALLBACK: u32 = WM_APP + 100;
    const WM_APP_UPDATE_STATUS: u32 = WM_APP + 1;
    const WM_APP_SHUTDOWN: u32 = WM_APP + 2;
    const WM_APP_NOTIFY: u32 = WM_APP + 3;

    const TRAY_ICON_ID: u32 = 1;

    const CMD_STATUS_HEADER: usize = 1000;
    const CMD_BATTERY_HEADER: usize = 1001;
    const CMD_CLAIM_NOW: usize = 1002;
    const CMD_RELEASE_NOW: usize = 1003;
    const CMD_TOGGLE_AUTO_SWITCH: usize = 1004;
    const CMD_TOGGLE_AUTO_RETURN: usize = 1005;
    const CMD_TOGGLE_RUN_AT_LOGON: usize = 1006;
    const CMD_QUIT: usize = 1007;
    const CMD_TOGGLE_NOTIFICATIONS: usize = 1008;
    const CMD_TOGGLE_IGNORE_WIN_NOTIFS: usize = 1009;

    const RUN_SUBKEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
    const RUN_VALUE_NAME: &str = "AirBridge";
    const SETTINGS_SUBKEY: &str = "Software\\AirBridge";
    const NOTIFICATIONS_VALUE_NAME: &str = "SwitchNotifications";
    pub(super) const IGNORE_WIN_NOTIFS_VALUE_NAME: &str = "IgnoreWindowsNotifications";

    struct TrayIcons {
        windows_active: HICON,
        peer_active: HICON,
        idle: HICON,
        disconnected: HICON,
    }

    impl TrayIcons {
        fn create() -> Result<Self, String> {
            Ok(Self {
                windows_active: create_hicon(TrayIconState::WindowsActive)?,
                peer_active: create_hicon(TrayIconState::PeerActive)?,
                idle: create_hicon(TrayIconState::Idle)?,
                disconnected: create_hicon(TrayIconState::Disconnected)?,
            })
        }

        fn for_state(&self, state: TrayIconState) -> HICON {
            match state {
                TrayIconState::WindowsActive => self.windows_active,
                TrayIconState::PeerActive => self.peer_active,
                TrayIconState::Idle => self.idle,
                TrayIconState::Disconnected => self.disconnected,
            }
        }
    }

    impl Drop for TrayIcons {
        fn drop(&mut self) {
            unsafe {
                let _ = DestroyIcon(self.windows_active);
                let _ = DestroyIcon(self.peer_active);
                let _ = DestroyIcon(self.idle);
                let _ = DestroyIcon(self.disconnected);
            }
        }
    }

    struct WindowState {
        status: Arc<Mutex<TrayStatus>>,
        pending_notification: Arc<Mutex<Option<(String, String)>>>,
        cmd_tx: mpsc::Sender<TrayCommand>,
        icons: TrayIcons,
        taskbar_created_msg: u32,
        icon_added: bool,
    }

    pub fn post_update(hwnd_raw: isize) {
        if hwnd_raw == 0 {
            return;
        }
        unsafe {
            let hwnd = HWND(hwnd_raw as *mut c_void);
            let _ = PostMessageW(hwnd, WM_APP_UPDATE_STATUS, WPARAM(0), LPARAM(0));
        }
    }

    pub fn post_notify(hwnd_raw: isize) {
        if hwnd_raw == 0 {
            return;
        }
        unsafe {
            let hwnd = HWND(hwnd_raw as *mut c_void);
            let _ = PostMessageW(hwnd, WM_APP_NOTIFY, WPARAM(0), LPARAM(0));
        }
    }

    pub fn post_shutdown(hwnd_raw: isize) {
        if hwnd_raw == 0 {
            return;
        }
        unsafe {
            let hwnd = HWND(hwnd_raw as *mut c_void);
            let _ = PostMessageW(hwnd, WM_APP_SHUTDOWN, WPARAM(0), LPARAM(0));
        }
    }

    pub fn spawn_tray(
        initial_status: TrayStatus,
    ) -> Result<(TrayHandle, mpsc::Receiver<TrayCommand>, JoinHandle<()>), String> {
        let shared_status = Arc::new(Mutex::new(initial_status));
        let pending_notification = Arc::new(Mutex::new(None));
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<isize, String>>(1);

        let status_for_thread = shared_status.clone();
        let notif_for_thread = pending_notification.clone();
        let thread = std::thread::Builder::new()
            .name("airbridge-tray".to_string())
            .spawn(move || {
                run_tray_thread(status_for_thread, notif_for_thread, cmd_tx, ready_tx);
            })
            .map_err(|e| format!("Failed to spawn tray thread: {}", e))?;

        let hwnd_raw = ready_rx
            .recv()
            .map_err(|_| "Tray thread terminated before signaling readiness".to_string())??;

        let handle = TrayHandle {
            status: shared_status,
            pending_notification,
            hwnd_raw,
        };
        Ok((handle, cmd_rx, thread))
    }

    fn run_tray_thread(
        status: Arc<Mutex<TrayStatus>>,
        pending_notification: Arc<Mutex<Option<(String, String)>>>,
        cmd_tx: mpsc::Sender<TrayCommand>,
        ready_tx: mpsc::SyncSender<Result<isize, String>>,
    ) {
        let icons = match TrayIcons::create() {
            Ok(i) => i,
            Err(e) => {
                let _ = ready_tx.send(Err(e));
                return;
            }
        };

        let class_name = to_wide("AirBridgeTrayWindowClass");
        let window_title = to_wide("AirBridgeTrayWindow");
        let taskbar_msg_name = to_wide("TaskbarCreated");

        let hinstance = unsafe {
            match GetModuleHandleW(None) {
                Ok(h) => HINSTANCE::from(h),
                Err(e) => {
                    let _ = ready_tx.send(Err(format!("GetModuleHandleW failed: {:?}", e)));
                    return;
                }
            }
        };

        let taskbar_created_msg =
            unsafe { RegisterWindowMessageW(PCWSTR(taskbar_msg_name.as_ptr())) };

        let wc = WNDCLASSW {
            lpfnWndProc: Some(tray_wnd_proc),
            hInstance: hinstance,
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };

        unsafe {
            // RegisterClassW returns 0 if already registered in the same process; harmless.
            let _ = RegisterClassW(&wc);
        }

        let state_box = Box::new(WindowState {
            status,
            pending_notification,
            cmd_tx,
            icons,
            taskbar_created_msg,
            icon_added: false,
        });
        let state_ptr = Box::into_raw(state_box);

        let hwnd_res = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(class_name.as_ptr()),
                PCWSTR(window_title.as_ptr()),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                HWND::default(),
                None,
                hinstance,
                Some(state_ptr as *const c_void),
            )
        };

        let hwnd = match hwnd_res {
            Ok(h) => h,
            Err(e) => {
                unsafe {
                    drop(Box::from_raw(state_ptr));
                }
                let _ = ready_tx.send(Err(format!("CreateWindowExW failed: {:?}", e)));
                return;
            }
        };

        // Add the initial tray icon immediately.
        unsafe {
            if let Some(state) = get_window_state(hwnd) {
                add_or_update_notify_icon(hwnd, state, false);
            }
        }

        let _ = ready_tx.send(Ok(hwnd.0 as isize));

        let mut msg = MSG::default();
        unsafe {
            while GetMessageW(&mut msg, HWND::default(), 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    unsafe fn get_window_state<'a>(hwnd: HWND) -> Option<&'a mut WindowState> {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WindowState;
        if ptr.is_null() {
            None
        } else {
            Some(&mut *ptr)
        }
    }

    unsafe extern "system" fn tray_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == WM_CREATE {
            let cs = &*(lparam.0 as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
            return LRESULT(0);
        }

        if msg == WM_APP_UPDATE_STATUS {
            if let Some(state) = get_window_state(hwnd) {
                add_or_update_notify_icon(hwnd, state, true);
            }
            return LRESULT(0);
        }

        if msg == WM_APP_NOTIFY {
            if let Some(state) = get_window_state(hwnd) {
                show_pending_notification(hwnd, state);
            }
            return LRESULT(0);
        }

        if msg == WM_APP_SHUTDOWN {
            let _ = DestroyWindow(hwnd);
            return LRESULT(0);
        }

        if msg == WM_TRAY_CALLBACK {
            let event = (lparam.0 as u32) & 0xFFFF;
            if event == WM_RBUTTONUP || event == WM_CONTEXTMENU || event == WM_LBUTTONUP {
                if let Some(state) = get_window_state(hwnd) {
                    show_context_menu(hwnd, state);
                }
            }
            return LRESULT(0);
        }

        if msg == WM_COMMAND {
            let cmd_id = wparam.0 & 0xFFFF;
            if let Some(state) = get_window_state(hwnd) {
                let cmd = match cmd_id {
                    CMD_CLAIM_NOW => Some(TrayCommand::ClaimNow),
                    CMD_RELEASE_NOW => Some(TrayCommand::ReleaseNow),
                    CMD_TOGGLE_AUTO_SWITCH => Some(TrayCommand::ToggleAutoSwitch),
                    CMD_TOGGLE_AUTO_RETURN => Some(TrayCommand::ToggleAutoReturn),
                    CMD_TOGGLE_IGNORE_WIN_NOTIFS => {
                        Some(TrayCommand::ToggleIgnoreWindowsNotifications)
                    }
                    CMD_TOGGLE_NOTIFICATIONS => Some(TrayCommand::ToggleNotifications),
                    CMD_TOGGLE_RUN_AT_LOGON => Some(TrayCommand::ToggleRunAtLogon),
                    CMD_QUIT => Some(TrayCommand::Quit),
                    _ => None,
                };
                if let Some(c) = cmd {
                    let _ = state.cmd_tx.send(c);
                }
            }
            return LRESULT(0);
        }

        if msg == WM_DESTROY {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WindowState;
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            if !ptr.is_null() {
                let state = Box::from_raw(ptr);
                if state.icon_added {
                    remove_notify_icon(hwnd);
                }
                drop(state);
            }
            PostQuitMessage(0);
            return LRESULT(0);
        }

        if let Some(state) = get_window_state(hwnd) {
            if state.taskbar_created_msg != 0 && msg == state.taskbar_created_msg {
                state.icon_added = false;
                add_or_update_notify_icon(hwnd, state, false);
                return LRESULT(0);
            }
        }

        DefWindowProcW(hwnd, msg, wparam, lparam)
    }

    unsafe fn add_or_update_notify_icon(hwnd: HWND, state: &mut WindowState, modify_if_added: bool) {
        let snapshot = state
            .status
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();

        let mut nid = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_ICON_ID,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_TRAY_CALLBACK,
            hIcon: state.icons.for_state(snapshot.icon_state),
            ..Default::default()
        };

        let tooltip = format_tooltip(&snapshot);
        write_wide_fixed(&tooltip, &mut nid.szTip);

        if modify_if_added && state.icon_added {
            let ok = Shell_NotifyIconW(NIM_MODIFY, &nid).as_bool();
            if !ok {
                state.icon_added = Shell_NotifyIconW(NIM_ADD, &nid).as_bool();
            }
        } else {
            state.icon_added = Shell_NotifyIconW(NIM_ADD, &nid).as_bool();
        }
    }

    unsafe fn show_pending_notification(hwnd: HWND, state: &mut WindowState) {
        if !state.icon_added {
            return;
        }
        let pending = state
            .pending_notification
            .lock()
            .ok()
            .and_then(|mut g| g.take());
        let Some((title, body)) = pending else {
            return;
        };

        let mut nid = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_ICON_ID,
            uFlags: NIF_INFO,
            dwInfoFlags: NIIF_INFO | NIIF_NOSOUND,
            ..Default::default()
        };
        write_wide_fixed(&title, &mut nid.szInfoTitle);
        write_wide_fixed(&body, &mut nid.szInfo);
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }

    unsafe fn remove_notify_icon(hwnd: HWND) {
        let nid = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_ICON_ID,
            ..Default::default()
        };
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }

    unsafe fn show_context_menu(hwnd: HWND, state: &WindowState) {
        let snapshot = state
            .status
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();

        let Ok(menu) = CreatePopupMenu() else {
            return;
        };

        let status_line = to_wide(&format_status_line(&snapshot));
        let battery_line = to_wide(&format_battery_line(&snapshot));
        let claim_label = to_wide("Claim to Windows Now");
        let release_label = to_wide("Release to iPhone");
        let auto_switch_label = to_wide("Auto-Switch Enabled");
        let auto_return_label = to_wide("Auto-Return When iPhone Stops");
        let ignore_win_notif_label = to_wide("Ignore Windows Notification Sounds");
        let notif_label = to_wide("Show Switch Notifications");
        let logon_label = to_wide("Start at Windows Logon");
        let quit_label = to_wide("Quit AirBridge");

        let _ = AppendMenuW(
            menu,
            MF_STRING | MF_GRAYED,
            CMD_STATUS_HEADER,
            PCWSTR(status_line.as_ptr()),
        );
        let _ = AppendMenuW(
            menu,
            MF_STRING | MF_GRAYED,
            CMD_BATTERY_HEADER,
            PCWSTR(battery_line.as_ptr()),
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());

        let action_flags = if snapshot.connected {
            MF_STRING
        } else {
            MF_STRING | MF_GRAYED
        };
        let _ = AppendMenuW(
            menu,
            action_flags,
            CMD_CLAIM_NOW,
            PCWSTR(claim_label.as_ptr()),
        );
        let _ = AppendMenuW(
            menu,
            action_flags,
            CMD_RELEASE_NOW,
            PCWSTR(release_label.as_ptr()),
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());

        let auto_switch_flags = MF_STRING
            | if snapshot.auto_switch {
                MF_CHECKED
            } else {
                MF_UNCHECKED
            };
        let _ = AppendMenuW(
            menu,
            auto_switch_flags,
            CMD_TOGGLE_AUTO_SWITCH,
            PCWSTR(auto_switch_label.as_ptr()),
        );

        let auto_return_flags = MF_STRING
            | if snapshot.auto_return {
                MF_CHECKED
            } else {
                MF_UNCHECKED
            };
        let _ = AppendMenuW(
            menu,
            auto_return_flags,
            CMD_TOGGLE_AUTO_RETURN,
            PCWSTR(auto_return_label.as_ptr()),
        );

        let ignore_win_notif_flags = MF_STRING
            | if snapshot.ignore_windows_notifications {
                MF_CHECKED
            } else {
                MF_UNCHECKED
            };
        let _ = AppendMenuW(
            menu,
            ignore_win_notif_flags,
            CMD_TOGGLE_IGNORE_WIN_NOTIFS,
            PCWSTR(ignore_win_notif_label.as_ptr()),
        );

        let notif_flags = MF_STRING
            | if snapshot.notifications_enabled {
                MF_CHECKED
            } else {
                MF_UNCHECKED
            };
        let _ = AppendMenuW(
            menu,
            notif_flags,
            CMD_TOGGLE_NOTIFICATIONS,
            PCWSTR(notif_label.as_ptr()),
        );

        let logon_flags = MF_STRING
            | if snapshot.run_at_logon {
                MF_CHECKED
            } else {
                MF_UNCHECKED
            };
        let _ = AppendMenuW(
            menu,
            logon_flags,
            CMD_TOGGLE_RUN_AT_LOGON,
            PCWSTR(logon_label.as_ptr()),
        );

        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, CMD_QUIT, PCWSTR(quit_label.as_ptr()));

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        // Required per MSDN so clicking outside the popup dismisses it cleanly.
        let _ = SetForegroundWindow(hwnd);
        let _ = TrackPopupMenu(
            menu,
            TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            0,
            hwnd,
            None,
        );
        let _ = DestroyMenu(menu);
    }

    fn create_hicon(state: TrayIconState) -> Result<HICON, String> {
        let pixels = render_icon_bgra(state);

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: 16,
                biHeight: -16, // top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        unsafe {
            let hdc = GetDC(HWND::default());
            let mut bits_ptr: *mut c_void = null_mut();
            let color_bmp: HBITMAP = CreateDIBSection(
                hdc,
                &bmi,
                DIB_RGB_COLORS,
                &mut bits_ptr,
                None,
                0,
            )
            .map_err(|e| format!("CreateDIBSection failed: {:?}", e))?;
            let _ = ReleaseDC(HWND::default(), hdc);

            if bits_ptr.is_null() {
                let _ = DeleteObject(HGDIOBJ::from(color_bmp));
                return Err("CreateDIBSection returned null pixel buffer".to_string());
            }

            std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits_ptr as *mut u8, pixels.len());

            // 1bpp mask bitmap (all zeroes; per-pixel alpha in 32bpp color bitmap controls transparency)
            let mask_bits = [0u8; 16 * 4];
            let mask_bmp: HBITMAP = CreateBitmap(
                16,
                16,
                1,
                1,
                Some(mask_bits.as_ptr() as *const c_void),
            );

            let icon_info = ICONINFO {
                fIcon: true.into(),
                xHotspot: 0,
                yHotspot: 0,
                hbmMask: mask_bmp,
                hbmColor: color_bmp,
            };

            let hicon_res = CreateIconIndirect(&icon_info);

            let _ = DeleteObject(HGDIOBJ::from(color_bmp));
            let _ = DeleteObject(HGDIOBJ::from(mask_bmp));

            hicon_res.map_err(|e| format!("CreateIconIndirect failed: {:?}", e))
        }
    }

    pub fn reg_is_run_at_logon_enabled() -> bool {
        let subkey = to_wide(RUN_SUBKEY);
        let value_name = to_wide(RUN_VALUE_NAME);
        unsafe {
            let mut hkey = HKEY::default();
            let rc = RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey.as_ptr()),
                0,
                KEY_READ,
                &mut hkey,
            );
            if rc != ERROR_SUCCESS {
                return false;
            }
            let mut size = 0u32;
            let qrc = RegQueryValueExW(
                hkey,
                PCWSTR(value_name.as_ptr()),
                None,
                None,
                None,
                Some(&mut size),
            );
            let _ = RegCloseKey(hkey);
            qrc == ERROR_SUCCESS && size > 2
        }
    }

    pub fn reg_set_run_at_logon(enabled: bool) -> Result<(), String> {
        let subkey = to_wide(RUN_SUBKEY);
        let value_name = to_wide(RUN_VALUE_NAME);

        unsafe {
            let mut hkey = HKEY::default();
            let rc = RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey.as_ptr()),
                0,
                KEY_WRITE,
                &mut hkey,
            );
            if rc != ERROR_SUCCESS {
                return Err(format!("RegOpenKeyExW failed: {:?}", rc));
            }

            let res = if enabled {
                let exe_path = std::env::current_exe()
                    .map_err(|e| format!("Failed to locate current executable: {}", e))?;
                let quoted = format!("\"{}\"", exe_path.display());
                let wide = to_wide(&quoted);
                let byte_slice = std::slice::from_raw_parts(
                    wide.as_ptr() as *const u8,
                    wide.len() * size_of::<u16>(),
                );
                let wrc = RegSetValueExW(
                    hkey,
                    PCWSTR(value_name.as_ptr()),
                    0,
                    REG_SZ,
                    Some(byte_slice),
                );
                if wrc == ERROR_SUCCESS {
                    Ok(())
                } else {
                    Err(format!("RegSetValueExW failed: {:?}", wrc))
                }
            } else {
                let drc = RegDeleteValueW(hkey, PCWSTR(value_name.as_ptr()));
                if drc == ERROR_SUCCESS || drc == ERROR_FILE_NOT_FOUND {
                    Ok(())
                } else {
                    Err(format!("RegDeleteValueW failed: {:?}", drc))
                }
            };

            let _ = RegCloseKey(hkey);
            res
        }
    }

    pub fn reg_get_bool_default_true(name: &str) -> bool {
        let subkey = to_wide(SETTINGS_SUBKEY);
        let value_name = to_wide(name);
        unsafe {
            let mut hkey = HKEY::default();
            let rc = RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey.as_ptr()),
                0,
                KEY_READ,
                &mut hkey,
            );
            if rc != ERROR_SUCCESS {
                return true;
            }
            let mut value = 1u32;
            let mut size = size_of::<u32>() as u32;
            let qrc = RegQueryValueExW(
                hkey,
                PCWSTR(value_name.as_ptr()),
                None,
                None,
                Some(&mut value as *mut u32 as *mut u8),
                Some(&mut size),
            );
            let _ = RegCloseKey(hkey);
            if qrc == ERROR_SUCCESS && size == size_of::<u32>() as u32 {
                value != 0
            } else {
                true
            }
        }
    }

    pub fn reg_set_bool(name: &str, enabled: bool) -> Result<(), String> {
        let subkey = to_wide(SETTINGS_SUBKEY);
        let value_name = to_wide(name);

        unsafe {
            let mut hkey = HKEY::default();
            let rc = RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey.as_ptr()),
                0,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE,
                None,
                &mut hkey,
                None,
            );
            if rc != ERROR_SUCCESS {
                return Err(format!("RegCreateKeyExW failed: {:?}", rc));
            }
            let data: u32 = if enabled { 1 } else { 0 };
            let byte_slice =
                std::slice::from_raw_parts(&data as *const u32 as *const u8, size_of::<u32>());
            let wrc = RegSetValueExW(
                hkey,
                PCWSTR(value_name.as_ptr()),
                0,
                REG_DWORD,
                Some(byte_slice),
            );
            let _ = RegCloseKey(hkey);
            if wrc == ERROR_SUCCESS {
                Ok(())
            } else {
                Err(format!("RegSetValueExW failed: {:?}", wrc))
            }
        }
    }

    pub fn reg_is_notifications_enabled() -> bool {
        reg_get_bool_default_true(NOTIFICATIONS_VALUE_NAME)
    }

    pub fn reg_set_notifications_enabled(enabled: bool) -> Result<(), String> {
        reg_set_bool(NOTIFICATIONS_VALUE_NAME, enabled)
    }

    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn write_wide_fixed(s: &str, dest: &mut [u16]) {
        dest.fill(0);
        if dest.is_empty() {
            return;
        }
        let max_chars = dest.len() - 1;
        for (i, unit) in s.encode_utf16().take(max_chars).enumerate() {
            dest[i] = unit;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tooltip_respects_127_utf16_limit() {
        let status = TrayStatus {
            connected: true,
            owner_label: "A".repeat(200),
            battery_summary: "L 100% | R 100% | Case 100%".to_string(),
            ..Default::default()
        };
        let tip = format_tooltip(&status);
        assert!(tip.encode_utf16().count() <= 127);
        assert!(tip.starts_with("AirBridge - Connected ("));
    }

    #[test]
    fn status_and_battery_lines_format_cleanly() {
        let connected = TrayStatus {
            connected: true,
            owner_label: "Windows".to_string(),
            battery_summary: "L 80% | R 75% | Case 100%".to_string(),
            ..Default::default()
        };
        assert_eq!(format_status_line(&connected), "AirBridge: Connected - Windows");
        assert_eq!(
            format_battery_line(&connected),
            "Battery: L 80% | R 75% | Case 100%"
        );

        let disconnected = TrayStatus::default();
        assert_eq!(format_status_line(&disconnected), "AirBridge: Disconnected");
    }

    #[test]
    fn icon_colors_are_distinct_across_states() {
        let win = icon_rgb_for_state(TrayIconState::WindowsActive);
        let peer = icon_rgb_for_state(TrayIconState::PeerActive);
        let idle = icon_rgb_for_state(TrayIconState::Idle);
        let disc = icon_rgb_for_state(TrayIconState::Disconnected);
        assert_ne!(win, peer);
        assert_ne!(win, idle);
        assert_ne!(win, disc);
        assert_ne!(peer, disc);
    }

    #[test]
    fn rendered_icon_has_transparent_corners_and_opaque_center() {
        let buf = render_icon_bgra(TrayIconState::WindowsActive);
        // Corner (0,0) must be transparent
        assert_eq!(buf[3], 0);
        // Center (8,8) must be opaque
        let center_alpha = buf[(8 * 16 + 8) * 4 + 3];
        assert_eq!(center_alpha, 0xFF);
    }

    #[test]
    fn notifications_enabled_by_default_and_formatted_safely() {
        assert!(TrayStatus::default().notifications_enabled);
        assert!(TrayStatus::default().ignore_windows_notifications);
        let (title, body) = format_switch_notification("Windows");
        assert_eq!(title, "AirBridge");
        assert_eq!(body, "Switched audio to Windows");

        let long_owner = "P".repeat(400);
        let (t2, b2) = format_switch_notification(&long_owner);
        assert!(t2.encode_utf16().count() <= 63);
        assert!(b2.encode_utf16().count() <= 255);
    }
}
