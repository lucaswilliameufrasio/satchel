//! Headless sync of regular files through a restic repository.
//!
//! The cursor is the snapshot parent plus the opaque device id. Subscriptions,
//! tombstones, and conflict marks ride in the encrypted snapshot description.
//! File bytes are read only for Baixar agora and Sincronizar sempre.
//!
//! A round does not hold file contents in memory. A work file counts as
//! unchanged while its size and modification time match the version it was
//! synced with, and a remote version as unchanged while its content blob ids
//! match. Bytes move in chunks of [`CHUNK`], and the stage that feeds the
//! backup holds hard links to the work files rather than copies.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use rustic_core::jiff::{Timestamp, tz::TimeZone};
use rustic_core::repofile::SnapshotFile;
use rustic_core::{
    BackupOptions, DataId, IndexedFullStatus, LsOptions, ParentOptions, PathList, Repository,
    SnapshotGroupCriterion, SnapshotOptions, TreeId,
};

use crate::Error;
use crate::format::{DeviceId, Location, init, open_indexed};
use crate::wake::{WakeEndpoint, WakePeer};

#[path = "history.rs"]
mod history;
pub use history::{FileVersion, RemovedFile, file_versions, removed_files, restore_version};

const STATE_VERSION: u32 = 1;
const CONFLICT_MARK: &str = ".satchel-conflict-";
/// Virtual root stored in the snapshot so the tree does not contain a machine path.
const TREE_ROOT: &str = "satchel";
/// Bytes moved per read or write when a file goes between the repository and disk.
const CHUNK: usize = 4 << 20;

/// How this device treats a file or a folder.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Follow {
    /// Metadata only. The content stays in storage.
    See,
    /// Download once and do not follow later changes.
    Once,
    /// Download, upload, and follow later changes.
    Always,
}

/// Snapshot cursor for one device.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Cursor {
    /// Id of the snapshot that recorded this cursor.
    pub snapshot_id: String,
    /// Parent snapshot this one is based on.
    pub parent_id: Option<String>,
    /// Opaque device id stored as the snapshot host.
    pub device_id: String,
    /// Controlled clock, as seconds since the Unix epoch.
    pub time_unix: i64,
}

/// One catalog row. Content packs are not read to build it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CatalogEntry {
    /// Relative path using `/`.
    pub path: String,
    /// True when the entry is a directory.
    pub is_directory: bool,
    /// Size in bytes. Directories are zero.
    pub size: u64,
    /// Unix time of the snapshot that won this path.
    pub version_unix: i64,
    /// Devices whose published state keeps a copy.
    pub devices: Vec<String>,
    /// Facts for `devices`, in the same order. A missing fact means that id has no snapshot.
    pub holders: Vec<DeviceCard>,
    /// This device's follow state for the path.
    pub follow: Follow,
}

/// What the catalog can say about one device. The id is the opaque repository id.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct DeviceCard {
    /// Opaque id. This is not a secret.
    pub id: String,
    /// Name published by that device. Absent when it never sent one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// System published by that device.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub os: Option<String>,
    /// Controlled clock of the first snapshot that carried the name.
    #[serde(rename = "enrolledUnix", skip_serializing_if = "Option::is_none")]
    pub enrolled_unix: Option<i64>,
    /// Time of that device's latest snapshot.
    #[serde(rename = "lastUnix")]
    pub last_unix: i64,
    /// True when that device says it is the main one.
    #[serde(skip_serializing_if = "is_false")]
    pub main: bool,
}

/// A conflicting version stored beside the primary path.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MarkedConflict {
    /// Primary path that was left in place.
    pub path: String,
    /// Marked path that holds the other bytes.
    pub marked_path: String,
    /// Device that uploaded the marked version.
    pub device_id: String,
    /// Snapshot that contains the marked bytes.
    pub snapshot_id: String,
}

/// What one sync wrote.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SyncOutcome {
    /// Cursor after the sync. Absent when this device has not published yet.
    pub cursor: Option<Cursor>,
    /// Conflicts created by this call.
    pub conflicts: Vec<MarkedConflict>,
    /// Other devices whose latest snapshot says where they listen for a wake notice.
    pub peers: Vec<WakePeer>,
    /// True when this call wrote a snapshot, which is when peers should be told.
    pub wrote: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct StateDoc {
    satchel: u32,
    #[serde(default)]
    follows: BTreeMap<String, Follow>,
    #[serde(default)]
    tombstones: BTreeSet<String>,
    #[serde(default)]
    once: BTreeMap<String, String>,
    #[serde(default)]
    conflicts: Vec<StoredConflict>,
    /// Name and system this device published. Absent on older snapshots.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    intro: Option<DeviceIntro>,
    /// Where this device listens for a wake notice. Absent when it does not listen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    wake: Option<WakeEndpoint>,
    /// The folder this snapshot belongs to. Absent for the first folder of a
    /// repository, which is also every snapshot written before folders existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    folder: Option<String>,
    /// The folder's name, as people see it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    folder_name: Option<String>,
}

/// One synced folder of a repository. A repository holds several; each one
/// syncs on its own, as if it were alone, and shares the keys and the storage.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Lane {
    /// `None` for the repository's first folder. Otherwise 1 to 64 of `a-z`, `0-9` and `-`.
    pub id: Option<String>,
    /// What people call it: `Documentos`, `Fotos`.
    pub name: String,
}

impl Lane {
    /// The first folder, the one older snapshots belong to.
    pub fn first(name: &str) -> Result<Self, Error> {
        Ok(Self {
            id: None,
            name: checked_label(name)?,
        })
    }

    /// Another folder. `id` stays the same on every device that syncs it.
    pub fn named(id: &str, name: &str) -> Result<Self, Error> {
        let valid = !id.is_empty()
            && id.len() <= 64
            && id
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-');
        if !valid {
            return Err(Error::Label);
        }
        Ok(Self {
            id: Some(id.to_string()),
            name: checked_label(name)?,
        })
    }

    /// A new random id for a folder being added.
    pub fn new_id() -> String {
        let mut bytes = [0_u8; 8];
        rand::fill(&mut bytes);
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }
}

/// A folder the repository holds, read from the snapshots.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FolderSummary {
    /// `None` for the first folder.
    pub id: Option<String>,
    /// The newest name any device published, if one did.
    pub name: Option<String>,
    /// Devices with a snapshot of this folder.
    pub devices: Vec<String>,
    /// The newest snapshot time of this folder.
    pub newest_unix: i64,
}

/// Chosen label stored inside the encrypted snapshot, not in `keys/`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct DeviceIntro {
    name: String,
    os: String,
    enrolled_unix: i64,
    /// True on the device that keeps the maintenance credential and the recovery password.
    #[serde(default, skip_serializing_if = "is_false")]
    main: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// How a device presents itself on its snapshots.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Intro {
    /// The name people gave the device.
    pub name: String,
    /// Its system, such as `macOS`.
    pub os: String,
    /// True on the main device: the one that removes devices.
    pub main: bool,
}

/// Label held in memory before the first snapshot seals the enrollment time.
#[derive(Clone, Debug, Eq, PartialEq)]
struct IntroDraft {
    name: String,
    os: String,
    enrolled_unix: Option<i64>,
    main: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct StoredConflict {
    path: String,
    marked_path: String,
    device_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    snapshot_id: Option<String>,
}

#[derive(Clone, Debug)]
struct Snap {
    id: String,
    parent_id: Option<String>,
    device_id: String,
    time_unix: i64,
    tree: TreeId,
    state: StateDoc,
    files: BTreeMap<String, FileMeta>,
}

#[derive(Clone, Debug)]
struct FileMeta {
    size: u64,
    is_dir: bool,
    mtime: Option<Timestamp>,
    /// Data blob ids. Two files with the same list hold the same bytes.
    content: Vec<DataId>,
}

/// One version of a file in the repository, and the work file that matches it.
#[derive(Clone, Debug)]
struct Stored {
    tree: TreeId,
    content: Vec<DataId>,
    size: u64,
    /// Modification time of the work file holding exactly this version.
    mtime: Option<Timestamp>,
}

/// A work file as `stat` reports it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Seen {
    size: u64,
    mtime: Option<Timestamp>,
}

#[derive(Clone, Debug)]
enum Presence {
    Content(Stored),
    Deleted,
}

#[derive(Clone, Debug)]
struct Base {
    presence: Presence,
}

enum Winner {
    Present {
        snapshot_id: String,
        time_unix: i64,
        size: u64,
    },
    Deleted {
        snapshot_id: String,
        time_unix: i64,
    },
}

enum Plan {
    /// Take the remote version, or the remote deletion when `None`.
    Adopt { remote: Option<Stored> },
    /// Keep the local file as a marked copy, then take the remote version.
    Conflict { remote: Option<Stored> },
    /// Send the local file, or its deletion when `present` is false.
    Upload { present: bool },
    /// Write back a version this device already holds.
    Restore(Stored),
    /// The work file already is the remote version: only the base moves.
    Settle(Stored),
}

