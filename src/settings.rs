//! App settings shared by the GUI and the CLI (`settings.json` in the data folder).

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::model;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Theme {
    #[default]
    System,
    Light,
    Dark,
    /// Glossy sky-blue Windows 7 look. The Windows 95 and XP themes were removed (their
    /// borders drew wrong); settings that still name them open in this one.
    #[serde(alias = "Windows95", alias = "WindowsXp")]
    FrutigerAero,
}

impl Theme {
    pub const ALL: [Theme; 4] = [Theme::System, Theme::Light, Theme::Dark, Theme::FrutigerAero];

    pub fn label(self) -> &'static str {
        match self {
            Theme::System if cfg!(windows) => "Follow Windows",
            Theme::System if cfg!(target_os = "macos") => "Follow macOS",
            Theme::System => "Follow the system",
            Theme::Light => "Light",
            Theme::Dark => "Dark",
            Theme::FrutigerAero => "Frutiger Aero (Windows 7)",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    /// Graph API version for new downloads and pushes.
    pub api_version: String,
    /// Environment variable checked first for the token.
    pub token_env: String,
    /// The name the token is saved under in the system's password store (Credential
    /// Manager, the macOS Keychain, the Linux keyring). The PowerShell "vault" of older
    /// versions is gone: on Windows the entry is the CredMan vault's own (src/keychain.rs).
    pub secret_name: String,
    /// Logged out: the token is not used until the user logs in again.
    pub logged_out: bool,
    /// Pause between writes when pushing or checking (Meta locks accounts that write too fast).
    pub push_delay_ms: u64,
    /// Default for "include archived" when downloading.
    pub include_archived: bool,
    pub theme: Theme,
    /// Use the system's own font (Segoe UI on Windows, the system font on a Mac or on
    /// Linux) instead of egui's. Older settings files call it `segoe_ui`.
    #[serde(alias = "segoe_ui")]
    pub system_font: bool,
    pub zoom: f32,
    /// Show the favorites bar under the toolbar.
    pub favorites_bar: bool,
    /// "Log in with Facebook" through your OWN Meta app: its App ID. Empty = the
    /// editor's app (`login::EDITOR_APP_ID`).
    pub login_app_id: String,
    /// Facebook Login for Business configuration ID, for business-type apps.
    pub login_config_id: String,
    /// Where Meta sends the browser back after the login. Empty = the login server's
    /// `/callback` page (any app can register it).
    pub login_redirect: String,
    /// The login server that extends tokens to 60 days. Empty = `login::LOGIN_SERVER`.
    pub login_server: String,
    /// The name your own app's secret is saved under in the password store, next to the
    /// token; used with `login_app_id`.
    pub own_app_secret_name: String,
    /// The last token check that worked (`TokenCheck`): the editor does not ask Meta
    /// again at each start.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_check: Option<TokenCheck>,
}

/// A token check that worked: who the token belongs to, its app, permissions and expiry.
/// Kept with a SHA-256 of the token, never the token itself.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TokenCheck {
    pub token_sha256: String,
    /// When Meta answered (RFC 3339).
    pub checked_at: String,
    pub info: crate::api::TokenInfo,
}

impl TokenCheck {
    pub fn new(token: &str, info: crate::api::TokenInfo) -> Self {
        TokenCheck { token_sha256: crate::library::sha256_hex(token), checked_at: chrono::Utc::now().to_rfc3339(), info }
    }

    /// What the check said, when it is about `token`, less than a day old, and the token
    /// has not expired since. (A token revoked meanwhile shows at its first real call.)
    pub fn reusable_for(&self, token: &str) -> Option<&crate::api::TokenInfo> {
        let now = chrono::Utc::now();
        let recent = chrono::DateTime::parse_from_rfc3339(&self.checked_at)
            .is_ok_and(|t| now.signed_duration_since(t) < chrono::Duration::hours(24) && t <= now);
        let alive = self.info.expires_at.is_none_or(|t| t > now.timestamp());
        (recent && alive && self.info.valid && self.token_sha256 == crate::library::sha256_hex(token)).then_some(&self.info)
    }
}

