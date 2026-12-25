use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use windows::core::PCWSTR;
use windows::Win32::Foundation::LocalFree;
use windows::Win32::Security::Cryptography::{
    BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom, CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN,
    CryptProtectData, CryptUnprotectData,
};

use crate::error::{ErrorCode, Result, WinCtlError};
use crate::logging::{append_audit, now_ms};
use crate::registry::config_dir;

const TOTP_PERIOD_SECS: u64 = 30;
const TOTP_DIGITS: u32 = 6;
const MAX_FAILED_ATTEMPTS: u32 = 5;
const LOCKOUT_MS: u64 = 30_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredAuthFile {
    schema_version: u32,
    issuer: String,
    account: String,
    period_secs: u64,
    digits: u32,
    created_ms: u64,
    dpapi_blob_hex: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnrollResult {
    pub issuer: String,
    pub account: String,
    pub secret_base32: String,
    pub otpauth_uri: String,
    pub digits: u32,
    pub period_secs: u64,
    pub storage_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthStatus {
    pub enrolled: bool,
    pub issuer: String,
    pub account: String,
    pub unlocked: bool,
    pub lease_remaining_secs: u64,
    pub failed_attempts: u32,
    pub locked_out_secs: u64,
    pub storage_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnlockResult {
    pub unlocked: bool,
    pub ttl_secs: u64,
    pub expires_ms: u64,
}

#[derive(Default)]
struct GuardState {
    lease_expires_ms: u64,
    last_used_step: Option<u64>,
    failed_attempts: u32,
    lockout_until_ms: u64,
}

pub struct AuthGuard {
    state: Mutex<GuardState>,
}

impl Default for AuthGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl AuthGuard {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(GuardState::default()),
        }
    }

    pub fn auth_file_path() -> PathBuf {
        config_dir().join("auth.dpapi.json")
    }

    pub fn is_enrolled(&self) -> bool {
        Self::auth_file_path().exists()
    }

    pub fn status(&self) -> AuthStatus {
        let path = Self::auth_file_path();
        let now = now_ms();
        let (enrolled, issuer, account) = if let Ok(raw) = fs::read_to_string(&path) {
            if let Ok(sf) = serde_json::from_str::<StoredAuthFile>(&raw) {
                (true, sf.issuer, sf.account)
            } else {
                (false, String::new(), String::new())
            }
        } else {
            (false, String::new(), String::new())
        };

        let guard = self.state.lock().unwrap();
        let lease_remaining_secs = guard.lease_expires_ms.saturating_sub(now) / 1000;
        let locked_out_secs = guard.lockout_until_ms.saturating_sub(now) / 1000;

        AuthStatus {
            enrolled,
            issuer,
            account,
            unlocked: lease_remaining_secs > 0,
            lease_remaining_secs,
            failed_attempts: guard.failed_attempts,
            locked_out_secs,
            storage_path: path.to_string_lossy().to_string(),
        }
    }

    /// Generate a 160-bit CSPRNG secret, seal with Windows DPAPI, and return a standard
    /// otpauth:// URI + Base32 key ready to import into any third-party authenticator app.
    pub fn enroll(&self, issuer: &str, account: &str, force: bool) -> Result<EnrollResult> {
        let path = Self::auth_file_path();
        if path.exists() && !force {
            return Err(WinCtlError::invalid(
                "passkey already enrolled; pass --force to rotate",
            ));
        }

        let mut secret = [0u8; 20];
        csprng_fill(&mut secret)?;
        let secret_b32 = base32_encode(&secret);
        let blob = dpapi_protect(&secret)?;
        // Scrub plaintext secret bytes from stack
        for b in &mut secret {
            *b = 0;
        }

        let clean_issuer = if issuer.trim().is_empty() {
            "winctl"
        } else {
            issuer.trim()
        };
        let clean_account = if account.trim().is_empty() {
            "controller"
        } else {
            account.trim()
        };

        let stored = StoredAuthFile {
            schema_version: 1,
            issuer: clean_issuer.to_string(),
            account: clean_account.to_string(),
            period_secs: TOTP_PERIOD_SECS,
            digits: TOTP_DIGITS,
            created_ms: now_ms(),
            dpapi_blob_hex: hex_encode(&blob),
        };

        let dir = config_dir();
        fs::create_dir_all(&dir)?;
        let body = serde_json::to_string_pretty(&stored)
            .map_err(|e| WinCtlError::new(ErrorCode::Internal, e.to_string()))?;
        fs::write(&path, body)?;

        if let Ok(mut g) = self.state.lock() {
            *g = GuardState::default();
        }

        let otpauth_uri = format!(
            "otpauth://totp/{}:{}?secret={}&issuer={}&algorithm=SHA1&digits={}&period={}",
            url_encode(clean_issuer),
            url_encode(clean_account),
            secret_b32,
            url_encode(clean_issuer),
            TOTP_DIGITS,
            TOTP_PERIOD_SECS
        );

        append_audit(
            "auth",
            "passkey_enroll",
            true,
            0,
            Some(format!("issuer={clean_issuer} account={clean_account}")),
            None,
        );

        Ok(EnrollResult {
            issuer: clean_issuer.to_string(),
            account: clean_account.to_string(),
            secret_base32: secret_b32,
            otpauth_uri,
            digits: TOTP_DIGITS,
            period_secs: TOTP_PERIOD_SECS,
            storage_path: path.to_string_lossy().to_string(),
        })
    }

    /// Enroll using an existing Base32 secret from a third-party authenticator / vault.
    pub fn enroll_secret(
        &self,
        issuer: &str,
        account: &str,
        secret_base32: &str,
        force: bool,
    ) -> Result<EnrollResult> {
        let path = Self::auth_file_path();
        if path.exists() && !force {
            return Err(WinCtlError::invalid(
                "passkey already enrolled; pass --force to rotate",
            ));
        }
        let mut raw = base32_decode(secret_base32)?;
        if raw.len() < 10 {
            return Err(WinCtlError::invalid(
                "TOTP secret must be at least 80 bits (16 Base32 chars)",
            ));
        }
        let normalized_b32 = base32_encode(&raw);
        let blob = dpapi_protect(&raw)?;
        for b in &mut raw {
            *b = 0;
        }

        let clean_issuer = if issuer.trim().is_empty() { "winctl" } else { issuer.trim() };
        let clean_account = if account.trim().is_empty() { "controller" } else { account.trim() };
        let stored = StoredAuthFile {
            schema_version: 1,
            issuer: clean_issuer.to_string(),
            account: clean_account.to_string(),
            period_secs: TOTP_PERIOD_SECS,
            digits: TOTP_DIGITS,
            created_ms: now_ms(),
            dpapi_blob_hex: hex_encode(&blob),
        };
        fs::create_dir_all(config_dir())?;
        fs::write(
            &path,
            serde_json::to_string_pretty(&stored)
                .map_err(|e| WinCtlError::new(ErrorCode::Internal, e.to_string()))?,
        )?;
        if let Ok(mut g) = self.state.lock() {
            *g = GuardState::default();
        }
        let otpauth_uri = format!(
            "otpauth://totp/{}:{}?secret={}&issuer={}&algorithm=SHA1&digits={}&period={}",
            url_encode(clean_issuer),
            url_encode(clean_account),
            normalized_b32,
            url_encode(clean_issuer),
            TOTP_DIGITS,
            TOTP_PERIOD_SECS
        );
        Ok(EnrollResult {
            issuer: clean_issuer.to_string(),
            account: clean_account.to_string(),
            secret_base32: normalized_b32,
            otpauth_uri,
            digits: TOTP_DIGITS,
            period_secs: TOTP_PERIOD_SECS,
            storage_path: path.to_string_lossy().to_string(),
        })
    }

    pub fn verify_code(&self, code: &str, enforce_replay: bool) -> Result<bool> {
        let now = now_ms();
        {
            let guard = self.state.lock().unwrap();
            if guard.lockout_until_ms > now {
                let rem = (guard.lockout_until_ms - now) / 1000 + 1;
                return Err(WinCtlError::new(
                    ErrorCode::ElevationMismatch,
                    format!("passkey locked out for {rem}s after repeated failures"),
                ));
            }
        }

        let path = Self::auth_file_path();
        if !path.exists() {
            return Err(WinCtlError::not_found(
                "no passkey enrolled; run 'winctl auth enroll' first",
            ));
        }
        let raw = fs::read_to_string(&path)?;
        let stored: StoredAuthFile = serde_json::from_str(&raw)
            .map_err(|e| WinCtlError::invalid(format!("corrupt auth file: {e}")))?;
        let blob = hex_decode(&stored.dpapi_blob_hex)?;
        let mut secret = dpapi_unprotect(&blob)?;

        let unix_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let cur_step = unix_secs / stored.period_secs.max(1);
        let clean_code = code.trim().replace(' ', "");

        let mut matched_step: Option<u64> = None;
        for delta in [-1i64, 0, 1] {
            let step = (cur_step as i64 + delta).max(0) as u64;
            let expected = totp_at_step(&secret, step, stored.digits);
            if ct_eq(clean_code.as_bytes(), expected.as_bytes()) {
                matched_step = Some(step);
                break;
            }
        }
        for b in &mut secret {
            *b = 0;
        }

        let mut guard = self.state.lock().unwrap();
        if let Some(step) = matched_step {
            if enforce_replay && guard.last_used_step == Some(step) {
                return Err(WinCtlError::new(
                    ErrorCode::ElevationMismatch,
                    "passkey code already used in this 30s window; wait for next code",
                ));
            }
            guard.last_used_step = Some(step);
            guard.failed_attempts = 0;
            guard.lockout_until_ms = 0;
            append_audit("auth", "passkey_verify", true, 0, None, None);
            Ok(true)
        } else {
            guard.failed_attempts += 1;
            if guard.failed_attempts >= MAX_FAILED_ATTEMPTS {
                guard.lockout_until_ms = now + LOCKOUT_MS;
            }
            append_audit(
                "auth",
                "passkey_verify",
                false,
                0,
                Some(format!("failed_attempts={}", guard.failed_attempts)),
                Some("invalid passkey code".to_string()),
            );
            Ok(false)
        }
    }

    pub fn unlock(&self, code: &str, ttl_secs: u64) -> Result<UnlockResult> {
        let ttl = ttl_secs.clamp(10, 3600);
        if !self.verify_code(code, true)? {
            return Err(WinCtlError::new(
                ErrorCode::ElevationMismatch,
                "invalid passkey code",
            ));
        }
        let expires_ms = now_ms() + ttl * 1000;
        {
            let mut guard = self.state.lock().unwrap();
            guard.lease_expires_ms = expires_ms;
        }
        append_audit(
            "auth",
            "passkey_unlock",
            true,
            0,
            Some(format!("ttl_secs={ttl}")),
            None,
        );
        Ok(UnlockResult {
            unlocked: true,
            ttl_secs: ttl,
            expires_ms,
        })
    }

    pub fn lock(&self) {
        if let Ok(mut guard) = self.state.lock() {
            guard.lease_expires_ms = 0;
        }
        append_audit("auth", "passkey_lock", true, 0, None, None);
    }

    pub fn revoke(&self, code: Option<&str>, force: bool) -> Result<()> {
        let path = Self::auth_file_path();
        if !path.exists() {
            return Ok(());
        }
        if !force {
            let c = code.ok_or_else(|| {
                WinCtlError::new(
                    ErrorCode::ElevationMismatch,
                    "revoking passkey requires --code or --force",
                )
            })?;
            if !self.verify_code(c, false)? {
                return Err(WinCtlError::new(
                    ErrorCode::ElevationMismatch,
                    "invalid passkey code",
                ));
            }
        }
        fs::remove_file(&path)?;
        self.lock();
        append_audit("auth", "passkey_revoke", true, 0, None, None);
        Ok(())
    }

    /// Gate privileged hardware/elevation operations when a passkey is enrolled.
    pub fn require_authorized(&self, op_name: &str, inline_code: Option<&str>) -> Result<()> {
        if !self.is_enrolled() {
            return Ok(());
        }
        let now = now_ms();
        {
            let guard = self.state.lock().unwrap();
            if guard.lease_expires_ms > now {
                return Ok(());
            }
        }
        if let Some(code) = inline_code.filter(|c| !c.trim().is_empty()) {
            if self.verify_code(code, true)? {
                return Ok(());
            }
            return Err(WinCtlError::new(
                ErrorCode::ElevationMismatch,
                format!("passkey rejected for privileged op '{op_name}'"),
            ));
        }
        Err(WinCtlError::new(
            ErrorCode::ElevationMismatch,
            format!(
                "passkey required for '{op_name}': run 'winctl auth unlock --code <6-digits>' or pass --passkey"
            ),
        ))
    }
}

/* ---------- Crypto & Encoding Primitives (RFC 6238 / RFC 4648 / Windows DPAPI) ---------- */

fn csprng_fill(buf: &mut [u8]) -> Result<()> {
    unsafe {
        BCryptGenRandom(None, buf, BCRYPT_USE_SYSTEM_PREFERRED_RNG)
            .ok()
            .map_err(|e| WinCtlError::win32(format!("BCryptGenRandom failed: {e}")))
    }
}

fn dpapi_protect(plain: &[u8]) -> Result<Vec<u8>> {
    unsafe {
        let mut inp = CRYPT_INTEGER_BLOB {
            cbData: plain.len() as u32,
            pbData: plain.as_ptr() as *mut u8,
        };
        let mut out = CRYPT_INTEGER_BLOB::default();
        CryptProtectData(
            &mut inp,
            PCWSTR::null(),
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out,
        )
        .map_err(|e| WinCtlError::win32(format!("CryptProtectData failed: {e}")))?;
        let slice = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        let _ = LocalFree(windows::Win32::Foundation::HLOCAL(out.pbData as *mut _));
        Ok(slice)
    }
}

fn dpapi_unprotect(cipher: &[u8]) -> Result<Vec<u8>> {
    unsafe {
        let mut inp = CRYPT_INTEGER_BLOB {
            cbData: cipher.len() as u32,
            pbData: cipher.as_ptr() as *mut u8,
        };
        let mut out = CRYPT_INTEGER_BLOB::default();
        CryptUnprotectData(
            &mut inp,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out,
        )
        .map_err(|e| WinCtlError::win32(format!("CryptUnprotectData failed: {e}")))?;
        let slice = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        let _ = LocalFree(windows::Win32::Foundation::HLOCAL(out.pbData as *mut _));
        Ok(slice)
    }
}

pub fn totp_at_step(secret: &[u8], step: u64, digits: u32) -> String {
    let msg = step.to_be_bytes();
    let mac = hmac_sha1(secret, &msg);
    let offset = (mac[19] & 0x0f) as usize;
    let bin_code = (((mac[offset] & 0x7f) as u32) << 24)
        | ((mac[offset + 1] as u32) << 16)
        | ((mac[offset + 2] as u32) << 8)
        | (mac[offset + 3] as u32);
    let modulo = 10u32.pow(digits);
    format!("{:0width$}", bin_code % modulo, width = digits as usize)
}

pub fn totp_now(secret: &[u8]) -> String {
    let unix_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    totp_at_step(secret, unix_secs / TOTP_PERIOD_SECS, TOTP_DIGITS)
}

fn hmac_sha1(key: &[u8], msg: &[u8]) -> [u8; 20] {
    let mut k_block = [0u8; 64];
    if key.len() > 64 {
        let h = sha1(key);
        k_block[..20].copy_from_slice(&h);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }
    let mut o_pad = [0x5cu8; 64];
    let mut i_pad = [0x36u8; 64];
    for i in 0..64 {
        o_pad[i] ^= k_block[i];
        i_pad[i] ^= k_block[i];
    }
    let mut inner = Vec::with_capacity(64 + msg.len());
    inner.extend_from_slice(&i_pad);
    inner.extend_from_slice(msg);
    let inner_hash = sha1(&inner);

    let mut outer = Vec::with_capacity(64 + 20);
    outer.extend_from_slice(&o_pad);
    outer.extend_from_slice(&inner_hash);
    sha1(&outer)
}

fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xEFCD_AB89;
    let mut h2: u32 = 0x98BA_DCFE;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xC3D2_E1F0;

    let bit_len = (data.len() as u64) * 8;
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }

    let mut out = [0u8; 20];
    out[0..4].copy_from_slice(&h0.to_be_bytes());
    out[4..8].copy_from_slice(&h1.to_be_bytes());
    out[8..12].copy_from_slice(&h2.to_be_bytes());
    out[12..16].copy_from_slice(&h3.to_be_bytes());
    out[16..20].copy_from_slice(&h4.to_be_bytes());
    out
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

