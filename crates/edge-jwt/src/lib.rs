//! JWT helpers shared by the control plane (which **issues** tokens at login) and
//! the data plane (which **verifies** them on every request, locally, with no
//! network call).

use std::time::{SystemTime, UNIX_EPOCH};

use edge_types::{Role, User};
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation, decode, encode};
use serde::{Deserialize, Serialize};

/// JWT payload. Small on purpose: everything a service needs to know about the caller.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Claims {
    /// Registered `sub` claim: a string per RFC 7519. The numeric id lives in `uid`.
    pub sub: String,
    pub uid: u32,
    pub name: String,
    pub email: String,
    pub role: Role,
    pub iat: u64,
    pub exp: u64,
}

impl From<Claims> for User {
    fn from(c: Claims) -> Self {
        User { id: c.uid, name: c.name, email: c.email, role: c.role }
    }
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Holds the signing key and the verification key for one shared secret.
pub struct Keys {
    encoding: EncodingKey,
    decoding: DecodingKey,
    validation: Validation,
}

impl Keys {
    /// The secret must be at least 32 bytes long.
    pub fn new(secret: &str) -> Result<Self, String> {
        if secret.len() < 32 {
            return Err("JWT secret must be at least 32 characters long".into());
        }
        let encoding =
            EncodingKey::from_secret(secret.as_bytes()).map_err(|e| format!("bad signing key: {e}"))?;
        let decoding =
            DecodingKey::from_secret(secret.as_bytes()).map_err(|e| format!("bad verification key: {e}"))?;
        let mut validation = Validation::new(Algorithm::HS256);
        validation.set_required_spec_claims(&["exp", "sub"]);
        Ok(Self { encoding, decoding, validation })
    }

    pub fn sign(&self, user: &User, ttl_secs: u64) -> Result<String, String> {
        let iat = now_secs();
        let claims = Claims {
            sub: user.id.to_string(),
            uid: user.id,
            name: user.name.clone(),
            email: user.email.clone(),
            role: user.role,
            iat,
            exp: iat + ttl_secs,
        };
        encode(&Header::new(Algorithm::HS256), &claims, &self.encoding)
            .map_err(|e| format!("could not sign token: {e}"))
    }

    /// Returns the claims of a valid, unexpired token, or `None`.
    pub fn verify(&self, token: &str) -> Option<Claims> {
        decode::<Claims>(token, &self.decoding, &self.validation).ok().map(|data| data.claims)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "0123456789abcdef0123456789abcdef";

    fn user() -> User {
        User { id: 7, name: "Asha".into(), email: "asha@example.dev".into(), role: Role::Admin }
    }

    #[test]
    fn sign_then_verify_round_trips() {
        let keys = Keys::new(SECRET).unwrap();
        let token = keys.sign(&user(), 60).unwrap();
        let claims = keys.verify(&token).expect("valid token");
        assert_eq!(claims.uid, 7);
        assert_eq!(claims.role, Role::Admin);
        assert_eq!(User::from(claims), user());
    }

    #[test]
    fn wrong_secret_and_garbage_are_rejected() {
        let keys = Keys::new(SECRET).unwrap();
        let other = Keys::new("ffffffffffffffffffffffffffffffff").unwrap();
        let token = keys.sign(&user(), 60).unwrap();
        assert!(other.verify(&token).is_none());
        assert!(keys.verify("not.a.token").is_none());
    }

    #[test]
    fn expired_tokens_are_rejected() {
        let keys = Keys::new(SECRET).unwrap();
        // Craft a token that expired long ago.
        let mut claims = Claims {
            sub: "1".into(),
            uid: 1,
            name: "x".into(),
            email: "x@x".into(),
            role: Role::Viewer,
            iat: 1,
            exp: 2,
        };
        claims.exp = 2;
        let token = encode(&Header::new(Algorithm::HS256), &claims, &keys.encoding).unwrap();
        assert!(keys.verify(&token).is_none());
    }

    #[test]
    fn short_secrets_are_refused() {
        assert!(Keys::new("short").is_err());
    }
}
