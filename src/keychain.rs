//! The system's own password store, for the access token and your own app's secret:
//! Windows Credential Manager, the macOS Keychain, or the Secret Service on Linux
//! (GNOME Keyring, KWallet, KeePassXC). Values go to the store through its own API,
//! never through another program, a command line or a file.
//!
//! Windows: an entry is the credential that PowerShell SecretManagement's Credential
//! Manager vault (SecretManagement.JustinGrote.CredMan) uses: a generic credential
//! named `ps:<name>`, kept on this computer, holding the text in UTF-16, with its type
//! (`SecureStringType`) in the comment. So `Get-Secret <name>` from such a vault reads
//! what the editor saves, and the editor reads what that vault saved.
//!
//! Mac and Linux: service `meta-ads-editor`, account `<name>`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::{Result, anyhow, bail};
use keyring_core::{CredentialStore, Entry, Error};

/// Mac and Linux: the service the entries are filed under.
pub const SERVICE: &str = "meta-ads-editor";

/// The store's name in messages: "Saved in …".
pub const STORE_NAME: &str = if cfg!(windows) {
    "Windows Credential Manager"
} else if cfg!(target_os = "macos") {
    "the macOS Keychain"
} else {
    "the system keyring"
};

/// The store's short name, for buttons: "Save to …".
pub const STORE_SHORT: &str = if cfg!(windows) {
    "Credential Manager"
} else if cfg!(target_os = "macos") {
    "Keychain"
} else {
    "keyring"
};

/// Windows: the CredMan vault names its credentials `ps:<name>`…
const CREDMAN_PREFIX: &str = "ps:";
/// …and reads one only when its comment names the type of the value.
const CREDMAN_TEXT_TYPES: [&str; 2] = ["SecureStringType", "StringType"];

/// Names stay simple: they are typed in Settings and show in the store's own app.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 200 && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// The secret saved as `name`, or `None` when there is none.
pub fn get(name: &str) -> Result<Option<String>> {
    match entry(name)?.get_password() {
        Ok(value) => Ok(Some(value)),
        Err(Error::NoEntry) => Ok(None),
        Err(e) => Err(explain(e)),
    }
}

/// Save `value` as `name`, replacing what was there.
pub fn set(name: &str, value: &str) -> Result<()> {
    let entry = entry(name)?;
    entry.set_password(value).map_err(explain)?;
    if cfg!(windows) {
        tag_for_credman(&entry)?;
    }
    Ok(())
}

/// Delete `name`. `false`: nothing was saved under it.
pub fn delete(name: &str) -> Result<bool> {
    match entry(name)?.delete_credential() {
        Ok(()) => Ok(true),
        Err(Error::NoEntry) => Ok(false),
        Err(e) => Err(explain(e)),
    }
}

fn entry(name: &str) -> Result<Entry> {
    if !valid_name(name) {
        bail!("the secret's name may only contain letters, digits, '-', '_' and '.'");
    }
    let mods = modifiers(name);
    let mods: HashMap<&str, &str> = mods.iter().map(|(k, v)| (*k, v.as_str())).collect();
    store()?.build(SERVICE, name, Some(&mods)).map_err(explain)
}

/// Store-specific details of an entry. Windows: named and kept like the CredMan vault's.
/// Linux: a label that says whose it is in the keyring app. A Mac keychain needs none.
fn modifiers(name: &str) -> Vec<(&'static str, String)> {
    if cfg!(windows) {
        vec![("target", format!("{CREDMAN_PREFIX}{name}")), ("persistence", "Local".to_string())]
    } else if cfg!(target_os = "macos") {
        Vec::new()
    } else {
        vec![("label", format!("Meta Ads Offline Editor: {name}"))]
    }
}

/// A credential the editor just made has no comment, and the CredMan vault would not
/// read it: tag it as text. A credential the vault made keeps its own tag.
fn tag_for_credman(entry: &Entry) -> Result<()> {
    let attributes = entry.get_attributes().map_err(explain)?;
    let tagged = attributes.get("comment").is_some_and(|c| CREDMAN_TEXT_TYPES.contains(&c.as_str()));
    if !tagged {
        entry.update_attributes(&HashMap::from([("comment", CREDMAN_TEXT_TYPES[0])])).map_err(explain)?;
    }
    Ok(())
}