/// One headless device. The work directory is the local copy.
pub struct Client {
    device_id: DeviceId,
    work: PathBuf,
    password: String,
    clock: i64,
    follows: BTreeMap<String, Follow>,
    cursor: Option<String>,
    last_cursor: Option<Cursor>,
    bases: BTreeMap<String, Base>,
    once_done: BTreeMap<String, String>,
    conflicts: Vec<StoredConflict>,
    tombstones: BTreeSet<String>,
    published: Option<StateDoc>,
    intro: Option<IntroDraft>,
    /// `None` until a caller says; then kept, or cleared with `Some(None)`.
    wake: Option<Option<WakeEndpoint>>,
    /// True after a snapshot was written in this session: see `remember_published_tree`.
    rebase: bool,
    /// Work files the sync wrote or deleted since the last `take_touched`.
    touched: BTreeSet<String>,
    /// The folder of the repository this client syncs. `None` is the first folder
    /// with no name published.
    lane: Option<Lane>,
}

impl Client {
    /// Open a device against `work`. `password` is any key that opens the repository.
    pub fn open(
        device_id: DeviceId,
        work: impl Into<PathBuf>,
        password: impl Into<String>,
    ) -> Result<Self, Error> {
        let password = password.into();
        if password.is_empty() {
            return Err(Error::EmptyPassword);
        }
        let work = work.into();
        fs::create_dir_all(&work).map_err(Error::repository)?;
        // Wall time by default, so a real snapshot carries a real date. Tests set
        // their own clock. A sync still moves it past the newest snapshot.
        let clock = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|time| i64::try_from(time.as_secs()).unwrap_or(0))
            .unwrap_or(0);
        Ok(Self {
            device_id,
            work,
            password,
            clock,
            follows: BTreeMap::new(),
            cursor: None,
            last_cursor: None,
            bases: BTreeMap::new(),
            once_done: BTreeMap::new(),
            conflicts: Vec::new(),
            tombstones: BTreeSet::new(),
            published: None,
            intro: None,
            wake: None,
            rebase: false,
            touched: BTreeSet::new(),
            lane: None,
        })
    }

    /// Sync one folder of the repository. Without a call, the first folder.
    pub fn in_lane(mut self, lane: Lane) -> Self {
        self.lane = Some(lane);
        self
    }

    fn lane_id(&self) -> Option<&str> {
        self.lane.as_ref().and_then(|lane| lane.id.as_deref())
    }

    /// Remember the name and system to publish on the next snapshot.
    ///
    /// The enrollment time stays on the first snapshot that carried a label.
    /// A later call can change the name without moving that time.
    pub fn introduce(&mut self, name: &str, os: &str) -> Result<(), Error> {
        let name = checked_label(name)?;
        let os = checked_label(os)?;
        let enrolled_unix = self.intro.as_ref().and_then(|intro| intro.enrolled_unix);
        let main = self.intro.as_ref().is_some_and(|intro| intro.main);
        self.intro = Some(IntroDraft {
            name,
            os,
            enrolled_unix,
            main,
        });
        Ok(())
    }

    /// Publish whether this is the main device. Takes effect with [`Client::introduce`].
    pub fn mark_main(&mut self, main: bool) {
        if let Some(intro) = &mut self.intro {
            intro.main = main;
        }
    }

    /// Publish where this device listens for a wake notice, or `None` to stop.
    ///
    /// Without a call, the endpoint on this device's last snapshot is kept.
    pub fn announce_wake(&mut self, endpoint: Option<WakeEndpoint>) {
        self.wake = Some(endpoint);
    }

    /// Set the controlled clock used as the snapshot time.
    pub fn set_clock(&mut self, unix_seconds: i64) -> Result<(), Error> {
        if unix_seconds < 0 {
            return Err(Error::Clock);
        }
        self.clock = unix_seconds;
        Ok(())
    }

    /// Set how this device treats `path` and, for a folder, its children.
    pub fn follow(&mut self, path: &str, follow: Follow) -> Result<(), Error> {
        let path = normalize_path(path)?;
        self.follows.insert(path, follow);
        Ok(())
    }

    /// True when a caller set a follow or a wake endpoint on this client since it was opened.
    pub(crate) fn has_marks(&self) -> bool {
        !self.follows.is_empty() || self.wake.is_some()
    }

    /// Work files the sync wrote or deleted since the last call.
    pub(crate) fn take_touched(&mut self) -> BTreeSet<String> {
        std::mem::take(&mut self.touched)
    }

    /// Local copy this client syncs.
    pub(crate) fn work(&self) -> &Path {
        &self.work
    }

    /// Borrow the opaque device id.
    pub fn device_id(&self) -> &DeviceId {
        &self.device_id
    }

    /// List names, sizes, times, and devices without writing the work copy.
    pub fn catalog(&self, location: &Location) -> Result<Vec<CatalogEntry>, Error> {
        let repo = open_indexed(location, &self.password)?;
        let snaps = load_snaps(&repo, Lanes::One(self.lane_id()))?;
        let latest = latest_by_device(&snaps);
        let follows = merged_follows(&self.follows, our_snap(&latest, self.device_id.as_str()));
        let found = winners(&latest);
        let mut entries = Vec::new();
        let mut paths = BTreeSet::new();
        for snap in latest.values() {
            for path in snap.files.keys() {
                if !is_marked(path) {
                    paths.insert(path.clone());
                }
            }
        }
        for path in paths {
            // A new phone has no marks yet. The row is still metadata, as Ver.
            let follow = follow_for(&follows, &path).unwrap_or(Follow::See);
            let Some(Winner::Present {
                time_unix, size, ..
            }) = found.get(&path)
            else {
                continue;
            };
            let is_directory = latest
                .values()
                .any(|snap| snap.files.get(&path).is_some_and(|meta| meta.is_dir));
            let devices = devices_keeping(&latest, &path);
            entries.push(CatalogEntry {
                holders: cards_for(&latest, &devices),
                devices,
                path,
                is_directory,
                size: *size,
                version_unix: *time_unix,
                follow,
            });
        }
        Ok(entries)
    }

    /// Exchange metadata and, where the follow state says so, file bytes.
    pub fn sync(&mut self, location: &Location) -> Result<SyncOutcome, Error> {
        let repo = open_indexed(location, &self.password)?;
        let snaps = load_snaps(&repo, Lanes::One(self.lane_id()))?;
        self.adopt_clock(&snaps);
        let materialize = if self.cursor.is_none() {
            self.resume_from_repository(&snaps)?
        } else {
            false
        };
        let latest = latest_by_device(&snaps);
        let follows = merged_follows(&self.follows, our_snap(&latest, self.device_id.as_str()));
        for (path, follow) in &follows {
            self.follows.entry(path.clone()).or_insert(*follow);
        }
        self.rebase_from(our_snap(&latest, self.device_id.as_str()));
        let found = winners(&latest);
        let local = scan_followed(&self.work, &self.follows, Follow::Always)?;
        let plans = self.plan_always(&repo, &latest, &found, &local, materialize)?;
        let mut dirty = false;
        let mut new_marks = Vec::new();
        let hold = self.hold_dir();
        for (path, plan) in plans {
            match plan {
                Plan::Adopt { remote } => {
                    self.apply_remote(&repo, &path, remote)?;
                }
                Plan::Conflict { remote } => {
                    let marked_path = format!(
                        "{path}{CONFLICT_MARK}{}-{}",
                        self.device_id.as_str(),
                        self.clock
                    );
                    // The local version waits beside the stage until the snapshot holds it.
                    let held = work_path(&hold, &marked_path)?;
                    if let Some(parent) = held.parent() {
                        fs::create_dir_all(parent).map_err(Error::repository)?;
                    }
                    fs::rename(work_path(&self.work, &path)?, &held).map_err(Error::repository)?;
                    new_marks.push((
                        StoredConflict {
                            path: path.clone(),
                            marked_path,
                            device_id: self.device_id.as_str().to_string(),
                            snapshot_id: None,
                        },
                        held,
                    ));
                    self.apply_remote(&repo, &path, remote)?;
                }
                Plan::Upload { present } => {
                    dirty = true;
                    if present {
                        self.tombstones.remove(&path);
                    } else {
                        remove_work(&self.work, &path)?;
                        self.tombstones.insert(path);
                    }
                }
                Plan::Restore(stored) => {
                    copy_out(&repo, stored.tree, &path, &self.work)?;
                    self.touched.insert(path);
                }
                Plan::Settle(stored) => {
                    self.tombstones.remove(&path);
                    self.bases.insert(
                        path,
                        Base {
                            presence: Presence::Content(stored),
                        },
                    );
                }
            }
        }
        self.apply_once(&repo, &snaps, &found)?;
        let outcome = self.publish(&repo, &latest, dirty, new_marks)?;
        // Only now does a snapshot hold the marked copies.
        let _ = fs::remove_dir_all(&hold);
        Ok(outcome)
    }

    /// Where a conflicting local version waits until the snapshot holds it.
    fn hold_dir(&self) -> PathBuf {
        self.stage_parent()
            .join(format!(".satchel-hold-{}", self.device_id.as_str()))
    }

    fn stage_parent(&self) -> PathBuf {
        self.work
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| self.work.clone())
    }

    /// Conflicts recorded on the latest snapshot of every device.
    pub fn conflicts(&self, location: &Location) -> Result<Vec<MarkedConflict>, Error> {
        let repo = open_indexed(location, &self.password)?;
        let snaps = load_snaps(&repo, Lanes::One(self.lane_id()))?;
        Ok(collect_conflicts(&latest_by_device(&snaps)))
    }

    fn adopt_clock(&mut self, snaps: &[Snap]) {
        let mut latest = 0_i64;
        for snap in snaps {
            if snap.time_unix > latest {
                latest = snap.time_unix;
            }
        }
        if self.clock <= latest {
            self.clock = latest.saturating_add(1);
        }
    }

    /// Returns whether a missing work tree should be filled from this device's snapshot.
    fn resume_from_repository(&mut self, snaps: &[Snap]) -> Result<bool, Error> {
        let latest = latest_by_device(snaps);
        let Some(our) = our_snap(&latest, self.device_id.as_str()) else {
            return Ok(false);
        };
        self.cursor = Some(our.id.clone());
        self.last_cursor = Some(cursor_from(our));
        for (path, follow) in &our.state.follows {
            self.follows.entry(path.clone()).or_insert(*follow);
        }
        for (path, snapshot_id) in &our.state.once {
            self.once_done
                .entry(path.clone())
                .or_insert_with(|| snapshot_id.clone());
        }
        for path in &our.state.tombstones {
            self.tombstones.insert(path.clone());
            self.bases.insert(
                path.clone(),
                Base {
                    presence: Presence::Deleted,
                },
            );
        }
        self.conflicts = resolve_conflicts(&our.state.conflicts, &our.id);
        if let Some(previous) = &our.state.intro {
            if let Some(current) = &mut self.intro {
                if current.enrolled_unix.is_none() {
                    current.enrolled_unix = Some(previous.enrolled_unix);
                }
            } else {
                self.intro = Some(IntroDraft {
                    name: previous.name.clone(),
                    os: previous.os.clone(),
                    enrolled_unix: Some(previous.enrolled_unix),
                    main: previous.main,
                });
            }
        }
        if self.wake.is_none() {
            self.wake = Some(our.state.wake.clone());
        }
        self.published = Some(published_doc(our));
        let empty = work_is_empty(&self.work)?;
        for (path, meta) in &our.files {
            if meta.is_dir || is_marked(path) {
                continue;
            }
            if follow_for(&self.follows, path) != Some(Follow::Always) {
                continue;
            }
            self.bases.insert(
                path.clone(),
                Base {
                    presence: Presence::Content(stored_from(our.tree, meta)),
                },
            );
        }
        Ok(empty)
    }

    fn plan_always(
        &self,
        repo: &Repository<IndexedFullStatus>,
        latest: &BTreeMap<String, Snap>,
        found: &BTreeMap<String, Winner>,
        local: &BTreeMap<String, Seen>,
        materialize: bool,
    ) -> Result<Vec<(String, Plan)>, Error> {
        let mut paths = BTreeSet::new();
        for path in local.keys() {
            paths.insert(path.clone());
        }
        for path in self.bases.keys() {
            if follow_for(&self.follows, path) == Some(Follow::Always) {
                paths.insert(path.clone());
            }
        }
        for path in found.keys() {
            if is_marked(path) {
                continue;
            }
            if follow_for(&self.follows, path) == Some(Follow::Always) {
                paths.insert(path.clone());
            }
        }
        let mut plans = Vec::new();
        for path in paths {
            let seen = local.get(&path).copied();
            let base = self.bases.get(&path);
            let remote = found.get(&path);
            let remote_stored = remote_version(latest, remote, &path)?;
            let remote_changed = remote_content_changed(base, remote, remote_stored.as_ref());
            // Concurrent edits can have identical sizes and timestamps. Before
            // settling a new remote version, confirm the work file has its bytes.
            if let (Some(seen), Some(stored)) = (seen, remote_stored.as_ref())
                && stored.mtime.is_some()
                && seen.size == stored.size
                && seen.mtime == stored.mtime
                && (!remote_changed || same_as_remote(repo, &self.work, &path, Some(stored))?)
            {
                if remote_changed {
                    plans.push((path, Plan::Settle(stored.clone())));
                }
                continue;
            }
            let local_changed = local_change(base, seen, materialize);
            if !local_changed && !remote_changed {
                if materialize
                    && seen.is_none()
                    && let Some(Base {
                        presence: Presence::Content(stored),
                    }) = base
                {
                    plans.push((path, Plan::Restore(stored.clone())));
                }
                continue;
            }
            if remote_changed {
                if remote.is_none() {
                    return Err(Error::repository("remote change without a snapshot"));
                }
                if local_changed
                    && seen.is_some()
                    && !same_as_remote(repo, &self.work, &path, remote_stored.as_ref())?
                {
                    plans.push((
                        path,
                        Plan::Conflict {
                            remote: remote_stored,
                        },
                    ));
                    continue;
                }
                plans.push((
                    path,
                    Plan::Adopt {
                        remote: remote_stored,
                    },
                ));
                continue;
            }
            plans.push((
                path,
                Plan::Upload {
                    present: seen.is_some(),
                },
            ));
        }
        Ok(plans)
    }

    fn apply_remote(
        &mut self,
        repo: &Repository<IndexedFullStatus>,
        path: &str,
        remote: Option<Stored>,
    ) -> Result<(), Error> {
        self.touched.insert(path.to_string());
        if let Some(mut stored) = remote {
            copy_out(repo, stored.tree, path, &self.work)?;
            // The base is the file as written here, whatever time the disk kept.
            if let Some(seen) = seen_at(&work_path(&self.work, path)?)? {
                stored.mtime = seen.mtime;
            }
            self.tombstones.remove(path);
            self.bases.insert(
                path.to_string(),
                Base {
                    presence: Presence::Content(stored),
                },
            );
        } else {
            remove_work(&self.work, path)?;
            self.tombstones.insert(path.to_string());
            self.bases.insert(
                path.to_string(),
                Base {
                    presence: Presence::Deleted,
                },
            );
        }
        Ok(())
    }

    fn apply_once(
        &mut self,
        repo: &Repository<IndexedFullStatus>,
        snaps: &[Snap],
        found: &BTreeMap<String, Winner>,
    ) -> Result<(), Error> {
        let mut downloads = Vec::new();
        let mut paths = BTreeSet::new();
        for (path, follow) in &self.follows {
            if *follow == Follow::Once {
                paths.insert(path.clone());
            }
        }
        for path in found.keys() {
            if follow_for(&self.follows, path) == Some(Follow::Once) && !is_marked(path) {
                paths.insert(path.clone());
            }
        }
        for path in paths {
            if follow_for(&self.follows, &path) != Some(Follow::Once) {
                continue;
            }
            let existing = seen_at(&work_path(&self.work, &path)?)?;
            if let Some(pinned) = self.once_done.get(&path) {
                if existing.is_none() {
                    downloads.push((path, pinned.clone()));
                }
                continue;
            }
            let Some(Winner::Present { snapshot_id, .. }) = found.get(&path) else {
                continue;
            };
            if existing.is_none() {
                downloads.push((path, snapshot_id.clone()));
            }
        }
        for (path, snapshot_id) in downloads {
            let snap = snaps
                .iter()
                .find(|snap| snap.id == snapshot_id)
                .ok_or_else(|| Error::MissingFile {
                    snapshot: snapshot_id.clone(),
                    path: path.clone(),
                })?;
            copy_out(repo, snap.tree, &path, &self.work).map_err(|_| Error::MissingFile {
                snapshot: snapshot_id.clone(),
                path: path.clone(),
            })?;
            self.touched.insert(path.clone());
            self.once_done.entry(path).or_insert(snapshot_id);
        }
        Ok(())
    }

    fn publish(
        &mut self,
        repo: &Repository<IndexedFullStatus>,
        latest: &BTreeMap<String, Snap>,
        dirty: bool,
        new_marks: Vec<(StoredConflict, PathBuf)>,
    ) -> Result<SyncOutcome, Error> {
        let extras: Vec<StoredConflict> = new_marks
            .iter()
            .map(|(conflict, _)| conflict.clone())
            .collect();
        self.seal_intro();
        let doc = self.state_doc(&extras);
        let state_changed = self.published.as_ref() != Some(&doc);
        if self.cursor.is_some() && !state_changed && !dirty {
            return Ok(SyncOutcome {
                cursor: self.last_cursor.clone(),
                conflicts: Vec::new(),
                peers: self.wake_peers(latest),
                wrote: false,
            });
        }

        let stage = self.stage_parent().join(match self.lane_id() {
            Some(lane) => format!(".satchel-stage-{}-{lane}", self.device_id.as_str()),
            None => format!(".satchel-stage-{}", self.device_id.as_str()),
        });
        let _cleanup = DeleteOnDrop(stage.clone());
        fill_stage(&stage, &self.work, &self.follows, &new_marks)?;

        let mut parents = Vec::new();
        if let Some(cursor) = &self.cursor {
            parents.push(cursor.clone());
        }
        for snap in latest.values() {
            if snap.device_id != self.device_id.as_str() && !parents.contains(&snap.id) {
                parents.push(snap.id.clone());
            }
        }
        // The stage holds hard links, so ctime and inode say nothing about the content.
        let parent_opts = if parents.is_empty() {
            ParentOptions::default()
                .force(true)
                .group_by(SnapshotGroupCriterion::new())
        } else {
            ParentOptions::default()
                .group_by(SnapshotGroupCriterion::new())
                .parents(parents.clone())
                .ignore_ctime(true)
                .ignore_inode(true)
        };
        let zoned = Timestamp::from_second(self.clock)
            .map_err(Error::repository)?
            .to_zoned(TimeZone::UTC);
        let description = serde_json::to_string(&doc).map_err(Error::repository)?;
        let snapshot = SnapshotOptions::default()
            .host(Some(self.device_id.as_str().to_string()))
            .command(Some("satchel".to_string()))
            .time(Some(zoned))
            .description(Some(description))
            .to_snapshot()
            .map_err(Error::repository)?;
        let stage_text = canonical_text(&stage)?;
        let paths = PathList::from_string(&stage_text)
            .map_err(Error::repository)?
            .sanitize()
            .map_err(Error::repository)?;
        let saved = repo
            .backup(
                &BackupOptions::default()
                    .parent_opts(parent_opts)
                    .as_path(PathBuf::from(TREE_ROOT)),
                &paths,
                snapshot,
            )
            .map_err(Error::repository)?;
        let snapshot_id = saved.id.to_hex().as_str().to_string();
        if saved.hostname != self.device_id.as_str() {
            return Err(Error::repository(
                "snapshot host was not the opaque device id",
            ));
        }
        let parent_id = saved
            .parent
            .map(|parent| parent.to_hex().as_str().to_string());
        if parents.is_empty() {
            if parent_id.is_some() {
                return Err(Error::repository("snapshot recorded an unexpected parent"));
            }
        } else if parent_id.as_deref() != Some(parents[0].as_str()) {
            return Err(Error::repository("snapshot parent was not the sync cursor"));
        }

        let mut stored = extras;
        for conflict in &mut stored {
            if conflict.snapshot_id.is_none() {
                conflict.snapshot_id = Some(snapshot_id.clone());
            }
        }
        self.conflicts.append(&mut stored.clone());
        let mut published = doc;
        published.conflicts = self.conflicts.clone();
        self.published = Some(published);
        self.cursor = Some(snapshot_id.clone());
        let cursor = Cursor {
            snapshot_id: snapshot_id.clone(),
            parent_id,
            device_id: self.device_id.as_str().to_string(),
            time_unix: self.clock,
        };
        self.last_cursor = Some(cursor.clone());
        self.remember_published_tree();
        let mut conflicts = Vec::new();
        for (conflict, _) in new_marks {
            conflicts.push(MarkedConflict {
                path: conflict.path,
                marked_path: conflict.marked_path,
                device_id: conflict.device_id,
                snapshot_id: snapshot_id.clone(),
            });
        }
        Ok(SyncOutcome {
            cursor: Some(cursor),
            conflicts,
            peers: self.wake_peers(latest),
            wrote: true,
        })
    }

    fn wake_peers(&self, latest: &BTreeMap<String, Snap>) -> Vec<WakePeer> {
        let mut peers = Vec::new();
        for snap in latest.values() {
            if snap.device_id == self.device_id.as_str() {
                continue;
            }
            if let Some(endpoint) = &snap.state.wake {
                peers.push(WakePeer {
                    device_id: snap.device_id.clone(),
                    endpoint: endpoint.clone(),
                });
            }
        }
        peers
    }

    fn state_doc(&self, extras: &[StoredConflict]) -> StateDoc {
        let mut conflicts = self.conflicts.clone();
        for extra in extras {
            conflicts.push(extra.clone());
        }
        StateDoc {
            satchel: STATE_VERSION,
            follows: self.follows.clone(),
            tombstones: self.tombstones.clone(),
            once: self.once_done.clone(),
            conflicts,
            intro: self.stored_intro(),
            wake: self.wake.clone().flatten(),
            folder: self.lane.as_ref().and_then(|lane| lane.id.clone()),
            folder_name: self.lane.as_ref().map(|lane| lane.name.clone()),
        }
    }

    fn seal_intro(&mut self) {
        let Some(intro) = &mut self.intro else {
            return;
        };
        if intro.enrolled_unix.is_none() {
            intro.enrolled_unix = Some(self.clock);
        }
    }

    fn stored_intro(&self) -> Option<DeviceIntro> {
        let intro = self.intro.as_ref()?;
        let enrolled_unix = intro.enrolled_unix?;
        Some(DeviceIntro {
            name: intro.name.clone(),
            os: intro.os.clone(),
            enrolled_unix,
            main: intro.main,
        })
    }

    /// The in-memory index does not know the tree just written, so the next round
    /// takes the bases of the sent files from this device's newest snapshot.
    fn remember_published_tree(&mut self) {
        self.rebase = true;
        let tombstones = self.tombstones.clone();
        for path in tombstones {
            self.bases.insert(
                path,
                Base {
                    presence: Presence::Deleted,
                },
            );
        }
    }

    fn rebase_from(&mut self, our: Option<&Snap>) {
        if !self.rebase {
            return;
        }
        self.rebase = false;
        let Some(our) = our else {
            return;
        };
        for (path, meta) in &our.files {
            if meta.is_dir
                || is_marked(path)
                || follow_for(&self.follows, path) != Some(Follow::Always)
            {
                continue;
            }
            self.bases.insert(
                path.clone(),
                Base {
                    presence: Presence::Content(stored_from(our.tree, meta)),
                },
            );
        }
    }
}

