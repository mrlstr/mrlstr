//! Process-local sealed continuation tokens.
use super::{Cursor, QueryRequest};
use crate::Error;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chacha20poly1305::{
    XChaCha20Poly1305, XNonce,
    aead::{Aead, KeyInit, Payload},
};
use rand::{TryRng, rngs::SysRng};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub(super) fn invalid() -> Error {
    Error::Validation("cursor does not match this query; restart the query".into())
}

pub(super) fn aad(space: &str, request: &QueryRequest) -> Result<[u8; 32], Error> {
    let canonical = serde_json::to_vec(&(
        space,
        request.list.to_string(),
        &request.filter,
        &request.sort,
        &request.group_by,
    ))?;
    Ok(Sha256::digest(canonical).into())
}

pub(super) fn prefix(values: &[Value]) -> Vec<Value> {
    values
        .iter()
        .map(|v| match v {
            Value::String(s) => {
                let mut end = s.len().min(256);
                while !s.is_char_boundary(end) {
                    end -= 1;
                }
                // JSON control-character escapes can expand sixfold. Bound each
                // encoded component as well as its decoded UTF-8 byte prefix.
                let mut encoded = 2;
                for (i, c) in s[..end].char_indices() {
                    let cost = match c {
                        '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
                        '\u{0}'..='\u{1f}' => 6,
                        _ => c.len_utf8(),
                    };
                    if encoded + cost > 384 {
                        end = i;
                        break;
                    }
                    encoded += cost;
                }
                Value::String(s[..end].into())
            }
            _ => v.clone(),
        })
        .collect()
}

pub(super) fn seal(secret: &[u8; 32], aad: &[u8; 32], values: &[Value]) -> Result<Cursor, Error> {
    let plain = serde_json::to_vec(&prefix(values))?;
    let mut nonce = [0; 24];
    SysRng
        .try_fill_bytes(&mut nonce)
        .map_err(std::io::Error::other)?;
    let cipher = XChaCha20Poly1305::new_from_slice(secret).map_err(|_| invalid())?;
    let ciphertext = cipher
        .encrypt(&XNonce::from(nonce), Payload { msg: &plain, aad })
        .map_err(|_| invalid())?;
    let mut bytes = nonce.to_vec();
    bytes.extend(ciphertext);
    let token = URL_SAFE_NO_PAD.encode(bytes);
    if token.len() > 4096 {
        return Err(invalid());
    }
    Ok(Cursor(token))
}

pub(super) fn needs_recovery(values: &[Value]) -> Result<bool, Error> {
    for value in values {
        if let Value::String(s) = value
            && (s.len() >= 253 || serde_json::to_vec(s)?.len() >= 379)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn open(
    secret: &[u8; 32],
    aad: &[u8; 32],
    cursor: &Cursor,
) -> Result<Vec<Value>, Error> {
    if cursor.0.len() > 4096 {
        return Err(invalid());
    }
    let bytes = URL_SAFE_NO_PAD.decode(&cursor.0).map_err(|_| invalid())?;
    if bytes.len() < 40 {
        return Err(invalid());
    }
    let nonce: [u8; 24] = bytes[..24].try_into().map_err(|_| invalid())?;
    let cipher = XChaCha20Poly1305::new_from_slice(secret).map_err(|_| invalid())?;
    let plain = cipher
        .decrypt(
            &XNonce::from(nonce),
            Payload {
                msg: &bytes[24..],
                aad,
            },
        )
        .map_err(|_| invalid())?;
    serde_json::from_slice(&plain).map_err(|_| invalid())
}
