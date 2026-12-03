//! Offline clipboard-sync pairing URI codec and ISO/IEC 18004 Byte-mode QR matrix generator.
//!
//! Pure offline (`std` + `serde_json` only, zero networking crates) so `tact-core` remains
//! physically network-isolated while sharing the exact `tactinput://pair?...` contract across
//! `windows-app` (`TactInput.exe`), iOS, Android, and macOS.

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Canonical URL scheme prefix for TactInput clipboard-sync pairing payloads.
pub const PAIRING_URI_SCHEME: &str = "tactinput://pair";

/// Current pairing URI schema version.
pub const PAIRING_URI_VERSION: u8 = 1;

/// Errors returned while encoding, decoding, or generating QR matrices for pairing bundles.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum PairingError {
    #[error("pairing secret must not be empty")]
    EmptySecret,
    #[error("pairing input is empty")]
    EmptyInput,
    #[error("unsupported pairing URI scheme or format")]
    UnsupportedFormat,
    #[error("unsupported pairing version: {0}")]
    UnsupportedVersion(u8),
    #[error("invalid UTF-8 percent encoding in pairing URI")]
    InvalidPercentEncoding,
    #[error("pairing payload too long ({0} bytes, max {MAX_QR_BYTES_V14_M})")]
    PayloadTooLong(usize),
}

const MAX_QR_BYTES_V14_M: usize = 528;

/// Portable E2EE clipboard-sync pairing configuration bundle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncPairingBundle {
    /// Pairing schema version (`1`).
    pub version: u8,
    /// 256-bit (or user-defined) shared room secret used to derive E2EE keys.
    pub secret: String,
    /// Optional room namespace salt (e.g. `"home"`, `"work"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room: Option<String>,
    /// Optional WebSocket relay URL (e.g. `"wss://tactinput-relay.xxx.workers.dev/ws"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_url: Option<String>,
    /// Optional static Bearer token for the WebSocket relay (`RELAY_TOKEN`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_token: Option<String>,
    /// Optional routing policy hint (`"lan-first"`, `"lan-only"`, or `"relay-only"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routing: Option<String>,
}

impl Default for SyncPairingBundle {
    fn default() -> Self {
        Self {
            version: PAIRING_URI_VERSION,
            secret: String::new(),
            room: None,
            relay_url: None,
            relay_token: None,
            routing: None,
        }
    }
}

impl SyncPairingBundle {
    /// Construct a normalized pairing bundle carrying a required secret.
    pub fn new(secret: impl Into<String>) -> Self {
        Self {
            version: PAIRING_URI_VERSION,
            secret: secret.into().trim().to_string(),
            ..Self::default()
        }
    }

    /// Encode this bundle as a compact `tactinput://pair?v=1&...` deep-link / QR URI.
    pub fn encode_uri(&self) -> Result<String, PairingError> {
        let secret = self.secret.trim();
        if secret.is_empty() {
            return Err(PairingError::EmptySecret);
        }
        let version = if self.version == 0 {
            PAIRING_URI_VERSION
        } else {
            self.version
        };
        if version != PAIRING_URI_VERSION {
            return Err(PairingError::UnsupportedVersion(version));
        }

        let mut uri = format!(
            "{PAIRING_URI_SCHEME}?v={version}&secret={}",
            percent_encode(secret)
        );
        if let Some(room) = clean_opt(self.room.as_deref()) {
            uri.push_str("&room=");
            uri.push_str(&percent_encode(room));
        }
        if let Some(relay) = clean_opt(self.relay_url.as_deref()) {
            uri.push_str("&relay=");
            uri.push_str(&percent_encode(relay));
        }
        if let Some(token) = clean_opt(self.relay_token.as_deref()) {
            uri.push_str("&token=");
            uri.push_str(&percent_encode(token));
        }
        if let Some(routing) = clean_opt(self.routing.as_deref()) {
            uri.push_str("&routing=");
            uri.push_str(&percent_encode(routing));
        }
        Ok(uri)
    }

