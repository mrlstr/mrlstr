//! Agent Token encoding, generation, parsing, and argon2id hashing.
//!
//! An Agent Token is `mrl_<token_id>_<secret>`: a 128-bit id and a 256-bit
//! secret from the operating system CSPRNG, each RFC 4648 base32 with the
//! lowercase alphabet `a-z2-7` and no padding (26 and 52 characters).

use argon2::{
    Algorithm, Argon2, Params, PasswordHash, PasswordHasher as _, PasswordVerifier as _, Version,
};
use rand::{TryRng as _, rngs::SysRng};
use sha2::{Digest as _, Sha256};
use zeroize::Zeroizing;

use crate::Error;

const PREFIX: &str = "mrl_";
const ID_BYTES: usize = 16;
const SECRET_BYTES: usize = 32;
const ID_LEN: usize = 26;
const SECRET_LEN: usize = 52;
const TOKEN_LEN: usize = PREFIX.len() + ID_LEN + 1 + SECRET_LEN;
const SALT_BYTES: usize = 16;
/// OWASP argon2id parameters: 19 MiB, two passes, one lane.
const M_COST: u32 = 19_456;
const T_COST: u32 = 2;
const P_COST: u32 = 1;

const ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";

/// RFC 4648 base32, lowercase, without padding.
///
/// The output is sized up front so the `String` never reallocates and leaves
/// no unzeroized copy of a secret behind.
pub(super) fn base32(bytes: &[u8]) -> Zeroizing<String> {
    let mut out = Zeroizing::new(String::with_capacity((bytes.len() * 8).div_ceil(5)));
    let mut buffer: u16 = 0;
    let mut bits: u32 = 0;
    for &byte in bytes {
        buffer = (buffer << 8) | u16::from(byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(char::from(ALPHABET[usize::from((buffer >> bits) & 31)]));
        }
    }
    if bits > 0 {
        out.push(char::from(
            ALPHABET[usize::from((buffer << (5 - bits)) & 31)],
        ));
    }
    out
}

/// A freshly issued token and the values stored for it.
pub(super) struct Generated {
    pub(super) id: String,
    pub(super) token: Zeroizing<String>,
    pub(super) secret_hash: Zeroizing<String>,
}

/// Fill `buffer` from the OS CSPRNG.
pub(super) fn fill(buffer: &mut [u8]) -> Result<(), Error> {
    SysRng
        .try_fill_bytes(buffer)
        .map_err(|source| Error::Io(std::io::Error::other(source)))
}

/// Generate a token from the OS CSPRNG and hash its secret.
pub(super) fn generate() -> Result<Generated, Error> {
    let mut id = [0_u8; ID_BYTES];
    fill(&mut id)?;
    let mut secret = Zeroizing::new([0_u8; SECRET_BYTES]);
    fill(secret.as_mut())?;
    let id = base32(&id);
    let secret = base32(secret.as_ref());
    let secret_hash = hash(&secret)?;
    let mut token = Zeroizing::new(String::with_capacity(TOKEN_LEN));
    token.push_str(PREFIX);
    token.push_str(&id);
    token.push('_');
    token.push_str(&secret);
    Ok(Generated {
        id: id.as_str().to_owned(),
        token,
        secret_hash,
    })
}

/// The two parts of a well-formed presented token.
pub(super) struct Presented<'a> {
    pub(super) id: &'a str,
    pub(super) secret: &'a str,
}

/// Split a presented token; `None` for any malformed input.
pub(super) fn parse(presented: &str) -> Option<Presented<'_>> {
    if presented.len() != TOKEN_LEN {
        return None;
    }
    let rest = presented.strip_prefix(PREFIX)?;
    let (id, rest) = rest.split_at_checked(ID_LEN)?;
    let secret = rest.strip_prefix('_')?;
    (secret.len() == SECRET_LEN && is_base32(id) && is_base32(secret))
        .then_some(Presented { id, secret })
}

pub(super) fn is_base32(value: &str) -> bool {
    value
        .bytes()
        .all(|byte| byte.is_ascii_lowercase() || (b'2'..=b'7').contains(&byte))
}

/// SHA-256 of the full presented token: the verification cache key.
pub(super) fn digest(presented: &str) -> [u8; 32] {
    Sha256::digest(presented.as_bytes()).into()
}

fn argon2() -> Result<Argon2<'static>, Error> {
    let params = Params::new(M_COST, T_COST, P_COST, None)
        .map_err(|error| Error::Io(std::io::Error::other(error)))?;
    Ok(Argon2::new(Algorithm::Argon2id, Version::V0x13, params))
}

fn hash(secret: &str) -> Result<Zeroizing<String>, Error> {
    let mut salt = [0_u8; SALT_BYTES];
    fill(&mut salt)?;
    let hash = argon2()?
        .hash_password_with_salt(secret.as_bytes(), &salt)
        .map_err(|error| Error::Io(std::io::Error::other(error)))?;
    Ok(Zeroizing::new(hash.to_string()))
}

