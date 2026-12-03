//! End-to-end encryption primitives for TactInput.
//!
//! Pure offline cryptography with zero network dependencies:
//! - X25519 device identity keypairs and Diffie-Hellman key agreement (`x25519-dalek`)
//! - HKDF-SHA256 domain-separated room / pairwise / auth / storage key derivation
//! - Authenticated encryption via XChaCha20-Poly1305 (default) and AES-256-GCM
//! - Opaque binary wire envelope serialization with AAD header binding

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce as AesNonce};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use x25519_dalek::{PublicKey, StaticSecret};
use zeroize::{Zeroize, ZeroizeOnDrop};

/// Binary magic bytes identifying a TactInput wire envelope.
pub const ENVELOPE_MAGIC: [u8; 4] = *b"TACT";
/// Current wire envelope protocol version.
pub const ENVELOPE_VERSION: u8 = 1;
/// Flag bit indicating an ephemeral X25519 public key is embedded in the envelope.
pub const FLAG_EPHEMERAL_PUBKEY: u8 = 0x01;
/// Maximum permitted sender ID length in bytes.
pub const MAX_SENDER_ID_BYTES: usize = 128;
/// Maximum permitted ciphertext length in a single envelope (1 MiB).
pub const MAX_ENVELOPE_CIPHERTEXT_BYTES: usize = 1024 * 1024;
/// Key verification sentinel plaintext stored in encrypted local `clipboard.db`.
pub const STORAGE_KEY_CHECK_PLAINTEXT: &[u8] = b"TACTINPUT-STORAGE-KEY-CHECK-V1";
/// AAD binding for the encrypted local `clipboard.db` key verification sentinel.
pub const STORAGE_KEY_CHECK_AAD: &[u8] = b"tactinput/v1/storage-key-check";
/// AAD binding for encrypted App Group outbox blobs passed from offline IME to Host App.
pub const OUTBOX_BLOB_AAD: &[u8] = b"tactinput/v1/appgroup-outbox";

const DEFAULT_HKDF_SALT: &[u8] = b"tactinput-v1-default-salt";
const INFO_ROOM_ENC_KEY: &[u8] = b"tactinput/v1/room-encryption-key";
const INFO_ROOM_ID: &[u8] = b"tactinput/v1/room-id";
const INFO_RELAY_AUTH_TOKEN: &[u8] = b"tactinput/v1/relay-auth-token";
const INFO_LOCAL_STORAGE_KEY: &[u8] = b"tactinput/v1/local-storage-key";
const INFO_PAIRWISE_KEY: &[u8] = b"tactinput/v1/pairwise-key";

type HmacSha256 = Hmac<Sha256>;

/// Errors produced by E2EE cryptographic operations and envelope decoding.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum CryptoError {
    #[error("shared secret must not be empty")]
    EmptySecret,
    #[error("X25519 shared secret is degenerate (all zero)")]
    WeakSharedSecret,
    #[error("HKDF key expansion failed")]
    KeyDerivationFailed,
    #[error("invalid nonce length: expected {expected}, got {actual}")]
    InvalidNonceLength { expected: usize, actual: usize },
    #[error("AEAD encryption failed")]
    EncryptionFailed,
    #[error("AEAD authentication or decryption failed")]
    DecryptionFailed,
    #[error("invalid envelope magic bytes")]
    InvalidMagic,
    #[error("unsupported envelope version: {0}")]
    UnsupportedVersion(u8),
    #[error("unknown cipher suite id: {0}")]
    UnknownCipherSuite(u8),
    #[error("envelope truncated or malformed")]
    MalformedEnvelope,
    #[error("sender id invalid or exceeds {MAX_SENDER_ID_BYTES} bytes")]
    InvalidSenderId,
    #[error("ciphertext exceeds maximum allowed size ({MAX_ENVELOPE_CIPHERTEXT_BYTES} bytes)")]
    PayloadTooLarge,
    #[error("missing ephemeral public key for pairwise envelope")]
    MissingEphemeralKey,
    #[error("clipboard payload serialization failed: {0}")]
    PayloadEncoding(String),
}

/// Supported authenticated encryption cipher suites.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum CipherSuite {
    /// XChaCha20-Poly1305 with 192-bit (24-byte) random nonces. Recommended default.
    XChaCha20Poly1305 = 1,
    /// AES-256-GCM with 96-bit (12-byte) random nonces.
    Aes256Gcm = 2,
}

impl CipherSuite {
    /// Nonce length in bytes required by this cipher suite.
    pub const fn nonce_len(self) -> usize {
        match self {
            Self::XChaCha20Poly1305 => 24,
            Self::Aes256Gcm => 12,
        }
    }