    /// Decode a `tactinput://pair?...` URI, legacy JSON pairing object, or bare 64-hex secret.
    pub fn decode_input(raw: &str) -> Result<Self, PairingError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(PairingError::EmptyInput);
        }

        if let Some(rest) = strip_prefix_ignore_ascii_case(trimmed, "tactinput://") {
            return decode_uri_body(rest);
        }

        if trimmed.starts_with('{') {
            return decode_json_bundle(trimmed);
        }

        if trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(Self {
                version: PAIRING_URI_VERSION,
                secret: trimmed.to_ascii_lowercase(),
                ..Self::default()
            });
        }

        Err(PairingError::UnsupportedFormat)
    }
}

fn clean_opt(val: Option<&str>) -> Option<&str> {
    val.map(str::trim).filter(|s| !s.is_empty())
}

fn strip_prefix_ignore_ascii_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len() && s[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

fn decode_uri_body(rest: &str) -> Result<SyncPairingBundle, PairingError> {
    let (route_part, query_part) = match rest.split_once('?') {
        Some((r, q)) => (r, q),
        None => return Err(PairingError::UnsupportedFormat),
    };
    let route = route_part.trim_matches('/');
    if !route.eq_ignore_ascii_case("pair") {
        return Err(PairingError::UnsupportedFormat);
    }

    let mut bundle = SyncPairingBundle::default();
    for pair in query_part.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let decoded = percent_decode(v)?;
        let val = decoded.trim();
        match k.to_ascii_lowercase().as_str() {
            "v" | "version" if !val.is_empty() => {
                let parsed = val
                    .parse::<u8>()
                    .map_err(|_| PairingError::UnsupportedVersion(0))?;
                if parsed != PAIRING_URI_VERSION {
                    return Err(PairingError::UnsupportedVersion(parsed));
                }
                bundle.version = parsed;
            }
            "secret" | "key" | "e2ee" if !val.is_empty() => {
                bundle.secret = val.to_string();
            }
            "room" if !val.is_empty() => {
                bundle.room = Some(val.to_string());
            }
            "relay" | "relay_url" | "url" if !val.is_empty() => {
                bundle.relay_url = Some(val.to_string());
            }
            "token" | "relay_token" if !val.is_empty() => {
                bundle.relay_token = Some(val.to_string());
            }
            "routing" | "route" if !val.is_empty() => {
                bundle.routing = Some(val.to_ascii_lowercase());
            }
            _ => {}
        }
    }

    if bundle.secret.trim().is_empty() {
        return Err(PairingError::EmptySecret);
    }
    Ok(bundle)
}

#[derive(Debug, Deserialize)]
struct LegacyJsonBundle {
    #[serde(default)]
    version: Option<u8>,
    #[serde(default)]
    secret: Option<String>,
    #[serde(default)]
    room: Option<String>,
    #[serde(default)]
    relay: Option<String>,
    #[serde(default)]
    relay_url: Option<String>,
    #[serde(default)]
    token: Option<String>,
    #[serde(default)]
    relay_token: Option<String>,
    #[serde(default)]
    routing: Option<String>,
}

fn decode_json_bundle(raw: &str) -> Result<SyncPairingBundle, PairingError> {
    let parsed: LegacyJsonBundle =
        serde_json::from_str(raw).map_err(|_| PairingError::UnsupportedFormat)?;
    let secret = parsed
        .secret
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or(PairingError::EmptySecret)?
        .to_string();
    let version = parsed.version.unwrap_or(PAIRING_URI_VERSION);
    if version != PAIRING_URI_VERSION {
        return Err(PairingError::UnsupportedVersion(version));
    }
    Ok(SyncPairingBundle {
        version,
        secret,
        room: clean_opt(parsed.room.as_deref()).map(ToString::to_string),
        relay_url: clean_opt(parsed.relay_url.as_deref().or(parsed.relay.as_deref()))
            .map(ToString::to_string),
        relay_token: clean_opt(parsed.relay_token.as_deref().or(parsed.token.as_deref()))
            .map(ToString::to_string),
        routing: clean_opt(parsed.routing.as_deref()).map(|s| s.to_ascii_lowercase()),
    })
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(hex_upper(b >> 4));
            out.push(hex_upper(b & 0x0F));
        }
    }
    out
}

