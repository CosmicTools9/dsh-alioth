//! TOTP-based MFA implementation (RFC 4226 / RFC 6238)
//!
//! 实现自持：HMAC-SHA1、30s 步长、6 位码、验证窗口 ±`leeway` 步（默认 ±1）。
//! 原实现走 `totp-rs`，它把 `constant_time_eq 0.4` 独立版本线带进编译图（与 `zip` 的 0.6 线并存）——
//! 按 `workspace-dependency-governance`（`dependency-single-version-and-single-path`）于 2026-11-14 移除。
//! 口径 MUST 保持：步长 30s / 6 位 / SHA1 是**已下发**的 otpauth 参数，改动会让存量用户口令全部失效。

use std::time::{SystemTime, UNIX_EPOCH};

use thiserror::Error;

/// TOTP 步长（秒）——存量 otpauth URI 已按 30s 登记，MUST NOT 变更。
const TOTP_STEP: u64 = 30;
/// 验证码位数——同上。
const TOTP_DIGITS: u32 = 6;

#[derive(Debug, Error)]
pub enum MfaError {
    #[error("Failed to generate TOTP secret")]
    SecretGenerationError,
    #[error("Failed to verify TOTP code")]
    VerificationError,
    #[error("Failed to encrypt secret")]
    EncryptionError,
    #[error("Failed to decrypt secret")]
    DecryptionError,
    #[error("Failed to generate QR code: {0}")]
    QrCodeError(String),
}

pub struct TotpSetup {
    pub secret: String,
    pub qr_code_data: String,
}

pub fn generate_totp_secret(account_name: &str, issuer: &str) -> Result<TotpSetup, MfaError> {
    // 20 字节（160 bit）= RFC 4226 推荐密钥长度
    let raw_secret: Vec<u8> = (0..20).map(|_| rand::random::<u8>()).collect();
    let encoded_secret = base32::RFC4648_NOPAD.encode(&raw_secret);

    // otpauth URI 与 totp-rs 6.0.0 `to_url()` 逐字对齐：label = `{issuer}:{account}`（各自 RFC 3986
    // 百分号编码），参数只写非默认值 ⇒ 仅 `secret` + `issuer`（digits=6 / algorithm=SHA1 / period=30 为默认）。
    let label = format!(
        "{}:{}",
        urlencoding::encode(issuer),
        urlencoding::encode(account_name)
    );
    let qr_code_data = format!(
        "otpauth://totp/{label}?secret={encoded_secret}&issuer={}",
        urlencoding::encode(issuer)
    );

    Ok(TotpSetup {
        secret: encoded_secret,
        qr_code_data,
    })
}

pub fn generate_qr_code_image(setup: &TotpSetup) -> Result<Vec<u8>, MfaError> {
    use qrcode::render::svg;
    use qrcode::QrCode;

    let code =
        QrCode::new(&setup.qr_code_data).map_err(|e| MfaError::QrCodeError(e.to_string()))?;

    let image = code
        .render()
        .min_dimensions(200, 200)
        .dark_color(svg::Color("#000000"))
        .light_color(svg::Color("#ffffff"))
        .build();

    Ok(image.into_bytes())
}

pub fn verify_totp_code(secret: &[u8], code: &str) -> bool {
    verify_totp_code_with_leeway(secret, code, 1)
}

pub fn verify_totp_code_with_leeway(secret: &[u8], code: &str, leeway: i64) -> bool {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    verify_totp_code_at(secret, code, leeway, now)
}

/// RFC 6238 验证；时间点显式传入（生产取墙钟，测试用固定时刻）。
fn verify_totp_code_at(secret: &[u8], code: &str, leeway: i64, unix_time: u64) -> bool {
    let candidate = code.as_bytes();
    // 形态不符直接拒绝（长度 / 全数字），避免对非法输入做 HMAC
    if secret.is_empty() || candidate.len() != TOTP_DIGITS as usize {
        return false;
    }
    if !candidate.iter().all(u8::is_ascii_digit) {
        return false;
    }

    let step = (unix_time / TOTP_STEP) as i64;
    let mut matched = false;
    // 不短路：窗口内所有候选一律比对（命中步位不产生时间差）
    for offset in -leeway.max(-1_000)..=leeway.max(0) {
        let counter = step.saturating_add(offset);
        if counter < 0 {
            continue;
        }
        let expected = format_hotp(totp_value(secret, counter as u64));
        matched |= constant_time_eq(expected.as_bytes(), candidate);
    }
    matched
}

