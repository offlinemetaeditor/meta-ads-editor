//! Access token lookup and storage. Order:
//! 1. the environment variable from settings (default `META_ACCESS_TOKEN`, override
//!    the name with `MAE_TOKEN_ENV`);
//! 2. the system's password store ([`keychain`]: Credential Manager on Windows, the
//!    Keychain on a Mac, the Secret Service keyring on Linux), under the name from
//!    settings (default `Meta-Long-Lived-Access-Token`, override with `MAE_SECRET_NAME`).
//!
//! When the user logged out (settings), no token is used. The token is never printed
//! or written anywhere by this program; it goes to the password store through its API.

use anyhow::{Context, Result, bail};

use crate::keychain;
use crate::settings::AppSettings;

/// Where the token came from, for display.
#[derive(Clone, Debug)]
pub enum TokenSource {
    Env(String),
    SecretStore { name: String },
}

impl std::fmt::Display for TokenSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TokenSource::Env(n) => write!(f, "environment variable {n}"),
            TokenSource::SecretStore { name } => write!(f, "{} ({name})", keychain::STORE_NAME),
        }
    }
}

pub fn token_env_name() -> String {
    AppSettings::load().effective_token_env()
}

/// How the error for "no token stored anywhere" starts. The welcome screen leaves that
/// error out: its connect card says the same. (The MCP server looks for "access token".)
pub const NO_TOKEN: &str = "no Meta access token found";

pub fn resolve_token() -> Result<String> {
    resolve_token_with_source().map(|(t, _)| t)
}

pub fn resolve_token_with_source() -> Result<(String, TokenSource)> {
    let settings = AppSettings::load();
    if settings.logged_out {
        bail!("logged out of Meta: log in again in Settings (or run `mae token login`)");
    }
    let env_name = settings.effective_token_env();
    if let Ok(t) = std::env::var(&env_name) {
        let t = t.trim().to_string();
        if !t.is_empty() {
            return Ok((t, TokenSource::Env(env_name)));
        }
    }
    let name = settings.effective_secret_name();
    match keychain::get(&name) {
        Ok(Some(t)) if !t.trim().is_empty() => Ok((t.trim().to_string(), TokenSource::SecretStore { name })),
        Ok(_) => bail!(
            "{NO_TOKEN}. Log in with Facebook in the editor or with `mae token connect`: the token comes back by \
             itself. Or get one on the token page, {}, and paste it into `mae token set`. Or set {env_name}",
            crate::login::token_page_url(&settings)
        ),
        Err(e) => bail!("no Meta access token: {e:#}. You can also set {env_name}"),
    }
}

/// Safe to show: the first 3 characters and the length.
pub fn mask(token: &str) -> String {
    let head: String = token.chars().take(3).collect();
    format!("{head}… ({} characters)", token.chars().count())
}

/// Save a token in the password store (replacing the old one) and log in.
pub fn store_token(token: &str) -> Result<()> {
    let token = token.trim();
    if token.len() < 20 || token.contains(char::is_whitespace) {
        bail!("that does not look like an access token");
    }
    let mut settings = AppSettings::load();
    keychain::set(&settings.effective_secret_name(), token).context("could not save the token")?;
    settings.logged_out = false;
    settings.save()
}

/// Read another secret from the password store: the user's own Meta app secret, for
/// "Log in with Facebook" through their own app. `None` if it isn't stored.
pub fn read_secret(name: &str) -> Result<Option<String>> {
    keychain::get(name)
}

/// Store another secret in the password store, next to the token.
pub fn store_secret(name: &str, value: &str) -> Result<()> {
    let value = value.trim();
    if value.len() < 8 || value.contains(char::is_whitespace) {
        bail!("that does not look like an app secret");
    }
    keychain::set(name, value).context("could not save the secret")
}

/// Delete the stored token from the password store.
pub fn delete_stored_token() -> Result<()> {
    let name = AppSettings::load().effective_secret_name();
    if !keychain::delete(&name).context("could not delete the token")? {
        bail!("no token is saved as \u{201c}{name}\u{201d} in {}", keychain::STORE_NAME);
    }
    Ok(())
}

pub fn set_logged_out(logged_out: bool) -> Result<()> {
    let mut s = AppSettings::load();
    s.logged_out = logged_out;
    s.save()
}

#[cfg(test)]
mod tests {
    #[test]
    fn mask_shows_only_prefix_and_length() {
        let m = super::mask("EAABwzLixnjYBO1234567890abcdef");
        assert_eq!(m, "EAA… (30 characters)");
    }
}