/// One argon2id verification; the comparison inside is constant time.
pub(super) fn verify(secret: &str, stored: &str) -> bool {
    // Verification failures become NotPaired without a source to avoid disclosing details.
    let Ok(parsed) = PasswordHash::new(stored) else {
        return false;
    };
    // Stored parameters are untrusted: refuse weaker hashes and unbounded work.
    if parsed.algorithm.as_str() != "argon2id"
        || parsed.params.get_decimal("m") != Some(M_COST)
        || parsed.params.get_decimal("t") != Some(T_COST)
        || parsed.params.get_decimal("p") != Some(P_COST)
        || parsed.salt.is_none_or(|salt| salt.len() != SALT_BYTES)
    {
        return false;
    }
    argon2().is_ok_and(|argon2| argon2.verify_password(secret.as_bytes(), &parsed).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base32_matches_rfc4648_vectors() {
        let vectors = [
            ("", ""),
            ("f", "my"),
            ("fo", "mzxq"),
            ("foo", "mzxw6"),
            ("foob", "mzxw6yq"),
            ("fooba", "mzxw6ytb"),
            ("foobar", "mzxw6ytboi"),
        ];
        for (input, expected) in vectors {
            assert_eq!(base32(input.as_bytes()).as_str(), expected, "{input:?}");
        }
    }

    #[test]
    fn base32_lengths_for_id_and_secret() {
        assert_eq!(base32(&[0xff; ID_BYTES]).len(), ID_LEN);
        assert_eq!(base32(&[0xff; SECRET_BYTES]).len(), SECRET_LEN);
        assert_eq!(base32(&[0; ID_BYTES]).as_str(), "a".repeat(ID_LEN));
    }

    #[test]
    fn generated_token_parses_and_verifies() -> Result<(), Error> {
        let generated = generate()?;
        assert_eq!(generated.token.len(), TOKEN_LEN);
        let parsed = parse(&generated.token).ok_or(Error::NotPaired)?;
        assert_eq!(parsed.id, generated.id);
        assert_eq!(
            generated.secret_hash.split('$').nth(4).map(str::len),
            Some(22)
        );
        assert!(
            generated
                .secret_hash
                .starts_with("$argon2id$v=19$m=19456,t=2,p=1$")
        );
        assert!(verify(parsed.secret, &generated.secret_hash));
        assert!(!verify(&"a".repeat(SECRET_LEN), &generated.secret_hash));
        Ok(())
    }

    #[test]
    fn parse_rejects_malformed_tokens() {
        let id = "a".repeat(ID_LEN);
        let secret = "b".repeat(SECRET_LEN);
        assert!(parse(&format!("{PREFIX}{id}_{secret}")).is_some());
        for (case, bad) in [
            format!("mrx_{id}_{secret}"),
            format!("{PREFIX}{}_{secret}", "A".repeat(ID_LEN)),
            format!("{PREFIX}{id}_{}", "1".repeat(SECRET_LEN)),
            format!("{PREFIX}{}_{secret}", "a".repeat(ID_LEN - 1)),
            format!("{PREFIX}{}_{secret}", "a".repeat(ID_LEN + 1)),
            format!("{PREFIX}{id}_{}", "b".repeat(SECRET_LEN - 1)),
            format!("{PREFIX}{id}_{}=", "b".repeat(SECRET_LEN - 1)),
            format!("{PREFIX}{id}-{secret}"),
            format!(" {PREFIX}{id}_{secret}"),
            String::new(),
        ]
        .into_iter()
        .enumerate()
        {
            assert!(parse(&bad).is_none(), "malformed case {case}");
        }
    }

    #[test]
    fn verify_rejects_weak_stored_parameters() -> Result<(), Box<dyn std::error::Error>> {
        let stored = "$argon2id$v=19$m=8,t=2,p=1$AAAAAAAAAAAAAAAAAAAAAA$AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
        assert!(PasswordHash::new(stored).is_ok());
        assert!(!verify("secret", stored));
        let weak = Argon2::new(
            Algorithm::Argon2id,
            Version::V0x13,
            Params::new(8, T_COST, P_COST, None)?,
        );
        let hash = weak.hash_password_with_salt(b"secret", &[0; SALT_BYTES])?;
        let stored = format!(
            "$argon2id$v=19$m=8,t=2,p=1$AAAAAAAAAAAAAAAAAAAAAA${}",
            hash.hash.ok_or("missing hash")?
        );
        let parsed = PasswordHash::new(&stored)?;
        assert!(weak.verify_password(b"secret", &parsed).is_ok());
        assert!(!verify("secret", &stored));
        Ok(())
    }
}
