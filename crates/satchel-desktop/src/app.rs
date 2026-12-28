use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use jiff::{Timestamp, tz::TimeZone};
use satchel_core::{
    Client, DeviceId, DeviceKeyRecord, FolderSummary, Location, QuietMark, S3Store, SetupCheck,
    StorageKind, StorageSetup, SyncOutcome, WakeEndpoint, WakeListener, change_recovery_password,
    check_setup, create_repository, folders, generate_recovery_password, list_other_device_keys,
    provision_device_key, quiet_mark, remove_device_key, send_wakes, sync_folder_introduced,
};
use satchel_pair::{
    ApprovalRequest, Decision, DeviceSecrets, Invite, ListenConfig, Offer, PairingSession,
};
use serde::Deserialize;

use crate::Error;
use crate::profile::{self, ObjectStore, Profile, Role, SyncedFolder, folder_name};
use crate::secrets::{Account, SecretStore};
use crate::text::Language;

/// What one tray menu row does.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TrayCommand {
    /// Label only.
    None,
    /// Open the add-device screen.
    OpenAddDevice,
    /// Close the add-device screen and stop discovery.
    CloseAddDevice,
    /// Send the grant.
    Approve,
    /// Send nothing.
    Deny,
    /// Publish the folder into the repository.
    Publish,
    /// Read device keys for the revoke rows.
    LoadDevices,
    /// Delete one device key. The id is 64 hex characters and is not a secret.
    Revoke(String),
    /// Open the local page that creates a repository or joins one.
    OpenSetup,
    /// Leave the app.
    Quit,
}

/// What the history page of one folder shows.
#[derive(Clone, Debug)]
pub struct FolderHistory {
    /// The folder, as this device keeps it.
    pub folder: SyncedFolder,
    /// Files the folder has now, as the catalog lists them.
    pub current: Vec<satchel_core::CatalogEntry>,
    /// Files no device keeps, newest removal first.
    pub removed: Vec<satchel_core::RemovedFile>,
}

/// What one publish wrote, and whether object versioning protects it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PublishReport {
    /// Snapshot cursor after the publish.
    pub outcome: satchel_core::SyncOutcome,
    /// Ready for object storage, or a warning for a local folder.
    pub protection: SetupCheck,
    /// Wake notices sent because this sync wrote a snapshot.
    pub wakes_sent: usize,
}

/// An access key pair for a bucket. The secret is never printed.
#[derive(Clone)]
pub struct AccessPair {
    /// Access key id.
    pub access_key_id: String,
    /// Secret access key.
    pub secret_access_key: String,
}

impl std::fmt::Debug for AccessPair {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("AccessPair").finish_non_exhaustive()
    }
}

/// What the person keeps after this device created the repository.
pub struct CreatedProfile {
    /// Opens the repository with the official `restic`. Shown once.
    pub recovery_password: String,
    /// Ready for object storage, a warning for a folder.
    pub protection: SetupCheck,
}

impl std::fmt::Debug for CreatedProfile {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CreatedProfile")
            .field("protection", &self.protection)
            .finish_non_exhaustive()
    }
}

/// What the invite gave the device that is joining.
#[derive(Clone, Debug)]
pub struct JoinTarget {
    /// Address of the device that holds the repository.
    pub address: SocketAddr,
    /// Six digits, with or without the display space.
    pub code: String,
    /// Certificate fingerprint from the invite.
    pub fingerprint: String,
    /// Name shown on the approval screen.
    pub device_name: String,
    /// System shown on the approval screen.
    pub os: String,
}

impl JoinTarget {
    /// Read the fields from the invite JSON the other device shows.
    pub fn from_invite(
        text: &str,
        device_name: impl Into<String>,
        os: impl Into<String>,
    ) -> Result<Self, Error> {
        let invite = Invite::decode(text)?;
        let address = invite
            .address
            .parse::<SocketAddr>()
            .map_err(|_| Error::Field { field: "address" })?;
        Ok(Self {
            address,
            code: invite.code,
            fingerprint: invite.fingerprint,
            device_name: device_name.into(),
            os: os.into(),
        })
    }
}

/// A grant and the opaque id this device sent to get it.
pub struct Granted {
    device_id: DeviceId,
    secrets: DeviceSecrets,
    /// The name this device asked to join with.
    name: String,
}

/// Pair with the device that holds the repository. Touches no desktop state.
pub fn request_grant(target: JoinTarget, timeout: Duration) -> Result<Granted, Error> {
    let device_id = DeviceId::generate();
    let name = target.device_name.clone();
    let secrets = satchel_pair::join(satchel_pair::JoinRequest {
        address: target.address,
        code: target.code,
        fingerprint: target.fingerprint,
        device_name: target.device_name,
        os: target.os,
        device_id: device_id.as_str().to_string(),
        claimed_address: String::new(),
        claimed_interface: String::new(),
        timeout,
    })?;
    Ok(Granted {
        device_id,
        secrets,
        name,
    })
}

/// Placeholder stored where a folder repository has no bucket credential.
const LOCAL_FOLDER: &str = "local-folder";

/// One row in the tray menu.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TrayItem {
    /// Text the menu shows.
    pub label: String,
    /// False for information rows.
    pub enabled: bool,
    /// What a click does.
    pub command: TrayCommand,
    /// PNG shown on the row. Used for the invite QR.
    pub icon_png: Option<Vec<u8>>,
}

/// Menu contents derived from the desktop state.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TrayView {
    /// Tooltip title.
    pub title: String,
    /// Rows from top to bottom.
    pub items: Vec<TrayItem>,
    /// Invite JSON while the add-device screen is open, before approval.
    pub invite: Option<String>,
}

/// One configured folder, the add-device session, and the approval on screen.
pub struct Desktop {
    config_dir: PathBuf,
    profile: Option<Profile>,
    session: Option<PairingSession>,
    pending: Option<ApprovalRequest>,
    device_keys: Option<Vec<DeviceKeyRecord>>,
    last_sync: Option<SyncStatus>,
    /// State after the last full sync, so the timer can skip a cycle with nothing to do.
    quiet: Option<(Vec<QuietMark>, SetupCheck)>,
    /// Folders the last sync skipped because their disk was not there.
    unreachable: BTreeSet<Option<String>>,
    /// The repository's folders, read on the last sync.
    repository_folders: Vec<FolderSummary>,
    /// The repository's devices as their snapshots present them, read on the last sync.
    devices: Vec<satchel_core::DeviceCard>,
    /// Where this desktop listens for wake notices, while it does.
    wake: Option<WakeEndpoint>,
    /// The language of the tray, from the system unless set.
    language: Language,
    /// The last thing that went wrong from the menu, in words for the person.
    problem: Option<String>,
    /// What the last approval gave the new device for the bucket.
    last_grant_key: Option<BucketKey>,
}

/// Whether a device holds a bucket key of its own, which removing it deletes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BucketKey {
    /// Its own IAM key: removing the device deletes it.
    Own,
    /// The key all devices share: it stays with the device after removal.
    Shared,
    /// The maintenance key could not tell.
    Unknown,
}

/// One line about the last sync, for the tray and the page.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SyncLine {
    pub text: String,
    pub tone: Tone,
}

/// Whether a line needs the person's attention.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Tone {
    Plain,
    /// The last sync ended well.
    Good,
    Warn,
}

/// How the last sync ended, for the tray. The error itself goes to the log, not the menu.
#[derive(Clone, Debug, Eq, PartialEq)]
enum SyncStatus {
    Done { unix: u64, unprotected: bool },
    Failed { unix: u64, hint: FailureHint },
}

/// What a failed sync asks the person to do next.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FailureHint {
    /// The keystore is locked or lost an entry.
    Keystore,
    /// The storage did not answer or refused the request.
    Storage,
    /// The synced folder is missing or unreadable.
    Folder,
    /// The disk that holds the encrypted copies is not connected.
    Disk,
    /// Anything else. The log has the details.
    Other,
}

fn failure_hint(err: &Error) -> FailureHint {
    use satchel_core::Error as Core;
    match err {
        Error::Store { .. }
        | Error::MissingSecret
        | Error::MissingRecovery
        | Error::MissingPhoneCredential => FailureHint::Keystore,
        Error::Path { .. }
        | Error::Io
        | Error::Device(Core::FolderUnavailable | Core::SourceDirectory { .. }) => {
            FailureHint::Folder
        }
        Error::Unreachable { .. } => FailureHint::Disk,
        Error::Grant
        | Error::Device(
            Core::Repository { .. } | Core::Probe | Core::ProbeDenied | Core::ObjectProtection,
        ) => FailureHint::Storage,
        _ => FailureHint::Other,
    }
}

/// `14:32` on the same local day as `now`, `2026-11-04 14:32` before it.
fn clock_label(unix: u64, now: u64, zone: &TimeZone) -> String {
    let at = |seconds: u64| {
        Timestamp::from_second(i64::try_from(seconds).unwrap_or(0))
            .unwrap_or(Timestamp::UNIX_EPOCH)
            .to_zoned(zone.clone())
    };
    let (then, today) = (at(unix), at(now));
    if then.date() == today.date() {
        then.strftime("%H:%M").to_string()
    } else {
        then.strftime("%Y-%m-%d %H:%M").to_string()
    }
}

