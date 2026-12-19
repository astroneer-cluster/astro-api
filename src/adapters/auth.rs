use axum::http::{HeaderMap, header::AUTHORIZATION};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::domain::Caller;

#[derive(Default)]
pub(super) struct Credentials {
    entries: Vec<(Caller, [u8; 32])>,
}

impl Credentials {
    pub(super) fn insert(&mut self, caller: Caller, token: &str) -> Result<(), &'static str> {
        let token = token
            .strip_suffix("\r\n")
            .or_else(|| token.strip_suffix('\n'))
            .unwrap_or(token);
        if !valid_token(token) {
            return Err("invalid caller token file");
        }
        let digest = Sha256::digest(token.as_bytes()).into();
        if self.entries.iter().any(|(_, existing)| existing == &digest) {
            return Err("duplicate caller credential");
        }
        self.entries.push((caller, digest));
        Ok(())
    }

    pub(super) fn authenticate(&self, headers: &HeaderMap) -> Option<&Caller> {
        let mut values = headers.get_all(AUTHORIZATION).iter();
        let value = values.next()?.to_str().ok()?;
        if values.next().is_some() {
            return None;
        }
        let (scheme, token) = value.split_once(' ')?;
        if !scheme.eq_ignore_ascii_case("bearer") || !valid_token(token) {
            return None;
        }
        let digest: [u8; 32] = Sha256::digest(token.as_bytes()).into();
        let mut found = None;
        for (caller, expected) in &self.entries {
            if bool::from(expected.ct_eq(&digest)) {
                found = Some(caller);
            }
        }
        found
    }
}

fn valid_token(token: &str) -> bool {
    let unpadded = token.trim_end_matches('=');
    (32..=256).contains(&token.len())
        && !unpadded.is_empty()
        && unpadded
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-._~+/".contains(&byte))
}
