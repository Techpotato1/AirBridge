//! Win32 overlapped L2CAP PSM 0x1001 transport and reconnecting supervisor for AirBridge.

use crate::aap::{self, AapEvent};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[cfg(windows)]
use windows::Win32::Foundation::HANDLE;

/// Device interface GUID exposed by `AirBridgeL2cap.sys`:
/// `{7A8E4B21-9D3C-4F12-A5B6-8C9E01234567}`
#[cfg(windows)]
pub const GUID_DEVINTERFACE_AIRBRIDGE_L2CAP: windows_core::GUID =
    windows_core::GUID::from_u128(0x7a8e4b21_9d3c_4f12_a5b6_8c9e01234567);

const HANDSHAKE_ACK_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_CONNECT_ATTEMPTS: u32 = 3;
const CONNECT_RETRY_BACKOFF: Duration = Duration::from_millis(1500);

#[derive(Debug, Clone)]
pub enum TransportEvent {
    Connected,
    Disconnected(String),
    Packet {
        raw: Vec<u8>,
        event: Option<AapEvent>,
    },
}

/// Returns the local Windows Bluetooth radio MAC address in big-endian byte order.
#[cfg(windows)]
pub fn get_local_bt_mac() -> Option<[u8; 6]> {
    use windows::Win32::Devices::Bluetooth::{
        BluetoothFindFirstRadio, BluetoothFindRadioClose, BluetoothGetRadioInfo,
        BLUETOOTH_FIND_RADIO_PARAMS, BLUETOOTH_RADIO_INFO,
    };
    use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS};

    unsafe {
        let params = BLUETOOTH_FIND_RADIO_PARAMS {
            dwSize: std::mem::size_of::<BLUETOOTH_FIND_RADIO_PARAMS>() as u32,
        };
        let mut radio = HANDLE::default();
        let find = BluetoothFindFirstRadio(&params, &mut radio).ok()?;
        let mut info = BLUETOOTH_RADIO_INFO {
            dwSize: std::mem::size_of::<BLUETOOTH_RADIO_INFO>() as u32,
            ..Default::default()
        };
        let rc = BluetoothGetRadioInfo(radio, &mut info);
        let _ = CloseHandle(radio);
        let _ = BluetoothFindRadioClose(find);
        if rc == ERROR_SUCCESS.0 {
            let mut mac = info.address.Anonymous.rgBytes;
            mac.reverse();
            Some(mac)
        } else {
            None
        }
    }
}

#[cfg(not(windows))]
pub fn get_local_bt_mac() -> Option<[u8; 6]> {
    None
}

/// Locates the active `AirBridgeL2cap` Win32 device interface path via SetupAPI.
#[cfg(windows)]
pub fn find_interface_path() -> windows_core::Result<String> {
    use windows::Win32::Devices::DeviceAndDriverInstallation::{
        SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
        SetupDiGetDeviceInterfaceDetailW, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT,
        SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
    };

    let guid = &GUID_DEVINTERFACE_AIRBRIDGE_L2CAP;
    unsafe {
        let hdev = SetupDiGetClassDevsW(
            Some(guid),
            None,
            None,
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        )?;
        let mut if_data = SP_DEVICE_INTERFACE_DATA {
            cbSize: std::mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
            ..Default::default()
        };
        if let Err(e) = SetupDiEnumDeviceInterfaces(hdev, None, guid, 0, &mut if_data) {
            let _ = SetupDiDestroyDeviceInfoList(hdev);
            return Err(e);
        }

        let mut req_size = 0u32;
        let _ =
            SetupDiGetDeviceInterfaceDetailW(hdev, &if_data, None, 0, Some(&mut req_size), None);

        let mut buf = vec![0u8; req_size as usize];
        let detail = buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
        (*detail).cbSize = std::mem::size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;

        if let Err(e) = SetupDiGetDeviceInterfaceDetailW(
            hdev,
            &if_data,
            Some(detail),
            req_size,
            None,
            None,
        ) {
            let _ = SetupDiDestroyDeviceInfoList(hdev);
            return Err(e);
        }

        let path_ptr = &(*detail).DevicePath as *const u16;
        let mut len = 0usize;
        while *path_ptr.add(len) != 0 {
            len += 1;
        }
        let path = String::from_utf16_lossy(std::slice::from_raw_parts(path_ptr, len));
        let _ = SetupDiDestroyDeviceInfoList(hdev);
        Ok(path)
    }
}