pub(crate) fn local_clock(unix: u64) -> String {
    clock_label(unix, now_unix(), &TimeZone::system())
}

/// How Add device listens: on the mesh address when there is one, else the LAN.
pub fn add_device_config() -> ListenConfig {
    // An unspecified address in the invite cannot be dialed from another device.
    let ip = satchel_pair::preferred_bind_ip().unwrap_or_else(|| [0, 0, 0, 0].into());
    ListenConfig {
        bind: std::net::SocketAddr::new(ip, 0),
        timeout: satchel_pair::DEFAULT_TIMEOUT,
        advertise: true,
    }
}

/// One mark per folder, in profile order. `None` when the repository can't be listed.
fn quiet_marks(location: &Location, profile: &Profile) -> Option<Vec<QuietMark>> {
    let mut marks = Vec::new();
    for folder in &profile.folders {
        marks.push(quiet_mark(location, &folder.path).ok()?);
    }
    Some(marks)
}

/// The system name this desktop publishes.
fn system_name() -> &'static str {
    if cfg!(target_os = "macos") {
        "macOS"
    } else if cfg!(target_os = "linux") {
        "Linux"
    } else {
        "Desktop"
    }
}

/// The folder with the home directory written as `~`.
fn folder_label(folder: &std::path::Path) -> String {
    if let Some(home) = std::env::var_os("HOME")
        && let Ok(rest) = folder.strip_prefix(&home)
    {
        if rest.as_os_str().is_empty() {
            return "~".to_string();
        }
        return format!("~/{}", rest.display());
    }
    folder.display().to_string()
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

impl Desktop {
    /// Load a config directory. The directory is created if it is missing.
    pub fn open(config_dir: impl Into<PathBuf>) -> Result<Self, Error> {
        let config_dir = config_dir.into();
        std::fs::create_dir_all(&config_dir).map_err(|_| Error::Io)?;
        let profile = profile::load(&config_dir)?;
        Ok(Self {
            config_dir,
            profile,
            session: None,
            pending: None,
            device_keys: None,
            last_sync: None,
            quiet: None,
            unreachable: BTreeSet::new(),
            repository_folders: Vec::new(),
            devices: Vec::new(),
            wake: None,
            problem: None,
            last_grant_key: None,
            language: Language::detect(),
        })
    }

    /// The language of the tray and the setup page's fallback.
    pub fn language(&self) -> Language {
        self.language
    }

    /// Use `language` instead of the system's.
    pub fn set_language(&mut self, language: Language) {
        self.language = language;
    }

    /// The same desktop, speaking `language`.
    pub fn with_language(mut self, language: Language) -> Self {
        self.language = language;
        self
    }

    /// The configured folder, when setup has been done.
    pub fn profile(&self) -> Option<&Profile> {
        self.profile.as_ref()
    }

    pub(crate) fn google_client_file(&self) -> PathBuf {
        self.config_dir.join(crate::google::CLIENT_FILE)
    }

    pub(crate) fn invite_history_path(&self) -> Option<PathBuf> {
        let device = self.profile()?.device_id.as_str();
        Some(
            self.config_dir
                .join(format!("invite-decisions-{device}.json")),
        )
    }

    /// Record the one folder. A second call fails.
    pub fn create_profile(
        &mut self,
        folder: PathBuf,
        repository: PathBuf,
        device_id: DeviceId,
    ) -> Result<(), Error> {
        if self.profile.is_some() {
            return Err(Error::ProfileExists);
        }
        let profile = profile::create(&self.config_dir, folder, repository, device_id)?;
        self.profile = Some(profile);
        Ok(())
    }

    /// Create the repository on the chosen storage and keep what this device must guard.
    ///
    /// The recovery password and the maintenance credential go to the keystore
    /// before the first write. S3, R2, and B2 need the limited device
    /// credential as well, because approving another device sends it. The
    /// setup gate runs before the bucket is written; a refusal removes what
    /// was just stored.
    pub fn create_repository(
        &mut self,
        store: &dyn SecretStore,
        folder: PathBuf,
        setup: StorageSetup,
        device_access: Option<AccessPair>,
    ) -> Result<CreatedProfile, Error> {
        if self.profile.is_some() {
            return Err(Error::ProfileExists);
        }
        let device_id = DeviceId::generate();
        let object_store = if setup.is_object_store() {
            Some(ObjectStore {
                bucket: setup.bucket.clone(),
                endpoint: setup.endpoint.clone(),
                region: setup.region.clone(),
                prefix: setup.prefix.clone(),
            })
        } else {
            None
        };
        let repository = match &object_store {
            Some(_) => self.config_dir.join("object-store"),
            None => setup.directory.clone(),
        };
        let candidate = Profile {
            folders: vec![SyncedFolder {
                lane: None,
                name: folder_name(&folder),
                path: folder.clone(),
            }],
            repository,
            device_id: device_id.clone(),
            object_store,
            kind: setup.kind,
            role: Role::Maintainer,
            name: crate::profile::computer_name(),
        };
        profile::check_new(&self.config_dir, &candidate)?;
        let (maintenance, limited) = if setup.is_object_store() {
            let Some(device_access) = device_access else {
                return Err(Error::DeviceKeyMissing);
            };
            if device_access.access_key_id.is_empty() || device_access.secret_access_key.is_empty()
            {
                return Err(Error::DeviceKeyMissing);
            }
            if device_access.access_key_id == setup.access_key_id {
                return Err(Error::DeviceKeySameAsMaintenance);
            }
            (
                access_json(&setup.access_key_id, &setup.secret_access_key)?,
                access_json(
                    &device_access.access_key_id,
                    &device_access.secret_access_key,
                )?,
            )
        } else {
            (LOCAL_FOLDER.to_string(), LOCAL_FOLDER.to_string())
        };
        let password = generate_recovery_password();
        store.put(Account::RecoveryPassword, &password)?;
        store.put(Account::BucketCredential, &maintenance)?;
        store.put(Account::PhoneCredential, &limited)?;
        let made = match create_repository(&setup, &device_id, &password) {
            Ok(made) => made,
            Err(err) => {
                forget_all(store);
                return Err(err.into());
            }
        };
        match profile::create_with(&self.config_dir, candidate) {
            Ok(profile) => self.profile = Some(profile),
            Err(err) => {
                forget_all(store);
                return Err(err);
            }
        }
        Ok(CreatedProfile {
            recovery_password: made.recovery_password,
            protection: made.protection,
        })
    }

    /// Initialize Drive, or reconnect to the existing encrypted files after
    /// checking both Google access and the recovery password.
    pub(crate) fn connect_drive(
        &mut self,
        store: &dyn SecretStore,
        folder: PathBuf,
        location: Location,
        refresh_token: &str,
        recovery: &str,
    ) -> Result<CreatedProfile, Error> {
        if self.profile.is_some() {
            return Err(Error::ProfileExists);
        }
        let device_id = DeviceId::generate();
        let exists = location.config_present()?;
        let profile = Profile {
            folders: vec![first_folder(folder)],
            repository: self.config_dir.join("google-drive"),
            device_id: device_id.clone(),
            object_store: None,
            kind: StorageKind::GoogleDrive,
            role: if exists {
                Role::Member
            } else {
                Role::Maintainer
            },
            name: profile::computer_name(),
        };
        profile::check_new(&self.config_dir, &profile)?;
        let recovery = if exists {
            let recovery = satchel_core::normalize_recovery_password(recovery)?;
            satchel_core::verify_recovery_password(&location, &recovery)
                .map_err(|_| Error::NotTheRecovery)?;
            Some(recovery)
        } else if !recovery.is_empty() {
            return Err(Error::Grant);
        } else {
            None
        };
        store.put(Account::GoogleRefreshToken, refresh_token)?;
        let recovery_password = if let Some(recovery) = recovery {
            let key = provision_device_key(&location, &recovery, &device_id)?;
            if let Err(error) = store.put(Account::DeviceKeyPassword, &key.device_key_password) {
                satchel_core::remove_device_key(&location, &recovery, &key.key_id)?;
                return Err(error);
            }
            match profile::create_with(&self.config_dir, profile) {
                Ok(profile) => self.profile = Some(profile),
                Err(error) => {
                    satchel_core::remove_device_key(&location, &recovery, &key.key_id)?;
                    return Err(error);
                }
            }
            String::new()
        } else {
            let password = generate_recovery_password();
            store.put(Account::RecoveryPassword, &password)?;
            satchel_core::init(&location, &password, &device_id)?;
            self.profile = Some(profile::create_with(&self.config_dir, profile)?);
            password
        };
        Ok(CreatedProfile {
            recovery_password,
            protection: SetupCheck::Unprotected,
        })
    }

    /// Join a repository another device holds. The storage account is not typed again.
    ///
    /// This blocks until the other device approves or the timeout ends. A caller
    /// that shares the `Desktop` should call [`request_grant`] outside the lock
    /// and then [`Desktop::join_with_grant`].
    pub fn join_repository(
        &mut self,
        store: &dyn SecretStore,
        folder: PathBuf,
        target: JoinTarget,
        timeout: Duration,
    ) -> Result<(), Error> {
        if self.profile.is_some() {
            return Err(Error::ProfileExists);
        }
        let granted = request_grant(target, timeout)?;
        self.join_with_grant(store, folder, granted)
    }

    /// Keep a grant: open the repository with the device key, then write the profile.
    ///
    /// The grant carries this device's own key and the limited credential. The
    /// recovery password is not part of it. The profile is written only after
    /// that key has opened the repository.
    pub fn join_with_grant(
        &mut self,
        store: &dyn SecretStore,
        folder: PathBuf,
        granted: Granted,
    ) -> Result<(), Error> {
        if self.profile.is_some() {
            return Err(Error::ProfileExists);
        }
        let Granted {
            device_id,
            secrets,
            name,
        } = granted;
        let (mut candidate, limited) =
            profile_from_grant(&self.config_dir, folder, device_id, &secrets)?;
        if !name.trim().is_empty() {
            candidate.name = name.trim().chars().take(64).collect();
        }
        profile::check_new(&self.config_dir, &candidate)?;
        let location = location_from(&candidate, limited.as_deref())?;
        let work = self.config_dir.join("join-check");
        let client = Client::open(
            candidate.device_id.clone(),
            &work,
            secrets.device_key_password.clone(),
        )
        .map_err(|_| Error::Grant)?;
        let opened = client.catalog(&location);
        let _ = std::fs::remove_dir_all(&work);
        opened.map_err(|_| Error::Grant)?;
        store.put(Account::DeviceKeyPassword, &secrets.device_key_password)?;
        let credential = limited.unwrap_or_else(|| LOCAL_FOLDER.to_string());
        store.put(Account::BucketCredential, &credential)?;
        match profile::create_with(&self.config_dir, candidate) {
            Ok(profile) => {
                self.profile = Some(profile);
                Ok(())
            }
            Err(err) => {
                forget_all(store);
                Err(err)
            }
        }
    }

    /// Remember an S3-compatible bucket. The access keys stay in the keystore.
    pub fn attach_object_store(&mut self, object_store: ObjectStore) -> Result<(), Error> {
        let Some(profile) = self.profile.clone() else {
            return Err(Error::Profile);
        };
        let updated = profile::attach_object_store(&self.config_dir, &profile, object_store)?;
        self.profile = Some(updated);
        Ok(())
    }

    /// Send the folder and bring in what other devices published. A local folder warns that
    /// versioning is absent. A device that joined uses its own key, not the recovery password.
    pub fn publish(&mut self, store: &dyn SecretStore) -> Result<PublishReport, Error> {
        self.quiet = None;
        let mut result = self.publish_inner(store);
        if let Ok(report) = &mut result {
            if report.outcome.wrote
                && let Some(profile) = &self.profile
            {
                report.wakes_sent =
                    send_wakes(&profile.device_id, &report.outcome.peers, now_unix());
            }
            self.remember_quiet(store, report.protection);
        }
        self.last_sync = Some(match &result {
            Ok(report) => SyncStatus::Done {
                unix: now_unix(),
                unprotected: report.protection == SetupCheck::Unprotected,
            },
            Err(err) => SyncStatus::Failed {
                unix: now_unix(),
                hint: failure_hint(err),
            },
        });
        result
    }

    /// Listen for wake notices on `ip` and announce it on the next sync.
    ///
    /// The caller owns the listener and waits on it outside the lock. `ip` should
    /// be this machine's address on the mesh network: peers elsewhere cannot reach
    /// it, and a LAN address would take notices from anyone on the LAN.
    pub fn listen_for_wakes(&mut self, ip: std::net::IpAddr) -> Result<WakeListener, Error> {
        let (listener, endpoint) =
            satchel_core::bind_saved_wake(&self.config_dir.join("wake.json"), ip)?;
        if self.wake.as_ref() != Some(&endpoint) {
            self.quiet = None;
        }
        self.wake = Some(endpoint);
        Ok(listener)
    }

    /// The timer's sync. When neither the folder nor the repository's snapshot
    /// list changed since the last full sync, this costs one listing and returns
    /// `None` instead of opening the repository.
    pub fn auto_sync(&mut self, store: &dyn SecretStore) -> Result<Option<PublishReport>, Error> {
        if let (Some((previous, protection)), Some(profile)) = (&self.quiet, &self.profile) {
            let protection = *protection;
            let location = self.open_location(store)?;
            if quiet_marks(&location, profile).as_ref() == Some(previous) {
                self.last_sync = Some(SyncStatus::Done {
                    unix: now_unix(),
                    unprotected: protection == SetupCheck::Unprotected,
                });
                return Ok(None);
            }
        }
        self.publish(store).map(Some)
    }

    fn remember_quiet(&mut self, store: &dyn SecretStore, protection: SetupCheck) {
        let Some(profile) = &self.profile else {
            return;
        };
        let Ok(location) = self.open_location(store) else {
            return;
        };
        self.quiet = quiet_marks(&location, profile).map(|marks| (marks, protection));
    }

    fn publish_inner(&mut self, store: &dyn SecretStore) -> Result<PublishReport, Error> {
        let Some(profile) = self.profile.clone() else {
            return Err(Error::Profile);
        };
        let account = match profile.role {
            Role::Maintainer => Account::RecoveryPassword,
            Role::Member => Account::DeviceKeyPassword,
        };
        let Some(password) = store.get(account)? else {
            return Err(match profile.role {
                Role::Maintainer => Error::MissingRecovery,
                Role::Member => Error::MissingSecret,
            });
        };
        // A repository on a disk that is not connected is not an empty repository.
        if self.storage_is_local_folder() && !profile.repository.is_dir() {
            return Err(Error::Unreachable {
                path: profile.repository.clone(),
            });
        }
        let location = self.open_location(store)?;
        let protection = self.object_protection(store)?;
        let mut outcome = SyncOutcome::default();
        let mut unreachable = BTreeSet::new();
        let intro = satchel_core::Intro {
            name: profile.name.clone(),
            os: system_name().to_string(),
            main: profile.role == Role::Maintainer,
        };
        for folder in &profile.folders {
            // A folder whose disk is away is skipped. Syncing it would read it as
            // empty and delete every file on the other devices.
            if !folder.path.is_dir() {
                unreachable.insert(folder.lane.clone());
                continue;
            }
            let lane = folder.lane()?;
            let round = sync_folder_introduced(
                &location,
                &password,
                &profile.device_id,
                &folder.path,
                &lane,
                Some(self.wake.clone()),
                &intro,
            )?;
            outcome.wrote |= round.wrote;
            outcome.conflicts.extend(round.conflicts);
            for peer in round.peers {
                if !outcome.peers.contains(&peer) {
                    outcome.peers.push(peer);
                }
            }
            outcome.cursor = round.cursor.or(outcome.cursor);
        }
        self.unreachable = unreachable;
        self.repository_folders = folders(&location, &password).unwrap_or_default();
        self.devices = satchel_core::devices(&location, &password).unwrap_or_default();
        Ok(PublishReport {
            outcome,
            protection,
            wakes_sent: 0,
        })
    }

    /// Read device keys that can be revoked. The recovery key is not included.
    pub fn load_device_keys(&mut self, store: &dyn SecretStore) -> Result<(), Error> {
        let Some(profile) = self.profile.clone() else {
            return Err(Error::Profile);
        };
        let Some(recovery_password) = store.get(Account::RecoveryPassword)? else {
            return Err(Error::MissingRecovery);
        };
        let location = self.open_location(store)?;
        self.device_keys = Some(list_other_device_keys(
            &location,
            &recovery_password,
            &profile.device_id,
        )?);
        Ok(())
    }

    /// True where each device can get its own bucket key: IAM on S3, application keys on B2.
    pub fn per_device_bucket_keys(&self) -> bool {
        self.profile.as_ref().is_some_and(|profile| {
            matches!(
                profile.kind,
                StorageKind::S3 | StorageKind::B2 | StorageKind::R2
            ) && profile.object_store.is_some()
        })
    }

    fn kind(&self) -> StorageKind {
        self.profile
            .as_ref()
            .map_or(StorageKind::Directory, |profile| profile.kind)
    }

    /// Whether this device may open Add device: only a main device of a bucket
    /// repository. A device that joined holds only its own bucket key and could
    /// only hand that one on; any device becomes main with the recovery password.
    pub fn may_add_devices(&self) -> bool {
        self.profile.as_ref().is_some_and(|profile| {
            profile.object_store.is_some() && profile.role == Role::Maintainer
        })
    }

    /// The maintenance key as an IAM signer, on a main device of an S3 repository.
    fn key_admin_parts(&self, store: &dyn SecretStore) -> Option<(String, AccessKey)> {
        if !self.per_device_bucket_keys() {
            return None;
        }
        let profile = self.profile.as_ref()?;
        if profile.role != Role::Maintainer {
            return None;
        }
        let object_store = profile.object_store.as_ref()?;
        let maintenance = store.get(Account::BucketCredential).ok()??;
        let mut access: AccessKey = serde_json::from_str(&maintenance).ok()?;
        if access.access_key_id.is_empty() || access.secret_access_key.is_empty() {
            return None;
        }
        // R2 makes device keys with a Cloudflare token, kept apart from the S3 key.
        if profile.kind == StorageKind::R2 {
            access.cloudflare_token = store.get(Account::CloudflareToken).ok()??;
        }
        Some((object_store.endpoint.clone(), access))
    }

    /// Whether `device_id` has a bucket key of its own.
    pub fn bucket_key_of(&self, store: &dyn SecretStore, device_id: &str) -> BucketKey {
        let Some((endpoint, access)) = self.key_admin_parts(store) else {
            return BucketKey::Shared;
        };
        let Some(object_store) = self
            .profile
            .as_ref()
            .and_then(|profile| profile.object_store.as_ref())
        else {
            return BucketKey::Shared;
        };
        let Ok(user) =
            satchel_core::device_key_user(&object_store.bucket, &object_store.prefix, device_id)
        else {
            return BucketKey::Unknown;
        };
        let admin = satchel_core::KeyAdmin {
            s3_endpoint: &endpoint,
            access_key_id: &access.access_key_id,
            secret_access_key: &access.secret_access_key,
            cloudflare_token: &access.cloudflare_token,
        };
        match satchel_core::own_key_exists(self.kind(), &admin, &user) {
            Some(Ok(true)) => BucketKey::Own,
            Some(Ok(false)) | None => BucketKey::Shared,
            Some(Err(_)) => BucketKey::Unknown,
        }
    }

    /// What the last approval gave the device for the bucket.
    pub fn last_grant_key(&self) -> Option<BucketKey> {
        self.last_grant_key
    }

    /// The other devices' keys, after [`Desktop::load_device_keys`].
    pub fn device_keys(&self) -> Option<&[DeviceKeyRecord]> {
        self.device_keys.as_deref()
    }

    /// Replace the recovery password. Only the device that created the repository can.
    ///
    /// The new value is kept in the keystore before the repository changes, so a
    /// crash between the two steps never loses the only copy. Device keys keep
    /// working: the master key does not change. Returns the new password for the
    /// caller to show once.
    pub fn change_recovery_password(&mut self, store: &dyn SecretStore) -> Result<String, Error> {
        let Some(profile) = self.profile.as_ref() else {
            return Err(Error::Profile);
        };
        if profile.role != Role::Maintainer {
            return Err(Error::NotMaintainer);
        }
        let Some(old) = store.get(Account::RecoveryPassword)? else {
            return Err(Error::MissingRecovery);
        };
        let location = self.open_location(store)?;
        let new = generate_recovery_password();
        store.put(Account::PendingRecoveryPassword, &new)?;
        if let Err(err) = change_recovery_password(&location, &old, &new) {
            let _ = store.delete(Account::PendingRecoveryPassword);
            return Err(err.into());
        }
        store.put(Account::RecoveryPassword, &new)?;
        let _ = store.delete(Account::PendingRecoveryPassword);
        Ok(new)
    }

    /// Delete one device key. The key that opened the repository stays.
    pub fn revoke_device_key(
        &mut self,
        store: &dyn SecretStore,
        key_id: &str,
    ) -> Result<(), Error> {
        let Some(recovery_password) = store.get(Account::RecoveryPassword)? else {
            return Err(Error::MissingRecovery);
        };
        let location = self.open_location(store)?;
        if self.device_keys.is_none() {
            self.load_device_keys(store)?;
        }
        let device_id = self
            .device_keys
            .as_ref()
            .and_then(|keys| keys.iter().find(|key| key.key_id == key_id))
            .map(|key| key.device_id.as_str().to_string())
            .ok_or(Error::Grant)?;
        // Keep the repository record until the provider confirms deletion.
        // A network failure must leave the same device available for retry.
        if let Some((endpoint, access)) = self.key_admin_parts(store)
            && let Some(object_store) = self
                .profile
                .as_ref()
                .and_then(|profile| profile.object_store.as_ref())
        {
            let user = satchel_core::device_key_user(
                &object_store.bucket,
                &object_store.prefix,
                &device_id,
            )?;
            let admin = satchel_core::KeyAdmin {
                s3_endpoint: &endpoint,
                access_key_id: &access.access_key_id,
                secret_access_key: &access.secret_access_key,
                cloudflare_token: &access.cloudflare_token,
            };
            match satchel_core::own_key_revoke(self.kind(), &admin, &user) {
                None | Some(Ok(())) => {}
                Some(Err(err)) => return Err(err.into()),
            }
        }
        remove_device_key(&location, &recovery_password, key_id)?;
        self.load_device_keys(store)
    }

    /// Start listening. Discovery follows `config.advertise` and ends when the session is dropped.
    pub fn open_add_device(&mut self, config: ListenConfig) -> Result<Offer, Error> {
        // A device that joined a bucket holds only its own bucket key: a main device adds.
        if self
            .profile
            .as_ref()
            .is_some_and(|profile| profile.object_store.is_some() && profile.role == Role::Member)
        {
            return Err(Error::MainDeviceAdds);
        }
        if self.session.is_some() {
            return Err(Error::AlreadyPairing);
        }
        let session = PairingSession::listen(config)?;
        let offer = session.offer().clone();
        self.session = Some(session);
        self.pending = None;
        Ok(offer)
    }

    /// True while the add-device screen owns a session.
    pub fn add_device_open(&self) -> bool {
        self.session.is_some()
    }

    /// Stop listening and stop announcing.
    pub fn close_add_device(&mut self) {
        self.pending = None;
        self.session = None;
    }

    /// Folders the last sync skipped because their disk was not there.
    pub fn unreachable_folders(&self) -> &BTreeSet<Option<String>> {
        &self.unreachable
    }

    /// The repository's folders as the last sync or [`Desktop::refresh_folders`] read them.
    pub fn repository_folders(&self) -> &[FolderSummary] {
        &self.repository_folders
    }

    /// Read the repository's folders now.
    pub fn refresh_folders(&mut self, store: &dyn SecretStore) -> Result<(), Error> {
        let password = self.sync_password(store)?;
        let location = self.open_location(store)?;
        self.repository_folders = folders(&location, &password)?;
        self.devices = satchel_core::devices(&location, &password)?;
        Ok(())
    }

    /// The repository's devices as the last sync or refresh read them.
    pub fn devices(&self) -> &[satchel_core::DeviceCard] {
        &self.devices
    }

    /// The main device's name when another device is the main one and said so.
    pub fn main_device_name(&self) -> Option<String> {
        let profile = self.profile.as_ref()?;
        self.devices
            .iter()
            .find(|card| card.main && card.id != profile.device_id.as_str())
            .and_then(|card| card.name.clone())
    }

    /// Become the main device: keep the recovery password and the maintenance
    /// credential here. Both are checked against the repository before anything
    /// is stored. The device's own key and folders stay as they are.
    pub fn become_main(
        &mut self,
        store: &dyn SecretStore,
        recovery_password: &str,
        maintenance: Option<AccessPair>,
    ) -> Result<(), Error> {
        let Some(mut profile) = self.profile.clone() else {
            return Err(Error::Profile);
        };
        if profile.role == Role::Maintainer {
            return Ok(());
        }
        let recovery_password = satchel_core::normalize_recovery_password(recovery_password)?;
        let recovery_password = recovery_password.as_str();
        let (maintenance_json, limited) = match (&profile.object_store, maintenance) {
            (Some(_), Some(pair)) => {
                if pair.access_key_id.is_empty() || pair.secret_access_key.is_empty() {
                    return Err(Error::Field {
                        field: "access_key_id",
                    });
                }
                let existing = store
                    .get(Account::BucketCredential)?
                    .ok_or(Error::MissingSecret)?;
                let existing: AccessKey =
                    serde_json::from_str(&existing).map_err(|_| Error::MissingSecret)?;
                if existing.access_key_id == pair.access_key_id {
                    return Err(Error::DeviceKeySameAsMaintenance);
                }
                (
                    access_json(&pair.access_key_id, &pair.secret_access_key)?,
                    String::new(),
                )
            }
            (Some(_), None) => {
                return Err(Error::Field {
                    field: "access_key_id",
                });
            }
            (None, _) => (LOCAL_FOLDER.to_string(), LOCAL_FOLDER.to_string()),
        };
        // The recovery password must open this repository through the access this
        // device already has, and then the maintenance key must open it too.
        let current = self.open_location(store)?;
        let check = self.config_dir.join("main-check");
        let open_with = |location: &Location| {
            Client::open(profile.device_id.clone(), &check, recovery_password)
                .and_then(|client| client.catalog(location))
                .map(|_| ())
        };
        let recovery = satchel_core::verify_recovery_password(&current, recovery_password);
        let maintained = match (&recovery, &profile.object_store) {
            (Ok(()), Some(_)) => {
                let location = location_from(&profile, Some(&maintenance_json))?;
                open_with(&location)
            }
            _ => Ok(()),
        };
        let _ = std::fs::remove_dir_all(&check);
        recovery.map_err(|_| Error::NotTheRecovery)?;
        maintained.map_err(|_| Error::MaintenanceRefused)?;
        store.put(Account::RecoveryPassword, recovery_password)?;
        store.put(Account::BucketCredential, &maintenance_json)?;
        if limited.is_empty() {
            store.delete(Account::PhoneCredential)?;
        } else {
            store.put(Account::PhoneCredential, &limited)?;
        }
        profile.role = Role::Maintainer;
        profile::save(&self.config_dir, &profile)?;
        self.profile = Some(profile);
        self.quiet = None;
        Ok(())
    }

    /// Start syncing another folder of this computer, as a new folder of the repository.
    ///
    /// An empty `name` takes the folder's own name.
    pub fn add_folder(&mut self, path: PathBuf, name: &str) -> Result<(), Error> {
        let Some(profile) = self.profile.clone() else {
            return Err(Error::Profile);
        };
        let name = match name.trim() {
            "" => folder_name(&path),
            typed => typed.to_string(),
        };
        // The repository's first folder keeps no id, so older phones still see it.
        let first_free = !profile.folders.iter().any(|folder| folder.lane.is_none())
            && !self
                .repository_folders
                .iter()
                .any(|folder| folder.id.is_none());
        let lane = if first_free {
            None
        } else {
            Some(satchel_core::Lane::new_id())
        };
        let folder = SyncedFolder { lane, name, path };
        folder.lane()?;
        self.profile = Some(profile::add_folder(&self.config_dir, &profile, folder)?);
        self.quiet = None;
        Ok(())
    }

    /// Keep here a folder that another device already syncs.
    pub fn receive_folder(
        &mut self,
        lane: Option<String>,
        name: &str,
        path: PathBuf,
    ) -> Result<(), Error> {
        let Some(profile) = self.profile.clone() else {
            return Err(Error::Profile);
        };
        let folder = SyncedFolder {
            lane,
            name: name.to_string(),
            path,
        };
        folder.lane()?;
        self.profile = Some(profile::add_folder(&self.config_dir, &profile, folder)?);
        self.quiet = None;
        Ok(())
    }

    /// Stop syncing one folder here. Its files stay on this disk and in the
    /// repository, and other devices keep syncing it.
    pub fn stop_folder(&mut self, lane: Option<&str>) -> Result<(), Error> {
        let Some(profile) = self.profile.clone() else {
            return Err(Error::Profile);
        };
        self.profile = Some(profile::remove_folder(&self.config_dir, &profile, lane)?);
        self.unreachable.remove(&lane.map(str::to_string));
        self.quiet = None;
        Ok(())
    }

    /// The history of one folder kept here: the files it has now and the files
    /// no device keeps any more, each with the last version the history holds.
    pub fn folder_history(
        &self,
        store: &dyn SecretStore,
        lane: Option<&str>,
    ) -> Result<FolderHistory, Error> {
        let (profile, folder) = self.kept_folder(lane)?;
        // Opening a client creates its folder: a disconnected disk must stay missing.
        if !folder.path.is_dir() {
            return Err(Error::Unreachable { path: folder.path });
        }
        let password = self.sync_password(store)?;
        let location = self.open_location(store)?;
        let client = Client::open(profile.device_id.clone(), &folder.path, password.clone())?
            .in_lane(folder.lane()?);
        let mut current = Vec::new();
        for entry in client.catalog(&location)? {
            if !entry.is_directory {
                current.push(entry);
            }
        }
        // A file already back in the folder waits for a sync, not for a second restore.
        let mut removed = satchel_core::removed_files(&location, &password, lane)?;
        removed.retain(|file| {
            let mut path = folder.path.clone();
            path.extend(file.path.split('/'));
            std::fs::symlink_metadata(path).is_err()
        });
        Ok(FolderHistory {
            folder,
            current,
            removed,
        })
    }

    /// Every distinct version of one file of a folder kept here, newest first.
    pub fn file_versions(
        &self,
        store: &dyn SecretStore,
        lane: Option<&str>,
        path: &str,
    ) -> Result<(SyncedFolder, Vec<satchel_core::FileVersion>), Error> {
        let (_, folder) = self.kept_folder(lane)?;
        let password = self.sync_password(store)?;
        let location = self.open_location(store)?;
        let versions = satchel_core::file_versions(&location, &password, lane, path)?;
        Ok((folder, versions))
    }

    /// Write one version from the history into the folder and say where it went.
    ///
    /// A removed file goes back to its place; an old version of a file that is
    /// there goes beside it with the date in the name. A sync follows at once,
    /// so the history stops listing the file as removed; when that sync fails,
    /// the file is still written and the next one sends it. Returns the path and
    /// whether the sync worked.
    pub fn restore_version(
        &mut self,
        store: &dyn SecretStore,
        lane: Option<&str>,
        snapshot_id: &str,
        path: &str,
    ) -> Result<(String, bool), Error> {
        let (_, folder) = self.kept_folder(lane)?;
        let password = self.sync_password(store)?;
        let location = self.open_location(store)?;
        let written = satchel_core::restore_version(
            &location,
            &password,
            lane,
            snapshot_id,
            path,
            &folder.path,
        )?;
        self.quiet = None;
        let synced = self.publish(store).is_ok();
        Ok((written, synced))
    }

    fn kept_folder(&self, lane: Option<&str>) -> Result<(&Profile, SyncedFolder), Error> {
        let Some(profile) = self.profile.as_ref() else {
            return Err(Error::Profile);
        };
        let folder = profile
            .folders
            .iter()
            .find(|folder| folder.lane.as_deref() == lane)
            .cloned()
            .ok_or(Error::Profile)?;
        Ok((profile, folder))
    }

    /// Forget the repository on this device: the settings and the keychain
    /// items. The folders, their files and the repository stay as they are.
    pub fn disconnect(&mut self, store: &dyn SecretStore) -> Result<(), Error> {
        self.close_add_device();
        profile::forget(&self.config_dir)?;
        forget_all(store);
        self.profile = None;
        self.device_keys = None;
        self.last_sync = None;
        self.quiet = None;
        self.unreachable.clear();
        self.repository_folders.clear();
        self.problem = None;
        Ok(())
    }

    fn sync_password(&self, store: &dyn SecretStore) -> Result<String, Error> {
        let Some(profile) = self.profile.as_ref() else {
            return Err(Error::Profile);
        };
        let account = match profile.role {
            Role::Maintainer => Account::RecoveryPassword,
            Role::Member => Account::DeviceKeyPassword,
        };
        store.get(account)?.ok_or(match profile.role {
            Role::Maintainer => Error::MissingRecovery,
            Role::Member => Error::MissingSecret,
        })
    }

    /// The invite on screen while Add device is open and nobody is waiting for approval.
    pub fn offer(&self) -> Option<&Offer> {
        self.session.as_ref().map(PairingSession::offer)
    }

    /// Keep what went wrong, in the tray's language, until [`Desktop::clear_problem`].
    pub fn report_problem(&mut self, err: &Error) {
        self.problem = Some(crate::text::describe(self.language, err));
    }

    /// The last problem from the menu, if it was not cleared.
    pub fn problem(&self) -> Option<&str> {
        self.problem.as_deref()
    }

    /// Forget the last problem, after the next action worked.
    pub fn clear_problem(&mut self) {
        self.problem = None;
    }

    /// Where the repository is, for a sentence: the folder or the bucket.
    pub fn storage_place(&self) -> Option<String> {
        self.profile
            .as_ref()
            .map(|profile| storage_label(self.language, profile))
    }

    /// True when the repository is a folder on this computer, which a phone cannot reach.
    pub fn storage_is_local_folder(&self) -> bool {
        self.profile.as_ref().is_some_and(|profile| {
            profile.kind == StorageKind::Directory && profile.object_store.is_none()
        })
    }

    /// Pull an approval in, if the joiner has passed the code check.
    pub fn poll(&mut self) {
        let Some(session) = self.session.as_ref() else {
            return;
        };
        if self.pending.is_some() {
            return;
        }
        match session.try_approval() {
            Ok(Some(request)) => self.pending = Some(request),
            Ok(None) => {}
            // The attempt ended on its own: the time ran out, or the code was wrong.
            Err(err) => {
                self.session = None;
                self.report_problem(&err.into());
            }
        }
    }

    /// The approval on screen, if the joiner has already passed the code check.
    pub fn pending(&self) -> Option<&ApprovalRequest> {
        self.pending.as_ref()
    }

    /// Send the endpoint, the bucket credential, and a new device key password.
    ///
    /// The recovery password is read only to wrap that device key. It is not sent.
    pub fn approve_pending(&mut self, store: &dyn SecretStore) -> Result<(), Error> {
        if self.pending.is_none() {
            return Err(satchel_pair::Error::Closed.into());
        }
        let Some(profile) = self.profile.clone() else {
            return Err(Error::Profile);
        };
        // Any key opens the repository to add one more: the main device uses the
        // recovery password, another device its own key. What a new device gets for
        // the bucket is the limited credential, which every device already holds.
        let (recovery_password, phone_secret) = match profile.role {
            Role::Maintainer => {
                let Some(recovery_password) = store.get(Account::RecoveryPassword)? else {
                    return Err(Error::MissingRecovery);
                };
                let Some(maintenance) = store.get(Account::BucketCredential)? else {
                    return Err(Error::MissingSecret);
                };
                if maintenance.is_empty() {
                    return Err(Error::MissingSecret);
                }
                let phone_secret = match store.get(Account::PhoneCredential)? {
                    Some(secret) => secret,
                    None if profile.object_store.is_some()
                        && store.get(Account::DeviceKeyPassword)?.is_some() =>
                    {
                        String::new()
                    }
                    None => return Err(Error::MissingPhoneCredential),
                };
                (recovery_password, phone_secret)
            }
            Role::Member => {
                let Some(own) = store.get(Account::DeviceKeyPassword)? else {
                    return Err(Error::MissingSecret);
                };
                let Some(limited) = store.get(Account::BucketCredential)? else {
                    return Err(Error::MissingSecret);
                };
                (own, limited)
            }
        };
        let device_id = DeviceId::parse(&self.pending.as_ref().expect("pending").device_id)?;
        let location = self.open_location(store)?;
        let provisioned = provision_device_key(&location, &recovery_password, &device_id)?;
        let key_id = provisioned.key_id;
        let device_key_password = provisioned.device_key_password;
        // On S3 the main device makes this device its own bucket key, so removing it later
        // cuts the bucket too. Without IAM rights the device gets the shared key.
        let mut issued_user = None;
        let mut device_secret = phone_secret;
        let mut granted_key = BucketKey::Shared;
        if let (Some((endpoint, access)), Some(object_store)) =
            (self.key_admin_parts(store), profile.object_store.as_ref())
        {
            let admin = satchel_core::KeyAdmin {
                s3_endpoint: &endpoint,
                access_key_id: &access.access_key_id,
                secret_access_key: &access.secret_access_key,
                cloudflare_token: &access.cloudflare_token,
            };
            match satchel_core::own_key_issue(
                profile.kind,
                &admin,
                &object_store.bucket,
                &object_store.prefix,
                device_id.as_str(),
            )
            .unwrap_or(Err(satchel_core::Error::Keys))
            {
                Ok(issued) => {
                    device_secret = access_json(&issued.access_key_id, &issued.secret_access_key)?;
                    issued_user = Some((endpoint.clone(), access.clone(), issued.user_name));
                    granted_key = BucketKey::Own;
                }
                Err(err) => eprintln!("satchel-desktop: device bucket key not issued: {err}"),
            }
        }
        if device_secret.is_empty() {
            remove_device_key(&location, &recovery_password, &key_id)?;
            self.deny_pending()?;
            return Err(Error::MissingPhoneCredential);
        }
        let bucket_credential = phone_grant_secret(profile.object_store.as_ref(), &device_secret)?;
        let secrets = DeviceSecrets {
            endpoint: grant_endpoint(&profile),
            bucket_credential,
            device_key_password,
        };
        if let Err(err) = self.finish(Decision::Approve(secrets)) {
            if let Some((endpoint, access, user)) = &issued_user {
                let admin = satchel_core::KeyAdmin {
                    s3_endpoint: endpoint,
                    access_key_id: &access.access_key_id,
                    secret_access_key: &access.secret_access_key,
                    cloudflare_token: &access.cloudflare_token,
                };
                let _ = satchel_core::own_key_revoke(profile.kind, &admin, user);
            }
            // A device key cannot always delete keys; the main device can remove it later.
            if let Err(remove_err) = remove_device_key(&location, &recovery_password, &key_id)
                && profile.role == Role::Maintainer
            {
                return Err(remove_err.into());
            }
            return Err(err);
        }
        self.last_grant_key = Some(granted_key);
        Ok(())
    }

    /// Close the attempt without a grant.
    pub fn deny_pending(&mut self) -> Result<(), Error> {
        if self.pending.is_none() {
            return Err(satchel_pair::Error::Closed.into());
        }
        self.finish(Decision::Deny)
    }

    /// How the last sync on this device ended, in words for the person: the first line is the
    /// state, the next ones say what it means or what to do. Empty without a repository.
    pub fn sync_lines(&self) -> Vec<SyncLine> {
        let t = |en: &'static str, pt: &'static str| self.language.pick(en, pt);
        let Some(profile) = &self.profile else {
            return Vec::new();
        };
        let mut items = Vec::new();
        let info = |text: String| SyncLine {
            text,
            tone: Tone::Plain,
        };
        let warn = |text: String| SyncLine {
            text,
            tone: Tone::Warn,
        };
        match &self.last_sync {
            None => items.push(info(
                t("Not synced yet", "Ainda não sincronizado").to_string(),
            )),
            Some(SyncStatus::Done { unix, unprotected }) => {
                items.push(SyncLine {
                    tone: Tone::Good,
                    text: format!(
                        "{} {}",
                        t("Synced at", "Sincronizado às"),
                        local_clock(*unix)
                    ),
                });
                if *unprotected && profile.kind == StorageKind::GoogleDrive {
                    items.push(info(
                        t(
                            "Encrypted copies are in Google Drive.",
                            "As cópias cifradas estão no Google Drive.",
                        )
                        .to_string(),
                    ));
                } else if *unprotected {
                    let place = storage_label(self.language, profile);
                    items.push(warn(match self.language {
                        Language::En => format!(
                            "{place} keeps no old versions: an overwritten copy cannot come back"
                        ),
                        Language::PtBr => format!(
                            "{place} não guarda versões antigas: uma cópia sobrescrita não volta"
                        ),
                    }));
                }
            }
            Some(SyncStatus::Failed { unix, hint }) => {
                items.push(warn(format!(
                    "{} {}",
                    t("Sync failed at", "A sincronização falhou às"),
                    local_clock(*unix)
                )));
                items.push(info(
                    match hint {
                        FailureHint::Keystore => t(
                            "Unlock the keychain, then sync again",
                            "Desbloqueie o chaveiro e sincronize de novo",
                        ),
                        FailureHint::Storage => t(
                            "The storage did not answer. Check the network, then sync again",
                            "O armazenamento não respondeu. Confira a rede e sincronize de novo",
                        ),
                        FailureHint::Folder => t(
                            "The folder is missing or unreadable. Check it, then sync again",
                            "A pasta sumiu ou não pode ser lida. Confira e sincronize de novo",
                        ),
                        FailureHint::Disk => t(
                            "The disk with the encrypted copies isn't connected. Nothing was deleted",
                            "O disco das cópias cifradas não está conectado. Nada foi apagado",
                        ),
                        FailureHint::Other => t(
                            "Sync again. If it keeps failing, see the log",
                            "Sincronize de novo. Se continuar falhando, veja o log",
                        ),
                    }
                    .to_string(),
                ));
            }
        }
        items
    }

    /// Rows for the tray. Labels include the approval fields and not the keystore values.
    pub fn tray_view(&self) -> TrayView {
        let t = |en: &'static str, pt: &'static str| self.language.pick(en, pt);
        let info = |label: String| item(label, false, TrayCommand::None);
        let mut items = Vec::new();
        if let Some(profile) = &self.profile {
            if profile.folders.is_empty() {
                items.push(info(
                    t("No folder on this device", "Nenhuma pasta neste aparelho").to_string(),
                ));
            }
            for folder in &profile.folders {
                let place = folder_label(&folder.path);
                items.push(info(if self.unreachable.contains(&folder.lane) {
                    match self.language {
                        Language::En => format!("{}: {place} isn't connected, paused", folder.name),
                        Language::PtBr => {
                            format!("{}: {place} não está conectada, pausada", folder.name)
                        }
                    }
                } else {
                    format!("{} · {place}", folder.name)
                }));
            }
            items.push(info(format!(
                "{} {}",
                t("Storage:", "Armazenamento:"),
                storage_label(self.language, profile)
            )));
            items.push(info(
                match profile.role {
                    Role::Maintainer => t(
                        "Main device: adds and removes devices",
                        "Aparelho principal: adiciona e remove aparelhos",
                    ),
                    Role::Member => t(
                        "Added through another device",
                        "Adicionado por outro aparelho",
                    ),
                }
                .to_string(),
            ));
            if profile.role == Role::Member {
                items.push(info(match (self.language, self.main_device_name()) {
                    (Language::En, Some(name)) => format!("Main device: {name}"),
                    (Language::PtBr, Some(name)) => format!("Aparelho principal: {name}"),
                    (Language::En, None) => "Main device: not seen yet".to_string(),
                    (Language::PtBr, None) => "Aparelho principal: ainda não visto".to_string(),
                }));
            }
            for line in self.sync_lines() {
                items.push(info(line.text));
            }
        } else {
            items.push(info(
                t("No folder set up", "Nenhuma pasta configurada").to_string(),
            ));
            items.push(item(
                t("Create or join…", "Criar ou entrar…").to_string(),
                true,
                TrayCommand::OpenSetup,
            ));
        }
        if let Some(problem) = &self.problem {
            items.push(info(format!("⚠ {problem}")));
        }
        let mut invite = None;
        if let Some(pending) = &self.pending {
            items.push(info(match self.language {
                Language::En => format!("“{}” wants to join", pending.device_name),
                Language::PtBr => format!("“{}” quer entrar", pending.device_name),
            }));
            items.push(info(format!("{} {}", t("System:", "Sistema:"), pending.os)));
            items.push(info(match self.language {
                Language::En => format!(
                    "From {} on {}",
                    pending.peer_address.ip(),
                    pending.local_interface
                ),
                Language::PtBr => format!(
                    "De {} pela {}",
                    pending.peer_address.ip(),
                    pending.local_interface
                ),
            }));
            items.push(info(format!(
                "{} {}",
                t("Code typed:", "Código digitado:"),
                pending.code
            )));
            items.push(item(
                format!("{} “{}”", t("Approve", "Aprovar"), pending.device_name),
                true,
                TrayCommand::Approve,
            ));
            items.push(item(
                t("Deny", "Recusar").to_string(),
                true,
                TrayCommand::Deny,
            ));
        } else if let Some(session) = &self.session {
            let offer = session.offer();
            invite = Some(offer.invite.clone());
            items.push(info(format!(
                "{} {}",
                t("Type on the other device:", "Digite no outro aparelho:"),
                offer.code
            )));
            if let Ok(invite) = Invite::decode(&offer.invite)
                && let Ok(png) = satchel_pair::invite_qr_png(&invite)
            {
                let mut qr = info(
                    t(
                        "Or scan this code with the phone",
                        "Ou leia este código com o celular",
                    )
                    .to_string(),
                );
                qr.icon_png = Some(png);
                items.push(qr);
            }
            items.push(info(format!(
                "{} {}",
                t("Address:", "Endereço:"),
                offer.address
            )));
            items.push(info(format!(
                "{} {}",
                t("Fingerprint:", "Impressão digital:"),
                grouped(&offer.fingerprint, 4)
            )));
            items.push(item(
                t("Stop adding", "Parar de adicionar").to_string(),
                true,
                TrayCommand::CloseAddDevice,
            ));
        } else if let Some(profile) = &self.profile {
            items.push(item(
                t("Sync now", "Sincronizar agora").to_string(),
                true,
                TrayCommand::Publish,
            ));
            items.push(item(
                t("Folders and this device…", "Pastas e este aparelho…").to_string(),
                true,
                TrayCommand::OpenSetup,
            ));
            // Only a main device adds devices, and only it removes them.
            let reachable = profile.object_store.is_some();
            items.push(item(
                t("Add device…", "Adicionar aparelho…").to_string(),
                reachable || profile.kind == StorageKind::GoogleDrive,
                TrayCommand::OpenAddDevice,
            ));
            if reachable && !self.may_add_devices() {
                items.push(info(
                    t(
                        "Verify ownership here to add a device",
                        "Confirme aqui que o armazenamento é seu para adicionar um aparelho",
                    )
                    .to_string(),
                ));
            }
            if !reachable && profile.kind != StorageKind::GoogleDrive {
                items.push(info(
                    t(
                        "Other devices can't reach a folder on this computer",
                        "Outros aparelhos não alcançam uma pasta deste computador",
                    )
                    .to_string(),
                ));
            }
            if profile.role == Role::Maintainer {
                items.push(item(
                    t("Show devices", "Mostrar aparelhos").to_string(),
                    true,
                    TrayCommand::LoadDevices,
                ));
            }
            if let Some(keys) = &self.device_keys {
                if keys.is_empty() {
                    items.push(info(
                        t("No other device yet", "Nenhum outro aparelho ainda").to_string(),
                    ));
                }
                for key in keys {
                    items.push(item(
                        format!(
                            "{} {}",
                            t("Remove device", "Remover aparelho"),
                            grouped(key.device_id.as_str(), 4)
                        ),
                        true,
                        TrayCommand::Revoke(key.key_id.clone()),
                    ));
                }
            }
        }
        items.push(item(
            t("Quit Satchel", "Sair do Satchel").to_string(),
            true,
            TrayCommand::Quit,
        ));
        TrayView {
            title: "Satchel".to_string(),
            items,
            invite,
        }
    }

    fn finish(&mut self, decision: Decision) -> Result<(), Error> {
        let Some(session) = self.session.as_ref() else {
            return Err(satchel_pair::Error::Closed.into());
        };
        session.decide(decision)?;
        self.pending = None;
        self.session = None;
        Ok(())
    }
}

/// Template pixels for the macOS status item: 36×36, black RGB, mark in the alpha.
pub fn tray_mark_rgba() -> &'static [u8] {
    include_bytes!("../../../assets/satchel-tray.rgba")
}

