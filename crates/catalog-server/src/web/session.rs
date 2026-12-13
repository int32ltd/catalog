//! Sessions: sign-ins in progress and signed-in browsers, in the database.
//!
//! Cookie values and `state` parameters are stored only as SHA-256 hashes.
//! Tokens are encrypted with AES-256-GCM before they reach the database, with
//! the row's hash as associated data.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use aws_lc_rs::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use aws_lc_rs::digest::{SHA256, digest};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

use crate::BoxError;
use crate::web::oidc::{Client, TokenError};

/// A session with no request for this long ends.
pub const IDLE: Duration = Duration::from_secs(8 * 3600);
/// A session ends this long after sign-in, whatever happens.
pub const ABSOLUTE: Duration = Duration::from_secs(7 * 24 * 3600);
/// A sign-in must come back from the provider within this long.
pub const LOGIN: Duration = Duration::from_secs(600);
/// Refresh the access token when it has less than this left.
const REFRESH_AHEAD: Duration = Duration::from_secs(60);
/// `last_used_at` is written at most this often per session.
const TOUCH_EVERY: Duration = Duration::from_secs(300);

/// Random bytes from the system's secure generator.
pub fn random<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    aws_lc_rs::rand::fill(&mut b).expect("system random generator");
    b
}

/// SHA-256, for storing secrets the browser holds.
pub fn hash(value: &str) -> Vec<u8> {
    digest(&SHA256, value.as_bytes()).as_ref().to_vec()
}

/// Base64url without padding (RFC 4648 §5), as PKCE and OIDC use.
pub fn base64url(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = match chunk.len() {
            3 => (u32::from(chunk[0]) << 16) | (u32::from(chunk[1]) << 8) | u32::from(chunk[2]),
            2 => (u32::from(chunk[0]) << 16) | (u32::from(chunk[1]) << 8),
            _ => u32::from(chunk[0]) << 16,
        };
        let chars = chunk.len() + 1;
        for i in 0..chars {
            out.push(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize] as char);
        }
    }
    out
}

/// The PKCE `S256` challenge for a verifier.
pub fn pkce_challenge(verifier: &str) -> String {
    base64url(digest(&SHA256, verifier.as_bytes()).as_ref())
}

#[derive(Serialize, Deserialize)]
struct SealedTokens {
    access: String,
    refresh: Option<String>,
    id: Option<String>,
}

/// A sign-in in progress, as stored.
#[derive(Debug)]
pub struct Login {
    /// PKCE verifier.
    pub verifier: String,
    /// Nonce the ID token must echo.
    pub nonce: String,
    /// Path to return to.
    pub return_to: String,
}

/// A signed-in browser, ready to use.
pub struct Active {
    /// The token subject.
    pub subject: String,
    /// Display name.
    pub name: String,
    /// A valid access token.
    pub access_token: String,
    /// The ID token, for signing out at the provider.
    pub id_token: Option<String>,
    /// When the session ends at the latest.
    pub expires_at: SystemTime,
}

impl std::fmt::Debug for Active {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Active")
            .field("subject", &self.subject)
            .finish_non_exhaustive()
    }
}

/// Sessions in the database.
pub struct Sessions {
    pool: PgPool,
    key: LessSafeKey,
}

impl std::fmt::Debug for Sessions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Sessions")
    }
}

fn secs(d: Duration) -> f64 {
    d.as_secs_f64()
}