/// RFC 4226 §5.3 动态截断 → `TOTP_DIGITS` 位十进制码。
fn totp_value(secret: &[u8], counter: u64) -> u32 {
    use hmac::{Hmac, KeyInit, Mac};
    use sha1::Sha1;

    let mut mac = Hmac::<Sha1>::new_from_slice(secret).expect("HMAC-SHA1 接受任意长度密钥");
    mac.update(&counter.to_be_bytes());
    let digest = mac.finalize().into_bytes();
    let offset = (digest[digest.len() - 1] & 0x0f) as usize;
    let truncated = ((digest[offset] as u32 & 0x7f) << 24)
        | ((digest[offset + 1] as u32) << 16)
        | ((digest[offset + 2] as u32) << 8)
        | (digest[offset + 3] as u32);
    truncated % 10u32.pow(TOTP_DIGITS)
}

fn format_hotp(value: u32) -> String {
    format!("{value:0width$}", width = TOTP_DIGITS as usize)
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn generate_mfa_bypass_codes(count: usize) -> Vec<String> {
    use rand::RngExt;
    const CHARSET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let mut rng = rand::rng();

    (0..count)
        .map(|_| {
            (0..8)
                .map(|_| {
                    let idx = rng.random_range(0..CHARSET.len());
                    CHARSET[idx] as char
                })
                .collect::<String>()
                .chars()
                .enumerate()
                .map(|(i, c)| {
                    if i > 0 && i % 4 == 0 {
                        format!("-{}", c)
                    } else {
                        c.to_string()
                    }
                })
                .collect::<String>()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RFC 6238 附录 B 的 SHA1 向量（8 位）取模 10^6 = 本实现的 6 位码。
    #[test]
    fn totp_rfc6238_sha1_vectors() {
        let secret = b"12345678901234567890";
        let cases = [
            (59u64, "287082"),
            (1_111_111_109, "081804"),
            (1_111_111_111, "050471"),
            (1_234_567_890, "005924"),
            (2_000_000_000, "279037"),
            (20_000_000_000, "353130"),
        ];
        for (unix_time, expected) in cases {
            let value = totp_value(secret, unix_time / TOTP_STEP);
            assert_eq!(format_hotp(value), expected, "T={unix_time}");
        }
    }

    #[test]
    fn verify_accepts_window_and_rejects_outside() {
        let secret = b"12345678901234567890";
        let now = 1_234_567_890u64;
        let current = format_hotp(totp_value(secret, now / TOTP_STEP));
        let previous = format_hotp(totp_value(secret, now / TOTP_STEP - 1));
        let two_back = format_hotp(totp_value(secret, now / TOTP_STEP - 2));

        assert!(verify_totp_code_at(secret, &current, 1, now));
        assert!(
            verify_totp_code_at(secret, &previous, 1, now),
            "±1 步内应接受"
        );
        assert!(
            !verify_totp_code_at(secret, &previous, 0, now),
            "leeway=0 只认当步"
        );
        assert!(
            !verify_totp_code_at(secret, &two_back, 1, now),
            "±2 步外应拒绝"
        );
    }

    #[test]
    fn verify_rejects_malformed_input() {
        let secret = b"12345678901234567890";
        assert!(!verify_totp_code(secret, "12345"), "位数不足");
        assert!(!verify_totp_code(secret, "1234567"), "位数过多");
        assert!(!verify_totp_code(secret, "12345a"), "非数字");
        assert!(!verify_totp_code(b"", "123456"), "空密钥");
    }

    #[test]
    fn generate_produces_20_byte_secret_and_otpauth_uri() {
        let setup = generate_totp_secret("test@example.com", "AliothStudio").unwrap();
        let decoded = base32::RFC4648_NOPAD.decode(&setup.secret).unwrap();
        assert_eq!(decoded.len(), 20);
        assert_eq!(
            setup.qr_code_data,
            format!(
                "otpauth://totp/AliothStudio:test%40example.com?secret={}&issuer=AliothStudio",
                setup.secret
            )
        );
    }

    #[test]
    fn generated_secret_verifies_its_own_current_code() {
        let setup = generate_totp_secret("test@example.com", "AliothStudio").unwrap();
        let secret = base32::RFC4648_NOPAD.decode(&setup.secret).unwrap();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let code = format_hotp(totp_value(&secret, now / TOTP_STEP));
        assert!(verify_totp_code(&secret, &code));
    }

    #[test]
    fn test_generate_qr_code() {
        let setup = generate_totp_secret("test@example.com", "AliothStudio").unwrap();
        let image = generate_qr_code_image(&setup).unwrap();
        assert!(!image.is_empty());
    }

    #[test]
    fn test_generate_bypass_codes() {
        let codes = generate_mfa_bypass_codes(5);
        assert_eq!(codes.len(), 5);
        for code in &codes {
            // 8 个字符，在第 4 个位置插入 1 个 dash，总长度 9
            assert_eq!(code.len(), 9, "Bypass code format should be XXXX-XXXX");
            assert!(code.contains('-'), "Bypass code should contain a dash");
        }
    }
}
