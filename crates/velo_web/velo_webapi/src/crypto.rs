//! WebCrypto API (`crypto.getRandomValues`, `crypto.randomUUID`, `crypto.subtle`)
//! backed strictly by `ring` and RustCrypto `aes`/`cbc` (zero hand-coded crypto tables):
//! - `AES-GCM` (128/256), `AES-CBC` (128/256 with PKCS#7)
//! - `ECDH` (P-256), `ECDSA` (P-256 / SHA-256), `Ed25519`, `X25519`
//! - `HMAC`, `SHA-256`, `SHA-384`, `SHA-512`, `HKDF`, `PBKDF2`

#![allow(clippy::unnecessary_wraps)]

use crate::helpers::{
    bytes_to_arraybuffer, def_host_fn, extract_bytes, get_prop_str, get_prop_val, set_prop_str,
    set_prop_val,
};
use aes::cipher::{BlockModeDecrypt, BlockModeEncrypt, KeyIvInit, block_padding::Pkcs7};
use ring::aead::{self, Aad, LessSafeKey, Nonce, UnboundKey};
use ring::agreement;
use ring::digest;
use ring::hkdf;
use ring::hmac;
use ring::pbkdf2;
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{self, KeyPair as _};
use std::cell::RefCell;
use std::collections::HashMap;
use std::num::NonZeroU32;
use std::rc::Rc;
use velo_js::event_loop::{new_pending_promise, reject_promise, resolve_promise};
use velo_js::heap::ObjectPayload;
use velo_js::{JsVal, Vm, VmError};

type Aes128CbcEnc = cbc::Encryptor<aes::Aes128>;
type Aes128CbcDec = cbc::Decryptor<aes::Aes128>;
type Aes256CbcEnc = cbc::Encryptor<aes::Aes256>;
type Aes256CbcDec = cbc::Decryptor<aes::Aes256>;

#[derive(Debug, Clone)]
enum StoredKeyMaterial {
    Symmetric {
        #[allow(dead_code)]
        alg: String,
        hash: Option<String>,
        bytes: Vec<u8>,
    },
    EcdhP256Private(Vec<u8>),
    EcdhP256Public(Vec<u8>),
    X25519Private(Vec<u8>),
    X25519Public(Vec<u8>),
    EcdsaP256Private(Vec<u8>),
    EcdsaP256Public(Vec<u8>),
    Ed25519Private(Vec<u8>),
    Ed25519Public(Vec<u8>),
}

#[derive(Debug, Clone)]
struct CryptoKeyEntry {
    #[allow(dead_code)]
    key_type: &'static str,
    extractable: bool,
    material: StoredKeyMaterial,
}

#[derive(Default)]
pub struct CryptoStore {
    next_id: u32,
    keys: HashMap<u32, CryptoKeyEntry>,
    ecdh_ephemeral_p256: HashMap<u32, agreement::EphemeralPrivateKey>,
    ecdh_ephemeral_x25519: HashMap<u32, agreement::EphemeralPrivateKey>,
}

impl CryptoStore {
    fn insert(&mut self, entry: CryptoKeyEntry) -> u32 {
        self.next_id += 1;
        let id = self.next_id;
        self.keys.insert(id, entry);
        id
    }
}

/// Installs `crypto` (`getRandomValues`, `randomUUID`, `subtle.*`) onto `vm.global`.
pub fn install_crypto(vm: &mut Vm) {
    let store = Rc::new(RefCell::new(CryptoStore::default()));
    let crypto_obj = vm.heap.alloc_plain(Some(vm.object_proto));
    let subtle_obj = vm.heap.alloc_plain(Some(vm.object_proto));

    def_host_fn(
        vm,
        crypto_obj,
        "getRandomValues",
        Vec::new(),
        Rc::new(|vm, _this, args| crypto_get_random_values(vm, args)),
    );
    def_host_fn(
        vm,
        crypto_obj,
        "randomUUID",
        Vec::new(),
        Rc::new(|vm, _this, _args| crypto_random_uuid(vm)),
    );

    let s = Rc::clone(&store);
    def_host_fn(
        vm,
        subtle_obj,
        "digest",
        Vec::new(),
        Rc::new(move |vm, _this, args| {
            let _ = &s;
            wrap_promise(vm, |vm| subtle_digest(vm, args))
        }),
    );
    let s = Rc::clone(&store);
    def_host_fn(
        vm,
        subtle_obj,
        "generateKey",
        Vec::new(),
        Rc::new(move |vm, _this, args| wrap_promise(vm, |vm| subtle_generate_key(vm, &s, args))),
    );
    let s = Rc::clone(&store);
    def_host_fn(
        vm,
        subtle_obj,
        "importKey",
        Vec::new(),
        Rc::new(move |vm, _this, args| wrap_promise(vm, |vm| subtle_import_key(vm, &s, args))),
    );
    let s = Rc::clone(&store);
    def_host_fn(
        vm,
        subtle_obj,
        "exportKey",
        Vec::new(),
        Rc::new(move |vm, _this, args| wrap_promise(vm, |vm| subtle_export_key(vm, &s, args))),
    );
    let s = Rc::clone(&store);
    def_host_fn(
        vm,
        subtle_obj,
        "encrypt",
        Vec::new(),
        Rc::new(move |vm, _this, args| wrap_promise(vm, |vm| subtle_encrypt(vm, &s, args))),
    );
    let s = Rc::clone(&store);
    def_host_fn(
        vm,
        subtle_obj,
        "decrypt",
        Vec::new(),
        Rc::new(move |vm, _this, args| wrap_promise(vm, |vm| subtle_decrypt(vm, &s, args))),
    );
    let s = Rc::clone(&store);
    def_host_fn(
        vm,
        subtle_obj,
        "sign",
        Vec::new(),
        Rc::new(move |vm, _this, args| wrap_promise(vm, |vm| subtle_sign(vm, &s, args))),
    );
    let s = Rc::clone(&store);
    def_host_fn(
        vm,
        subtle_obj,
        "verify",
        Vec::new(),
        Rc::new(move |vm, _this, args| wrap_promise(vm, |vm| subtle_verify(vm, &s, args))),
    );
    let s = Rc::clone(&store);
    def_host_fn(
        vm,
        subtle_obj,
        "deriveBits",
        Vec::new(),
        Rc::new(move |vm, _this, args| wrap_promise(vm, |vm| subtle_derive_bits(vm, &s, args))),
    );
    let s = Rc::clone(&store);
    def_host_fn(
        vm,
        subtle_obj,
        "deriveKey",
        Vec::new(),
        Rc::new(move |vm, _this, args| wrap_promise(vm, |vm| subtle_derive_key(vm, &s, args))),
    );

    set_prop_val(vm, crypto_obj, "subtle", JsVal::from_obj(subtle_obj));
    set_prop_val(vm, vm.global, "crypto", JsVal::from_obj(crypto_obj));
}

