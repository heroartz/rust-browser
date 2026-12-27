//! Validated Inter-Process Communication (IPC):
//! - Fixed-header binary frame wire format (`magic`, `version`, `msg_type`, `renderer_id`, `len`)
//! - Strict message-type & payload-size validation with immediate `TerminateRenderer` policy
//!   on malformed, truncated, unknown, or oversized packets
//! - Bounded `SharedMemRingBuffer` (backed by Windows `CreateFileMappingW`/`MapViewOfFile` or
//!   in-memory buffer for deterministic tests)
//! - Framed Windows Named Pipe channel (`PIPE_REJECT_REMOTE_CLIENTS`)

use crate::isolation::{RendererProcessId, SiteIsolationManager};
use crate::policy::SecurityOrigin;
use std::fmt;
use thiserror::Error;

/// 4-byte wire protocol magic identifying Velo IPC v1 frames.
pub const IPC_FRAME_MAGIC: [u8; 4] = *b"VLO1";
/// Current wire protocol schema version.
pub const IPC_PROTOCOL_VERSION: u16 = 1;
/// Fixed header length in bytes (`magic[4] + version[2] + msg_type[2] + renderer_id[4] + len[4]`).
pub const IPC_HEADER_BYTES: usize = 16;
/// Default maximum permitted IPC payload length (1 MiB).
pub const DEFAULT_MAX_IPC_PAYLOAD_BYTES: usize = 1024 * 1024;

/// Exhaustive allowlist of Broker <-> Renderer IPC message types.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u16)]
pub enum IpcMessageType {
    Navigate = 1,
    CommitNavigation = 2,
    DomInput = 3,
    FrameReady = 4,
    StorageRequest = 5,
    FetchRequest = 6,
    ConsoleLog = 7,
    Heartbeat = 8,
    Shutdown = 9,
}

impl IpcMessageType {
    #[must_use]
    pub const fn from_u16(raw: u16) -> Option<Self> {
        match raw {
            1 => Some(Self::Navigate),
            2 => Some(Self::CommitNavigation),
            3 => Some(Self::DomInput),
            4 => Some(Self::FrameReady),
            5 => Some(Self::StorageRequest),
            6 => Some(Self::FetchRequest),
            7 => Some(Self::ConsoleLog),
            8 => Some(Self::Heartbeat),
            9 => Some(Self::Shutdown),
            _ => None,
        }
    }
}

/// Validated IPC message frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IpcFrame {
    pub msg_type: IpcMessageType,
    pub sender_renderer_id: u32,
    pub payload: Vec<u8>,
}

/// Errors reported during IPC frame decoding, bounds validation, or transport I/O.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum IpcError {
    #[error("invalid IPC magic bytes")]
    InvalidMagic,
    #[error("unsupported IPC protocol version {0}")]
    UnsupportedVersion(u16),
    #[error("unknown IPC message type {0}")]
    UnknownMessageType(u16),
    #[error("IPC payload length {len} exceeds maximum allowed {max}")]
    PayloadTooLarge { len: usize, max: usize },
    #[error("truncated IPC frame (expected {expected} bytes, got {actual})")]
    TruncatedFrame { expected: usize, actual: usize },
    #[error("IPC ring buffer is full (needed {needed} bytes, available {available})")]
    RingBufferFull { needed: usize, available: usize },
    #[error("IPC origin lock violation: {0}")]
    OriginViolation(String),
    #[error("IPC OS transport error: {0}")]
    Transport(String),
}

/// Broker disposition after validating an incoming IPC frame from a renderer process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IpcBrokerAction {
    /// Frame passed wire schema, size cap, and `OriginLock` verification.
    Accept(IpcFrame),
    /// Frame violated wire schema, bounds, or `OriginLock` -> renderer MUST be terminated.
    TerminateRenderer {
        renderer_id: RendererProcessId,
        reason: String,
    },
}

/// Encodes `frame` into length-prefixed wire bytes, enforcing `max_payload_bytes`.
pub fn encode_ipc_frame(frame: &IpcFrame, max_payload_bytes: usize) -> Result<Vec<u8>, IpcError> {
    if frame.payload.len() > max_payload_bytes {
        return Err(IpcError::PayloadTooLarge {
            len: frame.payload.len(),
            max: max_payload_bytes,
        });
    }
    let payload_len =
        u32::try_from(frame.payload.len()).map_err(|_| IpcError::PayloadTooLarge {
            len: frame.payload.len(),
            max: max_payload_bytes,
        })?;
    let mut out = Vec::with_capacity(IPC_HEADER_BYTES + frame.payload.len());
    out.extend_from_slice(&IPC_FRAME_MAGIC);
    out.extend_from_slice(&IPC_PROTOCOL_VERSION.to_le_bytes());
    out.extend_from_slice(&(frame.msg_type as u16).to_le_bytes());
    out.extend_from_slice(&frame.sender_renderer_id.to_le_bytes());
    out.extend_from_slice(&payload_len.to_le_bytes());
    out.extend_from_slice(&frame.payload);
    Ok(out)
}