fn hex_upper(nibble: u8) -> char {
    match nibble {
        0..=9 => (b'0' + nibble) as char,
        10..=15 => (b'A' + (nibble - 10)) as char,
        _ => '0',
    }
}

fn percent_decode(input: &str) -> Result<String, PairingError> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hi = from_hex(bytes[i + 1]).ok_or(PairingError::InvalidPercentEncoding)?;
                let lo = from_hex(bytes[i + 2]).ok_or(PairingError::InvalidPercentEncoding)?;
                out.push((hi << 4) | lo);
                i += 3;
            }
            b'%' => return Err(PairingError::InvalidPercentEncoding),
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).map_err(|_| PairingError::InvalidPercentEncoding)
}

fn from_hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Square QR code bitmap (`true` = dark module, `false` = light module).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QrMatrix {
    /// QR symbol version (`1..=14`).
    pub version: u8,
    /// Matrix side dimension in modules (`17 + 4 * version`).
    pub size: usize,
    /// Row-major `size * size` dark-module flags (`true` = dark).
    pub modules: Vec<bool>,
}

impl QrMatrix {
    /// Return whether module `(x, y)` is dark (`false` if out of bounds).
    pub fn get(&self, x: usize, y: usize) -> bool {
        if x >= self.size || y >= self.size {
            return false;
        }
        self.modules[y * self.size + x]
    }

    /// Encode arbitrary UTF-8 text into a standard Byte-mode QR matrix (EC Level M, versions 1..=14).
    pub fn encode_str(data: &str) -> Result<Self, PairingError> {
        let payload = data.as_bytes();
        if payload.len() > MAX_QR_BYTES_V14_M {
            return Err(PairingError::PayloadTooLong(payload.len()));
        }

        let spec =
            select_version_m(payload.len()).ok_or(PairingError::PayloadTooLong(payload.len()))?;
        let data_codewords = encode_byte_mode_codewords(payload, spec);
        let final_codewords = build_final_codewords(&data_codewords, spec);

        let size = 17 + 4 * usize::from(spec.version);
        let mut base = vec![false; size * size];
        let mut is_function = vec![false; size * size];

        place_finder_and_separators(&mut base, &mut is_function, size);
        place_alignment_patterns(&mut base, &mut is_function, size, spec.version);
        place_timing_and_dark_module(&mut base, &mut is_function, size, spec.version);
        reserve_format_and_version(&mut is_function, size, spec.version);

        place_data_bits(&mut base, &is_function, size, &final_codewords);

        let mut best_mask = 0u8;
        let mut best_penalty = u32::MAX;
        let mut best_grid = Vec::new();

        for mask in 0u8..8 {
            let mut candidate = base.clone();
            apply_mask(&mut candidate, &is_function, size, mask);
            write_format_bits(&mut candidate, size, mask);
            if spec.version >= 7 {
                write_version_bits(&mut candidate, size, spec.version);
            }
            let penalty = compute_penalty(&candidate, size);
            if penalty < best_penalty {
                best_penalty = penalty;
                best_mask = mask;
                best_grid = candidate;
            }
        }
        let _ = best_mask;

        Ok(Self {
            version: spec.version,
            size,
            modules: best_grid,
        })
    }
}

#[derive(Clone, Copy)]
struct QrVersionSpecM {
    version: u8,
    total_data_codewords: usize,
    ec_per_block: usize,
    g1_blocks: usize,
    g1_data_cw: usize,
    g2_blocks: usize,
    g2_data_cw: usize,
}