#[cfg(windows)]
#[derive(Clone, Copy)]
struct SendHandle(isize);

#[cfg(windows)]
impl SendHandle {
    fn from_handle(h: HANDLE) -> Self {
        Self(h.0 as isize)
    }

    fn as_handle(self) -> HANDLE {
        HANDLE(self.0 as *mut core::ffi::c_void)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HandshakeWait {
    Pending,
    Acked,
    Closed,
}

struct LinkSync {
    handshake: HandshakeWait,
    closed: bool,
}

struct ConnectionState {
    closed: AtomicBool,
    handshake_acked: AtomicBool,
    sync: (Mutex<LinkSync>, Condvar),
}

impl ConnectionState {
    fn new() -> Self {
        Self {
            closed: AtomicBool::new(false),
            handshake_acked: AtomicBool::new(false),
            sync: (
                Mutex::new(LinkSync {
                    handshake: HandshakeWait::Pending,
                    closed: false,
                }),
                Condvar::new(),
            ),
        }
    }

    fn mark_handshake_acked(&self) {
        self.handshake_acked.store(true, Ordering::Release);
        let (lock, cvar) = &self.sync;
        if let Ok(mut guard) = lock.lock() {
            if guard.handshake == HandshakeWait::Pending {
                guard.handshake = HandshakeWait::Acked;
            }
            cvar.notify_all();
        }
    }

    fn mark_closed(&self) {
        self.closed.store(true, Ordering::Release);
        let (lock, cvar) = &self.sync;
        if let Ok(mut guard) = lock.lock() {
            guard.closed = true;
            if guard.handshake == HandshakeWait::Pending {
                guard.handshake = HandshakeWait::Closed;
            }
            cvar.notify_all();
        }
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }
}

#[cfg(windows)]
struct WriteState {
    event: SendHandle,
}

/// Active overlapped L2CAP PSM 0x1001 connection with a background reader thread and
/// thread-safe overlapped writer.
#[cfg(windows)]
pub struct L2capConnection {
    handle: SendHandle,
    write_state: Mutex<WriteState>,
    state: Arc<ConnectionState>,
    reader_thread: Mutex<Option<JoinHandle<()>>>,
}

#[cfg(windows)]
impl L2capConnection {
    /// Opens the AirBridge L2CAP device interface, spawns the background reader thread,
    /// performs the AACP handshake (waiting up to 3s for `HANDSHAKE_ACK`), and sends
    /// feature flags (`0x4D`), notification request (`0x0F`), and init (`0x29`).
    pub fn connect(event_tx: mpsc::Sender<TransportEvent>) -> windows_core::Result<Self> {
        Self::connect_cancellable(event_tx, None)
    }

    fn connect_cancellable(
        event_tx: mpsc::Sender<TransportEvent>,
        cancel: Option<&AtomicBool>,
    ) -> windows_core::Result<Self> {
        use windows::Win32::Foundation::{
            CloseHandle, ERROR_OPERATION_ABORTED, GENERIC_READ, GENERIC_WRITE,
        };
        use windows::Win32::Storage::FileSystem::{
            CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ,
            FILE_SHARE_WRITE, OPEN_EXISTING,
        };
        use windows::Win32::System::Threading::CreateEventW;
        use windows_core::{Error, HRESULT, PCWSTR};

        let dev_path = find_interface_path()?;
        let wide_path: Vec<u16> = dev_path.encode_utf16().chain(std::iter::once(0)).collect();

        let handle = unsafe {
            CreateFileW(
                PCWSTR(wide_path.as_ptr()),
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OVERLAPPED,
                None,
            )?
        };

        let write_event = match unsafe { CreateEventW(None, true, false, None) } {
            Ok(ev) => ev,
            Err(e) => {
                unsafe {
                    let _ = CloseHandle(handle);
                }
                return Err(e);
            }
        };

        let read_event = match unsafe { CreateEventW(None, true, false, None) } {
            Ok(ev) => ev,
            Err(e) => {
                unsafe {
                    let _ = CloseHandle(write_event);
                    let _ = CloseHandle(handle);
                }
                return Err(e);
            }
        };

        let state = Arc::new(ConnectionState::new());
        let send_handle = SendHandle::from_handle(handle);
        let send_read_event = SendHandle::from_handle(read_event);
        let send_write_event = SendHandle::from_handle(write_event);

        let _ = event_tx.send(TransportEvent::Connected);

        let reader_state = state.clone();
        let reader_tx = event_tx;
        let reader_thread = thread::Builder::new()
            .name("airbridge-l2cap-rx".to_string())
            .spawn(move || {
                let h = send_handle.as_handle();
                let ev = send_read_event.as_handle();
                let mut buf = vec![0u8; 4096];
                let reason = loop {
                    match read_overlapped(h, &mut buf, ev) {
                        Ok(0) => break "L2CAP channel closed (0 bytes read)".to_string(),
                        Ok(n) => {
                            let raw = buf[..n].to_vec();
                            let event = aap::parse_aap_packet(&raw);
                            if matches!(event, Some(AapEvent::HandshakeAck)) {
                                reader_state.mark_handshake_acked();
                            }
                            if reader_tx.send(TransportEvent::Packet { raw, event }).is_err() {
                                break "Event receiver dropped".to_string();
                            }
                        }
                        Err(e) => break format!("L2CAP read ended: {:?}", e),
                    }
                };
                reader_state.mark_closed();
                let _ = reader_tx.send(TransportEvent::Disconnected(reason));
                unsafe {
                    let _ = CloseHandle(ev);
                }
            })
            .map_err(|_| Error::from(HRESULT::from_win32(ERROR_OPERATION_ABORTED.0)))?;

        let conn = Self {
            handle: send_handle,
            write_state: Mutex::new(WriteState {
                event: send_write_event,
            }),
            state,
            reader_thread: Mutex::new(Some(reader_thread)),
        };

        conn.run_handshake_sequence(cancel)?;
        Ok(conn)
    }

    fn run_handshake_sequence(&self, cancel: Option<&AtomicBool>) -> windows_core::Result<()> {
        use windows::Win32::Foundation::ERROR_OPERATION_ABORTED;
        use windows_core::{Error, HRESULT};

        let cancelled = || {
            self.state.is_closed()
                || cancel.is_some_and(|flag| flag.load(Ordering::Acquire))
        };

        let abort_err = || Error::from(HRESULT::from_win32(ERROR_OPERATION_ABORTED.0));

        self.send(&aap::build_handshake_packet())?;

        // Wait up to 3s for HANDSHAKE_ACK before sending 0x4D, 0x0F, 0x29.
        let deadline = Instant::now() + HANDSHAKE_ACK_TIMEOUT;
        {
            let (lock, cvar) = &self.state.sync;
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            while guard.handshake == HandshakeWait::Pending {
                if cancelled() {
                    drop(guard);
                    self.shutdown();
                    return Err(abort_err());
                }
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                let step = (deadline - now).min(Duration::from_millis(100));
                let (next_guard, _) = cvar
                    .wait_timeout(guard, step)
                    .unwrap_or_else(|e| e.into_inner());
                guard = next_guard;
            }
            if guard.closed || cancelled() {
                drop(guard);
                self.shutdown();
                return Err(abort_err());
            }
        }

        if !self.sleep_interruptible(Duration::from_millis(50), cancel) {
            self.shutdown();
            return Err(abort_err());
        }
        self.send(&aap::build_feature_flags_packet())?;

        if !self.sleep_interruptible(Duration::from_millis(150), cancel) {
            self.shutdown();
            return Err(abort_err());
        }
        self.send(&aap::build_request_notifications_packet())?;

        if !self.sleep_interruptible(Duration::from_millis(150), cancel) {
            self.shutdown();
            return Err(abort_err());
        }
        self.send(&aap::build_init_29_packet())?;

        Ok(())
    }

    fn sleep_interruptible(&self, total: Duration, cancel: Option<&AtomicBool>) -> bool {
        let deadline = Instant::now() + total;
        let (lock, cvar) = &self.state.sync;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if guard.closed || cancel.is_some_and(|flag| flag.load(Ordering::Acquire)) {
                return false;
            }
            let now = Instant::now();
            if now >= deadline {
                return true;
            }
            let step = (deadline - now).min(Duration::from_millis(50));
            let (next_guard, _) = cvar
                .wait_timeout(guard, step)
                .unwrap_or_else(|e| e.into_inner());
            guard = next_guard;
        }
    }

    /// Thread-safe overlapped L2CAP packet write.
    /// If the write fails (e.g., ACL evicted by another host), immediately marks the
    /// connection closed and cancels pending overlapped I/O so the reader thread exits
    /// and emits `TransportEvent::Disconnected` instead of leaving a zombie handle.
    pub fn send(&self, data: &[u8]) -> windows_core::Result<usize> {
        use windows::Win32::Foundation::ERROR_OPERATION_ABORTED;
        use windows::Win32::System::IO::CancelIoEx;
        use windows_core::{Error, HRESULT};

        if self.state.is_closed() {
            return Err(Error::from(HRESULT::from_win32(ERROR_OPERATION_ABORTED.0)));
        }
        let guard = self.write_state.lock().unwrap_or_else(|e| e.into_inner());
        if self.state.is_closed() {
            return Err(Error::from(HRESULT::from_win32(ERROR_OPERATION_ABORTED.0)));
        }
        match write_overlapped(self.handle.as_handle(), data, guard.event.as_handle()) {
            Ok(written) => Ok(written),
            Err(e) => {
                drop(guard);
                self.state.mark_closed();
                unsafe {
                    let _ = CancelIoEx(self.handle.as_handle(), None);
                }
                Err(e)
            }
        }
    }

    pub fn is_connected(&self) -> bool {
        !self.state.is_closed()
    }

    pub fn handshake_acked(&self) -> bool {
        self.state.handshake_acked.load(Ordering::Acquire)
    }

    /// Blocks until the L2CAP reader exits or `shutdown()` is called.
    pub fn wait_for_disconnect(&self) {
        let (lock, cvar) = &self.state.sync;
        let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let _guard = cvar
            .wait_while(guard, |s| !s.closed)
            .unwrap_or_else(|e| e.into_inner());
    }

    /// Cancels pending overlapped I/O via `CancelIoEx` and joins the reader thread.
    /// Idempotent and safe to call from any thread.
    pub fn shutdown(&self) {
        use windows::Win32::System::IO::CancelIoEx;

        self.state.mark_closed();
        unsafe {
            let _ = CancelIoEx(self.handle.as_handle(), None);
        }
        let join_handle = self
            .reader_thread
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(jh) = join_handle {
            if jh.thread().id() != thread::current().id() {
                let _ = jh.join();
            }
        }
    }
}

#[cfg(windows)]
impl Drop for L2capConnection {
    fn drop(&mut self) {
        use windows::Win32::Foundation::CloseHandle;

        self.shutdown();
        let write_guard = self.write_state.lock().unwrap_or_else(|e| e.into_inner());
        unsafe {
            let _ = CloseHandle(write_guard.event.as_handle());
            let _ = CloseHandle(self.handle.as_handle());
        }
    }
}

#[cfg(windows)]
struct SupervisorSync {
    stopped: bool,
    connect_requested: bool,
}

#[cfg(windows)]
struct SupervisorShared {
    stop: AtomicBool,
    sync: (Mutex<SupervisorSync>, Condvar),
    active_conn: Mutex<Option<Arc<L2capConnection>>>,
}

#[cfg(windows)]
impl SupervisorShared {
    fn new() -> Self {
        Self {
            stop: AtomicBool::new(false),
            sync: (
                Mutex::new(SupervisorSync {
                    stopped: false,
                    connect_requested: true,
                }),
                Condvar::new(),
            ),
            active_conn: Mutex::new(None),
        }
    }