/// Validates a 16-byte IPC header BEFORE allocating any payload buffer.
pub fn validate_ipc_header(
    header: &[u8; IPC_HEADER_BYTES],
    max_payload_bytes: usize,
) -> Result<(IpcMessageType, u32, usize), IpcError> {
    if header[0..4] != IPC_FRAME_MAGIC {
        return Err(IpcError::InvalidMagic);
    }
    let version = u16::from_le_bytes([header[4], header[5]]);
    if version != IPC_PROTOCOL_VERSION {
        return Err(IpcError::UnsupportedVersion(version));
    }
    let raw_type = u16::from_le_bytes([header[6], header[7]]);
    let Some(msg_type) = IpcMessageType::from_u16(raw_type) else {
        return Err(IpcError::UnknownMessageType(raw_type));
    };
    let sender_renderer_id = u32::from_le_bytes([header[8], header[9], header[10], header[11]]);
    let payload_len = u32::from_le_bytes([header[12], header[13], header[14], header[15]]) as usize;
    if payload_len > max_payload_bytes {
        return Err(IpcError::PayloadTooLarge {
            len: payload_len,
            max: max_payload_bytes,
        });
    }
    Ok((msg_type, sender_renderer_id, payload_len))
}

/// Decodes and validates a complete raw IPC packet slice.
pub fn decode_ipc_frame(raw: &[u8], max_payload_bytes: usize) -> Result<IpcFrame, IpcError> {
    if raw.len() < IPC_HEADER_BYTES {
        return Err(IpcError::TruncatedFrame {
            expected: IPC_HEADER_BYTES,
            actual: raw.len(),
        });
    }
    let mut header = [0_u8; IPC_HEADER_BYTES];
    header.copy_from_slice(&raw[..IPC_HEADER_BYTES]);
    let (msg_type, sender_renderer_id, payload_len) =
        validate_ipc_header(&header, max_payload_bytes)?;
    let expected = IPC_HEADER_BYTES + payload_len;
    if raw.len() < expected {
        return Err(IpcError::TruncatedFrame {
            expected,
            actual: raw.len(),
        });
    }
    Ok(IpcFrame {
        msg_type,
        sender_renderer_id,
        payload: raw[IPC_HEADER_BYTES..expected].to_vec(),
    })
}

/// Validates a raw IPC packet on behalf of the Broker and enforces the kill-on-invalid policy
/// against `isolation` (checking both wire framing and optional `claimed_origin` `OriginLock`).
pub fn validate_broker_packet(
    isolation: &mut SiteIsolationManager,
    expected_renderer: RendererProcessId,
    raw: &[u8],
    max_payload_bytes: usize,
    claimed_origin: Option<&SecurityOrigin>,
) -> IpcBrokerAction {
    let frame = match decode_ipc_frame(raw, max_payload_bytes) {
        Ok(f) => f,
        Err(err) => {
            let reason = format!("malformed IPC frame: {err}");
            let _ = isolation.terminate_renderer(expected_renderer, reason.clone());
            return IpcBrokerAction::TerminateRenderer {
                renderer_id: expected_renderer,
                reason,
            };
        }
    };

    if u64::from(frame.sender_renderer_id) != expected_renderer.0 {
        let reason = format!(
            "renderer ID spoof: pipe belongs to {}, frame claimed {}",
            expected_renderer.0, frame.sender_renderer_id
        );
        let _ = isolation.terminate_renderer(expected_renderer, reason.clone());
        return IpcBrokerAction::TerminateRenderer {
            renderer_id: expected_renderer,
            reason,
        };
    }

    if let Some(origin) = claimed_origin
        && let Err(violation) = isolation.verify_renderer_access(expected_renderer, origin)
    {
        let reason = violation.to_string();
        let _ = isolation.terminate_renderer(expected_renderer, reason.clone());
        return IpcBrokerAction::TerminateRenderer {
            renderer_id: expected_renderer,
            reason,
        };
    }

    IpcBrokerAction::Accept(frame)
}

// =========================================================================
// Shared-Memory Ring Buffer (Windows File Mapping + In-Memory Backing)
// =========================================================================

