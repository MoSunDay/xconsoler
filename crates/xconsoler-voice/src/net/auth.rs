//! Bearer authentication header construction.
//!
//! A key comes from `api_key` (a [`Secret`], trimmed at use) or, when blank,
//! the environment variable named by `api_key_env`. Both blank means "no
//! Authorization header" (keyless LAN deployments). Keys never reach `Debug`.

use std::fmt;

/// An API key that never prints itself: `Debug` renders `Secret(set)` or `Secret(unset)`.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(raw: impl Into<String>) -> Self {
        Self(raw.into())
    }

    pub fn trimmed(&self) -> Option<&str> {
        let key = self.0.trim();
        (!key.is_empty()).then_some(key)
    }

    pub fn is_set(&self) -> bool {
        self.trimmed().is_some()
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.is_set() {
            "Secret(set)"
        } else {
            "Secret(unset)"
        })
    }
}

impl From<String> for Secret {
    fn from(raw: String) -> Self {
        Secret::new(raw)
    }
}

impl From<&str> for Secret {
    fn from(raw: &str) -> Self {
        Secret::new(raw)
    }
}

/// `Authorization: Bearer <key>` for `api_key` when set, else `api_key_env`.
pub fn bearer_headers_for(api_key: &Secret, api_key_env: &str) -> Vec<(String, String)> {
    let from_env = || {
        if api_key_env.trim().is_empty() {
            None
        } else {
            std::env::var(api_key_env).ok()
        }
    };
    let key = api_key
        .trimmed()
        .map(str::to_string)
        .or_else(from_env)
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    key.map(|key| vec![("Authorization".to_string(), format!("Bearer {key}"))])
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(key: &str) -> (String, String) {
        ("Authorization".to_string(), format!("Bearer {key}"))
    }

    #[test]
    fn env_key_and_secret_redaction_behave_consistently() {
        std::env::set_var("XC_VOICE_TEST_KEY", " tok ");
        assert_eq!(
            bearer_headers_for(&Secret::default(), "XC_VOICE_TEST_KEY"),
            vec![header("tok")]
        );
        assert_eq!(
            bearer_headers_for(&Secret::new(" cfg "), "XC_VOICE_TEST_KEY"),
            vec![header("cfg")]
        );
        std::env::remove_var("XC_VOICE_TEST_KEY");
        assert!(bearer_headers_for(&Secret::default(), "XC_VOICE_TEST_KEY").is_empty());

        let secret = Secret::new(" hidden ");
        assert_eq!(format!("{secret:?}"), "Secret(set)");
        assert!(!format!("{secret:?}").contains("hidden"));
        assert_eq!(format!("{:?}", Secret::default()), "Secret(unset)");
    }
}