    fn is_stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    /// Parks quietly on the Condvar until either `connect_requested` becomes `true` or
    /// `shutdown()` is called. Returns `true` if a connect attempt should proceed, or
    /// `false` if the supervisor has been stopped.
    fn wait_for_connect_request(&self) -> bool {
        let (lock, cvar) = &self.sync;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        guard = cvar
            .wait_while(guard, |s| !s.stopped && !s.connect_requested)
            .unwrap_or_else(|e| e.into_inner());
        if guard.stopped {
            return false;
        }
        guard.connect_requested = false;
        true
    }

    fn clear_connect_request(&self) {
        let (lock, _) = &self.sync;
        if let Ok(mut guard) = lock.lock() {
            guard.connect_requested = false;
        }
    }

    /// Waits up to `duration` for a retry backoff, returning `true` if stopped.
    fn wait_retry_backoff(&self, duration: Duration) -> bool {
        let (lock, cvar) = &self.sync;
        let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        if guard.stopped {
            return true;
        }
        let (guard, _) = cvar
            .wait_timeout_while(guard, duration, |s| !s.stopped)
            .unwrap_or_else(|e| e.into_inner());
        guard.stopped
    }
}

/// Supervises an `L2capConnection` using quiet-standby + demand-driven reconnect.
/// Connects on startup, then parks quietly after any disconnect or bounded failed
/// connect batch so idle Windows never pages AirPods or evicts peer Apple hosts.
#[cfg(windows)]
pub struct ReconnectingTransport {
    shared: Arc<SupervisorShared>,
    supervisor: Mutex<Option<JoinHandle<()>>>,
}

#[cfg(windows)]
impl ReconnectingTransport {
    /// Starts the on-demand L2CAP supervisor thread and returns a channel of `TransportEvent`s.
    pub fn start() -> (Self, mpsc::Receiver<TransportEvent>) {
        let (tx, rx) = mpsc::channel();
        (Self::start_with_sender(tx), rx)
    }