/// Config directory for the installed app.
pub fn default_config_dir() -> PathBuf {
    if let Some(config) = std::env::var_os("XDG_CONFIG_HOME") {
        return PathBuf::from(config).join("satchel");
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home).join(".config").join("satchel");
    }
    PathBuf::from(".config").join("satchel")
}

fn item(label: String, enabled: bool, command: TrayCommand) -> TrayItem {
    TrayItem {
        label,
        enabled,
        command,
        icon_png: None,
    }
}

/// `text` in groups of `size` characters, separated by spaces, for reading aloud or comparing.
fn grouped(text: &str, size: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    chars
        .chunks(size)
        .map(|chunk| chunk.iter().collect::<String>())
        .collect::<Vec<_>>()
        .join(" ")
}

fn storage_label(language: Language, profile: &Profile) -> String {
    let name = match profile.kind {
        StorageKind::Directory => language.pick("Folder", "Pasta"),
        StorageKind::GoogleDrive => return "Google Drive · Satchel".to_string(),
        StorageKind::S3 => "S3",
        StorageKind::R2 => "Cloudflare R2",
        StorageKind::B2 => "Backblaze B2",
        StorageKind::WebDav => "WebDAV",
        StorageKind::Sftp => "SFTP",
    };
    match &profile.object_store {
        Some(store) if store.prefix.is_empty() => format!("{name} · {}", store.bucket),
        Some(store) => format!("{name} · {}/{}", store.bucket, store.prefix),
        None => format!("{name} · {}", folder_label(&profile.repository)),
    }
}

