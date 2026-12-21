//! Windows 11 WASAPI audio activity monitoring and AirPods A2DP endpoint management.
//!
//! Strict A2DP output only:
//! - Only enumerates and inspects active playback (`eRender`) endpoints.
//! - Filters out all Hands-Free / Headset endpoints so HFP/SCO microphone mode is never triggered.
//! - Only updates default playback roles (`eMultimedia` and `eConsole`) when setting AirPods A2DP
//!   as the default output device.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Peak audio level above which playback is considered active.
pub const AUDIO_ACTIVE_PEAK_THRESHOLD: f32 = 0.0005;

/// Default polling interval used by [`AudioMonitor::start`].
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(200);

/// Periodic refresh interval so subscribers still receive updates even when state is steady.
const PERIODIC_REFRESH_INTERVAL: Duration = Duration::from_secs(2);

/// Minimum peak delta while active to trigger an immediate change notification.
const ACTIVE_PEAK_CHANGE_DELTA: f32 = 0.05;

/// Identifying metadata for an active Windows render endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EndpointInfo {
    /// Windows MMDevice endpoint identifier (e.g. `{0.0.0.00000000}.{...}`).
    pub id: String,
    /// Human-readable `PKEY_Device_FriendlyName` string.
    pub friendly_name: String,
}

/// Snapshot of Windows playback activity and AirPods A2DP routing status.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioActivity {
    /// `true` when peak render level exceeds [`AUDIO_ACTIVE_PEAK_THRESHOLD`].
    pub active: bool,
    /// Highest instantaneous peak meter value in `[0.0, 1.0]` across the default
    /// multimedia render endpoint (and the AirPods A2DP render endpoint if different).
    pub peak: f32,
    /// Best-effort short name of an application with an active WASAPI render session.
    pub active_app: Option<String>,
    /// Active AirPods A2DP stereo render endpoint, if currently connected and active.
    pub airpods_endpoint: Option<EndpointInfo>,
    /// `true` when the current default multimedia render endpoint is the AirPods A2DP endpoint.
    pub airpods_is_default: bool,
}

impl Default for AudioActivity {
    fn default() -> Self {
        Self {
            active: false,
            peak: 0.0,
            active_app: None,
            airpods_endpoint: None,
            airpods_is_default: false,
        }
    }
}

/// Returns `true` if a render endpoint friendly name identifies an AirPods A2DP stereo output
/// rather than a Hands-Free / Headset profile endpoint.
///
/// Accepts names containing `"AirPods"` (case-insensitive) that do NOT contain
/// `"Hands-Free"`, `"Hands Free"`, `"Headset"`, or `"AG Audio"` (case-insensitive).
pub fn is_airpods_a2dp_name(name: &str) -> bool {
    let lower = name.to_lowercase();
    lower.contains("airpods")
        && !lower.contains("hands-free")
        && !lower.contains("hands free")
        && !lower.contains("headset")
        && !lower.contains("ag audio")
}

/// Returns `true` when an active WASAPI render session name corresponds to a Windows
/// system/notification sound host rather than user media playback.
pub fn is_notification_sound_app(app: Option<&str>) -> bool {
    let Some(name) = app else {
        return false;
    };
    let lower = name.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "system sounds"
            | "shellexperiencehost"
            | "startmenuexperiencehost"
            | "searchhost"
            | "runtimebroker"
            | "lockapp"
            | "textinputhost"
            | "systemsettings"
            | "wermgr"
            | "consent"
    )
}

/// Returns `true` when two [`AudioActivity`] snapshots differ meaningfully enough
/// to emit an immediate update from [`AudioMonitor`].
fn activity_changed(prev: &AudioActivity, curr: &AudioActivity) -> bool {
    prev.active != curr.active
        || prev.active_app != curr.active_app
        || prev.airpods_endpoint != curr.airpods_endpoint
        || prev.airpods_is_default != curr.airpods_is_default
        || (curr.active && (curr.peak - prev.peak).abs() >= ACTIVE_PEAK_CHANGE_DELTA)
}

/// Extracts a concise application name from a full executable path.
#[cfg_attr(not(windows), allow(dead_code))]
fn clean_app_name_from_path(path: &str) -> Option<String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return None;
    }
    let file_name = trimmed.rsplit(['\\', '/']).next()?.trim();
    if file_name.is_empty() {
        return None;
    }
    let stem = if file_name.len() > 4 && file_name[file_name.len() - 4..].eq_ignore_ascii_case(".exe")
    {
        &file_name[..file_name.len() - 4]
    } else {
        file_name
    };
    let stem = stem.trim();
    if stem.is_empty() {
        None
    } else {
        Some(stem.to_string())
    }
}