    /// Decode a cipher suite from its wire byte identifier.
    pub fn from_u8(byte: u8) -> Result<Self, CryptoError> {
        match byte {
            1 => Ok(Self::XChaCha20Poly1305),
            2 => Ok(Self::Aes256Gcm),
            other => Err(CryptoError::UnknownCipherSuite(other)),
        }
    }
}

/// Long-term or ephemeral X25519 device identity keypair.
pub struct DeviceKeypair {
    secret: StaticSecret,
    public: PublicKey,
}

impl std::fmt::Debug for DeviceKeypair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceKeypair")
            .field("public_key", &hex::encode(self.public.as_bytes()))
            .field("secret", &"<redacted>")
            .finish()
    }
}

impl DeviceKeypair {
    /// Generate a fresh random X25519 device keypair using OS CSPRNG.
    pub fn generate() -> Self {
        let secret = StaticSecret::random_from_rng(OsRng);
        let public = PublicKey::from(&secret);
        Self { secret, public }
    }

    /// Reconstruct a keypair from a 32-byte raw X25519 secret scalar.
    pub fn from_secret_bytes(secret_bytes: [u8; 32]) -> Self {
        let secret = StaticSecret::from(secret_bytes);
        let public = PublicKey::from(&secret);
        Self { secret, public }
    }

    /// Return the 32-byte public key.
    pub fn public_key_bytes(&self) -> [u8; 32] {
        *self.public.as_bytes()
    }

    /// Return the 32-byte secret key material (caller should zeroize when done).
    pub fn secret_key_bytes(&self) -> [u8; 32] {
        self.secret.to_bytes()
    }

    /// Derive a deterministic URL-safe device fingerprint ID from the public key.
    pub fn device_fingerprint(&self) -> String {
        let digest = Sha256::digest(self.public.as_bytes());
        hex::encode(&digest[..16])
    }

    /// Perform X25519 Diffie-Hellman with a peer's 32-byte public key.
    pub fn diffie_hellman(&self, peer_public: &[u8; 32]) -> Result<SharedSecretBytes, CryptoError> {
        let peer = PublicKey::from(*peer_public);
        let shared = self.secret.diffie_hellman(&peer);
        let bytes = *shared.as_bytes();
        if bytes.iter().all(|&b| b == 0) {
            return Err(CryptoError::WeakSharedSecret);
        }
        Ok(SharedSecretBytes(bytes))
    }
}

/// Zeroize-on-drop wrapper around raw 32-byte shared secret bytes.
#[derive(Zeroize, ZeroizeOnDrop)]
pub struct SharedSecretBytes(pub [u8; 32]);

impl SharedSecretBytes {
    /// Access the raw shared secret bytes.
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

/// Domain-separated keys derived from a pairing secret / room passphrase.
///
/// The relay server only ever sees `room_id` (and optionally `relay_auth_token`),
/// neither of which can be reversed to obtain `encryption_key` or `storage_key`.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct RoomKeys {
    /// Symmetric 256-bit key for clipboard payload AEAD encryption.
    pub encryption_key: [u8; 32],
    /// Opaque 64-char hex room identifier safe to share with the zero-knowledge relay.
    #[zeroize(skip)]
    pub room_id: String,
    /// Optional 64-char hex token for relay authentication without revealing encryption keys.
    pub relay_auth_token: String,
    /// Symmetric 256-bit key dedicated to local encrypted clipboard storage.
    pub storage_key: [u8; 32],
}

impl std::fmt::Debug for RoomKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RoomKeys")
            .field("room_id", &self.room_id)
            .field("encryption_key", &"<redacted>")
            .field("relay_auth_token", &"<redacted>")
            .field("storage_key", &"<redacted>")
            .finish()
    }
}

/// Derive all domain-separated room keys using HKDF-SHA256.
pub fn derive_room_keys(shared_secret: &[u8], salt: &[u8]) -> Result<RoomKeys, CryptoError> {
    if shared_secret.is_empty() {
        return Err(CryptoError::EmptySecret);
    }

    let effective_salt = if salt.is_empty() {
        DEFAULT_HKDF_SALT
    } else {
        salt
    };
    let hk = Hkdf::<Sha256>::new(Some(effective_salt), shared_secret);

    let mut encryption_key = [0u8; 32];
    hk.expand(INFO_ROOM_ENC_KEY, &mut encryption_key)
        .map_err(|_| CryptoError::KeyDerivationFailed)?;

    let mut room_id_raw = [0u8; 32];
    hk.expand(INFO_ROOM_ID, &mut room_id_raw)
        .map_err(|_| CryptoError::KeyDerivationFailed)?;

    let mut relay_token_raw = [0u8; 32];
    hk.expand(INFO_RELAY_AUTH_TOKEN, &mut relay_token_raw)
        .map_err(|_| CryptoError::KeyDerivationFailed)?;

    let mut storage_key = [0u8; 32];
    hk.expand(INFO_LOCAL_STORAGE_KEY, &mut storage_key)
        .map_err(|_| CryptoError::KeyDerivationFailed)?;

    let room_id = hex::encode(room_id_raw);
    let relay_auth_token = hex::encode(relay_token_raw);
    relay_token_raw.zeroize();

    Ok(RoomKeys {
        encryption_key,
        room_id,
        relay_auth_token,
        storage_key,
    })
}