enum RingBacking {
    InMemory(Vec<u8>),
    #[cfg(windows)]
    Win32Shared {
        mapping: windows::Win32::Foundation::HANDLE,
        view_ptr: *mut u8,
        len: usize,
    },
}

impl RingBacking {
    fn as_slice(&self) -> &[u8] {
        match self {
            Self::InMemory(v) => v.as_slice(),
            #[cfg(windows)]
            Self::Win32Shared { view_ptr, len, .. } => {
                // SAFETY: `view_ptr` was mapped with `len` bytes by `MapViewOfFile` and stays valid until `Drop`.
                unsafe { std::slice::from_raw_parts(*view_ptr, *len) }
            }
        }
    }

    fn as_mut_slice(&mut self) -> &mut [u8] {
        match self {
            Self::InMemory(v) => v.as_mut_slice(),
            #[cfg(windows)]
            Self::Win32Shared { view_ptr, len, .. } => {
                // SAFETY: Exclusive `&mut self` guarantees unique mutable access to the mapped view.
                unsafe { std::slice::from_raw_parts_mut(*view_ptr, *len) }
            }
        }
    }
}

#[cfg(windows)]
impl Drop for RingBacking {
    fn drop(&mut self) {
        if let Self::Win32Shared {
            mapping, view_ptr, ..
        } = *self
        {
            use windows::Win32::Foundation::CloseHandle;
            use windows::Win32::System::Memory::{MEMORY_MAPPED_VIEW_ADDRESS, UnmapViewOfFile};
            // SAFETY: Unmaps the view once and closes the backing section handle.
            unsafe {
                let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: view_ptr.cast(),
                });
                let _ = CloseHandle(mapping);
            }
        }
    }
}

/// Bounded ring buffer transporting validated `IpcFrame` packets across shared memory.
pub struct SharedMemRingBuffer {
    backing: RingBacking,
    capacity: usize,
    read_pos: usize,
    write_pos: usize,
    used: usize,
    max_payload_bytes: usize,
}

impl fmt::Debug for SharedMemRingBuffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SharedMemRingBuffer")
            .field("capacity", &self.capacity)
            .field("used", &self.used)
            .field("max_payload_bytes", &self.max_payload_bytes)
            .finish_non_exhaustive()
    }
}

impl SharedMemRingBuffer {
    /// Creates an in-memory ring buffer (useful for unit tests and single-process simulation).
    #[must_use]
    pub fn new_in_memory(capacity: usize, max_payload_bytes: usize) -> Self {
        let cap = capacity.max(IPC_HEADER_BYTES + 64);
        Self {
            backing: RingBacking::InMemory(vec![0_u8; cap]),
            capacity: cap,
            read_pos: 0,
            write_pos: 0,
            used: 0,
            max_payload_bytes,
        }
    }

    /// Allocates a real Windows anonymous shared-memory section (`CreateFileMappingW` + `MapViewOfFile`).
    #[cfg(windows)]
    pub fn new_win32_shared(capacity: usize, max_payload_bytes: usize) -> Result<Self, IpcError> {
        use windows::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_ALL_ACCESS, MapViewOfFile, PAGE_READWRITE,
        };

        let cap = capacity.max(IPC_HEADER_BYTES + 64);
        let cap_u32 = u32::try_from(cap).map_err(|_| IpcError::PayloadTooLarge {
            len: cap,
            max: u32::MAX as usize,
        })?;