    /// Starts the on-demand L2CAP supervisor thread pushing events into an existing `Sender`.
    pub fn start_with_sender(event_tx: mpsc::Sender<TransportEvent>) -> Self {
        let shared = Arc::new(SupervisorShared::new());
        let sup_shared = shared.clone();

        let supervisor = thread::Builder::new()
            .name("airbridge-l2cap-supervisor".to_string())
            .spawn(move || {
                while sup_shared.wait_for_connect_request() {
                    for attempt in 0..MAX_CONNECT_ATTEMPTS {
                        if sup_shared.is_stopped() {
                            return;
                        }
                        match L2capConnection::connect_cancellable(
                            event_tx.clone(),
                            Some(&sup_shared.stop),
                        ) {
                            Ok(conn) => {
                                let conn = Arc::new(conn);
                                {
                                    let mut slot = sup_shared
                                        .active_conn
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner());
                                    *slot = Some(conn.clone());
                                }
                                // Clear any queued request that arrived while connecting;
                                // once this active connection drops, park quietly until a
                                // fresh post-disconnect `request_connect()` arrives.
                                sup_shared.clear_connect_request();

                                if sup_shared.is_stopped() {
                                    conn.shutdown();
                                } else {
                                    conn.wait_for_disconnect();
                                }
                                {
                                    let mut slot = sup_shared
                                        .active_conn
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner());
                                    *slot = None;
                                }
                                conn.shutdown();
                                break;
                            }
                            Err(_) => {
                                if sup_shared.is_stopped() {
                                    return;
                                }
                                if attempt + 1 < MAX_CONNECT_ATTEMPTS
                                    && sup_shared.wait_retry_backoff(CONNECT_RETRY_BACKOFF)
                                {
                                    return;
                                }
                            }
                        }
                    }
                }
            })
            .expect("failed to spawn AirBridge L2CAP supervisor thread");