// ISO/IEC 18004 Table 7 & Table 9 for Error Correction Level M (Versions 1..=14).
const QR_SPECS_M: &[QrVersionSpecM] = &[
    QrVersionSpecM {
        version: 1,
        total_data_codewords: 16,
        ec_per_block: 10,
        g1_blocks: 1,
        g1_data_cw: 16,
        g2_blocks: 0,
        g2_data_cw: 0,
    },
    QrVersionSpecM {
        version: 2,
        total_data_codewords: 28,
        ec_per_block: 16,
        g1_blocks: 1,
        g1_data_cw: 28,
        g2_blocks: 0,
        g2_data_cw: 0,
    },
    QrVersionSpecM {
        version: 3,
        total_data_codewords: 44,
        ec_per_block: 26,
        g1_blocks: 1,
        g1_data_cw: 44,
        g2_blocks: 0,
        g2_data_cw: 0,
    },
    QrVersionSpecM {
        version: 4,
        total_data_codewords: 64,
        ec_per_block: 18,
        g1_blocks: 2,
        g1_data_cw: 32,
        g2_blocks: 0,
        g2_data_cw: 0,
    },
    QrVersionSpecM {
        version: 5,
        total_data_codewords: 86,
        ec_per_block: 24,
        g1_blocks: 2,
        g1_data_cw: 43,
        g2_blocks: 0,
        g2_data_cw: 0,
    },
    QrVersionSpecM {
        version: 6,
        total_data_codewords: 108,
        ec_per_block: 16,
        g1_blocks: 4,
        g1_data_cw: 27,
        g2_blocks: 0,
        g2_data_cw: 0,
    },
    QrVersionSpecM {
        version: 7,
        total_data_codewords: 124,
        ec_per_block: 18,
        g1_blocks: 4,
        g1_data_cw: 31,
        g2_blocks: 0,
        g2_data_cw: 0,
    },
    QrVersionSpecM {
        version: 8,
        total_data_codewords: 154,
        ec_per_block: 22,
        g1_blocks: 2,
        g1_data_cw: 38,
        g2_blocks: 2,
        g2_data_cw: 39,
    },
    QrVersionSpecM {
        version: 9,
        total_data_codewords: 182,
        ec_per_block: 22,
        g1_blocks: 3,
        g1_data_cw: 36,
        g2_blocks: 2,
        g2_data_cw: 37,
    },
    QrVersionSpecM {
        version: 10,
        total_data_codewords: 216,
        ec_per_block: 26,
        g1_blocks: 4,
        g1_data_cw: 43,
        g2_blocks: 1,
        g2_data_cw: 44,
    },
    QrVersionSpecM {
        version: 11,
        total_data_codewords: 254,
        ec_per_block: 30,
        g1_blocks: 1,
        g1_data_cw: 50,
        g2_blocks: 4,
        g2_data_cw: 51,
    },
    QrVersionSpecM {
        version: 12,
        total_data_codewords: 290,
        ec_per_block: 22,
        g1_blocks: 6,
        g1_data_cw: 36,
        g2_blocks: 2,
        g2_data_cw: 37,
    },
    QrVersionSpecM {
        version: 13,
        total_data_codewords: 334,
        ec_per_block: 22,
        g1_blocks: 8,
        g1_data_cw: 37,
        g2_blocks: 1,
        g2_data_cw: 38,
    },
    QrVersionSpecM {
        version: 14,
        total_data_codewords: 365,
        ec_per_block: 24,
        g1_blocks: 4,
        g1_data_cw: 40,
        g2_blocks: 5,
        g2_data_cw: 41,
    },
];

fn select_version_m(byte_len: usize) -> Option<QrVersionSpecM> {
    for &spec in QR_SPECS_M {
        let cc_bits = if spec.version <= 9 { 8 } else { 16 };
        let needed_bits = 4 + cc_bits + byte_len * 8;
        if needed_bits <= spec.total_data_codewords * 8 {
            return Some(spec);
        }
    }
    None
}

fn push_bits(bits: &mut Vec<u8>, value: usize, count: usize) {
    for shift in (0..count).rev() {
        bits.push(((value >> shift) & 1) as u8);
    }
}

fn encode_byte_mode_codewords(payload: &[u8], spec: QrVersionSpecM) -> Vec<u8> {
    let mut bits = Vec::with_capacity(spec.total_data_codewords * 8);
    // Mode indicator: 0100 (Byte mode)
    push_bits(&mut bits, 0b0100, 4);
    let cc_bits = if spec.version <= 9 { 8 } else { 16 };
    push_bits(&mut bits, payload.len(), cc_bits);
    for &b in payload {
        push_bits(&mut bits, usize::from(b), 8);
    }
    let cap_bits = spec.total_data_codewords * 8;
    let terminator = (cap_bits - bits.len()).min(4);
    push_bits(&mut bits, 0, terminator);
    while bits.len() % 8 != 0 {
        bits.push(0);
    }

    let mut codewords = Vec::with_capacity(spec.total_data_codewords);
    for chunk in bits.as_chunks::<8>().0 {
        let mut byte = 0u8;
        for &bit in chunk {
            byte = (byte << 1) | bit;
        }
        codewords.push(byte);
    }
    const PAD_BYTES: [u8; 2] = [0xEC, 0x11];
    let mut pad_idx = 0;
    while codewords.len() < spec.total_data_codewords {
        codewords.push(PAD_BYTES[pad_idx % 2]);
        pad_idx += 1;
    }
    codewords
}