/// The store, opened on first use. A failure is not kept: on Linux the keyring may start
/// after the editor, and the next call tries again.
fn store() -> Result<Arc<CredentialStore>> {
    static STORE: Mutex<Option<Arc<CredentialStore>>> = Mutex::new(None);
    let mut slot = STORE.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(store) = slot.as_ref() {
        return Ok(store.clone());
    }
    let store = open_store().map_err(explain)?;
    *slot = Some(store.clone());
    Ok(store)
}

#[cfg(windows)]
fn open_store() -> keyring_core::Result<Arc<CredentialStore>> {
    Ok(windows_native_keyring_store::Store::new()?)
}

#[cfg(target_os = "macos")]
fn open_store() -> keyring_core::Result<Arc<CredentialStore>> {
    Ok(apple_native_keyring_store::keychain::Store::new()?)
}

#[cfg(all(unix, not(target_os = "macos")))]
fn open_store() -> keyring_core::Result<Arc<CredentialStore>> {
    Ok(zbus_secret_service_keyring_store::Store::new()?)
}

/// A store error, in words. On Linux most failures mean that no keyring is running.
fn explain(e: Error) -> anyhow::Error {
    let hint = if cfg!(any(windows, target_os = "macos")) {
        ""
    } else {
        " (is a keyring such as GNOME Keyring, KWallet or KeePassXC running?)"
    };
    match e {
        Error::NoStorageAccess(inner) => anyhow!("could not open {STORE_NAME}: {inner}{hint}"),
        Error::PlatformFailure(inner) => anyhow!("{STORE_NAME} failed: {inner}{hint}"),
        Error::BadEncoding(_) => anyhow!("what {STORE_NAME} holds under that name is not text"),
        other => anyhow!("{STORE_NAME}: {other}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_stay_simple() {
        assert!(valid_name("Meta-Long-Lived-Access-Token"));
        assert!(valid_name("my.app_secret-2"));
        for bad in ["", "a b", "ps:x", "x'y", "é", &"x".repeat(201)] {
            assert!(!valid_name(bad), "{bad}");
        }
    }

    /// Windows entries are the CredMan vault's own, so PowerShell's `Get-Secret` and the
    /// editor share them.
    #[test]
    fn entries_are_named_for_each_store() {
        let mods = modifiers("Meta-Long-Lived-Access-Token");
        if cfg!(windows) {
            assert_eq!(
                mods,
                vec![("target", "ps:Meta-Long-Lived-Access-Token".to_string()), ("persistence", "Local".to_string())]
            );
        } else if cfg!(target_os = "macos") {
            assert!(mods.is_empty());
        } else {
            assert_eq!(mods, vec![("label", "Meta Ads Offline Editor: Meta-Long-Lived-Access-Token".to_string())]);
        }
    }

    /// Writes, reads and deletes a throwaway value in the computer's real store. Run it
    /// by hand on each system: `cargo test --lib keychain -- --ignored`.
    #[test]
    #[ignore = "uses this computer's real password store"]
    fn round_trip_in_the_real_store() {
        let name = format!("MAE-Keychain-Test-{}", std::process::id());
        let value = "dummy-value-not-a-secret-ção";
        assert_eq!(get(&name).unwrap(), None);
        set(&name, value).unwrap();
        assert_eq!(get(&name).unwrap().as_deref(), Some(value));
        set(&name, "second-dummy").unwrap();
        assert_eq!(get(&name).unwrap().as_deref(), Some("second-dummy"));
        if cfg!(windows) {
            let attributes = entry(&name).unwrap().get_attributes().unwrap();
            assert_eq!(attributes["comment"], "SecureStringType");
            assert_eq!(attributes["persistence"], "Local");
        }
        assert!(delete(&name).unwrap());
        assert!(!delete(&name).unwrap());
        assert_eq!(get(&name).unwrap(), None);
    }
}
