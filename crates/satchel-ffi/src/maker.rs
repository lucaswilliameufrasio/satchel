//! A phone that creates the repository, and a phone that shows the invite.
//!
//! The creator keeps the recovery password and the maintenance credential in
//! its grant file. Another device never receives them: a joining device gets
//! its own key and the limited credential. Which device creates is decided by
//! the person, not by the operating system.

use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use satchel_core::{
    DeviceId, Location, StorageKind, StorageSetup, change_recovery_password, create_repository,
    generate_recovery_password, list_other_device_keys, provision_device_key, remove_device_key,
};
use satchel_pair::{
    ApprovalRequest, Decision, DeviceSecrets, Invite, ListenConfig, PairingSession,
};
use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

use crate::{CatalogFailure, GrantSpec, open_grant, read_grant};

#[cfg(test)]
#[path = "../../satchel-core/tests/support/floci.rs"]
mod floci_support;

const LOCAL_FOLDER: &str = "local-folder";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateSpec {
    #[serde(default)]
    access_token: String,
    #[serde(default)]
    recovery_password: Option<String>,
    kind: String,
    #[serde(default)]
    directory: String,
    #[serde(default)]
    endpoint: String,
    #[serde(default)]
    bucket: String,
    #[serde(default)]
    region: String,
    #[serde(default)]
    prefix: String,
    #[serde(default)]
    access_key_id: String,
    #[serde(default)]
    secret_access_key: String,
    #[serde(default)]
    device_access_key_id: String,
    #[serde(default)]
    device_secret_access_key: String,
    /// Opaque id this phone already uses. Generated when absent.
    #[serde(default)]
    device_id: String,
    /// R2 only, optional: a Cloudflare token that may create tokens, for one key per device.
    #[serde(default)]
    cloudflare_token: String,
}

/// The typed secrets do not outlive the call that used them.
impl Drop for CreateSpec {
    fn drop(&mut self) {
        self.recovery_password.zeroize();
        self.access_token.zeroize();
        self.secret_access_key.zeroize();
        self.device_secret_access_key.zeroize();
        self.access_key_id.zeroize();
        self.device_access_key_id.zeroize();
        self.cloudflare_token.zeroize();
    }
}

#[derive(Serialize)]
struct CreatorGrant<'a> {
    endpoint: &'a str,
    bucket_credential: &'a str,
    device_key_password: &'a str,
    device_id: &'a str,
    work: &'a str,
    role: &'a str,
    limited_credential: &'a str,
    kind: &'a str,
    #[serde(skip_serializing_if = "str::is_empty")]
    cloudflare_token: &'a str,
}

fn access_doc(setup: &StorageSetup, key: &str, secret: &str) -> Result<String, CatalogFailure> {
    serde_json::to_string(&serde_json::json!({
        "access_key_id": key,
        "secret_access_key": secret,
        "bucket": setup.bucket,
        "region": setup.region,
        "prefix": setup.prefix,
    }))
    .map_err(|_| CatalogFailure)
}

static LAST_FAILURE: Mutex<&'static str> = Mutex::new("");

fn fail(reason: &'static str) -> CatalogFailure {
    *LAST_FAILURE.lock().unwrap_or_else(|p| p.into_inner()) = reason;
    CatalogFailure
}

/// Why the last `create_phone_repository` was refused. Never carries a field value.
pub(crate) fn last_failure() -> String {
    LAST_FAILURE
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .to_string()
}

/// Create the repository and return `recovery password\ngrant JSON`.
///
/// The caller keeps the grant in the system keystore; this function writes nothing
/// but the repository. S3, R2, and B2 are probed first; versioning off or a lifecycle
/// rule that deletes objects refuses the setup before anything is written.
pub(crate) fn create_phone_repository(
    spec_json: &str,
    work: &Path,
) -> Result<String, CatalogFailure> {
    *LAST_FAILURE.lock().unwrap_or_else(|p| p.into_inner()) = "";
    let spec: CreateSpec = serde_json::from_str(spec_json).map_err(|_| fail("fields"))?;
    if spec.kind == "gdrive" {
        let location = crate::phone_drive_location(&spec.access_token)?;
        let device = DeviceId::parse(&spec.device_id).map_err(|_| fail("fields"))?;
        let exists = location.config_present().map_err(|_| fail("unreachable"))?;
        let (role, password, recovery) = match (exists, &spec.recovery_password) {
            (true, Some(input)) => {
                let recovery = satchel_core::normalize_recovery_password(input)
                    .map_err(|_| fail("recovery_format"))?;
                satchel_core::verify_recovery_password(&location, &recovery)
                    .map_err(|_| fail("recovery"))?;
                let member = provision_device_key(&location, &recovery, &device)
                    .map_err(|_| fail("unreachable"))?;
                ("member", member.device_key_password, String::new())
            }
            (false, None) => {
                let password = generate_recovery_password();
                satchel_core::init(&location, &password, &device)
                    .map_err(|_| fail("unreachable"))?;
                ("maintainer", password.clone(), password)
            }
            (true, None) => return Err(fail("drive_exists")),
            (false, Some(_)) => return Err(fail("drive_missing")),
        };
        // The token comes from this device's Google account. Never issue it
        // in an invite; the platform replaces it when it expires.
        let grant = serde_json::to_string(&CreatorGrant {
            endpoint: "gdrive",
            bucket_credential: &spec.access_token,
            device_key_password: &password,
            device_id: device.as_str(),
            work: work.to_str().ok_or_else(|| fail("fields"))?,
            role,
            limited_credential: "",
            kind: "gdrive",
            cloudflare_token: "",
        })
        .map_err(|_| fail("fields"))?;
        return Ok(format!("{recovery}\n{grant}"));
    }
    let kind = match spec.kind.as_str() {
        "folder" => StorageKind::Directory,
        "s3" => StorageKind::S3,
        "r2" => StorageKind::R2,
        "b2" => StorageKind::B2,
        _ => return Err(fail("fields")),
    };
    let mut setup = StorageSetup::directory(&spec.directory);
    setup.kind = kind;
    let (endpoint, maintenance, limited);
    if setup.is_object_store() {
        setup.endpoint = spec.endpoint.clone();
        setup.bucket = spec.bucket.clone();
        setup.region = spec.region.clone();
        setup.prefix = spec.prefix.clone();
        setup.access_key_id = spec.access_key_id.clone();
        setup.secret_access_key = spec.secret_access_key.clone();
        if spec.recovery_password.is_none()
            && (spec.device_access_key_id.is_empty()
                || spec.device_secret_access_key.is_empty()
                || spec.device_access_key_id == spec.access_key_id)
        {
            return Err(fail("fields"));
        }
        setup.location().map_err(|_| fail("fields"))?;
        endpoint = spec.endpoint.clone();
        maintenance = access_doc(&setup, &spec.access_key_id, &spec.secret_access_key)?;
        limited = if spec.recovery_password.is_some() {
            String::new()
        } else {
            access_doc(
                &setup,
                &spec.device_access_key_id,
                &spec.device_secret_access_key,
            )?
        };
    } else {
        if spec.directory.is_empty() {
            return Err(fail("fields"));
        }
        endpoint = spec.directory.clone();
        maintenance = LOCAL_FOLDER.to_string();
        limited = LOCAL_FOLDER.to_string();
    }
    let device_id = if spec.device_id.is_empty() {
        DeviceId::generate()
    } else {
        DeviceId::parse(&spec.device_id).map_err(|_| fail("fields"))?
    };
    let password = match &spec.recovery_password {
        Some(input) => {
            let password = satchel_core::normalize_recovery_password(input)
                .map_err(|_| fail("recovery_format"))?;
            let location = setup.location().map_err(|_| fail("fields"))?;
            satchel_core::verify_recovery_password(&location, &password)
                .map_err(|_| fail("recovery"))?;
            password
        }
        None => generate_recovery_password(),
    };
    let work_text = work.to_str().ok_or_else(|| fail("fields"))?;
    let body = serde_json::to_string(&CreatorGrant {
        endpoint: &endpoint,
        bucket_credential: &maintenance,
        device_key_password: &password,
        device_id: device_id.as_str(),
        work: work_text,
        role: "maintainer",
        limited_credential: &limited,
        kind: match kind {
            StorageKind::S3 => "s3",
            StorageKind::R2 => "r2",
            StorageKind::B2 => "b2",
            _ => "folder",
        },
        cloudflare_token: if kind == StorageKind::R2 {
            &spec.cloudflare_token
        } else {
            ""
        },
    })
    .map_err(|_| fail("fields"))?;
    if spec.recovery_password.is_none()
        && let Err(err) = create_repository(&setup, &device_id, &password)
    {
        return Err(fail(match err {
            satchel_core::Error::ObjectProtection => "protection",
            satchel_core::Error::ProbeDenied => "denied",
            satchel_core::Error::RepositoryExists => "exists",
            satchel_core::Error::EmptyField { .. } => "fields",
            _ => "unreachable",
        }));
    }
    Ok(format!("{password}\n{body}"))
}