fn wrap_promise(
    vm: &mut Vm,
    op: impl FnOnce(&mut Vm) -> Result<JsVal, VmError>,
) -> Result<JsVal, VmError> {
    let p = new_pending_promise(vm);
    match op(vm) {
        Ok(val) => resolve_promise(vm, p, val),
        Err(err) => {
            let reason = vm.vm_error_to_js_val(&err);
            reject_promise(vm, p, reason);
        }
    }
    Ok(JsVal::from_obj(p))
}

fn crypto_get_random_values(vm: &mut Vm, args: &[JsVal]) -> Result<JsVal, VmError> {
    let target = args.first().copied().unwrap_or(JsVal::UNDEFINED);
    let Some(oid) = target.as_obj() else {
        return Err(VmError::TypeError(String::from(
            "getRandomValues requires a TypedArray",
        )));
    };
    let Some((kind, buffer, byte_offset, length)) =
        vm.heap.get(oid).and_then(|o| match o.payload {
            ObjectPayload::TypedArray {
                kind,
                buffer,
                byte_offset,
                length,
            } => Some((kind, buffer, byte_offset, length)),
            _ => None,
        })
    else {
        return Err(VmError::TypeError(String::from(
            "getRandomValues requires a TypedArray",
        )));
    };
    let byte_len = length * kind.element_bytes();
    if byte_len > 65536 {
        return Err(VmError::RangeError(String::from(
            "QuotaExceededError: max 65536 random bytes",
        )));
    }
    let rng = SystemRandom::new();
    if let Some(buf_obj) = vm.heap.get_mut(buffer)
        && let ObjectPayload::ArrayBuffer(bytes) = &mut buf_obj.payload
    {
        let end = byte_offset.saturating_add(byte_len).min(bytes.len());
        if byte_offset < end {
            rng.fill(&mut bytes[byte_offset..end])
                .map_err(|_| VmError::TypeError(String::from("CSPRNG failed")))?;
        }
    }
    Ok(target)
}

fn crypto_random_uuid(vm: &mut Vm) -> Result<JsVal, VmError> {
    let rng = SystemRandom::new();
    let mut b = [0_u8; 16];
    rng.fill(&mut b)
        .map_err(|_| VmError::TypeError(String::from("CSPRNG failed")))?;
    b[6] = (b[6] & 0x0F) | 0x40; // RFC 4122 version 4
    b[8] = (b[8] & 0x3F) | 0x80; // RFC 4122 variant 1
    let uuid = format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0],
        b[1],
        b[2],
        b[3],
        b[4],
        b[5],
        b[6],
        b[7],
        b[8],
        b[9],
        b[10],
        b[11],
        b[12],
        b[13],
        b[14],
        b[15]
    );
    Ok(JsVal::from_str(vm.heap.strings.intern(&uuid)))
}

fn alg_name(vm: &mut Vm, val: JsVal) -> String {
    if let Some(oid) = val.as_obj() {
        get_prop_str(vm, oid, "name").unwrap_or_default()
    } else {
        vm.to_string(val)
    }
    .to_ascii_uppercase()
}

fn hash_name_from_alg(vm: &mut Vm, alg_val: JsVal) -> String {
    if let Some(oid) = alg_val.as_obj()
        && let Some(h) = get_prop_val(vm, oid, "hash")
    {
        return alg_name(vm, h);
    }
    String::from("SHA-256")
}