const B32_ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

pub fn base32_encode(data: &[u8]) -> String {
    let mut out = String::new();
    let mut buf: u32 = 0;
    let mut bits: u32 = 0;
    for &byte in data {
        buf = (buf << 8) | byte as u32;
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(B32_ALPHABET[((buf >> bits) & 0x1f) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(B32_ALPHABET[((buf << (5 - bits)) & 0x1f) as usize] as char);
    }
    out
}

pub fn base32_decode(s: &str) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut buf: u32 = 0;
    let mut bits: u32 = 0;
    for ch in s.chars() {
        if ch == '=' || ch.is_ascii_whitespace() || ch == '-' {
            continue;
        }
        let u = ch.to_ascii_uppercase() as u8;
        let val = match u {
            b'A'..=b'Z' => u - b'A',
            b'2'..=b'7' => u - b'2' + 26,
            _ => return Err(WinCtlError::invalid(format!("invalid Base32 char '{ch}'"))),
        };
        buf = (buf << 5) | val as u32;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xff) as u8);
        }
    }
    Ok(out)
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

fn hex_decode(s: &str) -> Result<Vec<u8>> {
    if s.len() % 2 != 0 {
        return Err(WinCtlError::invalid("invalid hex length"));
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    for i in (0..s.len()).step_by(2) {
        let b = u8::from_str_radix(&s[i..i + 2], 16)
            .map_err(|_| WinCtlError::invalid("invalid hex byte"))?;
        out.push(b);
    }
    Ok(out)
}

fn url_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}