/// Derive a 256-bit pairwise session key from X25519 ECDH + HKDF-SHA256.
pub fn derive_pairwise_key(
    our_keypair: &DeviceKeypair,
    peer_public_key: &[u8; 32],
    salt: &[u8],
) -> Result<[u8; 32], CryptoError> {
    let shared = our_keypair.diffie_hellman(peer_public_key)?;
    let effective_salt = if salt.is_empty() {
        DEFAULT_HKDF_SALT
    } else {
        salt
    };
    let hk = Hkdf::<Sha256>::new(Some(effective_salt), shared.as_bytes());
    let mut key = [0u8; 32];
    hk.expand(INFO_PAIRWISE_KEY, &mut key)
        .map_err(|_| CryptoError::KeyDerivationFailed)?;
    Ok(key)
}

/// Compute the relay HMAC-SHA256 signature matching the relay-server wire protocol:
/// `hex(HMAC-SHA256(secret, "{room_id}:{unix_secs}"))`.
pub fn compute_relay_hmac(secret: &[u8], room_id: &str, unix_secs: u64) -> String {
    let mut mac = <HmacSha256 as Mac>::new_from_slice(secret).expect("HMAC accepts any key length");
    mac.update(room_id.as_bytes());
    mac.update(b":");
    mac.update(unix_secs.to_string().as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

/// Generate a cryptographically secure random 256-bit (64 lowercase hex char) room secret.
pub fn generate_room_secret_hex() -> String {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

/// Build the canonical AAD for an encrypted `clipboard_history` SQLite row.
pub fn build_storage_record_aad(id: &str, created_at_ms: u64, content_hash: &str) -> Vec<u8> {
    let mut aad = Vec::with_capacity(32 + id.len() + content_hash.len());
    aad.extend_from_slice(b"tactinput/v1/history-row:");
    aad.extend_from_slice(id.as_bytes());
    aad.push(b':');
    aad.extend_from_slice(&created_at_ms.to_be_bytes());
    aad.push(b':');
    aad.extend_from_slice(content_hash.as_bytes());
    aad
}

/// Generate a cryptographically secure random nonce for the given cipher suite.
pub fn generate_nonce(cipher: CipherSuite) -> Vec<u8> {
    let mut nonce = vec![0u8; cipher.nonce_len()];
    OsRng.fill_bytes(&mut nonce);
    nonce
}

/// Encrypt plaintext using the chosen AEAD cipher suite and associated data.
pub fn encrypt_aead(
    cipher: CipherSuite,
    key: &[u8; 32],
    nonce: &[u8],
    aad: &[u8],
    plaintext: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    let expected = cipher.nonce_len();
    if nonce.len() != expected {
        return Err(CryptoError::InvalidNonceLength {
            expected,
            actual: nonce.len(),
        });
    }

    let payload = Payload {
        msg: plaintext,
        aad,
    };

    match cipher {
        CipherSuite::XChaCha20Poly1305 => {
            let aead = XChaCha20Poly1305::new(key.into());
            let xnonce = XNonce::from_slice(nonce);
            aead.encrypt(xnonce, payload)
                .map_err(|_| CryptoError::EncryptionFailed)
        }
        CipherSuite::Aes256Gcm => {
            let aead = Aes256Gcm::new(key.into());
            let aes_nonce = AesNonce::from_slice(nonce);
            aead.encrypt(aes_nonce, payload)
                .map_err(|_| CryptoError::EncryptionFailed)
        }
    }
}

/// Decrypt ciphertext using the chosen AEAD cipher suite and associated data.
pub fn decrypt_aead(
    cipher: CipherSuite,
    key: &[u8; 32],
    nonce: &[u8],
    aad: &[u8],
    ciphertext: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    let expected = cipher.nonce_len();
    if nonce.len() != expected {
        return Err(CryptoError::InvalidNonceLength {
            expected,
            actual: nonce.len(),
        });
    }

    let payload = Payload {
        msg: ciphertext,
        aad,
    };

    match cipher {
        CipherSuite::XChaCha20Poly1305 => {
            let aead = XChaCha20Poly1305::new(key.into());
            let xnonce = XNonce::from_slice(nonce);
            aead.decrypt(xnonce, payload)
                .map_err(|_| CryptoError::DecryptionFailed)
        }
        CipherSuite::Aes256Gcm => {
            let aead = Aes256Gcm::new(key.into());
            let aes_nonce = AesNonce::from_slice(nonce);
            aead.decrypt(aes_nonce, payload)
                .map_err(|_| CryptoError::DecryptionFailed)
        }
    }
}

/// Opaque encrypted envelope transmitted over LAN or the zero-knowledge relay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireEnvelope {
    pub version: u8,
    pub cipher: CipherSuite,
    pub flags: u8,
    pub sender_id: String,
    pub message_id: [u8; 16],
    pub timestamp_ms: u64,
    pub ephemeral_pubkey: Option<[u8; 32]>,
    pub nonce: Vec<u8>,
    pub ciphertext: Vec<u8>,
}

impl WireEnvelope {
    /// Encrypt plaintext for a shared room using the room's symmetric encryption key.
    pub fn seal_room(
        cipher: CipherSuite,
        room_key: &[u8; 32],
        room_id: &str,
        sender_id: impl Into<String>,
        timestamp_ms: u64,
        plaintext: &[u8],
    ) -> Result<Self, CryptoError> {
        let sender_id = sender_id.into();
        validate_sender_id(&sender_id)?;

        let mut message_id = [0u8; 16];
        OsRng.fill_bytes(&mut message_id);
        let nonce = generate_nonce(cipher);
        let flags = 0u8;

        let aad = build_room_aad(
            ENVELOPE_VERSION,
            cipher,
            flags,
            room_id,
            &sender_id,
            &message_id,
            timestamp_ms,
        );
        let ciphertext = encrypt_aead(cipher, room_key, &nonce, &aad, plaintext)?;
        if ciphertext.len() > MAX_ENVELOPE_CIPHERTEXT_BYTES {
            return Err(CryptoError::PayloadTooLarge);
        }

        Ok(Self {
            version: ENVELOPE_VERSION,
            cipher,
            flags,
            sender_id,
            message_id,
            timestamp_ms,
            ephemeral_pubkey: None,
            nonce,
            ciphertext,
        })
    }

    /// Authenticate and decrypt a room envelope.
    pub fn open_room(&self, room_key: &[u8; 32], room_id: &str) -> Result<Vec<u8>, CryptoError> {
        if self.version != ENVELOPE_VERSION {
            return Err(CryptoError::UnsupportedVersion(self.version));
        }
        let aad = build_room_aad(
            self.version,
            self.cipher,
            self.flags,
            room_id,
            &self.sender_id,
            &self.message_id,
            self.timestamp_ms,
        );
        decrypt_aead(self.cipher, room_key, &self.nonce, &aad, &self.ciphertext)
    }

    /// Encrypt plaintext directly to a recipient's X25519 public key using an ephemeral
    /// X25519 keypair (forward-secret sealed box for pairing or peer-to-peer handshakes).
    pub fn seal_pairwise(
        cipher: CipherSuite,
        sender_id: impl Into<String>,
        recipient_public_key: &[u8; 32],
        timestamp_ms: u64,
        plaintext: &[u8],
    ) -> Result<Self, CryptoError> {
        let sender_id = sender_id.into();
        validate_sender_id(&sender_id)?;

        let ephemeral = DeviceKeypair::generate();
        let eph_pub = ephemeral.public_key_bytes();

        let mut message_id = [0u8; 16];
        OsRng.fill_bytes(&mut message_id);
        let nonce = generate_nonce(cipher);
        let flags = FLAG_EPHEMERAL_PUBKEY;

        let key = derive_pairwise_key(&ephemeral, recipient_public_key, &message_id)?;
        let aad = build_pairwise_aad(
            ENVELOPE_VERSION,
            cipher,
            flags,
            &eph_pub,
            recipient_public_key,
            &sender_id,
            &message_id,
            timestamp_ms,
        );
        let ciphertext = encrypt_aead(cipher, &key, &nonce, &aad, plaintext)?;
        if ciphertext.len() > MAX_ENVELOPE_CIPHERTEXT_BYTES {
            return Err(CryptoError::PayloadTooLarge);
        }

        Ok(Self {
            version: ENVELOPE_VERSION,
            cipher,
            flags,
            sender_id,
            message_id,
            timestamp_ms,
            ephemeral_pubkey: Some(eph_pub),
            nonce,
            ciphertext,
        })
    }

    /// Decrypt a pairwise sealed envelope using the recipient's X25519 keypair.
    pub fn open_pairwise(&self, recipient_keypair: &DeviceKeypair) -> Result<Vec<u8>, CryptoError> {
        if self.version != ENVELOPE_VERSION {
            return Err(CryptoError::UnsupportedVersion(self.version));
        }
        let eph_pub = self
            .ephemeral_pubkey
            .ok_or(CryptoError::MissingEphemeralKey)?;
        let recipient_pub = recipient_keypair.public_key_bytes();
        let key = derive_pairwise_key(recipient_keypair, &eph_pub, &self.message_id)?;
        let aad = build_pairwise_aad(
            self.version,
            self.cipher,
            self.flags,
            &eph_pub,
            &recipient_pub,
            &self.sender_id,
            &self.message_id,
            self.timestamp_ms,
        );
        decrypt_aead(self.cipher, &key, &self.nonce, &aad, &self.ciphertext)
    }

    /// Serialize the envelope into its compact opaque binary wire format.
    pub fn to_bytes(&self) -> Result<Vec<u8>, CryptoError> {
        validate_sender_id(&self.sender_id)?;
        if self.ciphertext.len() > MAX_ENVELOPE_CIPHERTEXT_BYTES {
            return Err(CryptoError::PayloadTooLarge);
        }
        let expected_nonce = self.cipher.nonce_len();
        if self.nonce.len() != expected_nonce {
            return Err(CryptoError::InvalidNonceLength {
                expected: expected_nonce,
                actual: self.nonce.len(),
            });
        }

        let sender_bytes = self.sender_id.as_bytes();
        let has_eph = self.ephemeral_pubkey.is_some();
        let flags = if has_eph {
            self.flags | FLAG_EPHEMERAL_PUBKEY
        } else {
            self.flags & !FLAG_EPHEMERAL_PUBKEY
        };

        let capacity = 4
            + 1
            + 1
            + 1
            + 2
            + sender_bytes.len()
            + 16
            + 8
            + if has_eph { 32 } else { 0 }
            + 1
            + self.nonce.len()
            + 4
            + self.ciphertext.len();

        let mut out = Vec::with_capacity(capacity);
        out.extend_from_slice(&ENVELOPE_MAGIC);
        out.push(self.version);
        out.push(self.cipher as u8);
        out.push(flags);
        out.extend_from_slice(&(sender_bytes.len() as u16).to_be_bytes());
        out.extend_from_slice(sender_bytes);
        out.extend_from_slice(&self.message_id);
        out.extend_from_slice(&self.timestamp_ms.to_be_bytes());
        if let Some(eph) = &self.ephemeral_pubkey {
            out.extend_from_slice(eph);
        }
        out.push(self.nonce.len() as u8);
        out.extend_from_slice(&self.nonce);
        out.extend_from_slice(&(self.ciphertext.len() as u32).to_be_bytes());
        out.extend_from_slice(&self.ciphertext);
        Ok(out)
    }

    /// Decode an opaque binary wire envelope with strict bounds checking.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, CryptoError> {
        let mut cursor = 0usize;

        let magic = take_slice(bytes, &mut cursor, 4)?;
        if magic != ENVELOPE_MAGIC {
            return Err(CryptoError::InvalidMagic);
        }

        let version = take_slice(bytes, &mut cursor, 1)?[0];
        if version != ENVELOPE_VERSION {
            return Err(CryptoError::UnsupportedVersion(version));
        }

        let cipher = CipherSuite::from_u8(take_slice(bytes, &mut cursor, 1)?[0])?;
        let flags = take_slice(bytes, &mut cursor, 1)?[0];

        let sender_len_bytes: [u8; 2] = take_slice(bytes, &mut cursor, 2)?
            .try_into()
            .map_err(|_| CryptoError::MalformedEnvelope)?;
        let sender_len = u16::from_be_bytes(sender_len_bytes) as usize;
        if sender_len == 0 || sender_len > MAX_SENDER_ID_BYTES {
            return Err(CryptoError::InvalidSenderId);
        }
        let sender_bytes = take_slice(bytes, &mut cursor, sender_len)?;
        let sender_id =
            String::from_utf8(sender_bytes.to_vec()).map_err(|_| CryptoError::InvalidSenderId)?;

        let message_id: [u8; 16] = take_slice(bytes, &mut cursor, 16)?
            .try_into()
            .map_err(|_| CryptoError::MalformedEnvelope)?;

        let ts_bytes: [u8; 8] = take_slice(bytes, &mut cursor, 8)?
            .try_into()
            .map_err(|_| CryptoError::MalformedEnvelope)?;
        let timestamp_ms = u64::from_be_bytes(ts_bytes);

        let ephemeral_pubkey = if flags & FLAG_EPHEMERAL_PUBKEY != 0 {
            let eph: [u8; 32] = take_slice(bytes, &mut cursor, 32)?
                .try_into()
                .map_err(|_| CryptoError::MalformedEnvelope)?;
            Some(eph)
        } else {
            None
        };

        let nonce_len = take_slice(bytes, &mut cursor, 1)?[0] as usize;
        let expected_nonce = cipher.nonce_len();
        if nonce_len != expected_nonce {
            return Err(CryptoError::InvalidNonceLength {
                expected: expected_nonce,
                actual: nonce_len,
            });
        }
        let nonce = take_slice(bytes, &mut cursor, nonce_len)?.to_vec();

        let ct_len_bytes: [u8; 4] = take_slice(bytes, &mut cursor, 4)?
            .try_into()
            .map_err(|_| CryptoError::MalformedEnvelope)?;
        let ct_len = u32::from_be_bytes(ct_len_bytes) as usize;
        if ct_len > MAX_ENVELOPE_CIPHERTEXT_BYTES {
            return Err(CryptoError::PayloadTooLarge);
        }
        let ciphertext = take_slice(bytes, &mut cursor, ct_len)?.to_vec();

        if cursor != bytes.len() {
            return Err(CryptoError::MalformedEnvelope);
        }

        Ok(Self {
            version,
            cipher,
            flags,
            sender_id,
            message_id,
            timestamp_ms,
            ephemeral_pubkey,
            nonce,
            ciphertext,
        })
    }
}

/// Plaintext clipboard payload serialized strictly INSIDE an encrypted `WireEnvelope`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardPayload {
    pub id: String,
    pub content_type: String,
    pub text: String,
    pub source_device_id: String,
    pub created_at_ms: u64,
    pub sha256_hex: String,
}