fn wrap_crypto_key(vm: &mut Vm, id: u32, key_type: &str, alg: &str, extractable: bool) -> JsVal {
    let obj = vm.heap.alloc_plain(Some(vm.object_proto));
    set_prop_val(vm, obj, "__cryptoKeyId", JsVal::from_i32(id as i32));
    set_prop_str(vm, obj, "type", key_type);
    set_prop_val(vm, obj, "extractable", JsVal::from_bool(extractable));
    let alg_obj = vm.heap.alloc_plain(Some(vm.object_proto));
    set_prop_str(vm, alg_obj, "name", alg);
    set_prop_val(vm, obj, "algorithm", JsVal::from_obj(alg_obj));
    JsVal::from_obj(obj)
}

fn extract_key_id(vm: &mut Vm, val: JsVal) -> Result<u32, VmError> {
    let oid = val
        .as_obj()
        .ok_or_else(|| VmError::TypeError(String::from("expected CryptoKey")))?;
    let id = get_prop_val(vm, oid, "__cryptoKeyId")
        .and_then(JsVal::as_i32)
        .ok_or_else(|| VmError::TypeError(String::from("invalid CryptoKey")))?;
    Ok(id as u32)
}

fn subtle_digest(vm: &mut Vm, args: &[JsVal]) -> Result<JsVal, VmError> {
    let name = alg_name(vm, args.first().copied().unwrap_or(JsVal::UNDEFINED));
    let data = extract_bytes(vm, args.get(1).copied().unwrap_or(JsVal::UNDEFINED))?;
    let alg = match name.as_str() {
        "SHA-256" => &digest::SHA256,
        "SHA-384" => &digest::SHA384,
        "SHA-512" => &digest::SHA512,
        other => {
            return Err(VmError::TypeError(format!(
                "unsupported digest algorithm `{other}`"
            )));
        }
    };
    let d = digest::digest(alg, &data);
    Ok(bytes_to_arraybuffer(vm, d.as_ref().to_vec()))
}

fn subtle_generate_key(
    vm: &mut Vm,
    store: &Rc<RefCell<CryptoStore>>,
    args: &[JsVal],
) -> Result<JsVal, VmError> {
    let alg_val = args.first().copied().unwrap_or(JsVal::UNDEFINED);
    let extractable = args.get(1).copied().is_some_and(|v| vm.is_truthy(v));
    let name = alg_name(vm, alg_val);
    let rng = SystemRandom::new();

    match name.as_str() {
        "AES-GCM" | "AES-CBC" => {
            let bits = alg_val
                .as_obj()
                .and_then(|o| get_prop_val(vm, o, "length"))
                .map_or(256_usize, |v| vm.to_number(v) as usize);
            let byte_len = match bits {
                128 => 16,
                256 => 32,
                _ => {
                    return Err(VmError::RangeError(String::from(
                        "AES key length must be 128 or 256 bits",
                    )));
                }
            };
            let mut raw = vec![0_u8; byte_len];
            rng.fill(&mut raw)
                .map_err(|_| VmError::TypeError(String::from("CSPRNG failed")))?;
            let id = store.borrow_mut().insert(CryptoKeyEntry {
                key_type: "secret",
                extractable,
                material: StoredKeyMaterial::Symmetric {
                    alg: name.clone(),
                    hash: None,
                    bytes: raw,
                },
            });
            Ok(wrap_crypto_key(vm, id, "secret", &name, extractable))
        }
        "HMAC" => {
            let hash = hash_name_from_alg(vm, alg_val);
            let mut raw = vec![0_u8; 32];
            rng.fill(&mut raw)
                .map_err(|_| VmError::TypeError(String::from("CSPRNG failed")))?;
            let id = store.borrow_mut().insert(CryptoKeyEntry {
                key_type: "secret",
                extractable,
                material: StoredKeyMaterial::Symmetric {
                    alg: String::from("HMAC"),
                    hash: Some(hash),
                    bytes: raw,
                },
            });
            Ok(wrap_crypto_key(vm, id, "secret", "HMAC", extractable))
        }
        "ECDH" => {
            let priv_key = agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &rng)
                .map_err(|_| VmError::TypeError(String::from("ECDH keygen failed")))?;
            let pub_bytes = priv_key
                .compute_public_key()
                .map_err(|_| VmError::TypeError(String::from("ECDH pubkey failed")))?
                .as_ref()
                .to_vec();
            let mut st = store.borrow_mut();
            let priv_id = st.insert(CryptoKeyEntry {
                key_type: "private",
                extractable,
                material: StoredKeyMaterial::EcdhP256Private(pub_bytes.clone()),
            });
            st.ecdh_ephemeral_p256.insert(priv_id, priv_key);
            let pub_id = st.insert(CryptoKeyEntry {
                key_type: "public",
                extractable: true,
                material: StoredKeyMaterial::EcdhP256Public(pub_bytes),
            });
            drop(st);
            Ok(make_keypair_obj(vm, priv_id, pub_id, "ECDH", extractable))
        }
        "X25519" => {
            let priv_key = agreement::EphemeralPrivateKey::generate(&agreement::X25519, &rng)
                .map_err(|_| VmError::TypeError(String::from("X25519 keygen failed")))?;
            let pub_bytes = priv_key
                .compute_public_key()
                .map_err(|_| VmError::TypeError(String::from("X25519 pubkey failed")))?
                .as_ref()
                .to_vec();
            let mut st = store.borrow_mut();
            let priv_id = st.insert(CryptoKeyEntry {
                key_type: "private",
                extractable,
                material: StoredKeyMaterial::X25519Private(pub_bytes.clone()),
            });
            st.ecdh_ephemeral_x25519.insert(priv_id, priv_key);
            let pub_id = st.insert(CryptoKeyEntry {
                key_type: "public",
                extractable: true,
                material: StoredKeyMaterial::X25519Public(pub_bytes),
            });
            drop(st);
            Ok(make_keypair_obj(vm, priv_id, pub_id, "X25519", extractable))
        }
        "ECDSA" => {
            let pkcs8 = signature::EcdsaKeyPair::generate_pkcs8(
                &signature::ECDSA_P256_SHA256_FIXED_SIGNING,
                &rng,
            )
            .map_err(|_| VmError::TypeError(String::from("ECDSA keygen failed")))?;
            let kp = signature::EcdsaKeyPair::from_pkcs8(
                &signature::ECDSA_P256_SHA256_FIXED_SIGNING,
                pkcs8.as_ref(),
                &rng,
            )
            .map_err(|_| VmError::TypeError(String::from("ECDSA parse failed")))?;
            let pub_bytes = kp.public_key().as_ref().to_vec();
            let mut st = store.borrow_mut();
            let priv_id = st.insert(CryptoKeyEntry {
                key_type: "private",
                extractable,
                material: StoredKeyMaterial::EcdsaP256Private(pkcs8.as_ref().to_vec()),
            });
            let pub_id = st.insert(CryptoKeyEntry {
                key_type: "public",
                extractable: true,
                material: StoredKeyMaterial::EcdsaP256Public(pub_bytes),
            });
            drop(st);
            Ok(make_keypair_obj(vm, priv_id, pub_id, "ECDSA", extractable))
        }
        "ED25519" => {
            let pkcs8 = signature::Ed25519KeyPair::generate_pkcs8(&rng)
                .map_err(|_| VmError::TypeError(String::from("Ed25519 keygen failed")))?;
            let kp = signature::Ed25519KeyPair::from_pkcs8(pkcs8.as_ref())
                .map_err(|_| VmError::TypeError(String::from("Ed25519 parse failed")))?;
            let pub_bytes = kp.public_key().as_ref().to_vec();
            let mut st = store.borrow_mut();
            let priv_id = st.insert(CryptoKeyEntry {
                key_type: "private",
                extractable,
                material: StoredKeyMaterial::Ed25519Private(pkcs8.as_ref().to_vec()),
            });
            let pub_id = st.insert(CryptoKeyEntry {
                key_type: "public",
                extractable: true,
                material: StoredKeyMaterial::Ed25519Public(pub_bytes),
            });
            drop(st);
            Ok(make_keypair_obj(
                vm,
                priv_id,
                pub_id,
                "Ed25519",
                extractable,
            ))
        }
        other => Err(VmError::TypeError(format!(
            "unsupported generateKey algorithm `{other}`"
        ))),
    }
}