fn gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut r = 0u8;
    for _ in 0..8 {
        if (b & 1) != 0 {
            r ^= a;
        }
        let hi = (a & 0x80) != 0;
        a <<= 1;
        if hi {
            a ^= 0x1D;
        }
        b >>= 1;
    }
    r
}

fn rs_generator_poly(degree: usize) -> Vec<u8> {
    let mut poly = vec![1u8];
    let mut root = 1u8;
    for _ in 0..degree {
        let mut next = vec![0u8; poly.len() + 1];
        for (i, &c) in poly.iter().enumerate() {
            next[i] ^= c;
            next[i + 1] ^= gf_mul(c, root);
        }
        poly = next;
        root = gf_mul(root, 2);
    }
    poly
}

fn rs_remainder(data: &[u8], ec_len: usize) -> Vec<u8> {
    let gen = rs_generator_poly(ec_len);
    let mut rem = vec![0u8; ec_len];
    for &b in data {
        let factor = b ^ rem[0];
        rem.copy_within(1.., 0);
        rem[ec_len - 1] = 0;
        for (i, &g) in gen[1..].iter().enumerate() {
            rem[i] ^= gf_mul(g, factor);
        }
    }
    rem
}

fn build_final_codewords(data: &[u8], spec: QrVersionSpecM) -> Vec<u8> {
    let total_blocks = spec.g1_blocks + spec.g2_blocks;
    let mut data_blocks: Vec<&[u8]> = Vec::with_capacity(total_blocks);
    let mut ec_blocks: Vec<Vec<u8>> = Vec::with_capacity(total_blocks);

    let mut offset = 0usize;
    for _ in 0..spec.g1_blocks {
        let slice = &data[offset..offset + spec.g1_data_cw];
        offset += spec.g1_data_cw;
        ec_blocks.push(rs_remainder(slice, spec.ec_per_block));
        data_blocks.push(slice);
    }
    for _ in 0..spec.g2_blocks {
        let slice = &data[offset..offset + spec.g2_data_cw];
        offset += spec.g2_data_cw;
        ec_blocks.push(rs_remainder(slice, spec.ec_per_block));
        data_blocks.push(slice);
    }

    let max_data_len = spec.g1_data_cw.max(spec.g2_data_cw);
    let mut out = Vec::with_capacity(data.len() + total_blocks * spec.ec_per_block);
    for col in 0..max_data_len {
        for block in &data_blocks {
            if let Some(&b) = block.get(col) {
                out.push(b);
            }
        }
    }
    for col in 0..spec.ec_per_block {
        for block in &ec_blocks {
            out.push(block[col]);
        }
    }
    out
}

fn set_fn_module(
    grid: &mut [bool],
    is_fn: &mut [bool],
    size: usize,
    x: usize,
    y: usize,
    dark: bool,
) {
    let idx = y * size + x;
    grid[idx] = dark;
    is_fn[idx] = true;
}

fn place_finder_and_separators(grid: &mut [bool], is_fn: &mut [bool], size: usize) {
    let origins = [(0usize, 0usize), (size - 7, 0), (0, size - 7)];
    for (ox, oy) in origins {
        for dy in -1i32..=7 {
            for dx in -1i32..=7 {
                let x = ox as i32 + dx;
                let y = oy as i32 + dy;
                if x < 0 || y < 0 || x >= size as i32 || y >= size as i32 {
                    continue;
                }
                let dark = (0..=6).contains(&dx)
                    && (0..=6).contains(&dy)
                    && (dx == 0
                        || dx == 6
                        || dy == 0
                        || dy == 6
                        || (2..=4).contains(&dx) && (2..=4).contains(&dy));
                set_fn_module(grid, is_fn, size, x as usize, y as usize, dark);
            }
        }
    }
}