fn access_json(access_key_id: &str, secret_access_key: &str) -> Result<String, Error> {
    serde_json::to_string(&serde_json::json!({
        "access_key_id": access_key_id,
        "secret_access_key": secret_access_key,
    }))
    .map_err(|_| Error::PhoneCredential)
}

fn forget_all(store: &dyn SecretStore) {
    let _ = store.delete(Account::RecoveryPassword);
    let _ = store.delete(Account::PendingRecoveryPassword);
    let _ = store.delete(Account::BucketCredential);
    let _ = store.delete(Account::PhoneCredential);
    let _ = store.delete(Account::DeviceKeyPassword);
    let _ = store.delete(Account::CloudflareToken);
    let _ = store.delete(Account::GoogleRefreshToken);
}

#[derive(Deserialize)]
struct GrantAccess {
    access_key_id: String,
    secret_access_key: String,
    #[serde(default)]
    bucket: String,
    #[serde(default)]
    region: String,
    #[serde(default)]
    prefix: String,
}

/// The folder a device brings when it joins: the repository's first.
fn first_folder(path: PathBuf) -> SyncedFolder {
    SyncedFolder {
        lane: None,
        name: folder_name(&path),
        path,
    }
}

/// Profile for a device that joined, and the access key JSON to store for it.
fn profile_from_grant(
    config_dir: &std::path::Path,
    folder: PathBuf,
    device_id: DeviceId,
    secrets: &DeviceSecrets,
) -> Result<(Profile, Option<String>), Error> {
    if secrets.endpoint.starts_with("http://") || secrets.endpoint.starts_with("https://") {
        let access: GrantAccess =
            serde_json::from_str(&secrets.bucket_credential).map_err(|_| Error::Grant)?;
        let limited = access_json(&access.access_key_id, &access.secret_access_key)?;
        let profile = Profile {
            folders: vec![first_folder(folder)],
            repository: config_dir.join("object-store"),
            device_id,
            object_store: Some(ObjectStore {
                bucket: access.bucket,
                endpoint: secrets.endpoint.clone(),
                region: access.region,
                prefix: access.prefix,
            }),
            kind: StorageKind::S3,
            role: Role::Member,
            name: crate::profile::computer_name(),
        };
        return Ok((profile, Some(limited)));
    }
    if secrets.endpoint.is_empty() || secrets.device_key_password.is_empty() {
        return Err(Error::Grant);
    }
    let profile = Profile {
        folders: vec![first_folder(folder)],
        repository: PathBuf::from(&secrets.endpoint),
        device_id,
        object_store: None,
        kind: StorageKind::Directory,
        role: Role::Member,
        name: crate::profile::computer_name(),
    };
    Ok((profile, None))
}