        Self {
            shared,
            supervisor: Mutex::new(Some(supervisor)),
        }
    }

    /// Requests an immediate on-demand L2CAP connection attempt (no-op if already connected).
    pub fn request_connect(&self) {
        if self.is_connected() || self.shared.is_stopped() {
            return;
        }
        let (lock, cvar) = &self.shared.sync;
        if let Ok(mut guard) = lock.lock() {
            if !guard.stopped {
                guard.connect_requested = true;
                cvar.notify_all();
            }
        }
    }

    /// Sends a raw AAP packet over the currently active L2CAP connection.
    pub fn send(&self, data: Vec<u8>) -> Result<(), String> {
        self.send_bytes(&data)
    }

    /// Sends a raw AAP packet slice over the currently active L2CAP connection.
    pub fn send_bytes(&self, data: &[u8]) -> Result<(), String> {
        let conn = self
            .shared
            .active_conn
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        match conn {
            Some(c) => c.send(data).map(|_| ()).map_err(|e| format!("{:?}", e)),
            None => Err("AirBridge L2CAP transport is not connected".to_string()),
        }
    }

    /// Returns `true` when an L2CAP connection is currently open.
    pub fn is_connected(&self) -> bool {
        self.shared
            .active_conn
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|c| c.is_connected())
    }

    /// Stops the supervisor loop, cancels active overlapped I/O, and joins worker threads.
    pub fn shutdown(&self) {
        self.shared.stop.store(true, Ordering::Release);
        {
            let (lock, cvar) = &self.shared.sync;
            if let Ok(mut guard) = lock.lock() {
                guard.stopped = true;
            }
            cvar.notify_all();
        }
        let active = self
            .shared
            .active_conn
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(conn) = active {
            conn.shutdown();
        }
        let jh = self
            .supervisor
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(handle) = jh {
            if handle.thread().id() != thread::current().id() {
                let _ = handle.join();
            }
        }
    }
}

