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

fn encode_strings(values: &[Value]) -> Vec<Value> {
    values
        .iter()
        .map(|v| match v {
            // Lossless inner encoding avoids sixfold JSON escape expansion
            // without shortening the components that define SQL order.
            Value::String(s) => Value::String(URL_SAFE_NO_PAD.encode(s)),
            _ => v.clone(),
        })
        .collect()
}

pub(super) fn seal(secret: &[u8; 32], aad: &[u8; 32], values: &[Value]) -> Result<Cursor, Error> {
    let plain = serde_json::to_vec(&encode_strings(values))?;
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
    let mut values: Vec<Value> = serde_json::from_slice(&plain).map_err(|_| invalid())?;
    for value in &mut values {
        if let Value::String(text) = value {
            let bytes = URL_SAFE_NO_PAD.decode(&*text).map_err(|_| invalid())?;
            *text = String::from_utf8(bytes).map_err(|_| invalid())?;
        }
    }
    Ok(values)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn six_maximum_escaped_text_components_and_rest_fit_under_four_kib() -> Result<(), Error> {
        let mut values = vec![Value::String("\u{1}".repeat(256)); 6];
        values.push(Value::String("z".repeat(256)));
        values.push(Value::String(ulid::Ulid::from(u128::MAX).to_string()));
        values.extend(std::iter::repeat_n(Value::from(256), 4));
        let plain = serde_json::to_vec(&encode_strings(&values))?;
        assert_eq!(plain.len(), 2470);
        let token = seal(&[1; 32], &[2; 32], &values)?;
        assert_eq!(token.0.len(), 3347);
        assert!(token.0.len() < 4096);
        assert_eq!(open(&[1; 32], &[2; 32], &token)?, values);
        Ok(())
    }
}
