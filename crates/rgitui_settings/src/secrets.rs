//! The OS credential store.

use keyring::Entry;
use std::fmt;

const KEYRING_SERVICE: &str = "rgitui";

/// Why a credential could not be read from, saved to or removed from the
/// system's credential store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretError {
    /// There is no store: no keyring service is running, which is common on
    /// minimal Linux desktops and WSL.
    NoStore,
    /// The store refused access, usually because it is locked.
    Refused(String),
    Other(String),
}

impl fmt::Display for SecretError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoStore => f.write_str("no system keyring is available"),
            Self::Refused(reason) => write!(f, "the system keyring refused access: {reason}"),
            Self::Other(reason) => f.write_str(reason),
        }
    }
}

impl std::error::Error for SecretError {}

impl From<keyring::Error> for SecretError {
    fn from(error: keyring::Error) -> Self {
        match error {
            keyring::Error::NoDefaultStore => Self::NoStore,
            keyring::Error::NoStorageAccess(reason) => Self::Refused(reason.to_string()),
            other => Self::Other(other.to_string()),
        }
    }
}

/// Where credentials are kept, by account name.
pub(crate) trait SecretStore: Send + Sync {
    fn read(&self, account: &str) -> Result<Option<String>, SecretError>;
    fn write(&self, account: &str, secret: &str) -> Result<(), SecretError>;
    /// Removes the credential. There being none is not an error.
    fn delete(&self, account: &str) -> Result<(), SecretError>;
}

pub(crate) struct SystemKeyring;

impl SecretStore for SystemKeyring {
    fn read(&self, account: &str) -> Result<Option<String>, SecretError> {
        match Entry::new(KEYRING_SERVICE, account)?.get_password() {
            Ok(secret) => Ok(Some(secret)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    fn write(&self, account: &str, secret: &str) -> Result<(), SecretError> {
        Ok(Entry::new(KEYRING_SERVICE, account)?.set_password(secret)?)
    }

    fn delete(&self, account: &str) -> Result<(), SecretError> {
        match Entry::new(KEYRING_SERVICE, account)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
}

/// A store for tests, which must not touch the user's own. Made with
/// `failing`, it refuses everything, as a system without a keyring does.
#[derive(Default)]
pub(crate) struct MemoryStore {
    secrets: std::sync::Mutex<std::collections::BTreeMap<String, String>>,
    failing: bool,
}

impl MemoryStore {
    pub(crate) fn failing() -> Self {
        Self {
            failing: true,
            ..Self::default()
        }
    }

    fn entries(
        &self,
    ) -> Result<std::sync::MutexGuard<'_, std::collections::BTreeMap<String, String>>, SecretError>
    {
        if self.failing {
            return Err(SecretError::NoStore);
        }
        Ok(self
            .secrets
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()))
    }
}

impl SecretStore for MemoryStore {
    fn read(&self, account: &str) -> Result<Option<String>, SecretError> {
        Ok(self.entries()?.get(account).cloned())
    }

    fn write(&self, account: &str, secret: &str) -> Result<(), SecretError> {
        self.entries()?
            .insert(account.to_string(), secret.to_string());
        Ok(())
    }

    fn delete(&self, account: &str) -> Result<(), SecretError> {
        self.entries()?.remove(account);
        Ok(())
    }
}