fn alignment_centers(version: u8) -> &'static [usize] {
    match version {
        1 => &[],
        2 => &[6, 18],
        3 => &[6, 22],
        4 => &[6, 26],
        5 => &[6, 30],
        6 => &[6, 34],
        7 => &[6, 22, 38],
        8 => &[6, 24, 42],
        9 => &[6, 26, 46],
        10 => &[6, 28, 50],
        11 => &[6, 30, 54],
        12 => &[6, 32, 58],
        13 => &[6, 34, 62],
        14 => &[6, 26, 46, 66],
        _ => &[],
    }
}

fn place_alignment_patterns(grid: &mut [bool], is_fn: &mut [bool], size: usize, version: u8) {
    let centers = alignment_centers(version);
    if centers.is_empty() {
        return;
    }
    let last = centers.len() - 1;
    for (iy, &cy) in centers.iter().enumerate() {
        for (ix, &cx) in centers.iter().enumerate() {
            if (ix == 0 && iy == 0) || (ix == last && iy == 0) || (ix == 0 && iy == last) {
                continue;
            }
            for dy in -2i32..=2 {
                for dx in -2i32..=2 {
                    let x = (cx as i32 + dx) as usize;
                    let y = (cy as i32 + dy) as usize;
                    let dist = dx.abs().max(dy.abs());
                    let dark = dist == 2 || dist == 0;
                    set_fn_module(grid, is_fn, size, x, y, dark);
                }
            }
        }
    }
}

fn place_timing_and_dark_module(grid: &mut [bool], is_fn: &mut [bool], size: usize, version: u8) {
    for i in 8..(size - 8) {
        let dark = i % 2 == 0;
        if !is_fn[6 * size + i] {
            set_fn_module(grid, is_fn, size, i, 6, dark);
        }
        if !is_fn[i * size + 6] {
            set_fn_module(grid, is_fn, size, 6, i, dark);
        }
    }
    // Dark module at (8, 4 * version + 9)
    set_fn_module(grid, is_fn, size, 8, 4 * usize::from(version) + 9, true);
}

fn reserve_format_and_version(is_fn: &mut [bool], size: usize, version: u8) {
    for i in 0..=8 {
        is_fn[8 * size + i] = true;
        is_fn[i * size + 8] = true;
    }
    for i in (size - 8)..size {
        is_fn[8 * size + i] = true;
    }
    for i in (size - 7)..size {
        is_fn[i * size + 8] = true;
    }
    if version >= 7 {
        for a in 0..6 {
            for b in (size - 11)..(size - 8) {
                is_fn[b * size + a] = true;
                is_fn[a * size + b] = true;
            }
        }
    }
}

fn place_data_bits(grid: &mut [bool], is_fn: &[bool], size: usize, codewords: &[u8]) {
    let total_bits = codewords.len() * 8;
    let mut bit_idx = 0usize;
    let mut right = size as i32 - 1;
    let mut upward = true;

    while right >= 1 {
        if right == 6 {
            right -= 1;
        }
        for step in 0..size {
            let y = if upward { size - 1 - step } else { step };
            for col_off in 0..2 {
                let x = (right - col_off) as usize;
                let idx = y * size + x;
                if is_fn[idx] {
                    continue;
                }
                let dark = if bit_idx < total_bits {
                    let b = codewords[bit_idx / 8];
                    ((b >> (7 - (bit_idx % 8))) & 1) != 0
                } else {
                    false
                };
                grid[idx] = dark;
                bit_idx += 1;
            }
        }
        upward = !upward;
        right -= 2;
    }
}

fn mask_bit(mask: u8, x: usize, y: usize) -> bool {
    match mask {
        0 => (x + y).is_multiple_of(2),
        1 => y.is_multiple_of(2),
        2 => x.is_multiple_of(3),
        3 => (x + y).is_multiple_of(3),
        4 => ((y / 2) + (x / 3)).is_multiple_of(2),
        5 => (x * y) % 2 + (x * y) % 3 == 0,
        6 => ((x * y) % 2 + (x * y) % 3).is_multiple_of(2),
        _ => (((x + y) % 2) + ((x * y) % 3)).is_multiple_of(2),
    }
}