/// True when the grant file belongs to the device that created the repository.
pub(crate) fn is_maintainer(grant_path: &Path) -> bool {
    match read_grant(grant_path) {
        Ok(spec) => spec.role == "maintainer",
        Err(_) => false,
    }
}

/// Elevate an already paired phone without contacting the first device.
/// Never pass on this member's bucket key: the new administrator may only
/// enroll a device if the provider issues a separate key for it.
pub(crate) fn authorize_phone(
    grant: &str,
    recovery: &str,
    key: &str,
    secret: &str,
    cloudflare: &str,
) -> Result<String, CatalogFailure> {
    let member = read_grant(Path::new(grant))?;
    let recovery =
        satchel_core::normalize_recovery_password(recovery).map_err(|_| CatalogFailure)?;
    if member.endpoint == "gdrive" {
        let location = open_grant(&member)?;
        satchel_core::verify_recovery_password(&location, &recovery).map_err(|_| CatalogFailure)?;
        let mut promoted: serde_json::Value =
            serde_json::from_str(&grant_text(grant)?).map_err(|_| CatalogFailure)?;
        promoted["role"] = "maintainer".into();
        promoted["device_key_password"] = recovery.into();
        return Ok(promoted.to_string());
    }
    if recovery.is_empty()
        || member.device_key_password == recovery
        || key.is_empty()
        || secret.is_empty()
    {
        return Err(CatalogFailure);
    }
    let current = open_grant(&member)?;
    satchel_core::verify_recovery_password(&current, &recovery).map_err(|_| CatalogFailure)?;
    let mut coordinates: serde_json::Value =
        serde_json::from_str(&member.bucket_credential).map_err(|_| CatalogFailure)?;
    if coordinates["access_key_id"] == key || !coordinates["bucket"].is_string() {
        return Err(CatalogFailure);
    }
    coordinates["access_key_id"] = key.into();
    coordinates["secret_access_key"] = secret.into();
    let origin = member.endpoint.split('/').nth(2).unwrap_or("");
    let kind = if origin.ends_with(".r2.cloudflarestorage.com") {
        if cloudflare.is_empty() {
            return Err(CatalogFailure);
        }
        "r2"
    } else if origin.ends_with(".backblazeb2.com") {
        "b2"
    } else {
        "s3"
    };
    let promoted = serde_json::to_string(&CreatorGrant {
        endpoint: &member.endpoint,
        bucket_credential: &coordinates.to_string(),
        device_key_password: &recovery,
        device_id: &member.device_id,
        work: &member.work,
        role: "maintainer",
        limited_credential: "",
        kind,
        cloudflare_token: cloudflare,
    })
    .map_err(|_| CatalogFailure)?;
    if !grant_opens(&promoted) {
        return Err(CatalogFailure);
    }
    Ok(promoted)
}

fn grant_text(grant: &str) -> Result<String, CatalogFailure> {
    if grant.trim_start().starts_with('{') {
        return Ok(grant.to_string());
    }
    std::fs::read_to_string(grant).map_err(|_| CatalogFailure)
}

/// First half of changing the recovery password: `new password\nnew grant JSON`.
///
/// Nothing in the repository changes. The caller seals the new grant as pending
/// before calling [`recovery_commit`], so a crash in between never leaves the
/// device without a password that opens the repository.
pub(crate) fn recovery_prepare(grant: &str) -> Result<String, CatalogFailure> {
    let spec = read_grant(Path::new(grant))?;
    if spec.role != "maintainer" {
        return Err(CatalogFailure);
    }
    let mut value: serde_json::Value =
        serde_json::from_str(&grant_text(grant)?).map_err(|_| CatalogFailure)?;
    let fresh = generate_recovery_password();
    value["device_key_password"] = serde_json::Value::String(fresh.clone());
    let body = serde_json::to_string(&value).map_err(|_| CatalogFailure)?;
    Ok(format!("{fresh}\n{body}"))
}

