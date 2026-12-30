//! Erase what this app recorded about terminal use on this computer: replays,
//! connection records, typed commands, saved AI tool output, desktop screenshots
//! and the SSH debug log. Hosts, keys, chats, starred records and videos stay.
use super::*;

/// Asks every window of this profile to drop the copies it holds in memory.
pub(crate) struct UsageTracesCleared(pub PathBuf);
impl gpui_kit::Global for UsageTracesCleared {}

impl VaultRuntime {
    pub(crate) fn clear_usage_traces(&mut self) -> Result<(), DomainError> {
        let mut failed = Vec::new();
        let mut keep = |result: Result<(), String>| failed.extend(result.err());
        keep(self
            .update_shell_history(true, |rows, completions| {
                rows.clear();
                completions.clear();
            })
            .map_err(|e| e.to_string()));
        let mut starred = std::collections::HashSet::new();
        keep(self
            .edit_history(|logs| {
                logs.retain_mut(|log| {
                    let meta = log.remote_desktop_meta.as_mut();
                    if log.saved {
                        starred.extend(meta.and_then(|m| m.thumbnail_id.clone()));
                        return true;
                    }
                    let desktop = meta.is_some();
                    if let Some(meta) = meta {
                        meta.thumbnail_id = None;
                    }
                    secret_seal::clear_log_replay(log);
                    // A video needs its record, and an open desktop tab still updates its own.
                    !netcatty_domain::session_log::recording_clips(log).is_empty()
                        || (desktop && log.end_time.is_none())
                });
                Ok(false)
            })
            .map_err(|e| e.to_string()));
        // Continue after an error, so one locked file does not keep the rest.
        let root = self.root_dir().to_path_buf();
        keep(crate::runtime::rdp_vnc_runtime::recording_store::clear_screenshots(&root, &starred));
        keep(netcatty_transport::ai::ToolOutputProfile::clear(&root).map_err(|e| e.to_string()));
        keep(netcatty_transport::ssh::diagnostics::clear().map_err(|e| e.to_string()));
        if failed.is_empty() {
            Ok(())
        } else {
            Err(DomainError::Storage(failed.join("\n")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clearing_usage_traces_keeps_hosts_starred_records_and_videos() {
        let dir = tempfile::tempdir().unwrap();
        let mut vault = VaultRuntime::open_in_dir(dir.path().into(), true).unwrap();
        vault.create_group("Kept").unwrap();
        let id = |n: u8| format!("00000000-0000-4000-8000-0000000000{n:02}");
        let row = |name: &str, extra: serde_json::Value| -> ConnectionLog {
            let mut value = serde_json::json!({
                "id": name, "hostId": "h", "hostLabel": "H", "hostname": "example.invalid",
                "username": "u", "protocol": "ssh", "startTime": 10, "endTime": 20,
                "localUsername": "l", "localHostname": "m", "saved": false, "terminalData": "secret output"
            });
            value.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            serde_json::from_value(value).unwrap()
        };
        for log in [
            row("plain", serde_json::json!({})),
            row("starred", serde_json::json!({"saved": true})),
            row("shot", serde_json::json!({"protocol":"rdp","remoteDesktopMeta":{"thumbnailId":id(1)}})),
            row("shot-starred", serde_json::json!({"protocol":"rdp","saved":true,"remoteDesktopMeta":{"thumbnailId":id(2)}})),
            row("video", serde_json::json!({"protocol":"rdp","recordingId":id(3)})),
        ] {
            vault.record_connection_log(log).unwrap();
        }
        let media = dir.path().join("recordings");
        fs::create_dir_all(&media).unwrap();
        for name in [format!("{}.jpg", id(1)), format!("{}.jpg", id(2)), format!("{}.jpg", id(3)), format!("{}.webm", id(3))] {
            fs::write(media.join(name), b"x").unwrap();
        }
        let output = dir.path().join("tool-outputs/chat");
        fs::create_dir_all(&output).unwrap();
        fs::write(output.join("tool-output-1.txt"), "secret").unwrap();
        vault
            .update_shell_history(false, |rows, completions| {
                rows.push(serde_json::from_value(serde_json::json!({"id":"1","command":"mysql -psecret",
                    "sessionId":"s","hostLabel":"H","hostId":"h","timestamp":1})).unwrap());
                netcatty_domain::completion_history::record(completions, "mysql -psecret", "h", "linux", 1);
            })
            .unwrap();

        vault.clear_usage_traces().unwrap();
        let after = vault.reopen().unwrap();
        let mut ids: Vec<_> = after.snapshot().connection_logs.iter().map(|l| l.id.as_str()).collect();
        ids.sort_unstable();
        assert_eq!(ids, ["shot-starred", "starred", "video"]);
        assert!(after.load_connection_log_terminal_data("plain").is_none());
        assert!(after.load_connection_log_terminal_data("video").is_none());
        assert_eq!(after.load_connection_log_terminal_data("starred").as_deref(), Some("secret output"));
        assert!(after.snapshot().shell_history.is_empty() && after.snapshot().completion_history.is_empty());
        assert!(after.payload().custom_groups.iter().any(|g| g == "Kept"));
        assert!(!media.join(format!("{}.jpg", id(1))).exists());
        assert!(media.join(format!("{}.jpg", id(2))).exists());
        assert!(media.join(format!("{}.jpg", id(3))).exists() && media.join(format!("{}.webm", id(3))).exists());
        assert!(!output.exists());
    }

    /// The installed profile keeps replays in the databases shared with Electron.
    /// It belongs to the whole process, so every launch is its own.
    #[test]
    #[ignore = "uses the system credential store: run in an isolated session"]
    fn clearing_usage_traces_empties_the_shared_profile() {
        const STEP: &str = "NETCATTY_TEST_CLEAR_TRACES";
        if let Ok(step) = std::env::var(STEP) {
            FileVaultStore::connect_installed_desktop().unwrap();
            let mut vault = VaultRuntime::open_default().unwrap();
            assert!(vault.shares_desktop());
            let log = |id: &str, saved: bool| -> ConnectionLog {
                serde_json::from_value(serde_json::json!({
                    "id": id, "hostId": "h", "hostLabel": "H", "hostname": "example.invalid", "username": "u",
                    "protocol": "ssh", "startTime": 10, "endTime": 20, "localUsername": "l", "localHostname": "m",
                    "saved": saved, "terminalData": format!("output of {id}")
                })).unwrap()
            };
            match step.as_str() {
                "seed" => {
                    vault.create_group("Kept").unwrap();
                    vault.record_connection_log(log("plain", false)).unwrap();
                    vault.record_connection_log(log("starred", true)).unwrap();
                    vault.update_shell_history(false, |rows, completions| {
                        rows.push(serde_json::from_value(serde_json::json!({"id":"1","command":"typed",
                            "sessionId":"s","hostLabel":"H","hostId":"h","timestamp":1})).unwrap());
                        netcatty_domain::completion_history::record(completions, "typed", "h", "linux", 1);
                    }).unwrap();
                }
                "clear" => {
                    assert_eq!(vault.load_connection_log_terminal_data("plain").as_deref(), Some("output of plain"));
                    assert_eq!(vault.snapshot().shell_history.len(), 1);
                    assert_eq!(vault.snapshot().completion_history.len(), 1);
                    vault.clear_usage_traces().unwrap();
                }
                _ => {
                    let ids: Vec<_> = vault.snapshot().connection_logs.iter().map(|l| l.id.as_str()).collect();
                    assert_eq!(ids, ["starred"]);
                    assert_eq!(vault.load_connection_log_terminal_data("starred").as_deref(), Some("output of starred"));
                    let gone = FileVaultStore::desktop_replay(vault.root_dir(), "plain").unwrap().unwrap();
                    assert!(gone.is_none(), "the database no longer returns the output");
                    assert!(vault.snapshot().shell_history.is_empty() && vault.snapshot().completion_history.is_empty());
                    assert!(vault.payload().custom_groups.iter().any(|g| g == "Kept"));
                }
            }
            return;
        }
        let home = tempfile::tempdir().unwrap();
        for step in ["seed", "clear", "check"] {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.args(["--exact", std::thread::current().name().unwrap(), "--ignored", "--nocapture"]).env(STEP, step);
            for name in ["XDG_CONFIG_HOME", "XDG_DATA_HOME", "APPDATA", "LOCALAPPDATA"] {
                let dir = home.path().join(name);
                fs::create_dir_all(&dir).unwrap();
                child.env(name, dir);
            }
            assert!(child.status().unwrap().success(), "{step}");
        }
    }
}