impl ClipboardPayload {
    /// Construct a new UTF-8 text clipboard payload with random ID and SHA-256 digest.
    pub fn new_text(
        text: impl Into<String>,
        source_device_id: impl Into<String>,
        created_at_ms: u64,
    ) -> Self {
        let text = text.into();
        let mut id_bytes = [0u8; 16];
        OsRng.fill_bytes(&mut id_bytes);
        let sha256_hex = hex::encode(Sha256::digest(text.as_bytes()));
        Self {
            id: hex::encode(id_bytes),
            content_type: "text/plain".to_string(),
            text,
            source_device_id: source_device_id.into(),
            created_at_ms,
            sha256_hex,
        }
    }

    /// Encode this payload to JSON bytes ready for AEAD encryption.
    pub fn to_json_bytes(&self) -> Result<Vec<u8>, CryptoError> {
        serde_json::to_vec(self).map_err(|e| CryptoError::PayloadEncoding(e.to_string()))
    }

    /// Decode a decrypted JSON payload and verify its embedded SHA-256 digest.
    pub fn from_json_bytes(bytes: &[u8]) -> Result<Self, CryptoError> {
        let payload: Self = serde_json::from_slice(bytes)
            .map_err(|e| CryptoError::PayloadEncoding(e.to_string()))?;
        let computed = hex::encode(Sha256::digest(payload.text.as_bytes()));
        if !payload.sha256_hex.eq_ignore_ascii_case(&computed) {
            return Err(CryptoError::PayloadEncoding(
                "payload sha256 mismatch".to_string(),
            ));
        }
        Ok(payload)
    }
}