fn location_from(profile: &Profile, limited: Option<&str>) -> Result<Location, Error> {
    let Some(object_store) = &profile.object_store else {
        return Ok(Location::Directory(profile.repository.clone()));
    };
    let Some(limited) = limited else {
        return Err(Error::Grant);
    };
    let access: AccessKey = serde_json::from_str(limited).map_err(|_| Error::Grant)?;
    let s3 = S3Store::new(
        object_store.bucket.clone(),
        object_store.endpoint.clone(),
        object_store.region.clone(),
        object_store.prefix.clone(),
        access.access_key_id,
        access.secret_access_key,
    )?;
    Ok(Location::S3(s3))
}

fn grant_endpoint(profile: &Profile) -> String {
    if let Some(store) = &profile.object_store {
        return store.endpoint.clone();
    }
    profile.repository.display().to_string()
}

/// Credential placed in the grant. A directory keeps the stored text. An object
/// store adds the bucket coordinates to the phone access key.
pub fn phone_grant_secret(
    object_store: Option<&ObjectStore>,
    phone_secret: &str,
) -> Result<String, Error> {
    if phone_secret.is_empty() {
        return Err(Error::PhoneCredential);
    }
    let Some(object_store) = object_store else {
        return Ok(phone_secret.to_string());
    };
    let access: AccessKey =
        serde_json::from_str(phone_secret).map_err(|_| Error::PhoneCredential)?;
    if access.access_key_id.is_empty() || access.secret_access_key.is_empty() {
        return Err(Error::PhoneCredential);
    }
    let body = serde_json::json!({
        "access_key_id": access.access_key_id,
        "secret_access_key": access.secret_access_key,
        "bucket": object_store.bucket,
        "region": object_store.region,
        "prefix": object_store.prefix,
    });
    serde_json::to_string(&body).map_err(|_| Error::PhoneCredential)
}