/// Second half: replace the key file that `old` opens with one `new` opens.
/// Both grants must be this maintainer's, for the same repository and device.
pub(crate) fn recovery_commit(old: &str, new: &str) -> Result<(), CatalogFailure> {
    let before = read_grant(Path::new(old))?;
    let after = read_grant(Path::new(new))?;
    if before.role != "maintainer"
        || after.role != "maintainer"
        || before.device_id != after.device_id
        || before.endpoint != after.endpoint
        || before.bucket_credential != after.bucket_credential
    {
        return Err(CatalogFailure);
    }
    let location = open_grant(&before)?;
    change_recovery_password(
        &location,
        &before.device_key_password,
        &after.device_key_password,
    )
    .map(|_| ())
    .map_err(|_| CatalogFailure)
}

/// True when the grant's password opens the repository. Used on launch to settle
/// a change that stopped between [`recovery_prepare`] and the end of [`recovery_commit`].
pub(crate) fn grant_opens(grant: &str) -> bool {
    let Ok(spec) = read_grant(Path::new(grant)) else {
        return false;
    };
    let (Ok(location), Ok(device)) = (open_grant(&spec), DeviceId::parse(&spec.device_id)) else {
        return false;
    };
    list_other_device_keys(&location, &spec.device_key_password, &device).is_ok()
}

struct Holding {
    session: PairingSession,
    pending: Option<ApprovalRequest>,
}

static HOLDING: Mutex<Option<Holding>> = Mutex::new(None);

fn holding() -> MutexGuard<'static, Option<Holding>> {
    match HOLDING.lock() {
        Ok(guard) => guard,
        Err(poison) => poison.into_inner(),
    }
}

#[derive(Serialize)]
struct OfferJson<'a> {
    code: &'a str,
    address: String,
    fingerprint: &'a str,
    invite: &'a str,
}

/// Start showing the invite. `bind` is `ip:port`, or empty to pick the mesh or LAN address.
pub(crate) fn hold_start(
    grant_path: &Path,
    bind: &str,
    timeout: std::time::Duration,
) -> Result<String, CatalogFailure> {
    let spec = read_grant(grant_path)?;
    if spec.role != "maintainer" || spec.kind == "gdrive" {
        return Err(CatalogFailure);
    }
    let bind: SocketAddr = if bind.is_empty() {
        let ip = satchel_pair::preferred_bind_ip().ok_or(CatalogFailure)?;
        SocketAddr::new(ip, 0)
    } else {
        bind.parse().map_err(|_| CatalogFailure)?
    };
    let mut guard = holding();
    if guard.is_some() {
        return Err(CatalogFailure);
    }
    let session = PairingSession::listen(ListenConfig {
        bind,
        timeout,
        advertise: false,
    })
    .map_err(|_| CatalogFailure)?;
    let offer = session.offer();
    let json = serde_json::to_string(&OfferJson {
        code: &offer.code,
        address: offer.address.to_string(),
        fingerprint: &offer.fingerprint,
        invite: &offer.invite,
    })
    .map_err(|_| CatalogFailure)?;
    *guard = Some(Holding {
        session,
        pending: None,
    });
    Ok(json)
}

#[derive(Serialize)]
struct ApprovalJson<'a> {
    #[serde(rename = "deviceName")]
    device_name: &'a str,
    os: &'a str,
    #[serde(rename = "peerAddress")]
    peer_address: String,
    code: &'a str,
}

/// The approval to show, once the other device passed the code check. Empty until then.
pub(crate) fn hold_poll() -> Result<String, CatalogFailure> {
    let mut guard = holding();
    let Some(held) = guard.as_mut() else {
        return Err(CatalogFailure);
    };
    if held.pending.is_none() {
        match held.session.try_approval() {
            Ok(request) => held.pending = request,
            Err(_) => {
                guard.take();
                return Err(CatalogFailure);
            }
        }
    }
    let Some(pending) = held.pending.as_ref() else {
        return Ok(String::new());
    };
    serde_json::to_string(&ApprovalJson {
        device_name: &pending.device_name,
        os: &pending.os,
        peer_address: pending.peer_address.to_string(),
        code: &pending.code,
    })
    .map_err(|_| CatalogFailure)
}

/// Approve or deny the approval on screen, then stop listening.
///
/// Approving writes a key for the other device's opaque id, wrapped by a new
/// password, and sends that password and the limited credential. The recovery
/// password and the maintenance credential stay in `grant_path`.
pub(crate) fn hold_decide(grant_path: &Path, approve: bool) -> Result<(), CatalogFailure> {
    let mut guard = holding();
    let Some(held) = guard.take() else {
        return Err(CatalogFailure);
    };
    let Some(pending) = held.pending else {
        return Err(CatalogFailure);
    };
    if !approve {
        return held
            .session
            .decide(Decision::Deny)
            .map_err(|_| CatalogFailure);
    }
    let spec = read_grant(grant_path)?;
    if spec.role != "maintainer" {
        let _ = held.session.decide(Decision::Deny);
        return Err(CatalogFailure);
    }
    let result = approve_with(&spec, &pending, &held.session);
    if result.is_err() {
        let _ = held.session.decide(Decision::Deny);
    }
    result
}

fn approve_with(
    spec: &GrantSpec,
    pending: &ApprovalRequest,
    session: &PairingSession,
) -> Result<(), CatalogFailure> {
    let location: Location = open_grant(spec)?;
    let other = DeviceId::parse(&pending.device_id).map_err(|_| CatalogFailure)?;
    let provisioned = provision_device_key(&location, &spec.device_key_password, &other)
        .map_err(|_| CatalogFailure)?;
    // On S3 the other device gets a bucket key of its own, so removing it later cuts the
    // bucket too. Without IAM rights, or on R2, B2 and a local folder, it gets the shared key.
    let own = own_bucket_key(spec, &other);
    let bucket_credential = match &own {
        Some((credential, _)) => credential.clone(),
        None if spec.limited_credential.is_empty() => {
            let _ = remove_device_key(&location, &spec.device_key_password, &provisioned.key_id);
            return Err(CatalogFailure);
        }
        None => spec.limited_credential.clone(),
    };
    let secrets = DeviceSecrets {
        endpoint: spec.endpoint.clone(),
        bucket_credential,
        device_key_password: provisioned.device_key_password,
    };
    if session.decide(Decision::Approve(secrets)).is_err() {
        let _ = remove_device_key(&location, &spec.device_key_password, &provisioned.key_id);
        if let Some((_, user)) = own
            && let Some(maintenance) = maintenance_of(spec)
        {
            let _ = satchel_core::own_key_revoke(
                maintenance.kind,
                &maintenance.admin(&spec.endpoint),
                &user,
            );
        }
        return Err(CatalogFailure);
    }
    Ok(())
}