struct DeleteOnDrop(PathBuf);

impl Drop for DeleteOnDrop {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Winner {
    fn rank(&self) -> (i64, &str) {
        match self {
            Self::Present {
                time_unix,
                snapshot_id,
                ..
            }
            | Self::Deleted {
                time_unix,
                snapshot_id,
                ..
            } => (*time_unix, snapshot_id.as_str()),
        }
    }
}

fn remote_content_changed(
    base: Option<&Base>,
    remote: Option<&Winner>,
    remote_stored: Option<&Stored>,
) -> bool {
    match (base, remote) {
        (None, None) => false,
        (None, Some(_)) => true,
        (Some(_), None) => false,
        (Some(base), Some(Winner::Deleted { .. })) => !matches!(base.presence, Presence::Deleted),
        (Some(base), Some(Winner::Present { .. })) => match &base.presence {
            Presence::Deleted => true,
            Presence::Content(old) => remote_stored.is_none_or(|now| now.content != old.content),
        },
    }
}

fn local_change(base: Option<&Base>, local: Option<Seen>, materialize: bool) -> bool {
    match (base, local) {
        (None, None) => false,
        (None, Some(_)) => true,
        (Some(base), None) => {
            if materialize && matches!(base.presence, Presence::Content(_)) {
                false
            } else {
                matches!(base.presence, Presence::Content(_))
            }
        }
        (Some(base), Some(seen)) => match &base.presence {
            Presence::Deleted => true,
            Presence::Content(old) => old.size != seen.size || old.mtime != seen.mtime,
        },
    }
}

/// The version the winning snapshot holds for `path`, if it holds one.
fn remote_version(
    latest: &BTreeMap<String, Snap>,
    winner: Option<&Winner>,
    path: &str,
) -> Result<Option<Stored>, Error> {
    let Some(Winner::Present { snapshot_id, .. }) = winner else {
        return Ok(None);
    };
    let snap = latest
        .values()
        .find(|snap| snap.id == *snapshot_id)
        .ok_or_else(|| Error::repository(format!("missing snapshot {snapshot_id}")))?;
    let meta = snap
        .files
        .get(path)
        .ok_or_else(|| Error::repository(format!("snapshot {snapshot_id} lost `{path}`")))?;
    Ok(Some(stored_from(snap.tree, meta)))
}

fn stored_from(tree: TreeId, meta: &FileMeta) -> Stored {
    Stored {
        tree,
        content: meta.content.clone(),
        size: meta.size,
        mtime: meta.mtime,
    }
}

/// True when the work file holds the same bytes as `remote`. Reads both in chunks.
fn same_as_remote(
    repo: &Repository<IndexedFullStatus>,
    work: &Path,
    path: &str,
    remote: Option<&Stored>,
) -> Result<bool, Error> {
    let Some(remote) = remote else {
        return Ok(false);
    };
    let local_path = work_path(work, path)?;
    let Some(seen) = seen_at(&local_path)? else {
        return Ok(false);
    };
    if seen.size != remote.size {
        return Ok(false);
    }
    let node = repo
        .node_from_path(remote.tree, Path::new(&repo_path(path)))
        .map_err(Error::repository)?;
    let open = repo.open_file(&node).map_err(Error::repository)?;
    let mut local = fs::File::open(&local_path).map_err(Error::repository)?;
    let mut buffer = vec![0_u8; CHUNK];
    let mut offset = 0_usize;
    let size = usize::try_from(remote.size)
        .map_err(|_| Error::repository(format!("`{path}` is too large")))?;
    while offset < size {
        let want = CHUNK.min(size - offset);
        let theirs = repo
            .read_file_at(&open, offset, want)
            .map_err(Error::repository)?;
        local
            .read_exact(&mut buffer[..theirs.len()])
            .map_err(Error::repository)?;
        if buffer[..theirs.len()] != theirs[..] {
            return Ok(false);
        }
        if theirs.is_empty() {
            break;
        }
        offset += theirs.len();
    }
    Ok(true)
}

/// Publish every regular file in `folder` as Sincronizar sempre.
///
/// The repository is created when its config object is absent. The password is
/// any key that already opens an existing repository, or the recovery password
/// used to create it.
pub fn publish_folder(
    location: &Location,
    password: &str,
    device_id: &DeviceId,
    folder: &Path,
) -> Result<SyncOutcome, Error> {
    if !folder.is_dir() {
        return Err(Error::SourceDirectory {
            path: folder.to_path_buf(),
        });
    }
    if !location.config_present()? {
        init(location, password, device_id)?;
    }
    let mut client = Client::open(device_id.clone(), folder, password)?;
    let files = regular_files(folder)?;
    for path in files {
        client.follow(&path, Follow::Always)?;
    }
    client.sync(location)
}

/// Keep `folder` in step with the repository: send its regular files and
/// bring in every file another device published.
///
/// `password` is the recovery password on the device that created the
/// repository, or the device key password on a device that joined.
pub fn sync_folder(
    location: &Location,
    password: &str,
    device_id: &DeviceId,
    folder: &Path,
) -> Result<SyncOutcome, Error> {
    sync_folder_inner(location, password, device_id, folder, None)
}

/// [`sync_folder`], and publish where this device listens for a wake notice.
///
/// `None` stops announcing. The outcome lists the peers that announce one.
pub fn sync_folder_announcing(
    location: &Location,
    password: &str,
    device_id: &DeviceId,
    folder: &Path,
    wake: Option<WakeEndpoint>,
) -> Result<SyncOutcome, Error> {
    sync_folder_inner(location, password, device_id, folder, Some(wake))
}

/// Keep `folder` in step with one folder of the repository, as [`sync_folder`]
/// does with the first. `wake` is as in [`sync_folder_announcing`]; `None` keeps
/// what this device's last snapshot of that folder said.
pub fn sync_folder_in(
    location: &Location,
    password: &str,
    device_id: &DeviceId,
    folder: &Path,
    lane: &Lane,
    wake: Option<Option<WakeEndpoint>>,
) -> Result<SyncOutcome, Error> {
    sync_lane(
        location,
        password,
        device_id,
        folder,
        Some(lane),
        wake,
        None,
    )
}

/// [`sync_folder_in`], and say who this device is on its snapshot.
pub fn sync_folder_introduced(
    location: &Location,
    password: &str,
    device_id: &DeviceId,
    folder: &Path,
    lane: &Lane,
    wake: Option<Option<WakeEndpoint>>,
    intro: &Intro,
) -> Result<SyncOutcome, Error> {
    sync_lane(
        location,
        password,
        device_id,
        folder,
        Some(lane),
        wake,
        Some(intro),
    )
}

/// Every device with a snapshot, as its newest snapshot in any folder presents it.
pub fn devices(location: &Location, password: &str) -> Result<Vec<DeviceCard>, Error> {
    let repo = open_indexed(location, password)?;
    let snaps = load_snaps(&repo, Lanes::All)?;
    let latest = latest_by_device(&snaps);
    let ids: Vec<String> = latest.keys().cloned().collect();
    Ok(cards_for(&latest, &ids))
}

/// The folders this repository holds, from every snapshot's state.
///
/// A repository from before folders existed holds one, with no id and no name.
pub fn folders(location: &Location, password: &str) -> Result<Vec<FolderSummary>, Error> {
    let repo = open_indexed(location, password)?;
    let mut found: BTreeMap<Option<String>, (FolderSummary, i64)> = BTreeMap::new();
    for snapshot in repo.get_all_snapshots().map_err(Error::repository)? {
        let Some(state) = parse_state(&snapshot)? else {
            continue;
        };
        let time = snapshot.time.timestamp().as_second();
        let (summary, named_at) = found.entry(state.folder.clone()).or_insert_with(|| {
            (
                FolderSummary {
                    id: state.folder.clone(),
                    name: None,
                    devices: Vec::new(),
                    newest_unix: time,
                },
                i64::MIN,
            )
        });
        summary.newest_unix = summary.newest_unix.max(time);
        if !summary.devices.contains(&snapshot.hostname) {
            summary.devices.push(snapshot.hostname.clone());
        }
        if let Some(name) = state.folder_name
            && time >= *named_at
        {
            summary.name = Some(name);
            *named_at = time;
        }
    }
    Ok(found
        .into_values()
        .map(|(mut summary, _)| {
            summary.devices.sort();
            summary
        })
        .collect())
}

fn sync_folder_inner(
    location: &Location,
    password: &str,
    device_id: &DeviceId,
    folder: &Path,
    wake: Option<Option<WakeEndpoint>>,
) -> Result<SyncOutcome, Error> {
    sync_lane(location, password, device_id, folder, None, wake, None)
}

fn sync_lane(
    location: &Location,
    password: &str,
    device_id: &DeviceId,
    folder: &Path,
    lane: Option<&Lane>,
    wake: Option<Option<WakeEndpoint>>,
    intro: Option<&Intro>,
) -> Result<SyncOutcome, Error> {
    if !folder.is_dir() {
        return Err(Error::SourceDirectory {
            path: folder.to_path_buf(),
        });
    }
    if !location.config_present()? {
        init(location, password, device_id)?;
    }
    let mut client = Client::open(device_id.clone(), folder, password)?;
    if let Some(lane) = lane {
        client = client.in_lane(lane.clone());
    }
    if let Some(intro) = intro {
        client.introduce(&intro.name, &intro.os)?;
        client.mark_main(intro.main);
    }
    if let Some(wake) = wake {
        client.announce_wake(wake);
    }
    for entry in client.catalog(location)? {
        if !entry.is_directory {
            client.follow(&entry.path, Follow::Always)?;
        }
    }
    for path in regular_files(folder)? {
        client.follow(&path, Follow::Always)?;
    }
    client.sync(location)
}

/// A cheap answer to "did anything change since the last sync?".
///
/// It holds the snapshot ids in the repository and the name, size and
/// modification time of every file in the folder. Taking one costs a single
/// listing of `snapshots/` and a walk of the folder: no password, no key
/// derivation, no index. Two equal marks mean a sync would find nothing to do.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QuietMark {
    snapshots: Vec<String>,
    files: Vec<(String, u64, u128)>,
}

