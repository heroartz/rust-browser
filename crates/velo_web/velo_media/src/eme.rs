//! Encrypted Media Extensions (EME) API (`requestMediaKeySystemAccess`, `MediaKeys`,
//! `MediaKeySession`), external `CdmAdapter` trait boundary, and built-in W3C `ClearKeyCdm`
//! using `aes::Aes128` (zero hand-coded crypto tables).

use crate::types::MediaError;
use aes::Aes128;
use aes::cipher::{BlockCipherEncrypt, KeyInit};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;

/// W3C EME `org.w3.clearkey` key system identifier.
pub const CLEARKEY_KEY_SYSTEM: &str = "org.w3.clearkey";
/// External proprietary DRM key system: Widevine.
pub const WIDEVINE_KEY_SYSTEM: &str = "com.widevine.alpha";
/// External proprietary DRM key system: Microsoft PlayReady.
pub const PLAYREADY_KEY_SYSTEM: &str = "com.microsoft.playready";

/// Returns `true` when `key_system` requests an external proprietary CDM (Widevine or PlayReady)
/// that requires delegating to an authorized host fallback rather than built-in ClearKey.
#[must_use]
pub fn is_external_drm_key_system(key_system: &str) -> bool {
    let ks = key_system.trim().to_ascii_lowercase();
    ks == WIDEVINE_KEY_SYSTEM
        || ks == PLAYREADY_KEY_SYSTEM
        || ks.starts_with("com.microsoft.playready.")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InitDataType {
    Cenc,
    KeyIds,
    Webm,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CdmSessionType {
    Temporary,
    PersistentLicense,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyStatus {
    Usable,
    Expired,
    Released,
    OutputRestricted,
    StatusPending,
    InternalError,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaKeySessionEvent {
    Message {
        message_type: String,
        message: Vec<u8>,
    },
    KeyStatusesChange,
}

/// Pluggable Content Decryption Module (CDM) boundary for ClearKey or authorized external/platform CDMs.
pub trait CdmAdapter {
    fn key_system(&self) -> &str;
    fn supports_init_data_type(&self, init_data_type: InitDataType) -> bool;
    fn create_session(
        &mut self,
        session_id: &str,
        session_type: CdmSessionType,
    ) -> Result<(), MediaError>;
    fn generate_request(
        &mut self,
        session_id: &str,
        init_data_type: InitDataType,
        init_data: &[u8],
    ) -> Result<Vec<u8>, MediaError>;
    fn update(
        &mut self,
        session_id: &str,
        response: &[u8],
    ) -> Result<Vec<([u8; 16], KeyStatus)>, MediaError>;
    fn close_session(&mut self, session_id: &str) -> Result<(), MediaError>;
    fn decrypt_sample(
        &self,
        key_id: &[u8; 16],
        iv: &[u8; 16],
        ciphertext: &[u8],
    ) -> Result<Vec<u8>, MediaError>;
}

/// W3C ClearKey CDM supporting `keyids`, `cenc` (`pssh`), and `webm` init data + AES-128-CTR decryption.
#[derive(Debug, Default)]
pub struct ClearKeyCdm {
    sessions: HashMap<String, Vec<[u8; 16]>>,
    keys: HashMap<[u8; 16], [u8; 16]>,
}

#[derive(Serialize, Deserialize)]
struct ClearKeyRequestPayload {
    kids: Vec<String>,
    #[serde(rename = "type")]
    session_type: String,
}

#[derive(Deserialize)]
struct ClearKeyInitKeyIds {
    kids: Vec<String>,
}

#[derive(Deserialize)]
struct ClearKeyJwkSet {
    keys: Vec<ClearKeyJwk>,
}

#[derive(Deserialize)]
struct ClearKeyJwk {
    kty: String,
    kid: String,
    k: String,
}

impl ClearKeyCdm {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl CdmAdapter for ClearKeyCdm {
    fn key_system(&self) -> &str {
        CLEARKEY_KEY_SYSTEM
    }

    fn supports_init_data_type(&self, _init_data_type: InitDataType) -> bool {
        true
    }

    fn create_session(
        &mut self,
        session_id: &str,
        _session_type: CdmSessionType,
    ) -> Result<(), MediaError> {
        self.sessions.insert(session_id.to_owned(), Vec::new());
        Ok(())
    }

    fn generate_request(
        &mut self,
        session_id: &str,
        init_data_type: InitDataType,
        init_data: &[u8],
    ) -> Result<Vec<u8>, MediaError> {
        if !self.sessions.contains_key(session_id) {
            return Err(MediaError::Eme(format!(
                "unknown EME session `{session_id}`"
            )));
        }
        let kids = extract_init_kids(init_data_type, init_data)?;
        if kids.is_empty() {
            return Err(MediaError::Eme(String::from(
                "no key IDs found in initData",
            )));
        }
        let encoded_kids: Vec<String> = kids.iter().map(|k| URL_SAFE_NO_PAD.encode(k)).collect();
        self.sessions.insert(session_id.to_owned(), kids);
        let req = ClearKeyRequestPayload {
            kids: encoded_kids,
            session_type: String::from("temporary"),
        };
        serde_json::to_vec(&req).map_err(|e| MediaError::Eme(e.to_string()))
    }

    fn update(
        &mut self,
        session_id: &str,
        response: &[u8],
    ) -> Result<Vec<([u8; 16], KeyStatus)>, MediaError> {
        if !self.sessions.contains_key(session_id) {
            return Err(MediaError::Eme(format!(
                "unknown EME session `{session_id}`"
            )));
        }
        let jwk_set: ClearKeyJwkSet = serde_json::from_slice(response)
            .map_err(|e| MediaError::Eme(format!("invalid ClearKey JWK license: {e}")))?;
        let mut statuses = Vec::with_capacity(jwk_set.keys.len());
        for jwk in jwk_set.keys {
            if jwk.kty != "oct" {
                return Err(MediaError::Eme(format!(
                    "unsupported JWK kty `{}`",
                    jwk.kty
                )));
            }
            let kid = decode_16_b64url(&jwk.kid)?;
            let key = decode_16_b64url(&jwk.k)?;
            self.keys.insert(kid, key);
            statuses.push((kid, KeyStatus::Usable));
        }
        Ok(statuses)
    }

    fn close_session(&mut self, session_id: &str) -> Result<(), MediaError> {
        if let Some(kids) = self.sessions.remove(session_id) {
            for kid in kids {
                self.keys.remove(&kid);
            }
        }
        Ok(())
    }

    fn decrypt_sample(
        &self,
        key_id: &[u8; 16],
        iv: &[u8; 16],
        ciphertext: &[u8],
    ) -> Result<Vec<u8>, MediaError> {
        let key = self
            .keys
            .get(key_id)
            .ok_or_else(|| MediaError::Eme(String::from("requested decryption key not usable")))?;
        let cipher = Aes128::new_from_slice(key)
            .map_err(|e| MediaError::Eme(format!("AES-128 key init error: {e}")))?;
        Ok(aes128_ctr_xor(&cipher, *iv, ciphertext))
    }
}

/// Applies AES-128-CTR keystream XOR (incrementing the 128-bit big-endian counter per 16-byte block).
fn aes128_ctr_xor(cipher: &Aes128, mut counter: [u8; 16], input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    for chunk in input.chunks(16) {
        let mut block = aes::Block::from(counter);
        cipher.encrypt_block(&mut block);
        for (i, &b) in chunk.iter().enumerate() {
            out.push(b ^ block[i]);
        }
        // Increment 128-bit big-endian counter
        let c = u128::from_be_bytes(counter).wrapping_add(1);
        counter = c.to_be_bytes();
    }
    out
}

fn decode_16_b64url(encoded: &str) -> Result<[u8; 16], MediaError> {
    let bytes = URL_SAFE_NO_PAD
        .decode(encoded.trim_end_matches('='))
        .map_err(|e| MediaError::Eme(format!("invalid base64url key/kid: {e}")))?;
    <[u8; 16]>::try_from(bytes.as_slice())
        .map_err(|_| MediaError::Eme(String::from("ClearKey key/kid must be exactly 16 bytes")))
}

fn extract_init_kids(
    init_data_type: InitDataType,
    init_data: &[u8],
) -> Result<Vec<[u8; 16]>, MediaError> {
    match init_data_type {
        InitDataType::KeyIds => {
            let parsed: ClearKeyInitKeyIds = serde_json::from_slice(init_data)
                .map_err(|e| MediaError::Eme(format!("invalid keyids JSON: {e}")))?;
            parsed.kids.iter().map(|k| decode_16_b64url(k)).collect()
        }
        InitDataType::Webm => {
            if init_data.len() != 16 {
                return Err(MediaError::Eme(String::from(
                    "WebM initData must be 16-byte KID",
                )));
            }
            let mut kid = [0_u8; 16];
            kid.copy_from_slice(init_data);
            Ok(vec![kid])
        }
        InitDataType::Cenc => {
            // Parse one or more concatenated `pssh` boxes and collect v1 KIDs
            let mut kids = Vec::new();
            let mut pos = 0usize;
            while pos + 8 <= init_data.len() {
                let sz = u32::from_be_bytes([
                    init_data[pos],
                    init_data[pos + 1],
                    init_data[pos + 2],
                    init_data[pos + 3],
                ]) as usize;
                if sz < 32 || pos + sz > init_data.len() {
                    break;
                }
                if &init_data[pos + 4..pos + 8] == b"pssh" {
                    let version = init_data[pos + 8];
                    if version > 0 && pos + 32 <= init_data.len() {
                        let count = u32::from_be_bytes([
                            init_data[pos + 28],
                            init_data[pos + 29],
                            init_data[pos + 30],
                            init_data[pos + 31],
                        ]) as usize;
                        let mut kpos = pos + 32;
                        for _ in 0..count {
                            if kpos + 16 > pos + sz {
                                break;
                            }
                            let mut kid = [0_u8; 16];
                            kid.copy_from_slice(&init_data[kpos..kpos + 16]);
                            kids.push(kid);
                            kpos += 16;
                        }
                    }
                }
                pos += sz;
            }
            Ok(kids)
        }
    }
}

/// Requested EME key system configuration passed to `request_media_key_system_access`.
#[derive(Debug, Clone)]
pub struct MediaKeySystemConfiguration {
    pub init_data_types: Vec<InitDataType>,
    pub video_content_types: Vec<String>,
    pub audio_content_types: Vec<String>,
    pub session_types: Vec<CdmSessionType>,
}

/// Granted EME key system capability handle (`MediaKeySystemAccess`).
pub struct MediaKeySystemAccess {
    pub key_system: String,
    pub configuration: MediaKeySystemConfiguration,
    adapter_factory: Box<dyn Fn() -> Box<dyn CdmAdapter>>,
}

impl MediaKeySystemAccess {
    /// Creates a `MediaKeys` instance backed by the granted `CdmAdapter`.
    #[must_use]
    pub fn create_media_keys(&self) -> Rc<RefCell<MediaKeys>> {
        let adapter = (self.adapter_factory)();
        Rc::new(RefCell::new(MediaKeys {
            key_system: self.key_system.clone(),
            adapter,
            next_session: 0,
        }))
    }
}

/// W3C EME `navigator.requestMediaKeySystemAccess(keySystem, supportedConfigurations)`.
/// Supports built-in `org.w3.clearkey` and any registered external `CdmAdapter`.
pub fn request_media_key_system_access(
    key_system: &str,
    configs: &[MediaKeySystemConfiguration],
    external_factory: Option<Box<dyn Fn() -> Box<dyn CdmAdapter>>>,
) -> Result<MediaKeySystemAccess, MediaError> {
    if configs.is_empty() {
        return Err(MediaError::Eme(String::from(
            "supportedConfigurations must not be empty",
        )));
    }
    let factory: Box<dyn Fn() -> Box<dyn CdmAdapter>> = if let Some(ext) = external_factory {
        ext
    } else if key_system == CLEARKEY_KEY_SYSTEM {
        Box::new(|| Box::new(ClearKeyCdm::new()))
    } else {
        return Err(MediaError::Eme(format!(
            "NotSupportedError: key system `{key_system}` is not installed"
        )));
    };

    let probe = factory();
    if probe.key_system() != key_system {
        return Err(MediaError::Eme(format!(
            "CDM adapter key system `{}` does not match `{key_system}`",
            probe.key_system()
        )));
    }
    let selected = configs
        .iter()
        .find(|cfg| {
            cfg.init_data_types
                .iter()
                .all(|&ty| probe.supports_init_data_type(ty))
        })
        .cloned()
        .ok_or_else(|| {
            MediaError::Eme(String::from(
                "NotSupportedError: no requested EME configuration supported",
            ))
        })?;

    Ok(MediaKeySystemAccess {
        key_system: key_system.to_owned(),
        configuration: selected,
        adapter_factory: factory,
    })
}

/// Active EME `MediaKeys` instance attached to an `HtmlMediaElement`.
pub struct MediaKeys {
    pub key_system: String,
    adapter: Box<dyn CdmAdapter>,
    next_session: u64,
}

impl std::fmt::Debug for MediaKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MediaKeys")
            .field("key_system", &self.key_system)
            .finish_non_exhaustive()
    }
}

impl MediaKeys {
    pub fn create_session(
        keys_rc: &Rc<RefCell<Self>>,
        session_type: CdmSessionType,
    ) -> Result<MediaKeySession, MediaError> {
        let session_id = {
            let mut this = keys_rc.borrow_mut();
            this.next_session += 1;
            let sid = format!("velo-eme-{}", this.next_session);
            this.adapter.create_session(&sid, session_type)?;
            sid
        };
        Ok(MediaKeySession {
            session_id,
            keys: Rc::clone(keys_rc),
            key_statuses: HashMap::new(),
            events: VecDeque::new(),
            closed: false,
        })
    }

    pub fn decrypt_sample(
        &self,
        key_id: &[u8; 16],
        iv: &[u8; 16],
        ciphertext: &[u8],
    ) -> Result<Vec<u8>, MediaError> {
        self.adapter.decrypt_sample(key_id, iv, ciphertext)
    }
}

/// Individual EME `MediaKeySession` managing license exchange and key statuses.
pub struct MediaKeySession {
    pub session_id: String,
    keys: Rc<RefCell<MediaKeys>>,
    pub key_statuses: HashMap<[u8; 16], KeyStatus>,
    events: VecDeque<MediaKeySessionEvent>,
    pub closed: bool,
}

impl MediaKeySession {
    pub fn generate_request(
        &mut self,
        init_data_type: InitDataType,
        init_data: &[u8],
    ) -> Result<Vec<u8>, MediaError> {
        if self.closed {
            return Err(MediaError::Eme(String::from("session is closed")));
        }
        let msg = self.keys.borrow_mut().adapter.generate_request(
            &self.session_id,
            init_data_type,
            init_data,
        )?;
        self.events.push_back(MediaKeySessionEvent::Message {
            message_type: String::from("license-request"),
            message: msg.clone(),
        });
        Ok(msg)
    }

    pub fn update(&mut self, response: &[u8]) -> Result<(), MediaError> {
        if self.closed {
            return Err(MediaError::Eme(String::from("session is closed")));
        }
        let updated = self
            .keys
            .borrow_mut()
            .adapter
            .update(&self.session_id, response)?;
        for (kid, status) in updated {
            self.key_statuses.insert(kid, status);
        }
        self.events
            .push_back(MediaKeySessionEvent::KeyStatusesChange);
        Ok(())
    }

    pub fn close(&mut self) -> Result<(), MediaError> {
        if !self.closed {
            self.keys
                .borrow_mut()
                .adapter
                .close_session(&self.session_id)?;
            for st in self.key_statuses.values_mut() {
                *st = KeyStatus::Released;
            }
            self.closed = true;
            self.events
                .push_back(MediaKeySessionEvent::KeyStatusesChange);
        }
        Ok(())
    }

    pub fn drain_events(&mut self) -> Vec<MediaKeySessionEvent> {
        self.events.drain(..).collect()
    }
}
