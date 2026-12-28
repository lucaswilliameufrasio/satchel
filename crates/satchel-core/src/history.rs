//! Old versions and removed files, read from the snapshots a folder already has.
//!
//! Every sync that changes something writes a snapshot, and nothing in Satchel
//! deletes snapshots. A deletion on one device removes the work copy on the
//! others, but the bytes stay in the older snapshots. This module lists them
//! and writes one back into the folder, where the next sync sends it as a
//! normal local change. Nothing here writes to the repository.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use rustic_core::jiff::{Timestamp, tz::TimeZone};
use rustic_core::{DataId, IndexedFullStatus, Repository, TreeId};

use super::{
    Lanes, Snap, Winner, copy_node_to, is_marked, latest_by_device, list_tree, load_snaps,
    normalize_path, repo_path, winners, work_path,
};
use crate::Error;
use crate::format::{Location, open_indexed};

/// One distinct content a file had. Rows with the same bytes are folded into one.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FileVersion {
    /// Newest snapshot that held these bytes. Pass it to [`restore_version`].
    pub snapshot_id: String,
    /// Opaque id of the device that wrote that snapshot.
    pub device_id: String,
    /// Time of that snapshot, as seconds since the Unix epoch. Contents that
    /// came back (A, then B, then A again) sort by their latest appearance.
    pub time_unix: i64,
    /// Size in bytes.
    pub size: u64,
}

/// A file the folder no longer has, with the last version the history kept.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RemovedFile {
    /// Relative path using `/`.
    pub path: String,
    /// Newest snapshot that still held the file. Pass it to [`restore_version`].
    pub snapshot_id: String,
    /// Time of that snapshot.
    pub time_unix: i64,
    /// Size of that version.
    pub size: u64,
}

/// Every distinct version of `path` in one folder, newest first.
///
/// `lane` is the folder id: `None` for the repository's first folder. A path
/// that never existed gives an empty list. Besides the newest file list of each
/// device, which every repository read loads, only the trees on the path are read.
pub fn file_versions(
    location: &Location,
    password: &str,
    lane: Option<&str>,
    path: &str,
) -> Result<Vec<FileVersion>, Error> {
    let path = normalize_path(path)?;
    let repo = open_indexed(location, password)?;
    let mut snaps = oldest_first(load_snaps(&repo, Lanes::One(lane))?);
    snaps.reverse();
    let mut seen_trees = BTreeSet::new();
    let mut seen_content: BTreeSet<Vec<DataId>> = BTreeSet::new();
    let mut versions = Vec::new();
    for snap in &snaps {
        if !seen_trees.insert(snap.tree) {
            continue;
        }
        let Some((size, content)) = file_at(&repo, snap.tree, &path) else {
            continue;
        };
        if seen_content.insert(content) {
            versions.push(FileVersion {
                snapshot_id: snap.id.clone(),
                device_id: snap.device_id.clone(),
                time_unix: snap.time_unix,
                size,
            });
        }
    }
    Ok(versions)
}

/// Files that some snapshot of the folder held and that no device keeps now, newest first.
///
/// This reads the file list of every snapshot of the folder once, so it costs
/// more than a sync round; call it when someone opens the history.
pub fn removed_files(
    location: &Location,
    password: &str,
    lane: Option<&str>,
) -> Result<Vec<RemovedFile>, Error> {
    let repo = open_indexed(location, password)?;
    let snaps = load_snaps(&repo, Lanes::One(lane))?;
    let mut present = BTreeSet::new();
    for (path, winner) in winners(&latest_by_device(&snaps)) {
        if matches!(winner, Winner::Present { .. }) {
            present.insert(path);
        }
    }
    let mut snaps = oldest_first(snaps);
    snaps.reverse();
    let mut seen_trees = BTreeSet::new();
    let mut found: BTreeMap<String, RemovedFile> = BTreeMap::new();
    for snap in &snaps {
        if !seen_trees.insert(snap.tree) {
            continue;
        }
        for (path, meta) in list_tree(&repo, snap.tree)? {
            if meta.is_dir || is_marked(&path) || present.contains(&path) {
                continue;
            }
            found.entry(path.clone()).or_insert(RemovedFile {
                path,
                snapshot_id: snap.id.clone(),
                time_unix: snap.time_unix,
                size: meta.size,
            });
        }
    }
    let mut removed: Vec<RemovedFile> = found.into_values().collect();
    removed
        .sort_by(|left, right| (right.time_unix, &left.path).cmp(&(left.time_unix, &right.path)));
    Ok(removed)
}