fn apply_mask(grid: &mut [bool], is_fn: &[bool], size: usize, mask: u8) {
    for y in 0..size {
        for x in 0..size {
            let idx = y * size + x;
            if !is_fn[idx] && mask_bit(mask, x, y) {
                grid[idx] = !grid[idx];
            }
        }
    }
}

fn format_info_bits(mask: u8) -> u16 {
    // Error correction level M = 00 (2 bits), mask = 3 bits.
    let data = u16::from(mask & 0b111);
    let mut rem = data << 10;
    for shift in (0..=4).rev() {
        if (rem >> (shift + 10)) & 1 != 0 {
            rem ^= 0x537 << shift;
        }
    }
    ((data << 10) | rem) ^ 0x5412
}

fn write_format_bits(grid: &mut [bool], size: usize, mask: u8) {
    let bits = format_info_bits(mask);
    // Copy 1 around top-left finder (bit 0 at (8,0) .. bit 14 at (0,8))
    for i in 0..=5 {
        grid[i * size + 8] = ((bits >> i) & 1) != 0;
    }
    grid[7 * size + 8] = ((bits >> 6) & 1) != 0;
    grid[8 * size + 8] = ((bits >> 7) & 1) != 0;
    grid[8 * size + 7] = ((bits >> 8) & 1) != 0;
    for i in 9..=14 {
        grid[8 * size + (14 - i)] = ((bits >> i) & 1) != 0;
    }

    // Copy 2 on top-right row 8 (bits 0..=7) and bottom-left col 8 (bits 8..=14)
    for i in 0..=7 {
        grid[8 * size + (size - 1 - i)] = ((bits >> i) & 1) != 0;
    }
    for i in 8..=14 {
        grid[(size - 15 + i) * size + 8] = ((bits >> i) & 1) != 0;
    }
}

fn write_version_bits(grid: &mut [bool], size: usize, version: u8) {
    let mut rem = u32::from(version) << 12;
    for shift in (0..=5).rev() {
        if (rem >> (shift + 12)) & 1 != 0 {
            rem ^= 0x1F25 << shift;
        }
    }
    let bits = (u32::from(version) << 12) | rem;
    for i in 0..18 {
        let dark = ((bits >> i) & 1) != 0;
        let a = size - 11 + (i % 3);
        let b = i / 3;
        grid[b * size + a] = dark;
        grid[a * size + b] = dark;
    }
}

fn compute_penalty(grid: &[bool], size: usize) -> u32 {
    let mut penalty = 0u32;

    // Rule 1: Adjacent runs >= 5
    for y in 0..size {
        let mut run = 1u32;
        for x in 1..size {
            if grid[y * size + x] == grid[y * size + x - 1] {
                run += 1;
                if run == 5 {
                    penalty += 3;
                } else if run > 5 {
                    penalty += 1;
                }
            } else {
                run = 1;
            }
        }
    }
    for x in 0..size {
        let mut run = 1u32;
        for y in 1..size {
            if grid[y * size + x] == grid[(y - 1) * size + x] {
                run += 1;
                if run == 5 {
                    penalty += 3;
                } else if run > 5 {
                    penalty += 1;
                }
            } else {
                run = 1;
            }
        }
    }

    // Rule 2: 2x2 uniform blocks
    for y in 0..(size - 1) {
        for x in 0..(size - 1) {
            let c = grid[y * size + x];
            if grid[y * size + x + 1] == c
                && grid[(y + 1) * size + x] == c
                && grid[(y + 1) * size + x + 1] == c
            {
                penalty += 3;
            }
        }
    }

    // Rule 3: Finder-like 1:1:3:1:1 patterns
    for y in 0..size {
        for x in 0..=size.saturating_sub(11) {
            if matches_finder_like_row(grid, size, x, y) {
                penalty += 40;
            }
            if matches_finder_like_col(grid, size, y, x) {
                penalty += 40;
            }
        }
    }

    // Rule 4: Dark/light ratio balance
    let dark_count = grid.iter().filter(|&&m| m).count();
    let total = size * size;
    let pct = (dark_count * 100) / total;
    let diff = pct.abs_diff(50) / 5;
    penalty += (diff as u32) * 10;

    penalty
}

