//! The API keys (one per provider), kept in the OS keychain: Windows Credential Manager or
//! the Linux Secret Service (GNOME Keyring, KWallet). Never in a file.

use std::sync::OnceLock;

use crate::Provider;

const SERVICE: &str = "livre";

impl Provider {
    /// The keychain entry's user name.
    fn key_name(self) -> &'static str {
        match self {
            Provider::Claude => "claude-api-key",
            Provider::Gemini => "gemini-api-key",
        }
    }

    /// Used when nothing is saved (handy for development, and for systems
    /// without a keychain).
    fn env_names(self) -> &'static [&'static str] {
        match self {
            Provider::Claude => &["ANTHROPIC_API_KEY"],
            Provider::Gemini => &["GEMINI_API_KEY", "GOOGLE_API_KEY"],
        }
    }
}

/// Why `key` can't be a key for `provider`, if that's plain to see.
pub fn mismatch(provider: Provider, key: &str) -> Option<&'static str> {
    let claude = key.trim().starts_with("sk-ant-");
    match provider {
        Provider::Claude if !claude => {
            Some("That isn't a Claude key: they start with sk-ant-. Nothing was saved.")
        }
        Provider::Gemini if claude => {
            Some("That's a Claude key. Choose Claude above to use it. Nothing was saved.")
        }
        _ => None,
    }
}

#[derive(Debug, thiserror::Error)]
pub enum KeyError {
    #[error(
        "No keychain is available to keep the key safe. On Linux, install and start GNOME Keyring or KWallet."
    )]
    NoKeychain,
    #[error("The keychain refused: {0}")]
    Keychain(String),
}

/// Set up the platform store once.
fn store() -> Result<(), KeyError> {
    static READY: OnceLock<Result<(), String>> = OnceLock::new();
    READY
        .get_or_init(|| {
            #[cfg(windows)]
            let store = windows_native_keyring_store::Store::new();
            #[cfg(target_os = "linux")]
            let store = zbus_secret_service_keyring_store::Store::new();
            #[cfg(any(windows, target_os = "linux"))]
            {
                match store {
                    Ok(store) => {
                        keyring_core::set_default_store(store);
                        Ok(())
                    }
                    Err(err) => Err(err.to_string()),
                }
            }
            #[cfg(not(any(windows, target_os = "linux")))]
            Err("unsupported platform".to_string())
        })
        .clone()
        .map_err(|err| {
            tracing::warn!(%err, "no keychain");
            KeyError::NoKeychain
        })
}

fn entry(provider: Provider) -> Result<keyring_core::Entry, KeyError> {
    store()?;
    keyring_core::Entry::new(SERVICE, provider.key_name())
        .map_err(|e| KeyError::Keychain(e.to_string()))
}

/// The saved key, else the one in the environment.
pub fn load(provider: Provider) -> Option<String> {
    let saved = entry(provider).ok().and_then(|e| match e.get_password() {
        Ok(k) => Some(k),
        Err(keyring_core::Error::NoEntry) => None,
        Err(err) => {
            tracing::warn!(%err, "couldn't read the API key");
            None
        }
    });
    saved
        .or_else(|| {
            let mut names = provider.env_names().iter();
            names.find_map(|name| std::env::var(name).ok())
        })
        .map(|k| k.trim().to_string())
        .filter(|k| !k.is_empty())
}

pub fn save(provider: Provider, key: &str) -> Result<(), KeyError> {
    entry(provider)?
        .set_password(key.trim())
        .map_err(|e| KeyError::Keychain(e.to_string()))
}

pub fn delete(provider: Provider) -> Result<(), KeyError> {
    match entry(provider)?.delete_credential() {
        Ok(()) | Err(keyring_core::Error::NoEntry) => Ok(()),
        Err(e) => Err(KeyError::Keychain(e.to_string())),
    }
}

/// "sk-ant-…a1b2", for showing which key is saved.
pub fn masked(key: &str) -> String {
    let tail: String = key
        .chars()
        .rev()
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let head: String = key.chars().take(7).collect();
    format!("{head}…{tail}")
}

#[cfg(test)]
mod tests {
    use super::{Provider, mismatch};

    #[test]
    fn keys_for_the_other_provider() {
        assert!(mismatch(Provider::Claude, "sk-ant-api03-x").is_none());
        assert!(mismatch(Provider::Claude, "AIzaSyExample").is_some());
        assert!(mismatch(Provider::Gemini, " sk-ant-api03-x").is_some());
        assert!(mismatch(Provider::Gemini, "AIzaSyExample").is_none());
    }

    #[test]
    fn masks() {
        assert_eq!(super::masked("sk-ant-api03-abcdefgh1234"), "sk-ant-…1234");
    }
}