#[cfg(windows)]
impl Drop for ReconnectingTransport {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(windows)]
fn read_overlapped(handle: HANDLE, buf: &mut [u8], event: HANDLE) -> windows_core::Result<usize> {
    use windows::Win32::Foundation::ERROR_IO_PENDING;
    use windows::Win32::Storage::FileSystem::ReadFile;
    use windows::Win32::System::IO::{GetOverlappedResult, OVERLAPPED};
    use windows::Win32::System::Threading::ResetEvent;

    unsafe {
        let _ = ResetEvent(event);
        let mut ov = OVERLAPPED {
            hEvent: event,
            ..Default::default()
        };
        let mut transferred = 0u32;
        if let Err(e) = ReadFile(handle, Some(buf), None, Some(&mut ov)) {
            if e.code() != windows_core::HRESULT::from_win32(ERROR_IO_PENDING.0) {
                return Err(e);
            }
        }
        GetOverlappedResult(handle, &ov, &mut transferred, true)?;
        Ok(transferred as usize)
    }
}

#[cfg(windows)]
fn write_overlapped(handle: HANDLE, data: &[u8], event: HANDLE) -> windows_core::Result<usize> {
    use windows::Win32::Foundation::ERROR_IO_PENDING;
    use windows::Win32::Storage::FileSystem::WriteFile;
    use windows::Win32::System::IO::{GetOverlappedResult, OVERLAPPED};
    use windows::Win32::System::Threading::ResetEvent;

    unsafe {
        let _ = ResetEvent(event);
        let mut ov = OVERLAPPED {
            hEvent: event,
            ..Default::default()
        };
        let mut transferred = 0u32;
        if let Err(e) = WriteFile(handle, Some(data), None, Some(&mut ov)) {
            if e.code() != windows_core::HRESULT::from_win32(ERROR_IO_PENDING.0) {
                return Err(e);
            }
        }
        GetOverlappedResult(handle, &ov, &mut transferred, true)?;
        Ok(transferred as usize)
    }
}