fn make_keypair_obj(vm: &mut Vm, priv_id: u32, pub_id: u32, alg: &str, extractable: bool) -> JsVal {
    let pair = vm.heap.alloc_plain(Some(vm.object_proto));
    let priv_k = wrap_crypto_key(vm, priv_id, "private", alg, extractable);
    let pub_k = wrap_crypto_key(vm, pub_id, "public", alg, true);
    set_prop_val(vm, pair, "privateKey", priv_k);
    set_prop_val(vm, pair, "publicKey", pub_k);
    JsVal::from_obj(pair)
}

fn subtle_import_key(
    vm: &mut Vm,
    store: &Rc<RefCell<CryptoStore>>,
    args: &[JsVal],
) -> Result<JsVal, VmError> {
    let format = vm
        .to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED))
        .to_ascii_lowercase();
    let bytes = extract_bytes(vm, args.get(1).copied().unwrap_or(JsVal::UNDEFINED))?;
    let alg_val = args.get(2).copied().unwrap_or(JsVal::UNDEFINED);
    let extractable = args.get(3).copied().is_some_and(|v| vm.is_truthy(v));
    let name = alg_name(vm, alg_val);

    let (key_type, material) = match (format.as_str(), name.as_str()) {
        ("raw", "AES-GCM" | "AES-CBC" | "HKDF" | "PBKDF2") => (
            "secret",
            StoredKeyMaterial::Symmetric {
                alg: name.clone(),
                hash: None,
                bytes,
            },
        ),
        ("raw", "HMAC") => (
            "secret",
            StoredKeyMaterial::Symmetric {
                alg: String::from("HMAC"),
                hash: Some(hash_name_from_alg(vm, alg_val)),
                bytes,
            },
        ),
        ("raw" | "spki", "ECDH") => ("public", StoredKeyMaterial::EcdhP256Public(bytes)),
        ("raw" | "spki", "X25519") => ("public", StoredKeyMaterial::X25519Public(bytes)),
        ("raw" | "spki", "ECDSA") => ("public", StoredKeyMaterial::EcdsaP256Public(bytes)),
        ("raw" | "spki", "ED25519") => ("public", StoredKeyMaterial::Ed25519Public(bytes)),
        ("pkcs8", "ECDSA") => ("private", StoredKeyMaterial::EcdsaP256Private(bytes)),
        ("pkcs8", "ED25519") => ("private", StoredKeyMaterial::Ed25519Private(bytes)),
        _ => {
            return Err(VmError::TypeError(format!(
                "unsupported importKey ({format}, {name})"
            )));
        }
    };

    let id = store.borrow_mut().insert(CryptoKeyEntry {
        key_type,
        extractable,
        material,
    });
    Ok(wrap_crypto_key(vm, id, key_type, &name, extractable))
}

