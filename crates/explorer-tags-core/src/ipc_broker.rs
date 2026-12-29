use std::io::{self, Read, Write};
use std::sync::{mpsc, Arc, Mutex};

use serde::{Deserialize, Serialize};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, GENERIC_READ,
    GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FlushFileBuffers, ReadFile, WriteFile, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_NONE,
    OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, WaitNamedPipeW, PIPE_READMODE_BYTE,
    PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};

use crate::folder_size::FolderSizeResult;

pub const BROKER_PIPE_NAME: &str = r"\\.\pipe\ExplorerTagsBroker";
pub const BROKER_WORKER_COUNT: usize = 4;
const BROKER_QUEUE_CAPACITY: usize = 32;
const MAX_FRAME_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ExplorerFxSnapshot {
    pub hide_focus_rect: bool,
    pub zebra_stripes: bool,
    pub zebra_opacity: u8,
    pub folder_sizes_in_system_column: bool,
    pub mix_folders_when_sorting: bool,
    pub skip_system_folders: bool,
    pub skip_network_drives: bool,
}

impl Default for ExplorerFxSnapshot {
    fn default() -> Self {
        Self {
            hide_focus_rect: false,
            zebra_stripes: false,
            zebra_opacity: 10,
            folder_sizes_in_system_column: true,
            mix_folders_when_sorting: false,
            skip_system_folders: true,
            skip_network_drives: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type")]
pub enum BrokerRequest {
    Ping,
    GetFolderSize { path: String, allow_walk: bool },
    GetItemTags { path: String },
    GetFxConfig,
    GetGlassState,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type")]
pub enum BrokerResponse {
    Pong,
    FolderSize {
        found: bool,
        pending: bool,
        result: Option<FolderSizeResult>,
    },
    ItemTags {
        tags: Vec<String>,
    },
    FxConfig {
        config: ExplorerFxSnapshot,
    },
    GlassState {
        payload: crate::glass_ipc::GlassLivePayload,
    },
    Error {
        message: String,
    },
}

struct OwnedHandle(HANDLE);

// SAFETY: `OwnedHandle` владеет уникальным Win32 Named Pipe HANDLE, передаваемым ровно в один рабочий поток.
unsafe impl Send for OwnedHandle {}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0 .0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            // SAFETY: `self.0` был создан в этом процессе и закрывается ровно один раз.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

fn pipe_read_exact(handle: HANDLE, buf: &mut [u8]) -> io::Result<()> {
    let mut offset = 0usize;
    while offset < buf.len() {
        let mut read = 0u32;
        let slice = &mut buf[offset..];
        // SAFETY: `handle` открыт для чтения, `slice` валиден на время вызова.
        let res = unsafe { ReadFile(handle, Some(slice), Some(&mut read), None) };
        res.map_err(|_| io::Error::last_os_error())?;
        if read == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "pipe EOF"));
        }
        offset += read as usize;
    }
    Ok(())
}

fn pipe_write_all(handle: HANDLE, buf: &[u8]) -> io::Result<()> {
    let mut offset = 0usize;
    while offset < buf.len() {
        let mut written = 0u32;
        let slice = &buf[offset..];
        // SAFETY: `handle` открыт для записи, `slice` валиден на время вызова.
        let res = unsafe { WriteFile(handle, Some(slice), Some(&mut written), None) };
        res.map_err(|_| io::Error::last_os_error())?;
        if written == 0 {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "pipe write zero"));
        }
        offset += written as usize;
    }
    Ok(())
}

fn write_frame(handle: HANDLE, data: &[u8]) -> io::Result<()> {
    if data.len() > MAX_FRAME_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "frame too large"));
    }
    let len_bytes = (data.len() as u32).to_le_bytes();
    pipe_write_all(handle, &len_bytes)?;
    pipe_write_all(handle, data)?;
    Ok(())
}

fn read_frame(handle: HANDLE) -> io::Result<Vec<u8>> {
    let mut len_buf = [0u8; 4];
    pipe_read_exact(handle, &mut len_buf)?;
    let len = u32::from_le_bytes(len_buf) as usize;
    if len == 0 || len > MAX_FRAME_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid frame size"));
    }
    let mut buf = vec![0u8; len];
    pipe_read_exact(handle, &mut buf)?;
    Ok(buf)
}