/// The maintenance key in a main phone's grant.
struct Maintenance {
    kind: StorageKind,
    cloudflare_token: String,
    access_key_id: String,
    secret_access_key: String,
    bucket: String,
    region: String,
    prefix: String,
}

impl Maintenance {
    fn admin<'a>(&'a self, endpoint: &'a str) -> satchel_core::KeyAdmin<'a> {
        satchel_core::KeyAdmin {
            s3_endpoint: endpoint,
            access_key_id: &self.access_key_id,
            secret_access_key: &self.secret_access_key,
            cloudflare_token: &self.cloudflare_token,
        }
    }
}

fn maintenance_of(spec: &GrantSpec) -> Option<Maintenance> {
    // S3 has IAM and B2 application keys; R2, a folder and a grant from before `kind`
    // keep the shared device key.
    let kind = match spec.kind.as_str() {
        "s3" => StorageKind::S3,
        "b2" => StorageKind::B2,
        "r2" if !spec.cloudflare_token.is_empty() => StorageKind::R2,
        _ => return None,
    };
    if spec.bucket_credential == LOCAL_FOLDER {
        return None;
    }
    let doc: serde_json::Value = serde_json::from_str(&spec.bucket_credential).ok()?;
    let text = |name: &str| {
        doc.get(name)
            .and_then(|value| value.as_str())
            .unwrap_or("")
            .to_string()
    };
    let maintenance = Maintenance {
        kind,
        cloudflare_token: spec.cloudflare_token.clone(),
        access_key_id: text("access_key_id"),
        secret_access_key: text("secret_access_key"),
        bucket: text("bucket"),
        region: text("region"),
        prefix: text("prefix"),
    };
    if maintenance.access_key_id.is_empty() || maintenance.bucket.is_empty() {
        return None;
    }
    Some(maintenance)
}

/// Only keys in the current administrator's removable list can be revoked.
/// With no key selected this is a read-only list operation.
pub(crate) fn manage_devices(grant: &str, remove: &str) -> Result<String, CatalogFailure> {
    let spec = read_grant(Path::new(grant))?;
    if spec.role != "maintainer" {
        return Err(CatalogFailure);
    }
    let location = open_grant(&spec)?;
    let holder = DeviceId::parse(&spec.device_id).map_err(|_| CatalogFailure)?;
    let mut keys = list_other_device_keys(&location, &spec.device_key_password, &holder)
        .map_err(|_| CatalogFailure)?;
    if !remove.is_empty() {
        let key = keys
            .iter()
            .find(|key| key.key_id == remove)
            .ok_or(CatalogFailure)?;
        if let Some(maintenance) = maintenance_of(&spec) {
            let user = satchel_core::device_key_user(
                &maintenance.bucket,
                &maintenance.prefix,
                key.device_id.as_str(),
            )
            .map_err(|_| CatalogFailure)?;
            if let Some(result) = satchel_core::own_key_revoke(
                maintenance.kind,
                &maintenance.admin(&spec.endpoint),
                &user,
            ) {
                result.map_err(|_| CatalogFailure)?;
            }
        }
        remove_device_key(&location, &spec.device_key_password, remove)
            .map_err(|_| CatalogFailure)?;
        keys.retain(|key| key.key_id != remove);
    }
    let devices =
        satchel_core::devices(&location, &spec.device_key_password).map_err(|_| CatalogFailure)?;
    let rows: Vec<_> = keys
        .into_iter()
        .map(|key| {
            let id = key.device_id.as_str();
            let name = devices
                .iter()
                .find(|card| card.id == id)
                .and_then(|card| card.name.as_deref())
                .unwrap_or(id);
            serde_json::json!({"key":key.key_id,"name":name,"id":id})
        })
        .collect();
    serde_json::to_string(&rows).map_err(|_| CatalogFailure)
}

/// A new bucket key for `other`, as the grant's credential document, and its IAM user.
fn own_bucket_key(spec: &GrantSpec, other: &DeviceId) -> Option<(String, String)> {
    let maintenance = maintenance_of(spec)?;
    let issued = satchel_core::own_key_issue(
        maintenance.kind,
        &maintenance.admin(&spec.endpoint),
        &maintenance.bucket,
        &maintenance.prefix,
        other.as_str(),
    )?
    .ok()?;
    let credential = serde_json::to_string(&serde_json::json!({
        "access_key_id": issued.access_key_id,
        "secret_access_key": issued.secret_access_key,
        "bucket": maintenance.bucket,
        "region": maintenance.region,
        "prefix": maintenance.prefix,
    }))
    .ok()?;
    Some((credential, issued.user_name))
}

/// Stop listening without a decision.
pub(crate) fn hold_close() {
    holding().take();
}