impl Default for AppSettings {
    fn default() -> Self {
        AppSettings {
            api_version: model::DEFAULT_API_VERSION.to_string(),
            token_env: "META_ACCESS_TOKEN".into(),
            secret_name: "Meta-Long-Lived-Access-Token".into(),
            logged_out: false,
            push_delay_ms: 300,
            include_archived: false,
            theme: Theme::System,
            system_font: false,
            zoom: 1.0,
            favorites_bar: true,
            login_app_id: String::new(),
            login_config_id: String::new(),
            login_redirect: String::new(),
            login_server: String::new(),
            own_app_secret_name: "Meta-App-Secret".into(),
            token_check: None,
        }
    }
}

impl AppSettings {
    pub fn path() -> PathBuf {
        model::data_dir().join("settings.json")
    }

    pub fn load() -> Self {
        let mut s: AppSettings =
            std::fs::read_to_string(Self::path()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        if s.api_version.trim().is_empty() {
            s.api_version = model::DEFAULT_API_VERSION.into();
        }
        if !(0.5..=3.0).contains(&s.zoom) {
            s.zoom = 1.0;
        }
        s
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let p = Self::path();
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d)?;
        }
        std::fs::write(&p, serde_json::to_string_pretty(self)?)?;
        Ok(())
    }

    /// Environment variable names override the saved names (handy for scripts).
    pub fn effective_token_env(&self) -> String {
        std::env::var("MAE_TOKEN_ENV").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| self.token_env.clone())
    }

    pub fn effective_secret_name(&self) -> String {
        std::env::var("MAE_SECRET_NAME").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| self.secret_name.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_or_partial_files_get_defaults() {
        let s: AppSettings = serde_json::from_str(r#"{"theme": "FrutigerAero", "zoom": 9}"#).unwrap();
        assert_eq!(s.theme, Theme::FrutigerAero);
        assert_eq!(s.push_delay_ms, 300);
        assert_eq!(s.secret_name, "Meta-Long-Lived-Access-Token");
        assert_eq!(s.own_app_secret_name, "Meta-App-Secret");
        assert!(s.login_app_id.is_empty());
        // Files from before: the vault is ignored, and the font option keeps its value.
        let s: AppSettings = serde_json::from_str(r#"{"secret_vault": "Local", "segoe_ui": true}"#).unwrap();
        assert!(s.system_font);
        assert!(serde_json::to_string(&s).unwrap().contains("\"system_font\":true"));
        // The removed retro themes open as Frutiger Aero.
        for old in ["Windows95", "WindowsXp"] {
            let s: AppSettings = serde_json::from_str(&format!(r#"{{"theme": "{old}"}}"#)).unwrap();
            assert_eq!(s.theme, Theme::FrutigerAero);
        }
    }

    #[test]
    fn a_token_check_is_reused_for_a_day_and_never_holds_the_token() {
        let info = crate::api::TokenInfo { user_name: "Lu".into(), valid: true, ..Default::default() };
        let c = TokenCheck::new("EAAB-secret", info.clone());
        assert_eq!(c.reusable_for("EAAB-secret"), Some(&info));
        assert_eq!(c.reusable_for("EAAB-other"), None, "another token is checked");
        let saved = serde_json::to_string(&AppSettings { token_check: Some(c.clone()), ..Default::default() }).unwrap();
        assert!(!saved.contains("EAAB-secret"), "only its hash is kept");
        let old = TokenCheck { checked_at: (chrono::Utc::now() - chrono::Duration::hours(25)).to_rfc3339(), ..c.clone() };
        assert_eq!(old.reusable_for("EAAB-secret"), None, "a day later it is checked again");
        let expired = TokenCheck { info: crate::api::TokenInfo { expires_at: Some(1), ..info }, ..c };
        assert_eq!(expired.reusable_for("EAAB-secret"), None);
    }
}