fn subtle_export_key(
    vm: &mut Vm,
    store: &Rc<RefCell<CryptoStore>>,
    args: &[JsVal],
) -> Result<JsVal, VmError> {
    let key_id = extract_key_id(vm, args.get(1).copied().unwrap_or(JsVal::UNDEFINED))?;
    let bytes = {
        let st = store.borrow();
        let entry = st
            .keys
            .get(&key_id)
            .ok_or_else(|| VmError::TypeError(String::from("unknown CryptoKey")))?;
        if !entry.extractable {
            return Err(VmError::TypeError(String::from("key is not extractable")));
        }
        match &entry.material {
            StoredKeyMaterial::Symmetric { bytes, .. }
            | StoredKeyMaterial::EcdhP256Public(bytes)
            | StoredKeyMaterial::X25519Public(bytes)
            | StoredKeyMaterial::EcdsaP256Private(bytes)
            | StoredKeyMaterial::EcdsaP256Public(bytes)
            | StoredKeyMaterial::Ed25519Private(bytes)
            | StoredKeyMaterial::Ed25519Public(bytes)
            | StoredKeyMaterial::EcdhP256Private(bytes)
            | StoredKeyMaterial::X25519Private(bytes) => bytes.clone(),
        }
    };
    Ok(bytes_to_arraybuffer(vm, bytes))
}

fn subtle_encrypt(
    vm: &mut Vm,
    store: &Rc<RefCell<CryptoStore>>,
    args: &[JsVal],
) -> Result<JsVal, VmError> {
    let alg_val = args.first().copied().unwrap_or(JsVal::UNDEFINED);
    let key_id = extract_key_id(vm, args.get(1).copied().unwrap_or(JsVal::UNDEFINED))?;
    let plaintext = extract_bytes(vm, args.get(2).copied().unwrap_or(JsVal::UNDEFINED))?;
    let name = alg_name(vm, alg_val);

    let key_bytes = {
        let st = store.borrow();
        match st.keys.get(&key_id).map(|e| &e.material) {
            Some(StoredKeyMaterial::Symmetric { bytes, .. }) => bytes.clone(),
            _ => return Err(VmError::TypeError(String::from("expected symmetric key"))),
        }
    };

    let alg_oid = alg_val
        .as_obj()
        .ok_or_else(|| VmError::TypeError(String::from("algorithm must be an object")))?;
    let iv = get_prop_val(vm, alg_oid, "iv")
        .ok_or_else(|| VmError::TypeError(String::from("missing `iv`")))
        .and_then(|v| extract_bytes(vm, v))?;

    match name.as_str() {
        "AES-GCM" => {
            let aead_alg = match key_bytes.len() {
                16 => &aead::AES_128_GCM,
                32 => &aead::AES_256_GCM,
                _ => return Err(VmError::RangeError(String::from("invalid AES-GCM key len"))),
            };
            let nonce = Nonce::try_assume_unique_for_key(&iv)
                .map_err(|_| VmError::RangeError(String::from("AES-GCM IV must be 12 bytes")))?;
            let aad_bytes = get_prop_val(vm, alg_oid, "additionalData")
                .filter(|v| !v.is_nullish())
                .map(|v| extract_bytes(vm, v))
                .transpose()?
                .unwrap_or_default();
            let unbound = UnboundKey::new(aead_alg, &key_bytes)
                .map_err(|_| VmError::TypeError(String::from("invalid AES-GCM key")))?;
            let key = LessSafeKey::new(unbound);
            let mut in_out = plaintext;
            key.seal_in_place_append_tag(nonce, Aad::from(aad_bytes), &mut in_out)
                .map_err(|_| VmError::TypeError(String::from("AES-GCM encrypt failed")))?;
            Ok(bytes_to_arraybuffer(vm, in_out))
        }
        "AES-CBC" => {
            if iv.len() != 16 {
                return Err(VmError::RangeError(String::from(
                    "AES-CBC IV must be 16 bytes",
                )));
            }
            let ct = match key_bytes.len() {
                16 => Aes128CbcEnc::new_from_slices(&key_bytes, &iv)
                    .map_err(|_| VmError::TypeError(String::from("invalid AES-128-CBC key/iv")))?
                    .encrypt_padded_vec::<Pkcs7>(&plaintext),
                32 => Aes256CbcEnc::new_from_slices(&key_bytes, &iv)
                    .map_err(|_| VmError::TypeError(String::from("invalid AES-256-CBC key/iv")))?
                    .encrypt_padded_vec::<Pkcs7>(&plaintext),
                _ => return Err(VmError::RangeError(String::from("invalid AES-CBC key len"))),
            };
            Ok(bytes_to_arraybuffer(vm, ct))
        }
        other => Err(VmError::TypeError(format!(
            "unsupported encrypt algorithm `{other}`"
        ))),
    }
}