impl Sessions {
    /// Sessions in `pool` (the owner's connection), sealed with `key`.
    pub fn new(pool: PgPool, key: &[u8; 32]) -> Self {
        let key = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key).expect("a 32-byte key"));
        Self { pool, key }
    }

    fn seal(&self, aad: &[u8], tokens: &SealedTokens) -> Vec<u8> {
        let nonce = random::<NONCE_LEN>();
        let mut data = serde_json::to_vec(tokens).expect("tokens serialise");
        self.key
            .seal_in_place_append_tag(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(aad),
                &mut data,
            )
            .expect("sealing");
        let mut out = nonce.to_vec();
        out.extend(data);
        out
    }

    fn open(&self, aad: &[u8], sealed: &[u8]) -> Option<SealedTokens> {
        if sealed.len() < NONCE_LEN {
            return None;
        }
        let (nonce, data) = sealed.split_at(NONCE_LEN);
        let nonce = Nonce::try_assume_unique_for_key(nonce).ok()?;
        let mut data = data.to_vec();
        let plain = self
            .key
            .open_in_place(nonce, Aad::from(aad), &mut data)
            .ok()?;
        serde_json::from_slice(plain).ok()
    }

    /// Records a sign-in in progress; returns the `state` to send.
    pub async fn begin(&self, login: &Login) -> Result<String, BoxError> {
        let state = hex::encode(random::<32>());
        sqlx::query(
            "insert into session.login (state_hash, verifier, nonce, return_to) values ($1, $2, $3, $4)",
        )
        .bind(hash(&state))
        .bind(&login.verifier)
        .bind(&login.nonce)
        .bind(&login.return_to)
        .execute(&self.pool)
        .await?;
        Ok(state)
    }

    /// Takes the sign-in for `state` (single use), if it is recent.
    pub async fn take(&self, state: &str) -> Result<Option<Login>, BoxError> {
        let row: Option<(String, String, String)> = sqlx::query_as(
            "delete from session.login where state_hash = $1 \
             and created_at > now() - make_interval(secs => $2) \
             returning verifier, nonce, return_to",
        )
        .bind(hash(state))
        .bind(secs(LOGIN))
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|(verifier, nonce, return_to)| Login {
            verifier,
            nonce,
            return_to,
        }))
    }

    /// Starts a session; returns the cookie value.
    #[allow(clippy::too_many_arguments)]
    pub async fn create(
        &self,
        subject: &str,
        name: &str,
        access: String,
        refresh: Option<String>,
        id: Option<String>,
        access_ttl: Duration,
        user_agent: &str,
    ) -> Result<String, BoxError> {
        let cookie = hex::encode(random::<32>());
        let id_hash = hash(&cookie);
        let sealed = self.seal(
            &id_hash,
            &SealedTokens {
                access,
                refresh,
                id,
            },
        );
        sqlx::query(
            "insert into session.session \
               (id_hash, subject, name, tokens, access_expires_at, expires_at, user_agent) \
             values ($1, $2, $3, $4, now() + make_interval(secs => $5), \
                     now() + make_interval(secs => $6), $7)",
        )
        .bind(&id_hash)
        .bind(subject)
        .bind(name)
        .bind(sealed)
        .bind(secs(access_ttl))
        .bind(secs(ABSOLUTE))
        .bind(user_agent.chars().take(200).collect::<String>())
        .execute(&self.pool)
        .await?;
        Ok(cookie)
    }

    /// The session for a cookie, with a fresh access token: refreshed first
    /// when it is about to expire. `None` when there is no valid session,
    /// including when the provider refuses the refresh (the session is then
    /// deleted).
    pub async fn get(&self, cookie: &str, oidc: &Client) -> Result<Option<Active>, BoxError> {
        let id_hash = hash(cookie);
        let mut tx = self.pool.begin().await?;
        // Locked, so two replicas don't both refresh (and, with rotating
        // refresh tokens, invalidate each other).
        let row: Option<(String, String, Vec<u8>, f64, f64, f64)> = sqlx::query_as(
            "select subject, name, tokens, \
                    extract(epoch from access_expires_at - now())::float8, \
                    extract(epoch from expires_at)::float8, \
                    extract(epoch from now() - last_used_at)::float8 \
               from session.session \
              where id_hash = $1 and expires_at > now() \
                and last_used_at > now() - make_interval(secs => $2) \
              for update",
        )
        .bind(&id_hash)
        .bind(secs(IDLE))
        .fetch_optional(&mut *tx)
        .await?;
        let Some((subject, name, sealed, access_left, expires_at, idle)) = row else {
            return Ok(None);
        };
        let Some(mut tokens) = self.open(&id_hash, &sealed) else {
            tracing::warn!("a session's tokens could not be decrypted (key changed?); ending it");
            sqlx::query("delete from session.session where id_hash = $1")
                .bind(&id_hash)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            return Ok(None);
        };

        if access_left < secs(REFRESH_AHEAD) {
            let Some(refresh) = tokens.refresh.clone() else {
                sqlx::query("delete from session.session where id_hash = $1")
                    .bind(&id_hash)
                    .execute(&mut *tx)
                    .await?;
                tx.commit().await?;
                return Ok(None);
            };
            match oidc.refresh(&refresh).await {
                Ok(t) => {
                    tokens = SealedTokens {
                        access: t.access_token,
                        refresh: t.refresh_token.or(Some(refresh)),
                        id: t.id_token.or(tokens.id),
                    };
                    let ttl = t.expires_in.unwrap_or(300);
                    sqlx::query(
                        "update session.session set tokens = $2, \
                           access_expires_at = now() + make_interval(secs => $3) \
                         where id_hash = $1",
                    )
                    .bind(&id_hash)
                    .bind(self.seal(&id_hash, &tokens))
                    .bind(ttl as f64)
                    .execute(&mut *tx)
                    .await?;
                    tracing::debug!(subject, "session refreshed");
                }
                Err(TokenError::Refused(e)) => {
                    tracing::info!(subject, error = e, "refresh refused; ending the session");
                    sqlx::query("delete from session.session where id_hash = $1")
                        .bind(&id_hash)
                        .execute(&mut *tx)
                        .await?;
                    tx.commit().await?;
                    return Ok(None);
                }
                Err(TokenError::Unavailable(e)) => return Err(e.into()),
            }
        }
        if idle > secs(TOUCH_EVERY) {
            sqlx::query("update session.session set last_used_at = now() where id_hash = $1")
                .bind(&id_hash)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(Some(Active {
            subject,
            name,
            access_token: tokens.access,
            id_token: tokens.id,
            expires_at: UNIX_EPOCH + Duration::from_secs_f64(expires_at.max(0.0)),
        }))
    }

    /// Ends a session; returns its ID token, for signing out at the provider.
    pub async fn end(&self, cookie: &str) -> Result<Option<String>, BoxError> {
        let id_hash = hash(cookie);
        let row: Option<(Vec<u8>,)> =
            sqlx::query_as("delete from session.session where id_hash = $1 returning tokens")
                .bind(&id_hash)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row
            .and_then(|(sealed,)| self.open(&id_hash, &sealed))
            .and_then(|t| t.id))
    }

    /// Deletes ended sessions and abandoned sign-ins.
    pub async fn clean(&self) -> Result<(u64, u64), BoxError> {
        let sessions = sqlx::query(
            "delete from session.session where expires_at <= now() \
             or last_used_at <= now() - make_interval(secs => $1)",
        )
        .bind(secs(IDLE))
        .execute(&self.pool)
        .await?
        .rows_affected();
        let logins = sqlx::query(
            "delete from session.login where created_at <= now() - make_interval(secs => $1)",
        )
        .bind(secs(LOGIN))
        .execute(&self.pool)
        .await?
        .rows_affected();
        Ok((sessions, logins))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64url_matches_rfc_4648_vectors() {
        let cases = [
            ("", ""),
            ("f", "Zg"),
            ("fo", "Zm8"),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg"),
            ("fooba", "Zm9vYmE"),
            ("foobar", "Zm9vYmFy"),
        ];
        for (input, expected) in cases {
            assert_eq!(base64url(input.as_bytes()), expected);
        }
        assert_eq!(base64url(&[0xfb, 0xff]), "-_8");
    }

    #[test]
    fn pkce_challenge_matches_rfc_7636_appendix_b() {
        assert_eq!(
            pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }
}
