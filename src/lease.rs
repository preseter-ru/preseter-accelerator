use crate::protocol::LEASE_HEADER;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use serde::Deserialize;
use std::time::{SystemTime, UNIX_EPOCH};

/// Official Ed25519 public verifying key of preseter.ru for short-lived entitlement leases.
/// Safe to embed in open-source binaries: only the preseter.ru backend holds the matching private key.
const PRESETER_LEASE_PUBKEY: [u8; 32] = [
    0x07, 0x4a, 0xc3, 0x4c, 0xd9, 0xc1, 0x77, 0x82,
    0xee, 0xc6, 0xed, 0xf5, 0xa1, 0x16, 0x78, 0x15,
    0x21, 0xef, 0xe2, 0x74, 0xa9, 0x13, 0xe2, 0xf9,
    0x26, 0x6e, 0x74, 0x33, 0xe9, 0x97, 0x62, 0x38,
];

const MAX_CLOCK_SKEW_SEC: u64 = 300; // 5 minutes

#[derive(Debug, Clone, Deserialize)]
pub struct LeasePayload {
    pub v: u32,
    pub sub: String,
    #[allow(dead_code)]
    pub plan: String,
    #[allow(dead_code)]
    pub mode: String,
    pub iat: u64,
    pub exp: u64,
}

fn now_unix_sec() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn verify_lease_header(headers: &HeaderMap) -> Result<LeasePayload, Response> {
    let raw = headers
        .get(LEASE_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .unwrap_or("");
    if raw.is_empty() {
        return Err((
            StatusCode::PAYMENT_REQUIRED,
            "Требуется активный токен доступа preseter.ru. Обновите страницу Студии или проверьте тариф.",
        )
            .into_response());
    }
    verify_lease_with_key(raw, &PRESETER_LEASE_PUBKEY, now_unix_sec()).map_err(|msg| {
        (StatusCode::PAYMENT_REQUIRED, msg).into_response()
    })
}

pub fn verify_lease_with_key(
    token: &str,
    pubkey_bytes: &[u8; 32],
    now_sec: u64,
) -> Result<LeasePayload, String> {
    let mut parts = token.split('.');
    let Some(payload_b64) = parts.next() else {
        return Err("Некорректный формат токена доступа".to_string());
    };
    let Some(sig_b64) = parts.next() else {
        return Err("Некорректный формат токена доступа".to_string());
    };
    if parts.next().is_some() || payload_b64.is_empty() || sig_b64.is_empty() {
        return Err("Некорректный формат токена доступа".to_string());
    }

    let sig_bytes = URL_SAFE_NO_PAD
        .decode(sig_b64)
        .map_err(|_| "Некорректная подпись токена доступа".to_string())?;
    let sig = Signature::from_slice(&sig_bytes)
        .map_err(|_| "Некорректная длина подписи токена доступа".to_string())?;

    let verifying_key = VerifyingKey::from_bytes(pubkey_bytes)
        .map_err(|_| "Некорректный публичный ключ проверки".to_string())?;
    verifying_key
        .verify(payload_b64.as_bytes(), &sig)
        .map_err(|_| "Подпись токена доступа preseter.ru недействительна".to_string())?;

    let payload_bytes = URL_SAFE_NO_PAD
        .decode(payload_b64)
        .map_err(|_| "Некорректные данные токена доступа".to_string())?;
    let payload: LeasePayload = serde_json::from_slice(&payload_bytes)
        .map_err(|_| "Не удалось прочитать токен доступа".to_string())?;

    if payload.v != 1 || payload.sub.trim().is_empty() {
        return Err("Неподдерживаемая версия токена доступа".to_string());
    }
    if payload.exp <= now_sec {
        return Err("Срок действия токена доступа истёк — обновите страницу preseter.ru".to_string());
    }
    if payload.iat > now_sec.saturating_add(MAX_CLOCK_SKEW_SEC) {
        return Err("Некорректное системное время ПК для проверки токена доступа".to_string());
    }

    Ok(payload)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    fn make_signed_token(signing_key: &SigningKey, json: &str) -> String {
        let payload_b64 = URL_SAFE_NO_PAD.encode(json.as_bytes());
        let sig = signing_key.sign(payload_b64.as_bytes());
        let sig_b64 = URL_SAFE_NO_PAD.encode(sig.to_bytes());
        format!("{payload_b64}.{sig_b64}")
    }

    #[test]
    fn valid_ed25519_lease_passes() {
        let sk = SigningKey::from_bytes(&[7u8; 32]);
        let pk = sk.verifying_key().to_bytes();
        let tok = make_signed_token(
            &sk,
            r#"{"v":1,"sub":"u_123","plan":"pro","mode":"paid","iat":1000,"exp":1600}"#,
        );
        let parsed = verify_lease_with_key(&tok, &pk, 1200).expect("valid lease");
        assert_eq!(parsed.sub, "u_123");
        assert_eq!(parsed.plan, "pro");
    }

    #[test]
    fn expired_or_tampered_or_wrong_key_lease_rejected() {
        let sk = SigningKey::from_bytes(&[9u8; 32]);
        let pk = sk.verifying_key().to_bytes();
        let other_pk = SigningKey::from_bytes(&[10u8; 32]).verifying_key().to_bytes();

        let tok = make_signed_token(
            &sk,
            r#"{"v":1,"sub":"u_1","plan":"free","mode":"beta","iat":1000,"exp":1600}"#,
        );

        // Expired
        assert!(verify_lease_with_key(&tok, &pk, 1601).is_err());
        // Wrong public key
        assert!(verify_lease_with_key(&tok, &other_pk, 1200).is_err());
        // Tampered payload
        let sig_part = tok.split('.').nth(1).unwrap();
        let forged_payload = URL_SAFE_NO_PAD.encode(
            br#"{"v":1,"sub":"u_1","plan":"pro","mode":"paid","iat":1000,"exp":9999999999}"#,
        );
        let tampered = format!("{forged_payload}.{sig_part}");
        assert!(verify_lease_with_key(&tampered, &pk, 1200).is_err());
    }
}