/// PNG of the QR for an invite the phone shows.
pub(crate) fn invite_png(invite: &str) -> Result<Vec<u8>, CatalogFailure> {
    let invite = Invite::decode(invite).map_err(|_| CatalogFailure)?;
    satchel_pair::invite_qr_png(&invite).map_err(|_| CatalogFailure)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::Mutex;
    use std::thread;
    use std::time::{Duration, Instant};

    use super::*;
    use crate::{assemble_grant_json, catalog_grant, join_pairing};

    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

    struct Temp(PathBuf);

    impl Temp {
        fn new(tag: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "satchel-maker-{tag}-{}-{}",
                std::process::id(),
                DeviceId::generate().as_str()
            ));
            fs::create_dir_all(&path).expect("temp");
            Self(path)
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn folder_spec(root: &Path) -> String {
        serde_json::json!({
            "kind": "folder",
            "directory": root.join("repository").to_str().expect("path"),
        })
        .to_string()
    }

    /// `(recovery password, grant JSON)` from a fresh folder repository.
    fn made(root: &Path) -> (String, String) {
        let created =
            create_phone_repository(&folder_spec(root), &root.join("work")).expect("create");
        let (password, grant) = created.split_once('\n').expect("two parts");
        (password.to_string(), grant.to_string())
    }

    fn key_files(root: &Path) -> Vec<String> {
        let mut texts = Vec::new();
        for entry in fs::read_dir(root.join("repository/keys")).expect("keys") {
            texts.push(fs::read_to_string(entry.expect("entry").path()).expect("key"));
        }
        texts
    }

    #[test]
    fn phone_creates_a_folder_repository_and_keeps_the_password_out_of_the_invite() {
        let _guard = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
        let root = Temp::new("hold");
        let (password, grant_text) = made(&root.0);
        let grant = Path::new(&grant_text);
        assert_eq!(password.split_whitespace().count(), 24);
        assert!(
            !root.0.join("grant.json").exists(),
            "nothing is written to disk"
        );
        assert!(is_maintainer(grant));
        assert_eq!(catalog_grant(grant).expect("catalog"), "[]");
        assert!(create_phone_repository(&folder_spec(&root.0), &root.0.join("w")).is_err());
        assert_eq!(last_failure(), "exists");

        let offer = hold_start(grant, "127.0.0.1:0", Duration::from_secs(60)).expect("start");
        let offer: serde_json::Value = serde_json::from_str(&offer).expect("offer json");
        assert!(!offer.to_string().contains(&password));
        let address = offer["address"].as_str().expect("address").to_string();
        let code = offer["code"].as_str().expect("code").to_string();
        let fingerprint = offer["fingerprint"].as_str().expect("fp").to_string();
        let png = invite_png(offer["invite"].as_str().expect("invite")).expect("png");
        assert!(png.starts_with(b"\x89PNG"));

        let other = DeviceId::generate();
        let other_text = other.as_str().to_string();
        let joiner = thread::spawn(move || {
            join_pairing(
                &address,
                &code,
                &fingerprint,
                "Tablet",
                "android",
                &other_text,
                Duration::from_secs(60),
            )
        });
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut shown = String::new();
        while shown.is_empty() && Instant::now() < deadline {
            shown = hold_poll().expect("poll");
            thread::sleep(Duration::from_millis(20));
        }
        assert!(shown.contains("Tablet"));
        assert!(!shown.contains(&password));
        hold_decide(grant, true).expect("approve");
        let joined = joiner.join().expect("thread").expect("joined");
        assert!(!joined.contains(&password));
        assert!(!joined.contains("recovery"));
        let member = root.0.join("member-grant.json");
        let stored = assemble_grant_json(
            &joined,
            other.as_str(),
            root.0.join("member-work").to_str().expect("work"),
        )
        .expect("assemble");
        fs::write(&member, stored).expect("write member");
        assert_eq!(catalog_grant(&member).expect("member opens"), "[]");
        assert!(!is_maintainer(&member));
        assert!(hold_start(&member, "127.0.0.1:0", Duration::from_secs(5)).is_err());

        let keys = key_files(&root.0);
        assert_eq!(keys.len(), 2);
        for text in &keys {
            assert!(!text.contains("created"));
        }
        // The session ended with the decision.
        assert!(hold_poll().is_err());
    }

    #[test]
    fn two_phones_sync_their_folders_through_the_c_entry_point() {
        use std::ffi::{CStr, CString};

        let _guard = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
        let root = Temp::new("folder");
        let (password, maker_grant) = made(&root.0);
        let spec = read_grant(Path::new(&maker_grant)).expect("spec");
        let location = open_grant(&spec).expect("location");
        let other = DeviceId::generate();
        let provisioned = provision_device_key(&location, &password, &other).expect("device key");
        let mut member: serde_json::Value = serde_json::from_str(&maker_grant).expect("json");
        member["role"] = serde_json::Value::String(String::new());
        member["device_id"] = serde_json::Value::String(other.as_str().to_string());
        member["device_key_password"] =
            serde_json::Value::String(provisioned.device_key_password.clone());
        member["work"] =
            serde_json::Value::String(root.0.join("member-work").to_string_lossy().into_owned());
        let member_grant = member.to_string();

        let maker_folder = root.0.join("maker-folder");
        let member_folder = root.0.join("member-folder");
        fs::create_dir_all(maker_folder.join("trip")).expect("maker folder");
        fs::create_dir_all(&member_folder).expect("member folder");
        fs::write(maker_folder.join("trip/day1.txt"), b"day one").expect("file");

        let round = |grant: &str, folder: &Path, manifest: &str, mark: &str, follow: &str| {
            let c = |text: &str| CString::new(text).expect("c string");
            let (grant, folder) = (c(grant), c(folder.to_str().expect("utf-8")));
            let manifest = c(root.0.join(manifest).to_str().expect("utf-8"));
            let (mark, follow, name, os) = (c(mark), c(follow), c("Phone"), c("android"));
            let raw = crate::ios::satchel_sync_folder(
                grant.as_ptr(),
                folder.as_ptr(),
                manifest.as_ptr(),
                mark.as_ptr(),
                follow.as_ptr(),
                name.as_ptr(),
                os.as_ptr(),
            );
            assert!(!raw.is_null(), "the round runs");
            // SAFETY: the pointer came from leak_string and is freed right after.
            let text = unsafe { CStr::from_ptr(raw) }
                .to_str()
                .expect("utf-8")
                .to_string();
            crate::ios::satchel_free_string(raw);
            serde_json::from_str::<serde_json::Value>(&text).expect("report")
        };

        let first = round(&maker_grant, &maker_folder, "maker.manifest", "", "");
        assert_eq!(first["status"], "ok");
        assert_eq!(first["imported"], 1);
        assert_eq!(first["quiet"], false);
        let again = round(&maker_grant, &maker_folder, "maker.manifest", "", "");
        assert_eq!(again["quiet"], true, "nothing new: no repository open");

        let unmarked = round(&member_grant, &member_folder, "member.manifest", "", "");
        assert_eq!(unmarked["exported"], 0);
        assert!(
            !member_folder.join("trip/day1.txt").exists(),
            "an unmarked file stays in the catalog"
        );
        let marked = round(
            &member_grant,
            &member_folder,
            "member.manifest",
            "trip/day1.txt",
            "always",
        );
        assert_eq!(marked["exported"], 1);
        assert_eq!(
            fs::read(member_folder.join("trip/day1.txt")).expect("copied"),
            b"day one"
        );

        // The member edits it; the maker's folder follows.
        fs::write(member_folder.join("trip/day1.txt"), b"day one, edited").expect("edit");
        round(&member_grant, &member_folder, "member.manifest", "", "");
        let back = round(&maker_grant, &maker_folder, "maker.manifest", "", "");
        assert_eq!(back["exported"], 1);
        assert_eq!(
            fs::read(maker_folder.join("trip/day1.txt")).expect("maker copy"),
            b"day one, edited"
        );

        // A folder that lists nothing after holding files deletes nothing.
        fs::remove_file(maker_folder.join("trip/day1.txt")).expect("empty");
        let refused = round(&maker_grant, &maker_folder, "maker.manifest", "", "");
        assert_eq!(refused["status"], "unavailable");
        round(&member_grant, &member_folder, "member.manifest", "", "");
        assert!(member_folder.join("trip/day1.txt").exists());
    }

    #[test]
    fn phone_changes_the_recovery_password_in_two_steps_and_devices_keep_opening() {
        let _guard = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
        let root = Temp::new("recovery");
        let (old_password, old_grant) = made(&root.0);
        assert!(grant_opens(&old_grant));

        // Another device with its own key.
        let spec = read_grant(Path::new(&old_grant)).expect("spec");
        let location = open_grant(&spec).expect("location");
        let other = DeviceId::generate();
        let provisioned =
            provision_device_key(&location, &old_password, &other).expect("device key");
        let mut member: serde_json::Value = serde_json::from_str(&old_grant).expect("json");
        member["role"] = serde_json::Value::String(String::new());
        member["device_id"] = serde_json::Value::String(other.as_str().to_string());
        member["device_key_password"] =
            serde_json::Value::String(provisioned.device_key_password.clone());
        let member = member.to_string();
        assert!(grant_opens(&member));
        assert!(
            recovery_prepare(&member).is_err(),
            "only the maintainer prepares"
        );

        let prepared = recovery_prepare(&old_grant).expect("prepare");
        let (new_password, new_grant) = prepared.split_once('\n').expect("two parts");
        assert_eq!(new_password.split_whitespace().count(), 24);
        assert_ne!(new_password, old_password);
        assert!(!grant_opens(new_grant), "prepare changes nothing");
        assert!(grant_opens(&old_grant));
        assert!(recovery_commit(&member, new_grant).is_err());

        recovery_commit(&old_grant, new_grant).expect("commit");
        assert!(grant_opens(new_grant));
        assert!(!grant_opens(&old_grant));
        assert!(grant_opens(&member), "the other device keeps its key");
        assert!(is_maintainer(Path::new(new_grant)));
        assert_eq!(key_files(&root.0).len(), 2);
        for text in key_files(&root.0) {
            assert!(!text.contains("created"));
        }
        // A second commit with the stale grant is refused and changes nothing.
        assert!(recovery_commit(&old_grant, new_grant).is_err());
        assert!(grant_opens(new_grant));
    }

    #[test]
    fn denied_invite_writes_no_key() {
        let _guard = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
        let root = Temp::new("deny");
        let (_, grant_text) = made(&root.0);
        let grant = Path::new(&grant_text);
        let offer = hold_start(grant, "127.0.0.1:0", Duration::from_secs(60)).expect("start");
        let offer: serde_json::Value = serde_json::from_str(&offer).expect("offer json");
        let address = offer["address"].as_str().expect("address").to_string();
        let code = offer["code"].as_str().expect("code").to_string();
        let fingerprint = offer["fingerprint"].as_str().expect("fp").to_string();
        let other = DeviceId::generate().as_str().to_string();
        let joiner = thread::spawn(move || {
            join_pairing(
                &address,
                &code,
                &fingerprint,
                "Tablet",
                "android",
                &other,
                Duration::from_secs(60),
            )
        });
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut shown = String::new();
        while shown.is_empty() && Instant::now() < deadline {
            shown = hold_poll().expect("poll");
            thread::sleep(Duration::from_millis(20));
        }
        hold_decide(grant, false).expect("deny");
        assert!(joiner.join().expect("thread").is_err());
        assert_eq!(key_files(&root.0).len(), 1);
    }

    #[test]
    fn object_storage_needs_a_separate_device_key_and_writes_nothing_otherwise() {
        let root = Temp::new("s3");
        let base = serde_json::json!({
            "kind": "r2",
            "endpoint": "http://127.0.0.1:9",
            "bucket": "b",
            "region": "auto",
            "access_key_id": "maintenance",
            "secret_access_key": "m-secret",
        });
        assert!(create_phone_repository(&base.to_string(), &root.0.join("w")).is_err());
        assert_eq!(last_failure(), "fields");
        let mut same = base.clone();
        same["device_access_key_id"] = "maintenance".into();
        same["device_secret_access_key"] = "x".into();
        assert!(create_phone_repository(&same.to_string(), &root.0.join("w")).is_err());
        // Unreachable bucket: the gate fails and nothing is returned to keep.
        let mut full = base;
        full["device_access_key_id"] = "device".into();
        full["device_secret_access_key"] = "d-secret".into();
        assert!(create_phone_repository(&full.to_string(), &root.0.join("w")).is_err());
        assert_eq!(last_failure(), "unreachable");
    }

    #[test]
    fn phone_creates_on_a_bucket_refuses_an_unprotected_one_and_another_device_joins() {
        use super::floci_support::{ACCESS_KEY, LocalFloci, SECRET_KEY, aws};
        let _guard = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
        let floci = LocalFloci::start();
        let endpoint = floci.endpoint().to_string();
        let bucket = format!("satchel-phone-{}", std::process::id());
        aws(
            &endpoint,
            &["s3api", "create-bucket", "--bucket", bucket.as_str()],
        );
        let root = Temp::new("bucket");
        let spec = serde_json::json!({
            "kind": "b2",
            "endpoint": endpoint,
            "bucket": bucket,
            "region": "us-east-1",
            "prefix": "repo",
            "access_key_id": ACCESS_KEY,
            "secret_access_key": SECRET_KEY,
            "device_access_key_id": "device-key",
            "device_secret_access_key": "device-secret",
        })
        .to_string();

        // Versioning never turned on: refused before anything is written.
        assert!(create_phone_repository(&spec, &root.0.join("work")).is_err());
        assert_eq!(last_failure(), "protection");

        aws(
            &endpoint,
            &[
                "s3api",
                "put-bucket-versioning",
                "--bucket",
                bucket.as_str(),
                "--versioning-configuration",
                "Status=Enabled",
            ],
        );
        let created = create_phone_repository(&spec, &root.0.join("work")).expect("create");
        let (password, grant_text) = created.split_once('\n').expect("two parts");
        let grant = Path::new(grant_text);
        assert!(is_maintainer(grant));
        assert_eq!(catalog_grant(grant).expect("catalog"), "[]");

        let offer = hold_start(grant, "127.0.0.1:0", Duration::from_secs(60)).expect("start");
        let offer: serde_json::Value = serde_json::from_str(&offer).expect("offer");
        let address = offer["address"].as_str().expect("address").to_string();
        let code = offer["code"].as_str().expect("code").to_string();
        let fingerprint = offer["fingerprint"].as_str().expect("fp").to_string();
        let other = DeviceId::generate();
        let other_text = other.as_str().to_string();
        let joiner = thread::spawn(move || {
            join_pairing(
                &address,
                &code,
                &fingerprint,
                "Tablet",
                "android",
                &other_text,
                Duration::from_secs(60),
            )
        });
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut shown = String::new();
        while shown.is_empty() && Instant::now() < deadline {
            shown = hold_poll().expect("poll");
            thread::sleep(Duration::from_millis(20));
        }
        hold_decide(grant, true).expect("approve");
        let joined = joiner.join().expect("thread").expect("joined");
        // The joiner got the bucket, the limited key and its own password, never the rest.
        assert!(joined.contains("device-key"));
        assert!(!joined.contains(password));
        assert!(!joined.contains(&format!("\\\"access_key_id\\\":\\\"{ACCESS_KEY}\\\"")));
        let member_grant = assemble_grant_json(
            &joined,
            other.as_str(),
            root.0.join("member-work").to_str().expect("work"),
        )
        .expect("assemble");
        assert_eq!(
            catalog_grant(Path::new(&member_grant)).expect("member opens"),
            "[]"
        );
        assert!(!is_maintainer(Path::new(&member_grant)));
    }

    #[test]
    fn a_main_phone_on_s3_gives_the_joining_device_its_own_bucket_key() {
        use super::floci_support::{ACCESS_KEY, LocalFloci, SECRET_KEY, aws};
        let _guard = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
        let floci = LocalFloci::start();
        let endpoint = floci.endpoint().to_string();
        let bucket = format!("satchel-own-{}", std::process::id());
        aws(
            &endpoint,
            &["s3api", "create-bucket", "--bucket", bucket.as_str()],
        );
        aws(
            &endpoint,
            &[
                "s3api",
                "put-bucket-versioning",
                "--bucket",
                bucket.as_str(),
                "--versioning-configuration",
                "Status=Enabled",
            ],
        );
        let root = Temp::new("own-key");
        let spec = serde_json::json!({
            "kind": "s3",
            "endpoint": endpoint,
            "bucket": bucket,
            "region": "us-east-1",
            "prefix": "repo",
            "access_key_id": ACCESS_KEY,
            "secret_access_key": SECRET_KEY,
            "device_access_key_id": "shared-device-key",
            "device_secret_access_key": "shared-device-secret",
        })
        .to_string();
        let created = create_phone_repository(&spec, &root.0.join("work")).expect("create");
        let (_, grant_text) = created.split_once('\n').expect("two parts");
        let grant = Path::new(grant_text);
        let offer = hold_start(grant, "127.0.0.1:0", Duration::from_secs(60)).expect("start");
        let offer: serde_json::Value = serde_json::from_str(&offer).expect("offer");
        let address = offer["address"].as_str().expect("address").to_string();
        let code = offer["code"].as_str().expect("code").to_string();
        let fingerprint = offer["fingerprint"].as_str().expect("fp").to_string();
        let other = DeviceId::generate();
        let other_text = other.as_str().to_string();
        let joiner = thread::spawn(move || {
            join_pairing(
                &address,
                &code,
                &fingerprint,
                "Laptop",
                "macos",
                &other_text,
                Duration::from_secs(60),
            )
        });
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut shown = String::new();
        while shown.is_empty() && Instant::now() < deadline {
            shown = hold_poll().expect("poll");
            thread::sleep(Duration::from_millis(20));
        }
        hold_decide(grant, true).expect("approve");
        let joined = joiner.join().expect("thread").expect("joined");
        assert!(!joined.contains("shared-device-key"), "got the shared key");
        assert!(!joined.contains(ACCESS_KEY));
        let member_grant = assemble_grant_json(
            &joined,
            other.as_str(),
            root.0.join("member-work").to_str().expect("work"),
        )
        .expect("assemble");
        assert_eq!(
            catalog_grant(Path::new(&member_grant)).expect("member opens with its own key"),
            "[]"
        );
        let admin = satchel_core::KeyAdmin {
            s3_endpoint: &endpoint,
            access_key_id: ACCESS_KEY,
            secret_access_key: SECRET_KEY,
            cloudflare_token: "",
        };
        let user = satchel_core::device_key_user(&bucket, "repo", other.as_str()).expect("user");
        assert!(satchel_core::device_bucket_key_exists(&admin, &user).expect("listed"));
        let (recovery, _) = created.split_once('\n').expect("recovery");
        assert!(!joined.contains(recovery));
        assert!(!member_grant.contains(recovery));
        let mut restore: serde_json::Value = serde_json::from_str(&spec).expect("spec");
        let fields = restore.as_object_mut().expect("object");
        fields.remove("device_access_key_id");
        fields.remove("device_secret_access_key");
        restore["recovery_password"] = serde_json::json!("wrong");
        let work = root.0.join("replacement");
        assert!(create_phone_repository(&restore.to_string(), &work).is_err());
        assert_eq!(last_failure(), "recovery_format");
        let formatted = recovery.split_whitespace().collect::<Vec<_>>().join("\n");
        restore["recovery_password"] = serde_json::json!(formatted.to_uppercase());
        let restored = create_phone_repository(&restore.to_string(), &work)
            .expect("recover without another device");
        let (_, restored_grant) = restored.split_once('\n').expect("grant");
        assert!(is_maintainer(Path::new(restored_grant)));
        assert_eq!(
            catalog_grant(Path::new(restored_grant)).expect("recovered catalog"),
            "[]"
        );
        assert!(authorize_phone(&member_grant, "wrong", ACCESS_KEY, SECRET_KEY, "").is_err());
        let promoted = authorize_phone(&member_grant, recovery, ACCESS_KEY, SECRET_KEY, "")
            .expect("authorize second phone");
        assert!(is_maintainer(Path::new(&promoted)));
        assert!(
            read_grant(Path::new(&promoted))
                .expect("grant")
                .limited_credential
                .is_empty()
        );
        assert!(manage_devices(&member_grant, "").is_err());
        let rows: Vec<serde_json::Value> =
            serde_json::from_str(&manage_devices(restored_grant, "").expect("list")).expect("rows");
        let key = rows
            .iter()
            .find(|r| r["id"] == other.as_str())
            .expect("paired phone")["key"]
            .as_str()
            .expect("key");
        assert_eq!(manage_devices(restored_grant, key).expect("remove"), "[]");
        assert!(!satchel_core::device_bucket_key_exists(&admin, &user).expect("revoked"));
        assert!(catalog_grant(Path::new(&member_grant)).is_err());
    }

    #[test]
    fn a_phone_in_the_foreground_announces_once_sends_after_writing_and_wakes_on_a_notice() {
        use std::ffi::{CStr, CString};

        let _guard = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
        let root = Temp::new("wake");
        let (password, maker_grant) = made(&root.0);
        let spec = read_grant(Path::new(&maker_grant)).expect("spec");
        let location = open_grant(&spec).expect("location");
        let other = DeviceId::generate();
        let provisioned = provision_device_key(&location, &password, &other).expect("device key");
        let maker_folder = root.0.join("maker-folder");
        fs::create_dir_all(&maker_folder).expect("folder");
        fs::write(maker_folder.join("a.txt"), b"alpha").expect("file");
        let state = root.0.join("state");
        fs::create_dir_all(&state).expect("state");
        let c = |text: &str| CString::new(text).expect("c string");
        let take = |raw: *mut std::os::raw::c_char| {
            assert!(!raw.is_null());
            // SAFETY: the pointer came from leak_string and is freed right after.
            let text = unsafe { CStr::from_ptr(raw) }
                .to_str()
                .expect("utf-8")
                .to_string();
            crate::ios::satchel_free_string(raw);
            text
        };
        let round = || {
            let (grant, folder) = (c(&maker_grant), c(maker_folder.to_str().expect("utf-8")));
            let manifest = c(root.0.join("maker.manifest").to_str().expect("utf-8"));
            let (empty, name, os) = (c(""), c("Phone"), c("ios"));
            let raw = crate::ios::satchel_sync_folder(
                grant.as_ptr(),
                folder.as_ptr(),
                manifest.as_ptr(),
                empty.as_ptr(),
                empty.as_ptr(),
                name.as_ptr(),
                os.as_ptr(),
            );
            serde_json::from_str::<serde_json::Value>(&take(raw)).expect("report")
        };

        // Not started: nothing to wait for.
        assert_eq!(crate::ios::satchel_wake_wait(50), 0);
        let (dir, ip) = (c(state.to_str().expect("utf-8")), c("127.0.0.1"));
        let address = take(crate::ios::satchel_wake_start(dir.as_ptr(), ip.as_ptr()));
        assert!(address.starts_with("127.0.0.1:"), "{address}");

        // The first round writes and so carries the endpoint; the next one is quiet.
        let first = round();
        assert_eq!(first["imported"], 1);
        assert_eq!(first["woken"], 0, "no peer listens yet");
        assert_eq!(round()["quiet"], true, "the endpoint is already published");

        // A peer that listens reads the endpoint and is told when the phone writes.
        let key = satchel_core::generate_wake_key();
        let mut ear = satchel_core::WakeListener::bind("127.0.0.1:0".parse().expect("addr"), &key)
            .expect("bind");
        let peer_endpoint = satchel_core::WakeEndpoint {
            address: ear.local_addr().expect("addr").to_string(),
            key,
        };
        let peer_work = root.0.join("peer-work");
        let mut peer =
            satchel_core::Client::open(other.clone(), &peer_work, &provisioned.device_key_password)
                .expect("peer");
        peer.announce_wake(Some(peer_endpoint));
        let seen = peer.sync(&location).expect("peer sync");
        assert_eq!(
            seen.peers.len(),
            1,
            "the phone's endpoint is in its snapshot"
        );
        assert_eq!(seen.peers[0].endpoint.address, address);

        fs::write(maker_folder.join("b.txt"), b"beta").expect("file");
        let wrote = round();
        assert_eq!(wrote["woken"], 1);
        let now = || {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("time")
                .as_secs()
        };
        assert_eq!(
            ear.wait(Duration::from_secs(2), now).as_deref(),
            Some(spec.device_id.as_str())
        );

        // The peer writes and tells the phone. Two notices close together count once.
        fs::write(peer_work.join("c.txt"), b"gamma").expect("file");
        peer.follow("c.txt", satchel_core::Follow::Always)
            .expect("follow");
        let pushed = peer.sync(&location).expect("peer write");
        assert!(pushed.wrote);
        assert_eq!(satchel_core::send_wakes(&other, &pushed.peers, now()), 1);
        assert_eq!(crate::ios::satchel_wake_wait(2000), 1);
        assert_eq!(satchel_core::send_wakes(&other, &pushed.peers, now()), 1);
        let started = Instant::now();
        assert_eq!(
            crate::ios::satchel_wake_wait(1000),
            0,
            "held inside the gap"
        );
        assert_eq!(crate::ios::satchel_wake_wait(6000), 1);
        assert!(started.elapsed() >= Duration::from_secs(4));

        // In the background nothing listens. Coming back keeps the port, so the
        // endpoint in the snapshot still holds and the next round stays quiet.
        crate::ios::satchel_wake_stop();
        assert_eq!(crate::ios::satchel_wake_wait(50), 0);
        let back = take(crate::ios::satchel_wake_start(dir.as_ptr(), ip.as_ptr()));
        assert_eq!(back, address);
        round();
        assert_eq!(round()["quiet"], true);
        crate::ios::satchel_wake_stop();
        assert!(!round()["woken"].is_null());
    }
}