/// Take a [`QuietMark`] for `folder` and the repository at `location`.
pub fn quiet_mark(location: &Location, folder: &Path) -> Result<QuietMark, Error> {
    let snapshots = crate::format::snapshot_ids(location)?;
    let mut files = Vec::new();
    let mut pending = vec![(folder.to_path_buf(), String::new())];
    while let Some((dir, prefix)) = pending.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries {
            let entry = entry.map_err(Error::repository)?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let rel = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            let metadata = fs::symlink_metadata(entry.path()).map_err(Error::repository)?;
            if metadata.is_dir() {
                pending.push((entry.path(), rel.clone()));
            }
            let modified = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|age| age.as_nanos())
                .unwrap_or(0);
            files.push((rel, metadata.len(), modified));
        }
    }
    files.sort();
    Ok(QuietMark { snapshots, files })
}

/// Read cursors from every satchel snapshot.
pub fn cursors(location: &Location, password: &str) -> Result<Vec<Cursor>, Error> {
    let repo = open_indexed(location, password)?;
    let snaps = load_snaps(&repo, Lanes::All)?;
    let mut listed = Vec::new();
    for snap in snaps {
        listed.push(cursor_from(&snap));
    }
    Ok(listed)
}

/// Write the newest snapshot into an empty directory.
///
/// Only the recovery password and the repository location are required.
/// This follows the same snapshot `restic restore latest` would choose.
pub fn restore_latest(
    location: &Location,
    password: &str,
    destination: &Path,
) -> Result<(), Error> {
    let repo = open_indexed(location, password)?;
    let snaps = load_snaps(&repo, Lanes::All)?;
    let Some(snap) = snaps.iter().max_by(|left, right| {
        (left.time_unix, left.id.as_str()).cmp(&(right.time_unix, right.id.as_str()))
    }) else {
        return Err(Error::repository("repository has no satchel snapshot"));
    };
    fs::create_dir_all(destination).map_err(Error::repository)?;
    for (path, meta) in &snap.files {
        if meta.is_dir {
            continue;
        }
        let bytes = read_snapshot_file(&repo, snap.tree, path)?;
        write_under(destination, path, &bytes)?;
    }
    Ok(())
}

