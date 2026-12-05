use std::path::Path;
use std::time::{Duration, Instant};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rand::RngExt;
use reqwest::{Url, blocking::Client};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::Error;

const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const DRIVE_SCOPE: &str = "https://www.googleapis.com/auth/drive.file";
pub(crate) const ROOT: &str = "/Satchel";
pub(crate) const CLIENT_FILE: &str = "google-oauth.json";

pub(crate) struct Registration {
    id: String,
    secret: String,
}

impl Registration {
    pub(crate) fn load(path: &Path) -> Option<Self> {
        Self::from_environment().or_else(|| {
            if !cfg!(debug_assertions) {
                return None;
            }
            let json = std::fs::read(path).ok()?;
            Self::from_google_json(&json)
        })
    }

    fn from_environment() -> Option<Self> {
        let id = std::env::var("SATCHEL_GOOGLE_CLIENT_ID")
            .ok()
            .or_else(|| option_env!("SATCHEL_GOOGLE_CLIENT_ID").map(str::to_owned))?;
        let secret = std::env::var("SATCHEL_GOOGLE_CLIENT_SECRET")
            .ok()
            .or_else(|| option_env!("SATCHEL_GOOGLE_CLIENT_SECRET").map(str::to_owned))?;
        Self::new(id, secret)
    }

    pub(crate) fn from_google_json(json: &[u8]) -> Option<Self> {
        #[derive(Deserialize)]
        struct Download {
            installed: Installed,
        }
        #[derive(Deserialize)]
        struct Installed {
            client_id: String,
            client_secret: String,
        }
        let download: Download = serde_json::from_slice(json).ok()?;
        Self::new(
            download.installed.client_id,
            download.installed.client_secret,
        )
    }

    fn new(id: String, secret: String) -> Option<Self> {
        if id.trim().is_empty() || secret.trim().is_empty() {
            return None;
        }
        Some(Self { id, secret })
    }

    #[cfg(debug_assertions)]
    pub(crate) fn release_build(&self, cargo: &mut std::process::Command) {
        cargo
            .env("SATCHEL_GOOGLE_CLIENT_ID", &self.id)
            .env("SATCHEL_GOOGLE_CLIENT_SECRET", &self.secret);
    }

    fn exchange(&self, fields: &[(&str, &str)]) -> Result<Tokens, Error> {
        let mut form = fields.to_vec();
        form.extend([
            ("client_id", self.id.as_str()),
            ("client_secret", self.secret.as_str()),
        ]);
        Client::builder()
            .timeout(Duration::from_secs(25))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| Error::MaintenanceRefused)?
            .post(TOKEN_URL)
            .form(&form)
            .send()
            .and_then(|r| r.error_for_status())
            .and_then(|r| r.json())
            .map_err(|_| Error::MaintenanceRefused)
    }

    pub(crate) fn location(self, refresh: &str) -> satchel_core::Location {
        satchel_core::Location::GoogleDrive {
            root: ROOT.into(),
            refresh_token: refresh.to_string(),
            client_id: self.id,
            client_secret: self.secret,
        }
    }
}

#[derive(Deserialize)]
pub(crate) struct Tokens {
    pub(crate) refresh_token: Option<String>,
}

pub(crate) struct Consent {
    registration: Registration,
    redirect: String,
    state: String,
    verifier: String,
    started: Instant,
}

impl Consent {
    pub(crate) fn start(registration: Registration, host: &str) -> (Self, Url) {
        let mut random = rand::rng();
        let state = URL_SAFE_NO_PAD.encode(random.random::<[u8; 32]>());
        let verifier = URL_SAFE_NO_PAD.encode(random.random::<[u8; 32]>());
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let redirect = format!("http://{host}/oauth/google");
        let mut url =
            Url::parse("https://accounts.google.com/o/oauth2/v2/auth").expect("constant URL");
        url.query_pairs_mut().extend_pairs([
            ("client_id", registration.id.as_str()),
            ("redirect_uri", &redirect),
            ("response_type", "code"),
            ("scope", DRIVE_SCOPE),
            ("access_type", "offline"),
            ("prompt", "select_account consent"),
            ("state", &state),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
        ]);
        (
            Self {
                registration,
                redirect,
                state,
                verifier,
                started: Instant::now(),
            },
            url,
        )
    }

    pub(crate) fn matches(&self, state: &str) -> bool {
        self.started.elapsed() < Duration::from_secs(600) && self.state == state
    }

    pub(crate) fn finish(self, code: &str) -> Result<Tokens, Error> {
        self.registration.exchange(&[
            ("grant_type", "authorization_code"),
            ("redirect_uri", &self.redirect),
            ("code_verifier", &self.verifier),
            ("code", code),
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consent_binds_one_loopback_session_without_putting_secrets_in_the_url() {
        let registration = Registration {
            id: "desktop.apps.googleusercontent.com".into(),
            secret: "test-secret".into(),
        };
        let (consent, url) = Consent::start(registration, "127.0.0.1:41234");
        let fields: std::collections::BTreeMap<_, _> = url.query_pairs().collect();
        assert_eq!(fields["scope"], DRIVE_SCOPE);
        assert_eq!(
            fields["redirect_uri"],
            "http://127.0.0.1:41234/oauth/google"
        );
        assert_eq!(fields["code_challenge_method"], "S256");
        assert_eq!(
            fields["code_challenge"],
            URL_SAFE_NO_PAD.encode(Sha256::digest(consent.verifier.as_bytes()))
        );
        assert!(consent.matches(&fields["state"]));
        assert!(!consent.matches(""));
        assert!(!url.as_str().contains("test-secret"));
        assert!(!url.as_str().contains(&consent.verifier));
    }

    #[test]
    fn reads_google_desktop_download_but_rejects_web_clients_and_empty_credentials() {
        let desktop = br#"{"installed":{"client_id":"test-id","client_secret":"test-secret","project_id":"test"}}"#;
        let registration = Registration::from_google_json(desktop).expect("desktop client");
        assert_eq!(registration.id, "test-id");
        assert_eq!(registration.secret, "test-secret");
        assert!(
            Registration::from_google_json(
                br#"{"web":{"client_id":"test-id","client_secret":"test-secret"}}"#
            )
            .is_none()
        );
        assert!(
            Registration::from_google_json(
                br#"{"installed":{"client_id":"test-id","client_secret":" "}}"#
            )
            .is_none()
        );
    }
}