/// Отправляет одиночный синхронный запрос брокеру по именованному каналу `pipe_name`.
pub fn send_broker_request_on(
    pipe_name: &str,
    req: &BrokerRequest,
    timeout_ms: u32,
) -> Option<BrokerResponse> {
    let pipe_w: Vec<u16> = pipe_name.encode_utf16().chain(std::iter::once(0)).collect();
    let payload = serde_json::to_vec(req).ok()?;

    let mut handle = HANDLE::default();
    for attempt in 0..4 {
        // SAFETY: `pipe_w` — NUL-терминированная UTF-16 строка имени канала.
        let res = unsafe {
            CreateFileW(
                PCWSTR(pipe_w.as_ptr()),
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        };
        match res {
            Ok(h) if !h.0.is_null() && h != INVALID_HANDLE_VALUE => {
                handle = h;
                break;
            }
            _ => {
                let err = std::io::Error::last_os_error();
                let code = err.raw_os_error().unwrap_or(0) as u32;
                if attempt < 3 && code == ERROR_PIPE_BUSY.0 {
                    // SAFETY: `pipe_w` — NUL-терминированная UTF-16 строка.
                    unsafe {
                        let _ = WaitNamedPipeW(PCWSTR(pipe_w.as_ptr()), timeout_ms.min(200));
                    }
                    continue;
                }
                if attempt < 3 && code == ERROR_FILE_NOT_FOUND.0 {
                    // Короткое окно пересоздания экземпляра pipe на сервере.
                    std::thread::sleep(std::time::Duration::from_millis(10));
                    continue;
                }
                return None;
            }
        }
    }
    if handle.0.is_null() || handle == INVALID_HANDLE_VALUE {
        return None;
    }

    let _guard = OwnedHandle(handle);
    write_frame(handle, &payload).ok()?;
    let resp_bytes = read_frame(handle).ok()?;
    serde_json::from_slice(&resp_bytes).ok()
}

/// Отправляет запрос на стандартный брокер `\\.\pipe\ExplorerTagsBroker`.
pub fn send_broker_request(req: &BrokerRequest, timeout_ms: u32) -> Option<BrokerResponse> {
    send_broker_request_on(BROKER_PIPE_NAME, req, timeout_ms)
}

/// Запускает фоновый сервер Named Pipe на `pipe_name`, обрабатывая каждый запрос через ограниченный пул рабочих потоков.
pub fn start_broker_server_on<F>(pipe_name: impl Into<String>, handler: F)
where
    F: Fn(BrokerRequest) -> BrokerResponse + Send + Sync + 'static,
{
    let pipe_name = pipe_name.into();
    let handler = Arc::new(handler);
    let (tx, rx) = mpsc::sync_channel::<OwnedHandle>(BROKER_QUEUE_CAPACITY);
    let shared_rx = Arc::new(Mutex::new(rx));

    for worker_idx in 0..BROKER_WORKER_COUNT {
        let rx_clone = Arc::clone(&shared_rx);
        let handler_clone = Arc::clone(&handler);
        let _ = std::thread::Builder::new()
            .name(format!("ExplorerTags-BrokerWorker-{worker_idx}"))
            .spawn(move || loop {
                let pipe_owned = {
                    let Ok(guard) = rx_clone.lock() else {
                        break;
                    };
                    match guard.recv() {
                        Ok(h) => h,
                        Err(_) => break,
                    }
                };
                let _guard = pipe_owned;
                let pipe = _guard.0;
                if let Ok(req_bytes) = read_frame(pipe) {
                    let resp = match serde_json::from_slice::<BrokerRequest>(&req_bytes) {
                        Ok(req) => handler_clone(req),
                        Err(e) => BrokerResponse::Error {
                            message: format!("bad request: {e}"),
                        },
                    };
                    if let Ok(resp_bytes) = serde_json::to_vec(&resp) {
                        let _ = write_frame(pipe, &resp_bytes);
                        // SAFETY: Дожидаемся вычитывания ответа клиентом до отключения канала.
                        unsafe {
                            let _ = FlushFileBuffers(pipe);
                        }
                    }
                }
                // SAFETY: корректно отсоединяем клиентскую сессию перед закрытием handle.
                unsafe {
                    let _ = DisconnectNamedPipe(pipe);
                }
            });
    }

    std::thread::Builder::new()
        .name("ExplorerTags-BrokerPipe".to_string())
        .spawn(move || {
            let pipe_w: Vec<u16> = pipe_name.encode_utf16().chain(std::iter::once(0)).collect();
            loop {
                // SAFETY: `pipe_w` — NUL-терминированная UTF-16 строка имени Named Pipe.
                let pipe = unsafe {
                    CreateNamedPipeW(
                        PCWSTR(pipe_w.as_ptr()),
                        PIPE_ACCESS_DUPLEX,
                        PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                        PIPE_UNLIMITED_INSTANCES,
                        65536,
                        65536,
                        0,
                        None,
                    )
                };

                if pipe == INVALID_HANDLE_VALUE || pipe.0.is_null() {
                    std::thread::sleep(std::time::Duration::from_millis(200));
                    continue;
                }

                // SAFETY: `pipe` валидный экземпляр Named Pipe, открытый выше.
                let connected = unsafe { ConnectNamedPipe(pipe, None) };
                let ok = match connected {
                    Ok(()) => true,
                    Err(e) => e.code().0 as u32 == ERROR_PIPE_CONNECTED.0
                        || (e.code().0 as u32 & 0xFFFF) == ERROR_PIPE_CONNECTED.0,
                };

                if !ok {
                    // SAFETY: закрываем не подключённый pipe handle.
                    unsafe {
                        let _ = CloseHandle(pipe);
                    }
                    continue;
                }

                if tx.send(OwnedHandle(pipe)).is_err() {
                    break;
                }
            }
        })
        .ok();
}

/// Запускает брокер на стандартном канале `\\.\pipe\ExplorerTagsBroker`.
pub fn start_broker_server<F>(handler: F)
where
    F: Fn(BrokerRequest) -> BrokerResponse + Send + Sync + 'static,
{
    start_broker_server_on(BROKER_PIPE_NAME, handler);
}

/// Заглушка чтения без неиспользуемых предупреждений: пригодится при сериализации/потоках.
#[allow(dead_code)]
fn _touch_std_io<R: Read, W: Write>(_r: R, _w: W) {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::folder_size::FolderSizeSource;

    #[test]
    fn test_broker_pipe_roundtrip() {
        let pipe = format!(r"\\.\pipe\ExplorerTagsBrokerTest_{}", std::process::id());
        start_broker_server_on(pipe.clone(), |req| match req {
            BrokerRequest::Ping => BrokerResponse::Pong,
            BrokerRequest::GetFolderSize { .. } => BrokerResponse::FolderSize {
                found: true,
                pending: false,
                result: Some(FolderSizeResult {
                    bytes: 12345,
                    files_count: 3,
                    dirs_count: 1,
                    partial: false,
                    source: FolderSizeSource::Cache,
                }),
            },
            BrokerRequest::GetItemTags { .. } => BrokerResponse::ItemTags {
                tags: vec!["Тест".to_string()],
            },
            BrokerRequest::GetFxConfig => BrokerResponse::FxConfig {
                config: ExplorerFxSnapshot::default(),
            },
            BrokerRequest::GetGlassState => BrokerResponse::GlassState {
                payload: crate::glass_ipc::GlassLivePayload::default(),
            },
        });

        // Даём серверному потоку создать первый экземпляр pipe
        std::thread::sleep(std::time::Duration::from_millis(60));

        let pong = send_broker_request_on(&pipe, &BrokerRequest::Ping, 1000);
        assert_eq!(pong, Some(BrokerResponse::Pong));

        let sz = send_broker_request_on(
            &pipe,
            &BrokerRequest::GetFolderSize {
                path: "C:\\Test".to_string(),
                allow_walk: false,
            },
            1000,
        );
        match sz {
            Some(BrokerResponse::FolderSize {
                found: true,
                result: Some(r),
                ..
            }) => {
                assert_eq!(r.bytes, 12345);
            }
            other => panic!("Unexpected broker response: {other:?}"),
        }
    }

    #[test]
    fn test_broker_pool_handles_concurrent_burst() {
        assert_eq!(BROKER_WORKER_COUNT, 4);
        let pipe = format!(r"\\.\pipe\ExplorerTagsBrokerBurst_{}", std::process::id());
        start_broker_server_on(pipe.clone(), |req| match req {
            BrokerRequest::Ping => BrokerResponse::Pong,
            _ => BrokerResponse::Error {
                message: "unexpected".to_string(),
            },
        });
        std::thread::sleep(std::time::Duration::from_millis(60));

        let mut handles = Vec::with_capacity(20);
        for _ in 0..20 {
            let p = pipe.clone();
            handles.push(std::thread::spawn(move || {
                send_broker_request_on(&p, &BrokerRequest::Ping, 2000)
            }));
        }
        for h in handles {
            assert_eq!(h.join().expect("client thread"), Some(BrokerResponse::Pong));
        }
    }
}