/// Read the bytes this device keeps for `path`.
///
/// A Baixar agora pin names the snapshot that was downloaded. Without a pin,
/// the snapshot that currently holds the file is used. A later mark does not
/// have to copy those bytes into its own tree.
pub fn read_followed(
    location: &Location,
    password: &str,
    device_id: &DeviceId,
    path: &str,
) -> Result<Vec<u8>, Error> {
    read_followed_in(location, password, device_id, None, path)
}

/// [`read_followed`] in one folder of the repository: `None` is the first.
pub fn read_followed_in(
    location: &Location,
    password: &str,
    device_id: &DeviceId,
    lane: Option<&str>,
    path: &str,
) -> Result<Vec<u8>, Error> {
    let path = normalize_path(path)?;
    let repo = open_indexed(location, password)?;
    let snaps = load_snaps(&repo, Lanes::One(lane))?;
    let latest = latest_by_device(&snaps);
    if let Some(our) = our_snap(&latest, device_id.as_str())
        && let Some(pinned) = our.state.once.get(&path)
    {
        return read_tree_at(&repo, &snaps, pinned, &path);
    }
    let found = winners(&latest);
    let Some(Winner::Present { snapshot_id, .. }) = found.get(&path) else {
        return Err(Error::MissingFile {
            snapshot: String::new(),
            path,
        });
    };
    read_tree_at(&repo, &snaps, snapshot_id, &path)
}

