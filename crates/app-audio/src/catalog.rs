//! From a [`SystemSnapshot`] to the list of apps: processes grouped by settings key, the output
//! each app's audio goes to, and what changed between two readings.

use crate::model::{app_key, display_name, AudioProcess, ObjectId, OutputDevice, SystemSnapshot};
use std::collections::{BTreeMap, BTreeSet};

/// One app: every process that shares a settings key (e.g. several helper processes).
#[derive(Clone, Debug, PartialEq)]
pub struct AppEntry {
    /// Settings key ([`app_key`]).
    pub key: String,
    /// Display name (from the first process, by object id).
    pub name: String,
    /// The processes, sorted by object id.
    pub processes: Vec<AudioProcess>,
}

impl AppEntry {
    /// True while any of the app's processes runs audio output.
    pub fn running_output(&self) -> bool {
        self.processes.iter().any(|p| p.running_output)
    }

    /// The process object ids, sorted (what a tap is created for).
    pub fn object_ids(&self) -> Vec<ObjectId> {
        self.processes.iter().map(|p| p.object_id).collect()
    }
}

/// Groups the snapshot's processes by settings key. Leaves out the process `own_pid` (the
/// app itself: tapping its own output would feed back or silence it) and processes without a
/// key.
pub fn group_apps(snapshot: &SystemSnapshot, own_pid: i32) -> BTreeMap<String, AppEntry> {
    let mut apps: BTreeMap<String, AppEntry> = BTreeMap::new();
    let mut processes: Vec<&AudioProcess> =
        snapshot.processes.iter().filter(|p| p.pid != own_pid && p.object_id != 0).collect();
    processes.sort_by_key(|p| p.object_id);
    for process in processes {
        let Some(key) = app_key(process) else { continue };
        apps.entry(key.clone())
            .or_insert_with(|| AppEntry { key, name: display_name(process), processes: Vec::new() })
            .processes
            .push(process.clone());
    }
    apps
}

/// The device an app's processed audio is played to: the one output device all its processes
/// play to, when there is exactly one and it resolved; otherwise the default output.
pub fn choose_output<'a>(entry: &AppEntry, snapshot: &'a SystemSnapshot) -> Option<&'a OutputDevice> {
    let used: BTreeSet<ObjectId> = entry.processes.iter().flat_map(|p| p.output_devices.iter().copied()).collect();
    if used.len() == 1 {
        if let Some(device) = used.first().and_then(|id| snapshot.device(*id)) {
            return Some(device);
        }
    }
    snapshot.default_output.and_then(|id| snapshot.device(id))
}

/// Apps that appeared and disappeared between two groupings.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AppDiff {
    /// Keys only in the new grouping.
    pub appeared: Vec<String>,
    /// Keys only in the old grouping.
    pub vanished: Vec<String>,
    /// Keys in both whose set of process objects changed.
    pub changed: Vec<String>,
}

impl AppDiff {
    pub fn is_empty(&self) -> bool {
        self.appeared.is_empty() && self.vanished.is_empty() && self.changed.is_empty()
    }
}

/// Compares two groupings (keys come out sorted).
pub fn diff(old: &BTreeMap<String, AppEntry>, new: &BTreeMap<String, AppEntry>) -> AppDiff {
    let mut out = AppDiff::default();
    for (key, entry) in new {
        match old.get(key) {
            None => out.appeared.push(key.clone()),
            Some(before) if before.object_ids() != entry.object_ids() => out.changed.push(key.clone()),
            Some(_) => {}
        }
    }
    out.vanished = old.keys().filter(|k| !new.contains_key(*k)).cloned().collect();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process(object_id: ObjectId, pid: i32, bundle: &str, running: bool, devices: &[ObjectId]) -> AudioProcess {
        AudioProcess {
            object_id,
            pid,
            bundle_id: Some(bundle.to_string()),
            executable: None,
            running_output: running,
            output_devices: devices.to_vec(),
        }
    }

    fn device(id: ObjectId, uid: &str) -> OutputDevice {
        OutputDevice { id, uid: uid.into(), name: uid.into(), sample_rate: 48_000.0, input_streams: Some(0) }
    }

    fn snapshot(processes: Vec<AudioProcess>) -> SystemSnapshot {
        SystemSnapshot {
            processes,
            default_output: Some(1),
            devices: vec![device(1, "speakers"), device(2, "headphones")],
        }
    }

    #[test]
    fn processes_group_by_key_without_the_own_process() {
        let s = snapshot(vec![
            process(30, 300, "org.example.browser.helper", false, &[]),
            process(20, 200, "org.example.browser.helper", true, &[1]),
            process(10, 100, "org.example.player", false, &[]),
            process(40, 999, "org.example.self", true, &[1]),
            AudioProcess { object_id: 50, pid: 500, ..AudioProcess::default() },
        ]);
        let apps = group_apps(&s, 999);
        assert_eq!(apps.keys().collect::<Vec<_>>(), ["org.example.browser.helper", "org.example.player"]);
        let browser = &apps["org.example.browser.helper"];
        assert_eq!(browser.object_ids(), [20, 30]);
        assert!(browser.running_output());
        assert!(!apps["org.example.player"].running_output());
    }

    #[test]
    fn output_is_the_single_device_in_use_or_the_default() {
        let s = snapshot(vec![
            process(10, 100, "pinned", true, &[2]),
            process(20, 200, "default", true, &[1]),
            process(30, 300, "idle", false, &[]),
            process(40, 400, "split", true, &[1]),
            process(41, 401, "split", true, &[2]),
            process(50, 500, "unknown-device", true, &[9]),
        ]);
        let apps = group_apps(&s, 0);
        let out = |key: &str| choose_output(&apps[key], &s).map(|d| d.uid.clone());
        assert_eq!(out("pinned").as_deref(), Some("headphones"));
        assert_eq!(out("default").as_deref(), Some("speakers"));
        assert_eq!(out("idle").as_deref(), Some("speakers"));
        assert_eq!(out("split").as_deref(), Some("speakers"));
        assert_eq!(out("unknown-device").as_deref(), Some("speakers"));
        let no_default = SystemSnapshot { default_output: None, ..s.clone() };
        assert_eq!(choose_output(&apps["idle"], &no_default), None);
    }

    #[test]
    fn diff_reports_appeared_vanished_and_changed() {
        let before = group_apps(&snapshot(vec![process(10, 1, "a", true, &[]), process(20, 2, "b", true, &[])]), 0);
        let after = group_apps(
            &snapshot(vec![process(11, 1, "a", true, &[]), process(30, 3, "c", false, &[]), process(20, 2, "b", false, &[])]),
            0,
        );
        let d = diff(&before, &after);
        assert_eq!(d.appeared, ["c"]);
        assert_eq!(d.changed, ["a"], "a new process object id (coreaudiod restart) is a change");
        assert!(d.vanished.is_empty(), "b only stopped playing");
        let gone = diff(&after, &BTreeMap::new());
        assert_eq!(gone.vanished, ["a", "b", "c"]);
        assert!(diff(&after, &after).is_empty());
    }
}