fn subtle_decrypt(
    vm: &mut Vm,
    store: &Rc<RefCell<CryptoStore>>,
    args: &[JsVal],
) -> Result<JsVal, VmError> {
    let alg_val = args.first().copied().unwrap_or(JsVal::UNDEFINED);
    let key_id = extract_key_id(vm, args.get(1).copied().unwrap_or(JsVal::UNDEFINED))?;
    let ciphertext = extract_bytes(vm, args.get(2).copied().unwrap_or(JsVal::UNDEFINED))?;
    let name = alg_name(vm, alg_val);

    let key_bytes = {
        let st = store.borrow();
        match st.keys.get(&key_id).map(|e| &e.material) {
            Some(StoredKeyMaterial::Symmetric { bytes, .. }) => bytes.clone(),
            _ => return Err(VmError::TypeError(String::from("expected symmetric key"))),
        }
    };
    let alg_oid = alg_val
        .as_obj()
        .ok_or_else(|| VmError::TypeError(String::from("algorithm must be an object")))?;
    let iv = get_prop_val(vm, alg_oid, "iv")
        .ok_or_else(|| VmError::TypeError(String::from("missing `iv`")))
        .and_then(|v| extract_bytes(vm, v))?;

    match name.as_str() {
        "AES-GCM" => {
            let aead_alg = match key_bytes.len() {
                16 => &aead::AES_128_GCM,
                32 => &aead::AES_256_GCM,
                _ => return Err(VmError::RangeError(String::from("invalid AES-GCM key len"))),
            };
            let nonce = Nonce::try_assume_unique_for_key(&iv)
                .map_err(|_| VmError::RangeError(String::from("AES-GCM IV must be 12 bytes")))?;
            let aad_bytes = get_prop_val(vm, alg_oid, "additionalData")
                .filter(|v| !v.is_nullish())
                .map(|v| extract_bytes(vm, v))
                .transpose()?
                .unwrap_or_default();
            let unbound = UnboundKey::new(aead_alg, &key_bytes)
                .map_err(|_| VmError::TypeError(String::from("invalid AES-GCM key")))?;
            let key = LessSafeKey::new(unbound);
            let mut in_out = ciphertext;
            let pt = key
                .open_in_place(nonce, Aad::from(aad_bytes), &mut in_out)
                .map_err(|_| VmError::TypeError(String::from("AES-GCM authentication failed")))?;
            Ok(bytes_to_arraybuffer(vm, pt.to_vec()))
        }
        "AES-CBC" => {
            if iv.len() != 16 {
                return Err(VmError::RangeError(String::from(
                    "AES-CBC IV must be 16 bytes",
                )));
            }
            let pt = match key_bytes.len() {
                16 => Aes128CbcDec::new_from_slices(&key_bytes, &iv)
                    .map_err(|_| VmError::TypeError(String::from("invalid AES-128-CBC key/iv")))?
                    .decrypt_padded_vec::<Pkcs7>(&ciphertext)
                    .map_err(|_| VmError::TypeError(String::from("AES-CBC unpad failed")))?,
                32 => Aes256CbcDec::new_from_slices(&key_bytes, &iv)
                    .map_err(|_| VmError::TypeError(String::from("invalid AES-256-CBC key/iv")))?
                    .decrypt_padded_vec::<Pkcs7>(&ciphertext)
                    .map_err(|_| VmError::TypeError(String::from("AES-CBC unpad failed")))?,
                _ => return Err(VmError::RangeError(String::from("invalid AES-CBC key len"))),
            };
            Ok(bytes_to_arraybuffer(vm, pt))
        }
        other => Err(VmError::TypeError(format!(
            "unsupported decrypt algorithm `{other}`"
        ))),
    }
}

fn subtle_sign(
    vm: &mut Vm,
    store: &Rc<RefCell<CryptoStore>>,
    args: &[JsVal],
) -> Result<JsVal, VmError> {
    let key_id = extract_key_id(vm, args.get(1).copied().unwrap_or(JsVal::UNDEFINED))?;
    let data = extract_bytes(vm, args.get(2).copied().unwrap_or(JsVal::UNDEFINED))?;
    let material = store
        .borrow()
        .keys
        .get(&key_id)
        .map(|e| e.material.clone())
        .ok_or_else(|| VmError::TypeError(String::from("unknown signing key")))?;

    match material {
        StoredKeyMaterial::Symmetric { hash, bytes, .. } => {
            let alg = hmac_alg(hash.as_deref().unwrap_or("SHA-256"));
            let key = hmac::Key::new(alg, &bytes);
            let tag = hmac::sign(&key, &data);
            Ok(bytes_to_arraybuffer(vm, tag.as_ref().to_vec()))
        }
        StoredKeyMaterial::EcdsaP256Private(pkcs8) => {
            let rng = SystemRandom::new();
            let kp = signature::EcdsaKeyPair::from_pkcs8(
                &signature::ECDSA_P256_SHA256_FIXED_SIGNING,
                &pkcs8,
                &rng,
            )
            .map_err(|_| VmError::TypeError(String::from("invalid ECDSA key")))?;
            let sig = kp
                .sign(&rng, &data)
                .map_err(|_| VmError::TypeError(String::from("ECDSA sign failed")))?;
            Ok(bytes_to_arraybuffer(vm, sig.as_ref().to_vec()))
        }
        StoredKeyMaterial::Ed25519Private(pkcs8) => {
            let kp = signature::Ed25519KeyPair::from_pkcs8(&pkcs8)
                .map_err(|_| VmError::TypeError(String::from("invalid Ed25519 key")))?;
            let sig = kp.sign(&data);
            Ok(bytes_to_arraybuffer(vm, sig.as_ref().to_vec()))
        }
        _ => Err(VmError::TypeError(String::from("key cannot sign"))),
    }
}