/// Plaintext personal user-dictionary delta serialized strictly INSIDE an encrypted `WireEnvelope`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserDictDeltaPayload {
    pub origin_device_id: String,
    pub version: u64,
    pub entries: Vec<crate::ime::UserWordEntry>,
    pub timestamp_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum TaggedSyncPayload {
    UserDictDelta(UserDictDeltaPayload),
}

/// Decrypted application-level payload carried inside a [`WireEnvelope`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncWirePayload {
    Clipboard(ClipboardPayload),
    UserDictDelta(UserDictDeltaPayload),
}

impl SyncWirePayload {
    /// Serialize to JSON bytes while preserving exact wire compatibility for [`ClipboardPayload`].
    pub fn to_json_bytes(&self) -> Result<Vec<u8>, CryptoError> {
        match self {
            Self::Clipboard(clipboard) => clipboard.to_json_bytes(),
            Self::UserDictDelta(delta) => {
                serde_json::to_vec(&TaggedSyncPayload::UserDictDelta(delta.clone()))
                    .map_err(|e| CryptoError::PayloadEncoding(e.to_string()))
            }
        }
    }

    /// Parse decrypted JSON bytes into either a user-dict delta or clipboard payload.
    pub fn from_json_bytes(bytes: &[u8]) -> Result<Self, CryptoError> {
        if let Ok(TaggedSyncPayload::UserDictDelta(delta)) =
            serde_json::from_slice::<TaggedSyncPayload>(bytes)
        {
            return Ok(Self::UserDictDelta(delta));
        }
        Ok(Self::Clipboard(ClipboardPayload::from_json_bytes(bytes)?))
    }
}