/// Write the newest version of `path`, the one the catalog shows, to the file `dest`.
///
/// The bytes go in chunks, so a large file is never held whole. `dest` is
/// replaced in one rename and keeps the modification time of the version.
/// Nothing is written to the repository: a document provider reads this way.
pub fn write_latest(
    location: &Location,
    password: &str,
    path: &str,
    dest: &Path,
) -> Result<(), Error> {
    write_latest_in(location, password, None, path, dest)
}

/// [`write_latest`] in one folder of the repository: `None` is the first.
pub fn write_latest_in(
    location: &Location,
    password: &str,
    lane: Option<&str>,
    path: &str,
    dest: &Path,
) -> Result<(), Error> {
    let path = normalize_path(path)?;
    let repo = open_indexed(location, password)?;
    let snaps = load_snaps(&repo, Lanes::One(lane))?;
    let latest = latest_by_device(&snaps);
    let found = winners(&latest);
    let Some(Winner::Present { snapshot_id, .. }) = found.get(&path) else {
        return Err(Error::MissingFile {
            snapshot: String::new(),
            path,
        });
    };
    let snap = latest
        .values()
        .find(|snap| snap.id == *snapshot_id)
        .ok_or_else(|| Error::repository(format!("missing snapshot {snapshot_id}")))?;
    copy_node_to(&repo, snap.tree, &path, dest)
}

/// Read one file from a snapshot. This is the history path, not the sync queue.
pub fn read_version(
    location: &Location,
    password: &str,
    snapshot_id: &str,
    path: &str,
) -> Result<Vec<u8>, Error> {
    let path = normalize_path(path)?;
    let repo = open_indexed(location, password)?;
    let snaps = load_snaps(&repo, Lanes::All)?;
    read_tree_at(&repo, &snaps, snapshot_id, &path)
}

fn read_tree_at(
    repo: &Repository<IndexedFullStatus>,
    snaps: &[Snap],
    snapshot_id: &str,
    path: &str,
) -> Result<Vec<u8>, Error> {
    let snap = snaps
        .iter()
        .find(|snap| snap.id == snapshot_id)
        .ok_or_else(|| Error::MissingFile {
            snapshot: snapshot_id.to_string(),
            path: path.to_string(),
        })?;
    read_snapshot_file(repo, snap.tree, path).map_err(|_| Error::MissingFile {
        snapshot: snapshot_id.to_string(),
        path: path.to_string(),
    })
}

fn cursor_from(snap: &Snap) -> Cursor {
    Cursor {
        snapshot_id: snap.id.clone(),
        parent_id: snap.parent_id.clone(),
        device_id: snap.device_id.clone(),
        time_unix: snap.time_unix,
    }
}

/// Every satchel snapshot. Only the newest one of each device has its file list:
/// older trees are read on demand, so a round does not grow with the history.
/// Which folders' snapshots to load.
#[derive(Clone, Copy)]
enum Lanes<'a> {
    /// Every folder. The newest-per-device file lists then mix folders, so only
    /// callers that read a snapshot by id use this.
    All,
    /// One folder: `None` is the first.
    One(Option<&'a str>),
}

fn load_snaps(repo: &Repository<IndexedFullStatus>, lanes: Lanes<'_>) -> Result<Vec<Snap>, Error> {
    let mut snapshots = Vec::new();
    for snapshot in repo.get_all_snapshots().map_err(Error::repository)? {
        let keep = match (lanes, parse_state(&snapshot)?) {
            (_, None) => false,
            (Lanes::All, Some(_)) => true,
            (Lanes::One(lane), Some(state)) => state.folder.as_deref() == lane,
        };
        if keep {
            snapshots.push(snapshot);
        }
    }
    let mut newest: BTreeMap<String, (i64, String)> = BTreeMap::new();
    for snapshot in &snapshots {
        if parse_state(snapshot)?.is_none() {
            continue;
        }
        let key = (
            snapshot.time.timestamp().as_second(),
            snapshot.id.to_hex().as_str().to_string(),
        );
        let entry = newest
            .entry(snapshot.hostname.clone())
            .or_insert(key.clone());
        if key > *entry {
            *entry = key;
        }
    }
    let mut snaps = Vec::new();
    for snapshot in snapshots {
        let Some(state) = parse_state(&snapshot)? else {
            continue;
        };
        let id = snapshot.id.to_hex().as_str().to_string();
        let is_newest = newest
            .get(&snapshot.hostname)
            .is_some_and(|(_, newest_id)| *newest_id == id);
        let files = if is_newest {
            list_tree(repo, snapshot.tree)?
        } else {
            BTreeMap::new()
        };
        snaps.push(Snap {
            id,
            parent_id: snapshot
                .parent
                .map(|parent| parent.to_hex().as_str().to_string()),
            device_id: snapshot.hostname,
            time_unix: snapshot.time.timestamp().as_second(),
            tree: snapshot.tree,
            state,
            files,
        });
    }
    Ok(snaps)
}

fn parse_state(snapshot: &SnapshotFile) -> Result<Option<StateDoc>, Error> {
    let Some(text) = snapshot.description.as_deref() else {
        return Ok(None);
    };
    if !text.contains("\"satchel\"") {
        return Ok(None);
    }
    let doc: StateDoc = serde_json::from_str(text).map_err(Error::repository)?;
    if doc.satchel != STATE_VERSION {
        return Err(Error::repository(format!(
            "unsupported snapshot state version {}",
            doc.satchel
        )));
    }
    Ok(Some(doc))
}

fn list_tree(
    repo: &Repository<IndexedFullStatus>,
    tree: TreeId,
) -> Result<BTreeMap<String, FileMeta>, Error> {
    let root = repo
        .node_from_path(tree, Path::new(""))
        .map_err(Error::repository)?;
    let listing = repo
        .ls(&root, &LsOptions::default())
        .map_err(Error::repository)?;
    let mut files = BTreeMap::new();
    for item in listing {
        let (path, node) = item.map_err(Error::repository)?;
        if !node.is_file() && !node.is_dir() {
            continue;
        }
        let text = path_to_rel(&path)?;
        let Some(text) = logical_path(&text) else {
            continue;
        };
        if text.is_empty() || is_marked(&text) {
            continue;
        }
        files.insert(
            text,
            FileMeta {
                size: node.meta.size,
                is_dir: node.is_dir(),
                mtime: node.meta.mtime,
                content: node.content.clone().unwrap_or_default(),
            },
        );
    }
    Ok(files)
}

fn latest_by_device(snaps: &[Snap]) -> BTreeMap<String, Snap> {
    let mut latest: BTreeMap<String, Snap> = BTreeMap::new();
    for snap in snaps {
        let replace = match latest.get(&snap.device_id) {
            None => true,
            Some(current) => {
                (snap.time_unix, snap.id.as_str()) > (current.time_unix, current.id.as_str())
            }
        };
        if replace {
            latest.insert(snap.device_id.clone(), snap.clone());
        }
    }
    latest
}

fn our_snap<'a>(latest: &'a BTreeMap<String, Snap>, device_id: &str) -> Option<&'a Snap> {
    latest.get(device_id)
}

fn winners(latest: &BTreeMap<String, Snap>) -> BTreeMap<String, Winner> {
    let mut found = BTreeMap::new();
    for snap in latest.values() {
        for (path, meta) in &snap.files {
            if meta.is_dir || is_marked(path) || snap.state.tombstones.contains(path) {
                continue;
            }
            consider(
                &mut found,
                path,
                Winner::Present {
                    snapshot_id: snap.id.clone(),
                    time_unix: snap.time_unix,
                    size: meta.size,
                },
            );
        }
        for path in &snap.state.tombstones {
            consider(
                &mut found,
                path,
                Winner::Deleted {
                    snapshot_id: snap.id.clone(),
                    time_unix: snap.time_unix,
                },
            );
        }
    }
    found
}

fn consider(found: &mut BTreeMap<String, Winner>, path: &str, next: Winner) {
    match found.get(path) {
        Some(current) if current.rank() >= next.rank() => {}
        _ => {
            found.insert(path.to_string(), next);
        }
    }
}