fn subtle_verify(
    vm: &mut Vm,
    store: &Rc<RefCell<CryptoStore>>,
    args: &[JsVal],
) -> Result<JsVal, VmError> {
    let key_id = extract_key_id(vm, args.get(1).copied().unwrap_or(JsVal::UNDEFINED))?;
    let sig = extract_bytes(vm, args.get(2).copied().unwrap_or(JsVal::UNDEFINED))?;
    let data = extract_bytes(vm, args.get(3).copied().unwrap_or(JsVal::UNDEFINED))?;
    let material = store
        .borrow()
        .keys
        .get(&key_id)
        .map(|e| e.material.clone())
        .ok_or_else(|| VmError::TypeError(String::from("unknown verify key")))?;

    let ok = match material {
        StoredKeyMaterial::Symmetric { hash, bytes, .. } => {
            let alg = hmac_alg(hash.as_deref().unwrap_or("SHA-256"));
            let key = hmac::Key::new(alg, &bytes);
            hmac::verify(&key, &data, &sig).is_ok()
        }
        StoredKeyMaterial::EcdsaP256Public(pub_bytes) => {
            let pk =
                signature::UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_FIXED, &pub_bytes);
            pk.verify(&data, &sig).is_ok()
        }
        StoredKeyMaterial::Ed25519Public(pub_bytes) => {
            let pk = signature::UnparsedPublicKey::new(&signature::ED25519, &pub_bytes);
            pk.verify(&data, &sig).is_ok()
        }
        _ => return Err(VmError::TypeError(String::from("key cannot verify"))),
    };
    Ok(JsVal::from_bool(ok))
}

fn hmac_alg(hash: &str) -> hmac::Algorithm {
    match hash.to_ascii_uppercase().as_str() {
        "SHA-384" => hmac::HMAC_SHA384,
        "SHA-512" => hmac::HMAC_SHA512,
        _ => hmac::HMAC_SHA256,
    }
}