fn matches_finder_like_row(grid: &[bool], size: usize, x: usize, y: usize) -> bool {
    const PAT_A: [bool; 11] = [
        true, false, true, true, true, false, true, false, false, false, false,
    ];
    const PAT_B: [bool; 11] = [
        false, false, false, false, true, false, true, true, true, false, true,
    ];
    let row = &grid[y * size + x..y * size + x + 11];
    row == PAT_A || row == PAT_B
}

fn matches_finder_like_col(grid: &[bool], size: usize, x: usize, y: usize) -> bool {
    const PAT_A: [bool; 11] = [
        true, false, true, true, true, false, true, false, false, false, false,
    ];
    const PAT_B: [bool; 11] = [
        false, false, false, false, true, false, true, true, true, false, true,
    ];
    let mut col = [false; 11];
    for (i, dst) in col.iter_mut().enumerate() {
        *dst = grid[(y + i) * size + x];
    }
    col == PAT_A || col == PAT_B
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairing_uri_roundtrip_full_and_minimal() {
        let full = SyncPairingBundle {
            version: 1,
            secret: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".into(),
            room: Some("home & office".into()),
            relay_url: Some("wss://tactinput-relay.demo.workers.dev/ws".into()),
            relay_token: Some("tok+abc/123=".into()),
            routing: Some("lan-first".into()),
        };
        let uri = full.encode_uri().expect("encode pairing uri");
        assert!(uri.starts_with("tactinput://pair?v=1&secret="));
        assert!(!uri.contains(' '));

        let decoded = SyncPairingBundle::decode_input(&uri).expect("decode pairing uri");
        assert_eq!(decoded, full);

        let minimal = SyncPairingBundle::new("my-passphrase");
        let min_uri = minimal.encode_uri().unwrap();
        assert_eq!(min_uri, "tactinput://pair?v=1&secret=my-passphrase");
        assert_eq!(SyncPairingBundle::decode_input(&min_uri).unwrap(), minimal);
    }

    #[test]
    fn pairing_decode_accepts_legacy_json_and_bare_hex() {
        let hex64 = "a".repeat(64);
        let from_hex =
            SyncPairingBundle::decode_input(&format!("  {}  ", hex64.to_uppercase())).unwrap();
        assert_eq!(from_hex.secret, hex64);
        assert_eq!(from_hex.room, None);

        let json =
            r#"{"secret":"sec123","room":"work","relay":"wss://r.example/ws","relay_token":"t99"}"#;
        let from_json = SyncPairingBundle::decode_input(json).unwrap();
        assert_eq!(from_json.secret, "sec123");
        assert_eq!(from_json.room.as_deref(), Some("work"));
        assert_eq!(from_json.relay_url.as_deref(), Some("wss://r.example/ws"));
        assert_eq!(from_json.relay_token.as_deref(), Some("t99"));
    }

    #[test]
    fn qr_matrix_finder_timing_and_version_sizing() {
        let uri = "tactinput://pair?v=1&secret=0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef&relay=wss%3A%2F%2Ftactinput-relay.demo.workers.dev%2Fws";
        let qr = QrMatrix::encode_str(uri).expect("encode QR");
        assert!(qr.version >= 5 && qr.version <= 14);
        assert_eq!(qr.size, 17 + 4 * usize::from(qr.version));
        assert_eq!(qr.modules.len(), qr.size * qr.size);

        // Top-left 7x7 finder corners & center
        assert!(qr.get(0, 0));
        assert!(qr.get(6, 0));
        assert!(qr.get(0, 6));
        assert!(!qr.get(1, 1));
        assert!(qr.get(3, 3));
        // Separator around top-left finder
        assert!(!qr.get(7, 0));
        assert!(!qr.get(0, 7));
        // Dark module
        assert!(qr.get(8, 4 * usize::from(qr.version) + 9));
    }
}