fn merged_follows(
    session: &BTreeMap<String, Follow>,
    our: Option<&Snap>,
) -> BTreeMap<String, Follow> {
    let mut follows = our
        .map(|snap| snap.state.follows.clone())
        .unwrap_or_default();
    for (path, follow) in session {
        follows.insert(path.clone(), *follow);
    }
    follows
}

fn cards_for(latest: &BTreeMap<String, Snap>, ids: &[String]) -> Vec<DeviceCard> {
    let mut cards = Vec::new();
    for id in ids {
        let Some(snap) = latest.get(id) else {
            continue;
        };
        let name;
        let os;
        let enrolled_unix;
        let main;
        if let Some(intro) = &snap.state.intro {
            name = Some(intro.name.clone());
            os = Some(intro.os.clone());
            enrolled_unix = Some(intro.enrolled_unix);
            main = intro.main;
        } else {
            name = None;
            os = None;
            enrolled_unix = None;
            main = false;
        }
        cards.push(DeviceCard {
            id: id.clone(),
            name,
            os,
            enrolled_unix,
            last_unix: snap.time_unix,
            main,
        });
    }
    cards
}

fn checked_label(value: &str) -> Result<String, Error> {
    let count = value.chars().count();
    if count == 0 || count > 64 {
        return Err(Error::Label);
    }
    for character in value.chars() {
        if character.is_control() {
            return Err(Error::Label);
        }
    }
    Ok(value.to_string())
}

fn devices_keeping(latest: &BTreeMap<String, Snap>, path: &str) -> Vec<String> {
    let mut devices = Vec::new();
    for snap in latest.values() {
        let Some(follow) = follow_for(&snap.state.follows, path) else {
            continue;
        };
        if matches!(follow, Follow::Once | Follow::Always) {
            devices.push(snap.device_id.clone());
        }
    }
    devices.sort();
    devices
}

fn collect_conflicts(latest: &BTreeMap<String, Snap>) -> Vec<MarkedConflict> {
    let mut conflicts = Vec::new();
    let mut seen = BTreeSet::new();
    for snap in latest.values() {
        for conflict in resolve_conflicts(&snap.state.conflicts, &snap.id) {
            let Some(snapshot_id) = conflict.snapshot_id.clone() else {
                continue;
            };
            if !seen.insert(conflict.marked_path.clone()) {
                continue;
            }
            conflicts.push(MarkedConflict {
                path: conflict.path,
                marked_path: conflict.marked_path,
                device_id: conflict.device_id,
                snapshot_id,
            });
        }
    }
    conflicts
}

fn resolve_conflicts(conflicts: &[StoredConflict], snapshot_id: &str) -> Vec<StoredConflict> {
    let mut resolved = Vec::new();
    for conflict in conflicts {
        let mut conflict = conflict.clone();
        if conflict.snapshot_id.is_none() {
            conflict.snapshot_id = Some(snapshot_id.to_string());
        }
        resolved.push(conflict);
    }
    resolved
}

fn published_doc(snap: &Snap) -> StateDoc {
    StateDoc {
        satchel: STATE_VERSION,
        follows: snap.state.follows.clone(),
        tombstones: snap.state.tombstones.clone(),
        once: snap.state.once.clone(),
        conflicts: resolve_conflicts(&snap.state.conflicts, &snap.id),
        intro: snap.state.intro.clone(),
        wake: snap.state.wake.clone(),
        folder: snap.state.folder.clone(),
        folder_name: snap.state.folder_name.clone(),
    }
}

fn follow_for(follows: &BTreeMap<String, Follow>, path: &str) -> Option<Follow> {
    if let Some(follow) = follows.get(path) {
        return Some(*follow);
    }
    let mut best: Option<(&str, Follow)> = None;
    for (mark, follow) in follows {
        if path_is_inside(path, mark) {
            let replace = match best {
                None => true,
                Some((current, _)) => mark.len() > current.len(),
            };
            if replace {
                best = Some((mark.as_str(), *follow));
            }
        }
    }
    best.map(|(_, follow)| follow)
}

fn path_is_inside(path: &str, dir: &str) -> bool {
    let Some(rest) = path.strip_prefix(dir) else {
        return false;
    };
    rest.starts_with('/')
}

fn repo_path(logical: &str) -> String {
    format!("{TREE_ROOT}/{logical}")
}

fn logical_path(repo_path: &str) -> Option<String> {
    if repo_path == TREE_ROOT {
        return None;
    }
    repo_path
        .strip_prefix(&format!("{TREE_ROOT}/"))
        .map(ToString::to_string)
}

pub(crate) fn is_marked(path: &str) -> bool {
    let name = path.rsplit_once('/').map(|(_, name)| name).unwrap_or(path);
    name.contains(CONFLICT_MARK)
}

pub(crate) fn normalize_path(path: &str) -> Result<String, Error> {
    let path = path.trim_end_matches('/');
    if path.is_empty() || Path::new(path).is_absolute() {
        return Err(Error::Path {
            path: path.to_string(),
        });
    }
    let mut parts = Vec::new();
    for part in path.split('/') {
        if part.is_empty() || part == "." || part == ".." || part.contains('\\') {
            return Err(Error::Path {
                path: path.to_string(),
            });
        }
        parts.push(part);
    }
    Ok(parts.join("/"))
}

fn path_to_rel(path: &Path) -> Result<String, Error> {
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => {
                let text = part.to_str().ok_or_else(|| {
                    Error::repository(format!("path `{}` is not valid unicode", path.display()))
                })?;
                parts.push(text);
            }
            Component::CurDir => {}
            Component::RootDir | Component::ParentDir | Component::Prefix(_) => {
                return Err(Error::Path {
                    path: path.display().to_string(),
                });
            }
        }
    }
    Ok(parts.join("/"))
}

pub(crate) fn work_path(work: &Path, rel: &str) -> Result<PathBuf, Error> {
    let rel = normalize_path(rel)?;
    let mut path = work.to_path_buf();
    for part in rel.split('/') {
        path.push(part);
    }
    Ok(path)
}

pub(crate) fn write_under(root: &Path, rel: &str, bytes: &[u8]) -> Result<(), Error> {
    let path = work_path(root, rel)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(Error::repository)?;
    }
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| Error::repository("file name is not valid unicode"))?;
    let temp = path.with_file_name(format!(".{name}.satchel-write"));
    fs::write(&temp, bytes).map_err(Error::repository)?;
    fs::rename(&temp, &path).map_err(Error::repository)?;
    Ok(())
}

pub(crate) fn remove_work(work: &Path, rel: &str) -> Result<(), Error> {
    let path = work_path(work, rel)?;
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.file_type().is_file() => {
            fs::remove_file(&path).map_err(Error::repository)?;
        }
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(Error::repository(err)),
    }
    Ok(())
}

fn work_is_empty(work: &Path) -> Result<bool, Error> {
    let mut pending = vec![work.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir).map_err(Error::repository)? {
            let entry = entry.map_err(Error::repository)?;
            let metadata = fs::symlink_metadata(entry.path()).map_err(Error::repository)?;
            if metadata.file_type().is_symlink() {
                continue;
            }
            if metadata.is_dir() {
                pending.push(entry.path());
                continue;
            }
            if metadata.is_file() {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

pub(crate) fn regular_files(folder: &Path) -> Result<Vec<String>, Error> {
    let mut files = Vec::new();
    let mut pending = vec![(folder.to_path_buf(), String::new())];
    while let Some((dir, prefix)) = pending.pop() {
        for entry in fs::read_dir(&dir).map_err(Error::repository)? {
            let entry = entry.map_err(Error::repository)?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if name.ends_with(".satchel-read") || name.ends_with(".satchel-write") {
                continue;
            }
            let rel = if prefix.is_empty() {
                name.to_string()
            } else {
                format!("{prefix}/{name}")
            };
            let metadata = fs::symlink_metadata(entry.path()).map_err(Error::repository)?;
            if metadata.file_type().is_symlink() {
                continue;
            }
            if metadata.is_dir() {
                pending.push((entry.path(), rel));
                continue;
            }
            if !metadata.is_file() || is_marked(&rel) {
                continue;
            }
            files.push(rel);
        }
    }
    Ok(files)
}

fn scan_followed(
    work: &Path,
    follows: &BTreeMap<String, Follow>,
    want: Follow,
) -> Result<BTreeMap<String, Seen>, Error> {
    let mut found = BTreeMap::new();
    let mut pending = vec![(work.to_path_buf(), String::new())];
    while let Some((dir, prefix)) = pending.pop() {
        for entry in fs::read_dir(&dir).map_err(Error::repository)? {
            let entry = entry.map_err(Error::repository)?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if name.ends_with(".satchel-read") || name.ends_with(".satchel-write") {
                continue;
            }
            let rel = if prefix.is_empty() {
                name.to_string()
            } else {
                format!("{prefix}/{name}")
            };
            let metadata = fs::symlink_metadata(entry.path()).map_err(Error::repository)?;
            if metadata.file_type().is_symlink() {
                continue;
            }
            if metadata.is_dir() {
                pending.push((entry.path(), rel));
                continue;
            }
            if !metadata.is_file() || is_marked(&rel) {
                continue;
            }
            if follow_for(follows, &rel) != Some(want) {
                continue;
            }
            found.insert(rel, seen_from(&metadata));
        }
    }
    Ok(found)
}

fn fill_stage(
    stage: &Path,
    work: &Path,
    follows: &BTreeMap<String, Follow>,
    marks: &[(StoredConflict, PathBuf)],
) -> Result<(), Error> {
    fs::create_dir_all(stage).map_err(Error::repository)?;
    let files = scan_followed(work, follows, Follow::Always)?;
    for rel in files.keys() {
        link_into(&work_path(work, rel)?, &work_path(stage, rel)?)?;
    }
    for (conflict, held) in marks {
        link_into(held, &work_path(stage, &conflict.marked_path)?)?;
    }
    Ok(())
}

/// The temporary name a file is written under before it replaces `target`.
pub(crate) fn temp_beside(target: &Path) -> Result<PathBuf, Error> {
    let name = target
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| Error::repository("file name is not valid unicode"))?;
    Ok(target.with_file_name(format!(".{name}.satchel-write")))
}

/// Copy `source` to `rel` under `root`, replacing it in one rename.
pub(crate) fn copy_file_into(source: &Path, root: &Path, rel: &str) -> Result<(), Error> {
    let target = work_path(root, rel)?;
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(Error::repository)?;
    }
    let temp = temp_beside(&target)?;
    fs::copy(source, &temp).map_err(Error::repository)?;
    fs::rename(&temp, &target).map_err(Error::repository)
}

/// Put `source` at `target` as a hard link, or a copy with the same mtime across filesystems.
fn link_into(source: &Path, target: &Path) -> Result<(), Error> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(Error::repository)?;
    }
    if fs::hard_link(source, target).is_ok() {
        return Ok(());
    }
    fs::copy(source, target).map_err(Error::repository)?;
    let modified = fs::metadata(source)
        .and_then(|metadata| metadata.modified())
        .map_err(Error::repository)?;
    fs::File::options()
        .write(true)
        .open(target)
        .and_then(|file| file.set_modified(modified))
        .map_err(Error::repository)
}