fn derive_raw_bits(
    vm: &mut Vm,
    store: &Rc<RefCell<CryptoStore>>,
    alg_val: JsVal,
    base_key_val: JsVal,
    bit_len: usize,
) -> Result<Vec<u8>, VmError> {
    if !bit_len.is_multiple_of(8) || bit_len == 0 {
        return Err(VmError::RangeError(String::from(
            "deriveBits length must be a positive multiple of 8",
        )));
    }
    let byte_len = bit_len / 8;
    let name = alg_name(vm, alg_val);
    let base_id = extract_key_id(vm, base_key_val)?;
    let alg_oid = alg_val
        .as_obj()
        .ok_or_else(|| VmError::TypeError(String::from("derive algorithm must be an object")))?;

    match name.as_str() {
        "ECDH" => {
            let pub_val = get_prop_val(vm, alg_oid, "public")
                .ok_or_else(|| VmError::TypeError(String::from("ECDH missing `public` key")))?;
            let pub_id = extract_key_id(vm, pub_val)?;
            let peer_bytes = {
                let st = store.borrow();
                match st.keys.get(&pub_id).map(|e| &e.material) {
                    Some(StoredKeyMaterial::EcdhP256Public(b)) => b.clone(),
                    _ => {
                        return Err(VmError::TypeError(String::from(
                            "ECDH public must be a P-256 public key",
                        )));
                    }
                }
            };
            let priv_key = store
                .borrow_mut()
                .ecdh_ephemeral_p256
                .remove(&base_id)
                .ok_or_else(|| {
                    VmError::TypeError(String::from("ECDH private key missing or already consumed"))
                })?;
            let peer_pub = agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, &peer_bytes);
            let shared = agreement::agree_ephemeral(priv_key, &peer_pub, |secret| {
                secret[..byte_len.min(secret.len())].to_vec()
            })
            .map_err(|_| VmError::TypeError(String::from("ECDH agreement failed")))?;
            Ok(shared)
        }
        "X25519" => {
            let pub_val = get_prop_val(vm, alg_oid, "public")
                .ok_or_else(|| VmError::TypeError(String::from("X25519 missing `public` key")))?;
            let pub_id = extract_key_id(vm, pub_val)?;
            let peer_bytes = {
                let st = store.borrow();
                match st.keys.get(&pub_id).map(|e| &e.material) {
                    Some(StoredKeyMaterial::X25519Public(b)) => b.clone(),
                    _ => {
                        return Err(VmError::TypeError(String::from(
                            "X25519 public must be an X25519 public key",
                        )));
                    }
                }
            };
            let priv_key = store
                .borrow_mut()
                .ecdh_ephemeral_x25519
                .remove(&base_id)
                .ok_or_else(|| {
                    VmError::TypeError(String::from("X25519 private key missing or consumed"))
                })?;
            let peer_pub = agreement::UnparsedPublicKey::new(&agreement::X25519, &peer_bytes);
            let shared = agreement::agree_ephemeral(priv_key, &peer_pub, |secret| {
                secret[..byte_len.min(secret.len())].to_vec()
            })
            .map_err(|_| VmError::TypeError(String::from("X25519 agreement failed")))?;
            Ok(shared)
        }
        "HKDF" => {
            let ikm = {
                let st = store.borrow();
                match st.keys.get(&base_id).map(|e| &e.material) {
                    Some(StoredKeyMaterial::Symmetric { bytes, .. }) => bytes.clone(),
                    _ => {
                        return Err(VmError::TypeError(String::from(
                            "HKDF needs raw secret key",
                        )));
                    }
                }
            };
            let hash = hash_name_from_alg(vm, alg_val);
            let salt_bytes = get_prop_val(vm, alg_oid, "salt")
                .map(|v| extract_bytes(vm, v))
                .transpose()?
                .unwrap_or_default();
            let info_bytes = get_prop_val(vm, alg_oid, "info")
                .map(|v| extract_bytes(vm, v))
                .transpose()?
                .unwrap_or_default();
            let hkdf_alg = match hash.as_str() {
                "SHA-384" => hkdf::HKDF_SHA384,
                "SHA-512" => hkdf::HKDF_SHA512,
                _ => hkdf::HKDF_SHA256,
            };
            let salt = hkdf::Salt::new(hkdf_alg, &salt_bytes);
            let prk = salt.extract(&ikm);
            let info_slices = [info_bytes.as_slice()];
            let okm = prk
                .expand(&info_slices, HkdfLen(byte_len))
                .map_err(|_| VmError::TypeError(String::from("HKDF expand failed")))?;
            let mut out = vec![0_u8; byte_len];
            okm.fill(&mut out)
                .map_err(|_| VmError::TypeError(String::from("HKDF fill failed")))?;
            Ok(out)
        }
        "PBKDF2" => {
            let password = {
                let st = store.borrow();
                match st.keys.get(&base_id).map(|e| &e.material) {
                    Some(StoredKeyMaterial::Symmetric { bytes, .. }) => bytes.clone(),
                    _ => return Err(VmError::TypeError(String::from("PBKDF2 needs raw key"))),
                }
            };
            let hash = hash_name_from_alg(vm, alg_val);
            let salt_bytes = get_prop_val(vm, alg_oid, "salt")
                .map(|v| extract_bytes(vm, v))
                .transpose()?
                .unwrap_or_default();
            let iters = get_prop_val(vm, alg_oid, "iterations")
                .map_or(1_u32, |v| (vm.to_number(v) as u32).max(1));
            let pbkdf2_alg = match hash.as_str() {
                "SHA-384" => pbkdf2::PBKDF2_HMAC_SHA384,
                "SHA-512" => pbkdf2::PBKDF2_HMAC_SHA512,
                _ => pbkdf2::PBKDF2_HMAC_SHA256,
            };
            let mut out = vec![0_u8; byte_len];
            let nz = NonZeroU32::new(iters).unwrap_or(NonZeroU32::MIN);
            pbkdf2::derive(pbkdf2_alg, nz, &salt_bytes, &password, &mut out);
            Ok(out)
        }
        other => Err(VmError::TypeError(format!(
            "unsupported derive algorithm `{other}`"
        ))),
    }
}

struct HkdfLen(usize);
impl hkdf::KeyType for HkdfLen {
    fn len(&self) -> usize {
        self.0
    }
}

fn subtle_derive_bits(
    vm: &mut Vm,
    store: &Rc<RefCell<CryptoStore>>,
    args: &[JsVal],
) -> Result<JsVal, VmError> {
    let alg_val = args.first().copied().unwrap_or(JsVal::UNDEFINED);
    let base_key = args.get(1).copied().unwrap_or(JsVal::UNDEFINED);
    let bit_len = args
        .get(2)
        .map_or(256_usize, |&v| vm.to_number(v).max(0.0) as usize);
    let bytes = derive_raw_bits(vm, store, alg_val, base_key, bit_len)?;
    Ok(bytes_to_arraybuffer(vm, bytes))
}

fn subtle_derive_key(
    vm: &mut Vm,
    store: &Rc<RefCell<CryptoStore>>,
    args: &[JsVal],
) -> Result<JsVal, VmError> {
    let alg_val = args.first().copied().unwrap_or(JsVal::UNDEFINED);
    let base_key = args.get(1).copied().unwrap_or(JsVal::UNDEFINED);
    let derived_alg = args.get(2).copied().unwrap_or(JsVal::UNDEFINED);
    let extractable = args.get(3).copied().is_some_and(|v| vm.is_truthy(v));

    let derived_name = alg_name(vm, derived_alg);
    let bit_len = derived_alg
        .as_obj()
        .and_then(|o| get_prop_val(vm, o, "length"))
        .map_or(256_usize, |v| vm.to_number(v) as usize);
    let bytes = derive_raw_bits(vm, store, alg_val, base_key, bit_len)?;
    let hash = (derived_name == "HMAC").then(|| hash_name_from_alg(vm, derived_alg));

    let id = store.borrow_mut().insert(CryptoKeyEntry {
        key_type: "secret",
        extractable,
        material: StoredKeyMaterial::Symmetric {
            alg: derived_name.clone(),
            hash,
            bytes,
        },
    });
    Ok(wrap_crypto_key(
        vm,
        id,
        "secret",
        &derived_name,
        extractable,
    ))
}