#[derive(Clone, Deserialize)]
struct AccessKey {
    access_key_id: String,
    secret_access_key: String,
    /// Not in the stored document: filled from the keystore on R2.
    #[serde(skip)]
    cloudflare_token: String,
}

impl Desktop {
    fn open_location(&self, store: &dyn SecretStore) -> Result<Location, Error> {
        let Some(profile) = self.profile.as_ref() else {
            return Err(Error::Profile);
        };
        if profile.kind == StorageKind::GoogleDrive {
            let registration = crate::google::Registration::load(&self.google_client_file())
                .ok_or(Error::MissingSecret)?;
            let token = store
                .get(Account::GoogleRefreshToken)?
                .ok_or(Error::MissingSecret)?;
            return Ok(registration.location(&token));
        }
        let Some(object_store) = profile.object_store.as_ref() else {
            return Ok(Location::Directory(profile.repository.clone()));
        };
        let Some(maintenance) = store.get(Account::BucketCredential)? else {
            return Err(Error::MissingSecret);
        };
        let access: AccessKey =
            serde_json::from_str(&maintenance).map_err(|_| Error::MissingSecret)?;
        if access.access_key_id.is_empty() || access.secret_access_key.is_empty() {
            return Err(Error::MissingSecret);
        }
        let s3 = S3Store::new(
            object_store.bucket.clone(),
            object_store.endpoint.clone(),
            object_store.region.clone(),
            object_store.prefix.clone(),
            access.access_key_id,
            access.secret_access_key,
        )?;
        Ok(Location::S3(s3))
    }