/// Filters out empty or indirect resource strings (`@...`) returned by WASAPI `GetDisplayName`.
#[cfg_attr(not(windows), allow(dead_code))]
fn clean_session_display_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with('@') {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Background monitor that polls [`probe_audio_activity`] every 200ms and sends
/// [`AudioActivity`] snapshots on state change or periodically.
///
/// Dropping `AudioMonitor` signals the background thread to exit and joins it cleanly.
pub struct AudioMonitor {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl AudioMonitor {
    /// Spawns the background audio monitor polling every 200ms.
    pub fn start(tx: mpsc::Sender<AudioActivity>) -> Self {
        Self::start_with_interval(tx, DEFAULT_POLL_INTERVAL)
    }

    /// Spawns the background audio monitor with a custom polling interval.
    pub fn start_with_interval(tx: mpsc::Sender<AudioActivity>, poll_interval: Duration) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let interval = if poll_interval.is_zero() {
            DEFAULT_POLL_INTERVAL
        } else {
            poll_interval
        };

        let handle = thread::Builder::new()
            .name("airbridge-audio".to_string())
            .spawn(move || {
                #[cfg(windows)]
                let _com = win_impl::ComGuard::init_mta();

                let mut last_sent: Option<AudioActivity> = None;
                let mut last_sent_at = Instant::now();

                while !stop_flag.load(Ordering::Relaxed) {
                    #[cfg(windows)]
                    let sample = if _com.is_some() {
                        win_impl::probe_audio_activity_in_com()
                    } else {
                        AudioActivity::default()
                    };
                    #[cfg(not(windows))]
                    let sample = probe_audio_activity();

                    let should_send = match &last_sent {
                        None => true,
                        Some(prev) => {
                            activity_changed(prev, &sample)
                                || last_sent_at.elapsed() >= PERIODIC_REFRESH_INTERVAL
                        }
                    };

                    if should_send {
                        if tx.send(sample.clone()).is_err() {
                            break;
                        }
                        last_sent = Some(sample);
                        last_sent_at = Instant::now();
                    }

                    // Sleep in small increments so stop/Drop joins quickly.
                    let deadline = Instant::now() + interval;
                    while !stop_flag.load(Ordering::Relaxed) {
                        let now = Instant::now();
                        if now >= deadline {
                            break;
                        }
                        let remaining = deadline.saturating_duration_since(now);
                        thread::sleep(remaining.min(Duration::from_millis(50)));
                    }
                }
            })
            .ok();

        Self { stop, handle }
    }

    /// Signals the background monitor thread to stop and waits for it to exit.
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for AudioMonitor {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Probes current Windows WASAPI render endpoints, peak output meter level, and active render
/// audio session application name.
///
/// Safe to call from any thread; initializes and cleans up COM automatically and never panics
/// on COM or Win32 errors.
pub fn probe_audio_activity() -> AudioActivity {
    #[cfg(windows)]
    {
        win_impl::probe_audio_activity()
    }
    #[cfg(not(windows))]
    {
        AudioActivity::default()
    }
}

/// Best-effort ensures the active AirPods A2DP stereo render endpoint is selected as the default
/// Windows multimedia and console playback device.
///
/// - Never touches communication roles or recording endpoints.
/// - Returns `true` if the AirPods A2DP endpoint is already the default playback endpoint or was
///   successfully set as default.
/// - Returns `false` gracefully if no active AirPods A2DP endpoint is found or if `IPolicyConfig`
///   fails.
pub fn ensure_airpods_a2dp_default() -> bool {
    #[cfg(windows)]
    {
        win_impl::ensure_airpods_a2dp_default()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

#[cfg(windows)]
mod win_impl {
    use super::{
        clean_app_name_from_path, clean_session_display_name, is_airpods_a2dp_name, AudioActivity,
        EndpointInfo, AUDIO_ACTIVE_PEAK_THRESHOLD,
    };
    use std::ffi::c_void;
    use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
    use windows::Win32::Foundation::{
        CloseHandle, HANDLE, RPC_E_CHANGED_MODE, S_FALSE, S_OK,
    };
    use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
    use windows::Win32::Media::Audio::{
        eConsole, eMultimedia, eRender, AudioSessionStateActive, IAudioSessionControl2,
        IAudioSessionManager2, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator,
        DEVICE_STATE_ACTIVE,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
        COINIT_MULTITHREADED, STGM_READ,
    };
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows_core::{Interface, PCWSTR, PWSTR};

    #[allow(
        dead_code,
        non_snake_case,
        non_camel_case_types,
        clippy::too_many_arguments
    )]
    mod policy_config {
        use std::ffi::c_void;
        use windows::Win32::Media::Audio::ERole;
        use windows_core::{interface, IUnknown, IUnknown_Vtbl, GUID, HRESULT, PCWSTR};

        pub const CLSID_POLICY_CONFIG_CLIENT: GUID =
            GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);

        #[interface("f8679f50-850a-41cf-9c72-430f290290c8")]
        pub unsafe trait IPolicyConfig: IUnknown {
            fn GetMixFormat(&self, device_id: PCWSTR, format: *mut *mut c_void) -> HRESULT;
            fn GetDeviceFormat(
                &self,
                device_id: PCWSTR,
                default: i32,
                format: *mut *mut c_void,
            ) -> HRESULT;
            fn ResetDeviceFormat(&self, device_id: PCWSTR) -> HRESULT;
            fn SetDeviceFormat(
                &self,
                device_id: PCWSTR,
                endpoint_format: *mut c_void,
                mix_format: *mut c_void,
            ) -> HRESULT;
            fn GetProcessingPeriod(
                &self,
                device_id: PCWSTR,
                default: i32,
                default_period: *mut i64,
                min_period: *mut i64,
            ) -> HRESULT;
            fn SetProcessingPeriod(&self, device_id: PCWSTR, period: *mut i64) -> HRESULT;
            fn GetShareMode(&self, device_id: PCWSTR, mode: *mut c_void) -> HRESULT;
            fn SetShareMode(&self, device_id: PCWSTR, mode: *mut c_void) -> HRESULT;
            fn GetPropertyValue(
                &self,
                device_id: PCWSTR,
                fx_store: i32,
                key: *const c_void,
                prop: *mut c_void,
            ) -> HRESULT;
            fn SetPropertyValue(
                &self,
                device_id: PCWSTR,
                fx_store: i32,
                key: *const c_void,
                prop: *mut c_void,
            ) -> HRESULT;
            fn SetDefaultEndpoint(&self, device_id: PCWSTR, role: ERole) -> HRESULT;
            fn SetEndpointVisibility(&self, device_id: PCWSTR, visible: i32) -> HRESULT;
        }

        pub unsafe fn set_default_endpoint(
            policy: &IPolicyConfig,
            device_id: PCWSTR,
            role: ERole,
        ) -> HRESULT {
            policy.SetDefaultEndpoint(device_id, role)
        }
    }

    /// Per-thread RAII COM initializer.
    ///
    /// Declare this BEFORE any COM interface locals so that all COM pointers are released
    /// before `CoUninitialize` executes.
    pub(super) struct ComGuard {
        should_uninit: bool,
    }

    impl ComGuard {
        pub(super) fn init_mta() -> Option<Self> {
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            if hr == S_OK || hr == S_FALSE {
                Some(Self {
                    should_uninit: true,
                })
            } else if hr == RPC_E_CHANGED_MODE {
                // COM is already initialized on this thread (e.g. STA on a UI thread).
                // WASAPI calls still work, and we must not uninitialize the caller's apartment.
                Some(Self {
                    should_uninit: false,
                })
            } else {
                None
            }
        }
    }

    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.should_uninit {
                unsafe { CoUninitialize() };
            }
        }
    }

    struct HandleGuard(HANDLE);

    impl Drop for HandleGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
    }

    unsafe fn pwstr_to_string_and_free(pwstr: PWSTR) -> Option<String> {
        if pwstr.is_null() {
            return None;
        }
        let text = pwstr.to_string().ok();
        CoTaskMemFree(Some(pwstr.0 as *const c_void));
        text
    }

    fn get_device_id(device: &IMMDevice) -> Option<String> {
        unsafe {
            let raw = device.GetId().ok()?;
            pwstr_to_string_and_free(raw)
        }
    }

    fn get_device_friendly_name(device: &IMMDevice) -> Option<String> {
        unsafe {
            let store = device.OpenPropertyStore(STGM_READ).ok()?;
            let prop = store.GetValue(&PKEY_Device_FriendlyName).ok()?;
            let name = prop.to_string();
            if name.is_empty() {
                None
            } else {
                Some(name)
            }
        }
    }

    /// Finds the active AirPods A2DP stereo render (`eRender`) endpoint.
    fn find_airpods_a2dp_device(
        enumerator: &IMMDeviceEnumerator,
    ) -> Option<(IMMDevice, EndpointInfo)> {
        let collection = unsafe {
            enumerator
                .EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)
                .ok()?
        };
        let count = unsafe { collection.GetCount().ok()? };

        let mut best: Option<(IMMDevice, EndpointInfo)> = None;
        for idx in 0..count {
            let Ok(device) = (unsafe { collection.Item(idx) }) else {
                continue;
            };
            let Some(friendly_name) = get_device_friendly_name(&device) else {
                continue;
            };
            if !is_airpods_a2dp_name(&friendly_name) {
                continue;
            }
            let Some(id) = get_device_id(&device) else {
                continue;
            };
            let is_headphones = friendly_name.to_lowercase().starts_with("headphones");
            let info = EndpointInfo { id, friendly_name };
            if is_headphones {
                return Some((device, info));
            }
            if best.is_none() {
                best = Some((device, info));
            }
        }
        best
    }

    fn read_endpoint_peak(device: &IMMDevice) -> f32 {
        unsafe {
            let Ok(meter) = device.Activate::<IAudioMeterInformation>(CLSCTX_ALL, None) else {
                return 0.0;
            };
            match meter.GetPeakValue() {
                Ok(val) if val.is_finite() && val >= 0.0 => val,
                _ => 0.0,
            }
        }
    }

    fn process_name_from_pid(pid: u32) -> Option<String> {
        if pid == 0 {
            return None;
        }
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
            let _guard = HandleGuard(handle);
            let mut buf = vec![0u16; 512];
            let mut size = buf.len() as u32;
            QueryFullProcessImageNameW(
                handle,
                PROCESS_NAME_WIN32,
                PWSTR(buf.as_mut_ptr()),
                &mut size,
            )
            .ok()?;
            let len = (size as usize).min(buf.len());
            let path = String::from_utf16_lossy(&buf[..len]);
            clean_app_name_from_path(&path)
        }
    }

    fn find_active_session_app(device: &IMMDevice) -> Option<String> {
        unsafe {
            let manager = device
                .Activate::<IAudioSessionManager2>(CLSCTX_ALL, None)
                .ok()?;
            let enumerator = manager.GetSessionEnumerator().ok()?;
            let count = enumerator.GetCount().ok()?;

            let mut system_sounds_fallback: Option<String> = None;
            for idx in 0..count {
                let Ok(control) = enumerator.GetSession(idx) else {
                    continue;
                };
                if control.GetState().ok() != Some(AudioSessionStateActive) {
                    continue;
                }

                if let Ok(control2) = control.cast::<IAudioSessionControl2>() {
                    if control2.IsSystemSoundsSession() == S_OK {
                        if system_sounds_fallback.is_none() {
                            system_sounds_fallback = Some("System Sounds".to_string());
                        }
                        continue;
                    }
                    if let Ok(pid) = control2.GetProcessId() {
                        if let Some(app) = process_name_from_pid(pid) {
                            return Some(app);
                        }
                    }
                }

                if let Ok(raw_name) = control.GetDisplayName() {
                    if let Some(display) = pwstr_to_string_and_free(raw_name) {
                        if let Some(cleaned) = clean_session_display_name(&display) {
                            return Some(cleaned);
                        }
                    }
                }
            }
            system_sounds_fallback
        }
    }

    pub(super) fn probe_audio_activity() -> AudioActivity {
        let _com = match ComGuard::init_mta() {
            Some(guard) => guard,
            None => return AudioActivity::default(),
        };
        probe_audio_activity_in_com()
    }

    pub(super) fn probe_audio_activity_in_com() -> AudioActivity {
        let enumerator: IMMDeviceEnumerator =
            match unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) } {
                Ok(e) => e,
                Err(_) => return AudioActivity::default(),
            };

        let airpods = find_airpods_a2dp_device(&enumerator);
        let default_device = unsafe {
            enumerator
                .GetDefaultAudioEndpoint(eRender, eMultimedia)
                .ok()
        };
        let default_id = default_device.as_ref().and_then(get_device_id);

        let airpods_is_default = match (&airpods, &default_id) {
            (Some((_, info)), Some(def_id)) => info.id.eq_ignore_ascii_case(def_id),
            _ => false,
        };

        let default_peak = default_device
            .as_ref()
            .map(read_endpoint_peak)
            .unwrap_or(0.0);
        let airpods_peak = if !airpods_is_default {
            airpods
                .as_ref()
                .map(|(dev, _)| read_endpoint_peak(dev))
                .unwrap_or(0.0)
        } else {
            0.0
        };

        let peak = default_peak.max(airpods_peak);
        let active = peak > AUDIO_ACTIVE_PEAK_THRESHOLD;

        let active_app = if !airpods_is_default && airpods_peak > default_peak {
            airpods
                .as_ref()
                .and_then(|(dev, _)| find_active_session_app(dev))
                .or_else(|| default_device.as_ref().and_then(find_active_session_app))
        } else {
            default_device
                .as_ref()
                .and_then(find_active_session_app)
                .or_else(|| {
                    if !airpods_is_default {
                        airpods
                            .as_ref()
                            .and_then(|(dev, _)| find_active_session_app(dev))
                    } else {
                        None
                    }
                })
        };

        let airpods_endpoint = airpods.map(|(_, info)| info);

        AudioActivity {
            active,
            peak,
            active_app,
            airpods_endpoint,
            airpods_is_default,
        }
    }

    pub(super) fn ensure_airpods_a2dp_default() -> bool {
        let _com = match ComGuard::init_mta() {
            Some(guard) => guard,
            None => return false,
        };

        let enumerator: IMMDeviceEnumerator =
            match unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) } {
                Ok(e) => e,
                Err(_) => return false,
            };

        let Some((_, airpods_info)) = find_airpods_a2dp_device(&enumerator) else {
            return false;
        };

        let default_multimedia_id = unsafe {
            enumerator
                .GetDefaultAudioEndpoint(eRender, eMultimedia)
                .ok()
        }
        .and_then(|d| get_device_id(&d));
        let default_console_id = unsafe {
            enumerator
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .ok()
        }
        .and_then(|d| get_device_id(&d));

        let multimedia_matches = default_multimedia_id
            .as_deref()
            .is_some_and(|id| id.eq_ignore_ascii_case(&airpods_info.id));
        let console_matches = default_console_id
            .as_deref()
            .is_some_and(|id| id.eq_ignore_ascii_case(&airpods_info.id));

        if multimedia_matches && console_matches {
            return true;
        }

        let policy: policy_config::IPolicyConfig = match unsafe {
            CoCreateInstance(
                &policy_config::CLSID_POLICY_CONFIG_CLIENT,
                None,
                CLSCTX_ALL,
            )
        } {
            Ok(p) => p,
            Err(_) => return false,
        };

        let wide_id: Vec<u16> = airpods_info
            .id
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let pcwstr = PCWSTR(wide_id.as_ptr());

        // Set ONLY playback roles (eMultimedia and eConsole) — never communication roles.
        let multimedia_ok = if multimedia_matches {
            true
        } else {
            unsafe { policy_config::set_default_endpoint(&policy, pcwstr, eMultimedia) }.is_ok()
        };
        let console_ok = if console_matches {
            true
        } else {
            unsafe { policy_config::set_default_endpoint(&policy, pcwstr, eConsole) }.is_ok()
        };

        multimedia_ok && console_ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn airpods_a2dp_name_accepts_known_a2dp_and_rejects_hfp() {
        // Common Windows 11 endpoints (curly apostrophe U+2019).
        assert!(is_airpods_a2dp_name(
            "Headphones (Alex\u{2019}s AirPods Pro - Find My)"
        ));
        assert!(!is_airpods_a2dp_name(
            "Headset (Alex\u{2019}s AirPods Pro - Find My Hands-Free)"
        ));
        assert!(!is_airpods_a2dp_name(
            "Headset (Alex\u{2019}s AirPods Pro - Find My)"
        ));

        // ASCII apostrophe variants and other common naming patterns.
        assert!(is_airpods_a2dp_name(
            "Headphones (Alex's AirPods Pro - Find My)"
        ));
        assert!(is_airpods_a2dp_name("Headphones (AirPods Pro Stereo)"));
        assert!(is_airpods_a2dp_name("AIRPODS MAX"));

        // Must reject Hands-Free / Headset / AG Audio / non-AirPods devices.
        assert!(!is_airpods_a2dp_name(
            "Headset (Alex's AirPods Pro - Find My Hands-Free)"
        ));
        assert!(!is_airpods_a2dp_name(
            "Headphones (AirPods Pro Hands-Free AG Audio)"
        ));
        assert!(!is_airpods_a2dp_name("AirPods Pro Hands Free"));
        assert!(!is_airpods_a2dp_name("AirPods Pro AG Audio"));
        assert!(!is_airpods_a2dp_name("HEADSET (AirPods)"));
        assert!(!is_airpods_a2dp_name("Speakers (Realtek(R) Audio)"));
        assert!(!is_airpods_a2dp_name("Headphones (Sony WH-1000XM5)"));
        assert!(!is_airpods_a2dp_name(""));
    }

    #[test]
    fn clean_app_name_extracts_executable_stem() {
        assert_eq!(
            clean_app_name_from_path(r"C:\Program Files\Google\Chrome\Application\chrome.exe"),
            Some("chrome".to_string())
        );
        assert_eq!(
            clean_app_name_from_path(r"C:\Users\user\AppData\Roaming\Spotify\Spotify.EXE"),
            Some("Spotify".to_string())
        );
        assert_eq!(
            clean_app_name_from_path("/usr/bin/player"),
            Some("player".to_string())
        );
        assert_eq!(clean_app_name_from_path(""), None);
        assert_eq!(clean_app_name_from_path(".exe"), Some(".exe".to_string()));
    }

    #[test]
    fn notification_sound_app_detection() {
        assert!(is_notification_sound_app(Some("System Sounds")));
        assert!(is_notification_sound_app(Some("ShellExperienceHost")));
        assert!(is_notification_sound_app(Some("  runtimebroker  ")));
        assert!(!is_notification_sound_app(Some("vivaldi")));
        assert!(!is_notification_sound_app(Some("Spotify")));
        assert!(!is_notification_sound_app(None));
    }

    #[test]
    fn clean_session_display_name_ignores_indirect_resources() {
        assert_eq!(
            clean_session_display_name("Spotify"),
            Some("Spotify".to_string())
        );
        assert_eq!(
            clean_session_display_name("  YouTube Music  "),
            Some("YouTube Music".to_string())
        );
        assert_eq!(
            clean_session_display_name(r"@%SystemRoot%\System32\AudioSrv.Dll,-202"),
            None
        );
        assert_eq!(clean_session_display_name("   "), None);
    }

    #[test]
    fn activity_changed_detects_meaningful_transitions() {
        let base = AudioActivity::default();
        assert!(!activity_changed(&base, &base));

        let mut active = base.clone();
        active.active = true;
        active.peak = 0.25;
        assert!(activity_changed(&base, &active));

        let mut tiny_peak_jitter = active.clone();
        tiny_peak_jitter.peak = 0.26;
        assert!(!activity_changed(&active, &tiny_peak_jitter));

        let mut large_peak_shift = active.clone();
        large_peak_shift.peak = 0.50;
        assert!(activity_changed(&active, &large_peak_shift));

        let mut app_changed = active.clone();
        app_changed.active_app = Some("chrome".to_string());
        assert!(activity_changed(&active, &app_changed));

        let mut default_changed = base.clone();
        default_changed.airpods_is_default = true;
        assert!(activity_changed(&base, &default_changed));
    }

    #[test]
    fn probe_audio_activity_smoke_does_not_panic() {
        let activity = probe_audio_activity();
        assert!(activity.peak.is_finite());
        assert!(activity.peak >= 0.0);
        if let Some(ep) = &activity.airpods_endpoint {
            assert!(is_airpods_a2dp_name(&ep.friendly_name));
            assert!(!ep.id.is_empty());
        }
    }

    #[test]
    fn audio_monitor_emits_initial_snapshot_and_stops_cleanly() {
        let (tx, rx) = mpsc::channel();
        let mut monitor = AudioMonitor::start_with_interval(tx, Duration::from_millis(50));
        let first = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("AudioMonitor should emit an initial AudioActivity snapshot");
        assert!(first.peak.is_finite());
        monitor.stop();
    }
}