        // SAFETY: Creates an anonymous pagefile-backed section and maps `cap` readable/writable bytes.
        unsafe {
            let mapping =
                CreateFileMappingW(INVALID_HANDLE_VALUE, None, PAGE_READWRITE, 0, cap_u32, None)
                    .map_err(|e| IpcError::Transport(format!("CreateFileMappingW failed: {e}")))?;

            let view = MapViewOfFile(mapping, FILE_MAP_ALL_ACCESS, 0, 0, cap);
            if view.Value.is_null() {
                let _ = CloseHandle(mapping);
                return Err(IpcError::Transport(String::from("MapViewOfFile failed")));
            }
            Ok(Self {
                backing: RingBacking::Win32Shared {
                    mapping,
                    view_ptr: view.Value.cast::<u8>(),
                    len: cap,
                },
                capacity: cap,
                read_pos: 0,
                write_pos: 0,
                used: 0,
                max_payload_bytes,
            })
        }
    }

    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.capacity
    }

    #[must_use]
    pub const fn used_bytes(&self) -> usize {
        self.used
    }

    /// Writes a validated `IpcFrame` into the ring buffer with wrap-around handling.
    pub fn push_frame(&mut self, frame: &IpcFrame) -> Result<(), IpcError> {
        let encoded = encode_ipc_frame(frame, self.max_payload_bytes)?;
        self.push_raw_bytes(&encoded)
    }

    /// Writes raw bytes directly into the ring buffer (also used to test malformed-frame rejection).
    pub fn push_raw_bytes(&mut self, data: &[u8]) -> Result<(), IpcError> {
        let avail = self.capacity.saturating_sub(self.used);
        if data.len() > avail {
            return Err(IpcError::RingBufferFull {
                needed: data.len(),
                available: avail,
            });
        }
        let cap = self.capacity;
        let first_len = (cap - self.write_pos).min(data.len());
        let buf = self.backing.as_mut_slice();
        buf[self.write_pos..self.write_pos + first_len].copy_from_slice(&data[..first_len]);
        let rem = data.len() - first_len;
        if rem > 0 {
            buf[..rem].copy_from_slice(&data[first_len..]);
        }
        self.write_pos = (self.write_pos + data.len()) % cap;
        self.used += data.len();
        Ok(())
    }

    /// Pops and validates the next `IpcFrame` from the ring buffer.
    /// Rejects invalid magic, version, message type, or oversized payloads BEFORE allocating payload storage.
    pub fn pop_frame(&mut self) -> Result<Option<IpcFrame>, IpcError> {
        if self.used == 0 {
            return Ok(None);
        }
        if self.used < IPC_HEADER_BYTES {
            return Err(IpcError::TruncatedFrame {
                expected: IPC_HEADER_BYTES,
                actual: self.used,
            });
        }

        let mut header = [0_u8; IPC_HEADER_BYTES];
        self.peek_bytes(&mut header);
        let (msg_type, sender_renderer_id, payload_len) =
            validate_ipc_header(&header, self.max_payload_bytes)?;
        let total = IPC_HEADER_BYTES + payload_len;
        if self.used < total {
            return Err(IpcError::TruncatedFrame {
                expected: total,
                actual: self.used,
            });
        }

        self.advance_read(IPC_HEADER_BYTES);
        let mut payload = vec![0_u8; payload_len];
        self.read_bytes(&mut payload);
        Ok(Some(IpcFrame {
            msg_type,
            sender_renderer_id,
            payload,
        }))
    }

    fn peek_bytes(&self, dst: &mut [u8]) {
        let cap = self.capacity;
        let buf = self.backing.as_slice();
        let first_len = (cap - self.read_pos).min(dst.len());
        dst[..first_len].copy_from_slice(&buf[self.read_pos..self.read_pos + first_len]);
        let rem = dst.len() - first_len;
        if rem > 0 {
            dst[first_len..].copy_from_slice(&buf[..rem]);
        }
    }

    fn read_bytes(&mut self, dst: &mut [u8]) {
        self.peek_bytes(dst);
        self.advance_read(dst.len());
    }

    fn advance_read(&mut self, count: usize) {
        self.read_pos = (self.read_pos + count) % self.capacity;
        self.used = self.used.saturating_sub(count);
    }
}

// =========================================================================
// Windows Named Pipe Framed IPC Channel (`PIPE_REJECT_REMOTE_CLIENTS`)
// =========================================================================

/// RAII Windows Named Pipe endpoint enforcing local-only access and strict frame validation.
#[cfg(windows)]
pub struct NamedPipeEndpoint {
    handle: windows::Win32::Foundation::HANDLE,
    max_payload_bytes: usize,
}

#[cfg(windows)]
impl fmt::Debug for NamedPipeEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NamedPipeEndpoint")
            .field("max_payload_bytes", &self.max_payload_bytes)
            .finish_non_exhaustive()
    }
}

#[cfg(windows)]
impl NamedPipeEndpoint {
    /// Creates a local-only Named Pipe server at `\\.\pipe\<pipe_suffix>` rejecting remote clients.
    pub fn create_server(pipe_suffix: &str, max_payload_bytes: usize) -> Result<Self, IpcError> {
        use windows::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
        use windows::Win32::System::Pipes::{
            CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
            PIPE_WAIT,
        };
        use windows_core::HSTRING;

        let full_name = HSTRING::from(format!(r"\\.\pipe\{pipe_suffix}"));
        let buf_sz = (max_payload_bytes.min(65536) + IPC_HEADER_BYTES) as u32;
        // SAFETY: Creates a local-only byte-stream named pipe with bounded kernel buffers.
        let handle = unsafe {
            CreateNamedPipeW(
                &full_name,
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                buf_sz,
                buf_sz,
                0,
                None,
            )
        };
        if handle.is_invalid() {
            return Err(IpcError::Transport(String::from(
                "CreateNamedPipeW returned INVALID_HANDLE_VALUE",
            )));
        }
        Ok(Self {
            handle,
            max_payload_bytes,
        })
    }