    fn object_protection(&self, store: &dyn SecretStore) -> Result<SetupCheck, Error> {
        let Some(profile) = self.profile.as_ref() else {
            return Err(Error::Profile);
        };
        let Some(object_store) = profile.object_store.as_ref() else {
            return check_setup(StorageKind::Directory, None, false).map_err(Error::from);
        };
        // A device that joined holds the limited key, which may not read the bucket's
        // settings. The main device checked them and warns; this one just syncs.
        if profile.role == Role::Member {
            return Ok(SetupCheck::Ready);
        }
        let Some(maintenance) = store.get(Account::BucketCredential)? else {
            return Err(Error::MissingSecret);
        };
        let access: AccessKey =
            serde_json::from_str(&maintenance).map_err(|_| Error::MissingSecret)?;
        let probed = satchel_core::probe_storage(
            profile.kind,
            &object_store.endpoint,
            &object_store.bucket,
            &object_store.region,
            &access.access_key_id,
            &access.secret_access_key,
        )?;
        check_setup(
            profile.kind,
            probed.versioning,
            probed.lifecycle_deletes_objects,
        )
        .map_err(Error::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconnecting_to_drive_uses_a_revocable_device_key() {
        let root = tempfile::tempdir().expect("workspace");
        let repository = root.path().join("repository");
        let folder = root.path().join("files");
        std::fs::create_dir_all(&repository).unwrap();
        std::fs::create_dir_all(&folder).unwrap();
        let location = || Location::Directory(repository.clone());
        let creator_store = crate::MemoryStore::default();
        let mut creator = Desktop::open(root.path().join("creator")).unwrap();
        let recovery = creator
            .connect_drive(&creator_store, folder.clone(), location(), "test-token", "")
            .unwrap()
            .recovery_password;
        std::fs::write(
            folder.join("example.txt"),
            "bytes from the original computer",
        )
        .unwrap();
        satchel_core::sync_folder(
            &location(),
            &recovery,
            &creator.profile().unwrap().device_id,
            &folder,
        )
        .unwrap();
        drop(creator);
        let other_folder = root.path().join("other-files");
        std::fs::create_dir(&other_folder).unwrap();
        let store = crate::MemoryStore::default();
        let mut second = Desktop::open(root.path().join("second")).unwrap();
        assert!(
            second
                .connect_drive(&store, folder.clone(), location(), "another-token", "wrong")
                .is_err()
        );
        assert!(store.get(Account::GoogleRefreshToken).unwrap().is_none());
        let typed = recovery.split_whitespace().collect::<Vec<_>>().join("  ");
        second
            .connect_drive(
                &store,
                other_folder.clone(),
                location(),
                "another-token",
                &typed.to_uppercase(),
            )
            .unwrap();
        assert_eq!(second.profile().unwrap().role, Role::Member);
        assert!(store.get(Account::RecoveryPassword).unwrap().is_none());
        let password = store.get(Account::DeviceKeyPassword).unwrap().unwrap();
        assert!(satchel_core::verify_recovery_password(&location(), &password).is_err());
        assert!(password != recovery);
        let profile = std::fs::read_to_string(root.path().join("second/profile.json")).unwrap();
        assert!(!profile.contains(&recovery));
        satchel_core::sync_folder(
            &location(),
            &password,
            &second.profile().unwrap().device_id,
            &other_folder,
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(other_folder.join("example.txt")).unwrap(),
            "bytes from the original computer"
        );
    }

    #[test]
    fn the_clock_is_local_and_shows_the_date_only_for_an_earlier_day() {
        let sao_paulo = TimeZone::fixed(jiff::tz::offset(-3));
        // 2023-11-14 22:13:20 UTC is 19:13 in São Paulo, the same day.
        let synced = 1_700_000_000;
        assert_eq!(clock_label(synced, synced + 60, &sao_paulo), "19:13");
        assert_eq!(clock_label(synced, synced + 60, &TimeZone::UTC), "22:13");
        // Two hours later it is past midnight in UTC and still the 14th in São Paulo.
        let later = synced + 2 * 3600;
        assert_eq!(clock_label(synced, later, &sao_paulo), "19:13");
        assert_eq!(
            clock_label(synced, later, &TimeZone::UTC),
            "2023-11-14 22:13"
        );
    }

    #[test]
    fn a_failed_sync_names_what_to_check_without_the_error_text() {
        assert_eq!(
            failure_hint(&Error::Store { kind: "locked" }),
            FailureHint::Keystore
        );
        assert_eq!(failure_hint(&Error::MissingSecret), FailureHint::Keystore);
        assert_eq!(
            failure_hint(&Error::Device(satchel_core::Error::Repository {
                message: "connection refused".to_string()
            })),
            FailureHint::Storage
        );
        assert_eq!(
            failure_hint(&Error::Device(satchel_core::Error::FolderUnavailable)),
            FailureHint::Folder
        );
        assert_eq!(failure_hint(&Error::Profile), FailureHint::Other);
    }

    #[test]
    fn ids_are_grouped_for_reading() {
        assert_eq!(grouped("0123456789ab", 4), "0123 4567 89ab");
        assert_eq!(grouped("01234", 4), "0123 4");
        assert_eq!(grouped("", 4), "");
    }
}