/// Write the version of `path` held by `snapshot_id` into `folder`, and say where.
///
/// When `folder` has no file at `path`, the version goes there: a removed file
/// comes back. Otherwise it goes beside, as `name (YYYY-MM-DD HH.MM).ext` in
/// the snapshot's local time, numbered when that name is taken, so the current
/// file and earlier restores are never overwritten. The next sync sends it.
/// Returns the relative path written.
pub fn restore_version(
    location: &Location,
    password: &str,
    lane: Option<&str>,
    snapshot_id: &str,
    path: &str,
    folder: &Path,
) -> Result<String, Error> {
    let path = normalize_path(path)?;
    if !folder.is_dir() {
        return Err(Error::SourceDirectory {
            path: folder.to_path_buf(),
        });
    }
    let repo = open_indexed(location, password)?;
    let snaps = load_snaps(&repo, Lanes::One(lane))?;
    let missing = || Error::MissingFile {
        snapshot: snapshot_id.to_string(),
        path: path.clone(),
    };
    let snap = snaps
        .iter()
        .find(|snap| snap.id == snapshot_id)
        .ok_or_else(missing)?;
    if file_at(&repo, snap.tree, &path).is_none() {
        return Err(missing());
    }
    let target = free_name(folder, &path, snap.time_unix)?;
    copy_node_to(&repo, snap.tree, &path, &work_path(folder, &target)?)?;
    Ok(target)
}

fn oldest_first(mut snaps: Vec<Snap>) -> Vec<Snap> {
    snaps.sort_by(|left, right| {
        (left.time_unix, left.id.as_str()).cmp(&(right.time_unix, right.id.as_str()))
    });
    snaps
}

/// Size and content ids of the regular file at `path`, if the tree has one.
fn file_at(
    repo: &Repository<IndexedFullStatus>,
    tree: TreeId,
    path: &str,
) -> Option<(u64, Vec<DataId>)> {
    let node = repo
        .node_from_path(tree, Path::new(&repo_path(path)))
        .ok()?;
    if !node.is_file() {
        return None;
    }
    Some((node.meta.size, node.content.clone().unwrap_or_default()))
}

/// `path` itself when nothing is there, else a dated name beside it that is free.
fn free_name(folder: &Path, path: &str, time_unix: i64) -> Result<String, Error> {
    if !taken(folder, path)? {
        return Ok(path.to_string());
    }
    let (dir, name) = match path.rsplit_once('/') {
        Some((dir, name)) => (Some(dir), name),
        None => (None, path),
    };
    let (stem, extension) = match name.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => (stem, Some(extension)),
        _ => (name, None),
    };
    let stamp = Timestamp::from_second(time_unix)
        .map_err(Error::repository)?
        .to_zoned(TimeZone::system())
        .strftime("%Y-%m-%d %H.%M")
        .to_string();
    for number in 1_u32..10_000 {
        let label = if number == 1 {
            stamp.clone()
        } else {
            format!("{stamp} {number}")
        };
        let file = match extension {
            Some(extension) => format!("{stem} ({label}).{extension}"),
            None => format!("{stem} ({label})"),
        };
        let candidate = match dir {
            Some(dir) => format!("{dir}/{file}"),
            None => file,
        };
        if !taken(folder, &candidate)? {
            return Ok(candidate);
        }
    }
    Err(Error::repository("no free name beside the file"))
}

fn taken(folder: &Path, rel: &str) -> Result<bool, Error> {
    match fs::symlink_metadata(work_path(folder, rel)?) {
        Ok(_) => Ok(true),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(Error::repository(err)),
    }
}