fn validate_sender_id(sender_id: &str) -> Result<(), CryptoError> {
    if sender_id.is_empty() || sender_id.len() > MAX_SENDER_ID_BYTES {
        return Err(CryptoError::InvalidSenderId);
    }
    Ok(())
}

fn take_slice<'a>(buf: &'a [u8], cursor: &mut usize, len: usize) -> Result<&'a [u8], CryptoError> {
    let end = cursor
        .checked_add(len)
        .ok_or(CryptoError::MalformedEnvelope)?;
    if end > buf.len() {
        return Err(CryptoError::MalformedEnvelope);
    }
    let slice = &buf[*cursor..end];
    *cursor = end;
    Ok(slice)
}

fn build_room_aad(
    version: u8,
    cipher: CipherSuite,
    flags: u8,
    room_id: &str,
    sender_id: &str,
    message_id: &[u8; 16],
    timestamp_ms: u64,
) -> Vec<u8> {
    let mut aad = Vec::with_capacity(64 + room_id.len() + sender_id.len());
    aad.extend_from_slice(&ENVELOPE_MAGIC);
    aad.push(version);
    aad.push(cipher as u8);
    aad.push(flags);
    aad.extend_from_slice(&(room_id.len() as u16).to_be_bytes());
    aad.extend_from_slice(room_id.as_bytes());
    aad.extend_from_slice(&(sender_id.len() as u16).to_be_bytes());
    aad.extend_from_slice(sender_id.as_bytes());
    aad.extend_from_slice(message_id);
    aad.extend_from_slice(&timestamp_ms.to_be_bytes());
    aad
}