fn seen_from(metadata: &fs::Metadata) -> Seen {
    Seen {
        size: metadata.len(),
        mtime: metadata
            .modified()
            .ok()
            .and_then(|time| Timestamp::try_from(time).ok()),
    }
}

/// The regular file at `path`, or `None` when there is none.
fn seen_at(path: &Path) -> Result<Option<Seen>, Error> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => Ok(Some(seen_from(&metadata))),
        Ok(_) => Ok(None),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(Error::repository(err)),
    }
}

/// Write `path` from `tree` into `root` in chunks, with the stored modification time.
fn copy_out(
    repo: &Repository<IndexedFullStatus>,
    tree: TreeId,
    path: &str,
    root: &Path,
) -> Result<(), Error> {
    copy_node_to(repo, tree, path, &work_path(root, path)?)
}

/// Write `path` from `tree` to the file `target` in chunks, with the stored modification time.
fn copy_node_to(
    repo: &Repository<IndexedFullStatus>,
    tree: TreeId,
    path: &str,
    target: &Path,
) -> Result<(), Error> {
    let node = repo
        .node_from_path(tree, Path::new(&repo_path(path)))
        .map_err(Error::repository)?;
    if !node.is_file() {
        return Err(Error::repository(format!("`{path}` is not a file")));
    }
    let open = repo.open_file(&node).map_err(Error::repository)?;
    let size = usize::try_from(node.meta.size)
        .map_err(|_| Error::repository(format!("`{path}` is too large")))?;
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(Error::repository)?;
    }
    let temp = temp_beside(target)?;
    let mut file = fs::File::create(&temp).map_err(Error::repository)?;
    let mut offset = 0_usize;
    while offset < size {
        let bytes = repo
            .read_file_at(&open, offset, CHUNK.min(size - offset))
            .map_err(Error::repository)?;
        if bytes.is_empty() {
            break;
        }
        file.write_all(&bytes).map_err(Error::repository)?;
        offset += bytes.len();
    }
    if let Some(mtime) = node.meta.mtime {
        file.set_modified(std::time::SystemTime::from(mtime))
            .map_err(Error::repository)?;
    }
    drop(file);
    fs::rename(&temp, target).map_err(Error::repository)?;
    Ok(())
}

fn canonical_text(path: &Path) -> Result<String, Error> {
    let canonical = fs::canonicalize(path).map_err(Error::repository)?;
    canonical
        .into_os_string()
        .into_string()
        .map_err(|_| Error::repository(format!("path `{}` is not valid unicode", path.display())))
}

fn read_snapshot_file(
    repo: &Repository<IndexedFullStatus>,
    tree: TreeId,
    path: &str,
) -> Result<Vec<u8>, Error> {
    let node = repo
        .node_from_path(tree, Path::new(&repo_path(path)))
        .map_err(Error::repository)?;
    if !node.is_file() {
        return Err(Error::repository(format!("`{path}` is not a file")));
    }
    let open = repo.open_file(&node).map_err(Error::repository)?;
    let size = usize::try_from(node.meta.size)
        .map_err(|_| Error::repository(format!("`{path}` is too large")))?;
    let bytes = repo
        .read_file_at(&open, 0, size)
        .map_err(Error::repository)?;
    Ok(bytes.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_follow_covers_a_new_child_and_an_explicit_child_wins() {
        let mut follows = BTreeMap::new();
        follows.insert("docs".to_string(), Follow::Always);
        follows.insert("docs/secret.txt".to_string(), Follow::See);
        assert_eq!(follow_for(&follows, "docs/a.txt"), Some(Follow::Always));
        assert_eq!(follow_for(&follows, "docs/secret.txt"), Some(Follow::See));
        assert_eq!(follow_for(&follows, "other.txt"), None);
    }

    #[test]
    fn marked_names_and_parent_segments_are_rejected() {
        assert!(is_marked(
            "docs/a.txt.satchel-conflict-0123456789abcdef0123456789abcdef-10"
        ));
        assert!(normalize_path("../a.txt").is_err());
        assert!(normalize_path("/etc/passwd").is_err());
        assert_eq!(normalize_path("docs/a.txt").expect("path"), "docs/a.txt");
    }

    #[test]
    fn introduced_name_is_listed_and_stays_out_of_the_key_file() {
        let workspace = tempfile::tempdir().expect("temp dir");
        let repository = workspace.path().join("repository");
        let source = workspace.path().join("source");
        fs::create_dir_all(&repository).expect("repository");
        fs::create_dir_all(&source).expect("source");
        fs::write(source.join("kept.txt"), b"kept-bytes").expect("file");
        let holder = DeviceId::parse("0123456789abcdef0123456789abcdef").expect("id");
        let location = Location::Directory(repository.clone());
        init(&location, "recovery-password", &holder).expect("init");
        let mut publisher =
            Client::open(holder.clone(), &source, "recovery-password").expect("open");
        assert!(publisher.introduce("", "exemplo").is_err());
        publisher
            .introduce("Publicador", "exemplo")
            .expect("introduce");
        publisher
            .follow("kept.txt", Follow::Always)
            .expect("follow");
        publisher.set_clock(1_700_000_000).expect("clock");
        publisher.sync(&location).expect("sync");

        let reader = DeviceId::parse("fedcba9876543210fedcba9876543210").expect("reader");
        let listed = Client::open(reader, workspace.path().join("work"), "recovery-password")
            .expect("reader")
            .catalog(&location)
            .expect("catalog");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].holders.len(), 1);
        let card = &listed[0].holders[0];
        assert_eq!(card.id, holder.as_str());
        assert_eq!(card.name.as_deref(), Some("Publicador"));
        assert_eq!(card.os.as_deref(), Some("exemplo"));
        assert_eq!(card.enrolled_unix, Some(1_700_000_000));
        assert_eq!(card.last_unix, 1_700_000_000);

        let mut renamed =
            Client::open(holder.clone(), &source, "recovery-password").expect("reopen");
        renamed.introduce("Outro nome", "exemplo").expect("rename");
        renamed.set_clock(1_700_000_060).expect("later");
        renamed.sync(&location).expect("rename sync");
        let again = Client::open(
            DeviceId::parse("fedcba9876543210fedcba9876543210").expect("reader"),
            workspace.path().join("work-2"),
            "recovery-password",
        )
        .expect("reader")
        .catalog(&location)
        .expect("catalog");
        let card = &again[0].holders[0];
        assert_eq!(card.name.as_deref(), Some("Outro nome"));
        assert_eq!(card.enrolled_unix, Some(1_700_000_000));
        assert_eq!(card.last_unix, 1_700_000_060);

        let mut saw_key = false;
        for entry in fs::read_dir(repository.join("keys")).expect("keys") {
            let entry = entry.expect("entry");
            let text = fs::read_to_string(entry.path()).expect("key");
            assert!(!text.contains("Publicador"));
            assert!(!text.contains("Outro nome"));
            assert!(!text.contains("exemplo"));
            assert!(text.contains(holder.as_str()));
            let value: serde_json::Value = serde_json::from_str(&text).expect("json");
            assert!(value.get("created").is_none());
            saw_key = true;
        }
        assert!(saw_key);
    }
}