    /// Waits for a client renderer to connect to the server pipe.
    pub fn accept_client(&self) -> Result<(), IpcError> {
        use windows::Win32::Foundation::ERROR_PIPE_CONNECTED;
        use windows::Win32::System::Pipes::ConnectNamedPipe;
        // SAFETY: Blocks until client opens the pipe; `ERROR_PIPE_CONNECTED` means client arrived early.
        let res = unsafe { ConnectNamedPipe(self.handle, None) };
        match res {
            Ok(()) => Ok(()),
            Err(err) if err.code() == ERROR_PIPE_CONNECTED.to_hresult() => Ok(()),
            Err(err) => Err(IpcError::Transport(format!(
                "ConnectNamedPipe failed: {err}"
            ))),
        }
    }

    /// Connects a client endpoint to an existing local server pipe `\\.\pipe\<pipe_suffix>`.
    pub fn connect_client(pipe_suffix: &str, max_payload_bytes: usize) -> Result<Self, IpcError> {
        use windows::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE};
        use windows::Win32::Storage::FileSystem::{
            CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_NONE, OPEN_EXISTING,
        };
        use windows_core::HSTRING;

        let full_name = HSTRING::from(format!(r"\\.\pipe\{pipe_suffix}"));
        // SAFETY: Opens existing local named pipe with read/write access.
        let handle = unsafe {
            CreateFileW(
                &full_name,
                (GENERIC_READ | GENERIC_WRITE).0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        }
        .map_err(|e| IpcError::Transport(format!("CreateFileW pipe failed: {e}")))?;

        Ok(Self {
            handle,
            max_payload_bytes,
        })
    }

    /// Writes a validated `IpcFrame` over the Named Pipe.
    pub fn send_frame(&self, frame: &IpcFrame) -> Result<(), IpcError> {
        let wire = encode_ipc_frame(frame, self.max_payload_bytes)?;
        self.write_all_raw(&wire)
    }

    /// Writes raw bytes over the Named Pipe (also used in tests to send corrupted/oversized frames).
    pub fn write_all_raw(&self, mut data: &[u8]) -> Result<(), IpcError> {
        use windows::Win32::Storage::FileSystem::{FlushFileBuffers, WriteFile};
        while !data.is_empty() {
            let mut written = 0_u32;
            // SAFETY: Writes valid slice into open pipe handle.
            unsafe {
                WriteFile(self.handle, Some(data), Some(&raw mut written), None)
                    .map_err(|e| IpcError::Transport(format!("WriteFile failed: {e}")))?;
            }
            if written == 0 {
                return Err(IpcError::Transport(String::from("WriteFile wrote 0 bytes")));
            }
            data = &data[written as usize..];
        }
        // SAFETY: Flushes buffered pipe output.
        unsafe {
            let _ = FlushFileBuffers(self.handle);
        }
        Ok(())
    }

    /// Reads and validates one `IpcFrame` from the Named Pipe, rejecting invalid/oversized headers
    /// BEFORE allocating payload memory.
    pub fn recv_frame(&self) -> Result<IpcFrame, IpcError> {
        let mut header = [0_u8; IPC_HEADER_BYTES];
        self.read_exact_raw(&mut header)?;
        let (msg_type, sender_renderer_id, payload_len) =
            validate_ipc_header(&header, self.max_payload_bytes)?;
        let mut payload = vec![0_u8; payload_len];
        if payload_len > 0 {
            self.read_exact_raw(&mut payload)?;
        }
        Ok(IpcFrame {
            msg_type,
            sender_renderer_id,
            payload,
        })
    }

    fn read_exact_raw(&self, mut dst: &mut [u8]) -> Result<(), IpcError> {
        use windows::Win32::Storage::FileSystem::ReadFile;
        while !dst.is_empty() {
            let mut read_n = 0_u32;
            // SAFETY: Reads into valid mutable slice from open pipe handle.
            unsafe {
                ReadFile(self.handle, Some(dst), Some(&raw mut read_n), None)
                    .map_err(|e| IpcError::Transport(format!("ReadFile failed: {e}")))?;
            }
            if read_n == 0 {
                return Err(IpcError::TruncatedFrame {
                    expected: dst.len(),
                    actual: 0,
                });
            }
            let (_, rest) = dst.split_at_mut(read_n as usize);
            dst = rest;
        }
        Ok(())
    }
}

#[cfg(windows)]
impl Drop for NamedPipeEndpoint {
    fn drop(&mut self) {
        // SAFETY: Closes owned pipe handle once.
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.handle);
        }
    }
}