#[allow(clippy::too_many_arguments)]
fn build_pairwise_aad(
    version: u8,
    cipher: CipherSuite,
    flags: u8,
    ephemeral_pub: &[u8; 32],
    recipient_pub: &[u8; 32],
    sender_id: &str,
    message_id: &[u8; 16],
    timestamp_ms: u64,
) -> Vec<u8> {
    let mut aad = Vec::with_capacity(112 + sender_id.len());
    aad.extend_from_slice(&ENVELOPE_MAGIC);
    aad.push(version);
    aad.push(cipher as u8);
    aad.push(flags);
    aad.extend_from_slice(ephemeral_pub);
    aad.extend_from_slice(recipient_pub);
    aad.extend_from_slice(&(sender_id.len() as u16).to_be_bytes());
    aad.extend_from_slice(sender_id.as_bytes());
    aad.extend_from_slice(message_id);
    aad.extend_from_slice(&timestamp_ms.to_be_bytes());
    aad
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn room_key_derivation_is_deterministic_and_domain_separated() {
        let k1 = derive_room_keys(b"correct-horse-battery-staple", b"salt-1").unwrap();
        let k2 = derive_room_keys(b"correct-horse-battery-staple", b"salt-1").unwrap();
        let k3 = derive_room_keys(b"correct-horse-battery-staple", b"salt-2").unwrap();

        assert_eq!(k1.encryption_key, k2.encryption_key);
        assert_eq!(k1.room_id, k2.room_id);
        assert_eq!(k1.relay_auth_token, k2.relay_auth_token);
        assert_eq!(k1.storage_key, k2.storage_key);
        assert_eq!(k1.room_id.len(), 64);

        // Domain separation: encryption, storage, room_id, relay_auth_token are distinct.
        assert_ne!(k1.encryption_key, k1.storage_key);
        assert_ne!(k1.room_id, k1.relay_auth_token);
        assert_ne!(k1.room_id, hex::encode(k1.encryption_key));
        // Different salts yield different keys.
        assert_ne!(k1.encryption_key, k3.encryption_key);
        assert_ne!(k1.room_id, k3.room_id);
    }

    #[test]
    fn room_envelope_roundtrip_both_ciphers_and_wire_serialization() {
        let keys = derive_room_keys(b"shared-pairing-secret", b"").unwrap();
        let payload =
            ClipboardPayload::new_text("你好 TactInput E2EE!", "win-desktop-1", 1_700_000_000_000);
        let plaintext = payload.to_json_bytes().unwrap();

        for cipher in [CipherSuite::XChaCha20Poly1305, CipherSuite::Aes256Gcm] {
            let env = WireEnvelope::seal_room(
                cipher,
                &keys.encryption_key,
                &keys.room_id,
                "win-desktop-1",
                1_700_000_000_000,
                &plaintext,
            )
            .unwrap();

            let raw = env.to_bytes().unwrap();
            // Plaintext must NEVER appear in the serialized wire bytes.
            assert!(!raw.windows(9).any(|w| w == b"TactInput"));

            let decoded = WireEnvelope::from_bytes(&raw).unwrap();
            assert_eq!(decoded, env);

            let decrypted = decoded
                .open_room(&keys.encryption_key, &keys.room_id)
                .unwrap();
            let parsed = ClipboardPayload::from_json_bytes(&decrypted).unwrap();
            assert_eq!(parsed, payload);
        }
    }

    #[test]
    fn room_envelope_rejects_tampering_and_wrong_room_or_key() {
        let keys_a = derive_room_keys(b"room-a-secret", b"").unwrap();
        let keys_b = derive_room_keys(b"room-b-secret", b"").unwrap();

        let env = WireEnvelope::seal_room(
            CipherSuite::XChaCha20Poly1305,
            &keys_a.encryption_key,
            &keys_a.room_id,
            "dev-a",
            12345,
            b"secret clipboard text",
        )
        .unwrap();

        // Wrong key fails.
        assert_eq!(
            env.open_room(&keys_b.encryption_key, &keys_a.room_id),
            Err(CryptoError::DecryptionFailed)
        );
        // Cross-room replay fails via AAD binding.
        assert_eq!(
            env.open_room(&keys_a.encryption_key, &keys_b.room_id),
            Err(CryptoError::DecryptionFailed)
        );

        // Tampered sender_id fails via AAD binding.
        let mut tampered_sender = env.clone();
        tampered_sender.sender_id = "evil-dev".to_string();
        assert_eq!(
            tampered_sender.open_room(&keys_a.encryption_key, &keys_a.room_id),
            Err(CryptoError::DecryptionFailed)
        );

        // Tampered ciphertext bit fails AEAD tag check.
        let mut tampered_ct = env;
        tampered_ct.ciphertext[0] ^= 0x01;
        assert_eq!(
            tampered_ct.open_room(&keys_a.encryption_key, &keys_a.room_id),
            Err(CryptoError::DecryptionFailed)
        );
    }

    #[test]
    fn pairwise_x25519_sealed_envelope_roundtrip() {
        let alice = DeviceKeypair::generate();
        let bob = DeviceKeypair::generate();
        let eve = DeviceKeypair::generate();

        // Direct ECDH yields identical symmetric key for Alice & Bob.
        let k_ab = derive_pairwise_key(&alice, &bob.public_key_bytes(), b"pair").unwrap();
        let k_ba = derive_pairwise_key(&bob, &alice.public_key_bytes(), b"pair").unwrap();
        assert_eq!(k_ab, k_ba);

        for cipher in [CipherSuite::XChaCha20Poly1305, CipherSuite::Aes256Gcm] {
            let env = WireEnvelope::seal_pairwise(
                cipher,
                alice.device_fingerprint(),
                &bob.public_key_bytes(),
                999_999,
                b"pairing-room-secret-payload",
            )
            .unwrap();

            let bytes = env.to_bytes().unwrap();
            let decoded = WireEnvelope::from_bytes(&bytes).unwrap();
            assert!(decoded.ephemeral_pubkey.is_some());

            let plain = decoded.open_pairwise(&bob).unwrap();
            assert_eq!(plain, b"pairing-room-secret-payload");
            assert_eq!(
                decoded.open_pairwise(&eve),
                Err(CryptoError::DecryptionFailed)
            );
        }
    }

    #[test]
    fn relay_hmac_is_deterministic_and_64_hex_chars() {
        let sig1 = compute_relay_hmac(b"relay-secret", "room123", 1_700_000_000);
        let sig2 = compute_relay_hmac(b"relay-secret", "room123", 1_700_000_000);
        let sig3 = compute_relay_hmac(b"relay-secret", "room123", 1_700_000_001);
        assert_eq!(sig1, sig2);
        assert_ne!(sig1, sig3);
        assert_eq!(sig1.len(), 64);
    }

    #[test]
    fn sync_wire_payload_preserves_clipboard_compat_and_roundtrips_user_dict() {
        let clip = ClipboardPayload::new_text("hello", "dev-a", 100);
        let wire = SyncWirePayload::Clipboard(clip.clone());
        let raw = wire.to_json_bytes().unwrap();
        assert_eq!(ClipboardPayload::from_json_bytes(&raw).unwrap(), clip);
        assert_eq!(
            SyncWirePayload::from_json_bytes(&raw).unwrap(),
            SyncWirePayload::Clipboard(clip)
        );

        let delta = UserDictDeltaPayload {
            origin_device_id: "dev-a".to_string(),
            version: 7,
            entries: vec![crate::ime::UserWordEntry {
                code: "funingna".to_string(),
                syllables: "fu ning na".to_string(),
                text: "芙宁娜".to_string(),
                hit_count: 3,
                last_used_ms: 1_700_000_000_000,
                updated_version: 7,
                source_device_id: "dev-a".to_string(),
                unconfirmed: false,
            }],
            timestamp_ms: 1_700_000_000_000,
        };
        let delta_raw = SyncWirePayload::UserDictDelta(delta.clone())
            .to_json_bytes()
            .unwrap();
        assert_eq!(
            SyncWirePayload::from_json_bytes(&delta_raw).unwrap(),
            SyncWirePayload::UserDictDelta(delta)
        );
    }
}
