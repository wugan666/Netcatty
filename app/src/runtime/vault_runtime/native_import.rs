//! One-time move of the data kept by earlier native builds (`netcatty-gpui`)
//! into the profile shared with the Electron application.
//!
//! The previous directory is only ever read. The shared profile is copied to a
//! backup folder before its database is opened for the first time.
use super::cloud_provider_preferences::map_secrets;
use super::*;
use crate::runtime::cloud_connections::{self, Connection, SyncProviderCredentials};
use crate::runtime::settings_runtime::{write_atomic, SettingsRuntime};
use netcatty_domain::credentials::normalize_known_host_key;
use netcatty_domain::models::KnownHost;
use netcatty_domain::default_key_passphrases::{DefaultKeyPassphraseFile, SECRET_SLOT};
use netcatty_domain::storage::{DesktopSync, Device, ProfileSecrets};
use netcatty_domain::sync::{carry_forward_sync_deletions, merge_sync_payloads};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

pub(crate) const MARKER: &str = "rust-import.json";
pub(crate) const BACKUP: &str = "backup-before-rust-import";
const PARTIAL: &str = "backup-before-rust-import.partial";
const WORK: &str = "rust-import-work";
const MASTER_PASSWORD: &str = "master-password-v1";

/// Everything the shared application state consists of. Caches, logs and
/// recordings are neither changed by the import nor worth duplicating.
const SHARED_DIRECTORIES: [&str; 3] = ["Local Storage", "IndexedDB", "credentials"];
const SHARED_FILES: [&str; 3] =
    ["Local State", "storage-key-id", "netcatty_cloud_sync_master_password_v1"];

static FAILED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static NOTICE: Mutex<Option<String>> = Mutex::new(None);

pub(crate) fn failed() -> bool {
    FAILED.load(std::sync::atomic::Ordering::Acquire)
}

/// Shown once after an import that could not carry over every optional item.
pub(crate) fn take_notice() -> Option<String> {
    NOTICE.lock().ok()?.take()
}

fn io(error: std::io::Error) -> DomainError {
    DomainError::Storage(error.to_string())
}

pub(crate) struct Import {
    old: PathBuf,
    new: PathBuf,
    keychain: Arc<dyn SecretStore>,
}

/// `None` once imported, and on a computer that never ran the earlier build.
pub(crate) fn pending() -> Result<Option<Import>, DomainError> {
    use netcatty_domain::profile_directory::{previous_native_directory, profile_directory};
    let (Some(old), Some(new)) = (previous_native_directory(), profile_directory()) else {
        return Ok(None);
    };
    Import::find(old, new, Arc::new(KeyringSecretStore::with_service("netcatty-gpui.local.v1")))
}

impl Import {
    fn find(old: PathBuf, new: PathBuf, keychain: Arc<dyn SecretStore>) -> Result<Option<Self>, DomainError> {
        if old == new || new.join(MARKER).try_exists().map_err(io)? {
            return Ok(None);
        }
        let used = old.join("vault.json").try_exists().map_err(io)?
            || old.join("settings.json").try_exists().map_err(io)?;
        Ok(used.then_some(Self { old, new, keychain }))
    }

    /// Run before the shared database is opened. A finished backup from an
    /// interrupted import shows the state before it began, so keep that one.
    pub(crate) fn backup(&self) -> Result<(), DomainError> {
        self.tracked(|| {
            let done = self.new.join(BACKUP);
            if done.try_exists().map_err(io)? {
                return Ok(());
            }
            FileVaultStore::wait_for_desktop_exit(&self.new)?;
            let partial = self.new.join(PARTIAL);
            remove_own_directory(&partial)?;
            fs::create_dir_all(&partial).map_err(io)?;
            let result = (|| {
                for name in SHARED_DIRECTORIES {
                    copy_tree(&self.new.join(name), &partial.join(name))?;
                }
                for entry in fs::read_dir(&self.new).map_err(io)? {
                    let entry = entry.map_err(io)?;
                    let name = entry.file_name();
                    let text = name.to_string_lossy();
                    if SHARED_FILES.contains(&&*text) || text.ends_with(".json") {
                        copy_file(&entry.path(), &partial.join(&name))?;
                    }
                }
                fs::rename(&partial, &done).map_err(io)
            })();
            if result.is_err() {
                let _ = remove_own_directory(&partial);
            }
            result
        })
    }

    pub(crate) fn run(&self) -> Result<(), DomainError> {
        self.tracked(|| {
            let work = self.new.join(WORK);
            remove_own_directory(&work)?;
            let result = self.import(&work);
            let _ = remove_own_directory(&work);
            let skipped = result?;
            let record = json!({"version":1, "importedAt":Utc::now().timestamp_millis(), "skipped":skipped});
            write_atomic(&self.new.join(MARKER), record.to_string().as_bytes())?;
            if !skipped.is_empty() {
                if let Ok(mut notice) = NOTICE.lock() {
                    *notice = Some(skipped.join(", "));
                }
            }
            Ok(())
        })
    }

    fn tracked<T>(&self, action: impl FnOnce() -> Result<T, DomainError>) -> Result<T, DomainError> {
        let result = action();
        if result.is_err() {
            FAILED.store(true, std::sync::atomic::Ordering::Release);
        }
        result
    }

    /// Opening a native profile can repair and rewrite its files. Work on a
    /// copy, so the directory the earlier build still uses stays unchanged.
    fn open_copy(&self, work: &Path) -> Result<(VaultRuntime, Arc<Device>), DomainError> {
        fs::create_dir_all(work).map_err(io)?;
        for entry in fs::read_dir(&self.old).map_err(io)? {
            let entry = entry.map_err(io)?;
            let name = entry.file_name();
            let text = name.to_string_lossy();
            if entry.file_type().map_err(io)?.is_file()
                && (text.ends_with(".json") || text == "storage-key-id")
            {
                copy_file(&entry.path(), &work.join(&name))?;
            }
        }
        copy_tree(&self.old.join("credentials"), &work.join("credentials"))?;
        let device = Device::new(work.to_owned(), self.keychain.clone());
        let vault = VaultRuntime::open_with_provider_keys(
            FileVaultStore::with_device(work.to_owned(), device.clone()),
            Arc::new(ProfileSecrets::new(device.clone(), "vault")),
            Arc::new(ProfileSecrets::new(device.clone(), "ai")),
        )?;
        Ok((vault, device))
    }

    fn import(&self, work: &Path) -> Result<Vec<&'static str>, DomainError> {
        let mut skipped = Vec::new();
        let (source, device) = self.open_copy(work)?;
        let source_settings = SettingsRuntime::open_in_dir(work.to_owned())?;
        // Read every saved secret before the first change to the shared profile.
        let mine = source.payload_for_export(false)?;
        let adopted = self.adopt_device_key(work, &mine)?;

        let mut target = VaultRuntime::open_default()?;
        let mut settings = SettingsRuntime::open_default()?;
        let lock_path = self.new.join("app-lock-settings.json");
        let previous_lock = match fs::read(&lock_path) {
            Ok(bytes) => Some(bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(io(e)),
        };
        // Protected data must never sit in an unlocked profile, not even
        // between two writes. An existing lock keeps its own password.
        let locked = settings.adopt_native_lock(&source_settings)?;
        let result = self.import_core(&source, mine, &source_settings, &mut target, &mut settings, &mut skipped);
        if let Err(error) = result {
            if locked {
                match previous_lock {
                    Some(bytes) => write_atomic(&lock_path, &bytes)?,
                    None => fs::remove_file(&lock_path).map_err(io)?,
                }
                // Only a profile without a lock adopts one, so it had no second copy.
                FileVaultStore::save_desktop_lock_guard(&self.new, None)?;
            }
            return Err(error);
        }

        let mut optional = |name, result: Result<(), DomainError>| {
            if result.is_err() {
                skipped.push(name);
            }
        };
        optional("connection history", self.import_history(&source, &mut target));
        optional("SSH key passphrases", import_file_passphrases(&source, &target));
        optional("cloud sync sign-in", self.import_sync(&source, &source_settings, &device, &target, &mut settings));
        optional("window layout", settings.adopt_native_layout(&source_settings));
        optional("remote desktop data", self.import_desktop_files());
        optional("plugins", if adopted {
            copy_missing(&self.old.join("plugins"), &self.new.join("plugins"))
        } else if self.old.join("plugins").exists() {
            Err(DomainError::Storage("plugin data belongs to another key".into()))
        } else { Ok(()) });
        optional("recordings", link_missing(&self.old.join("recordings"), &self.new.join("recordings")));
        optional("other local files", self.import_files());
        Ok(skipped)
    }

    /// Native credentials are bound to a key ID, not to a directory. Reusing
    /// the ID keeps agent and plugin sign-ins readable without decrypting them.
    fn adopt_device_key(&self, work: &Path, mine: &SyncPayload) -> Result<bool, DomainError> {
        let marker = self.new.join("storage-key-id");
        let Ok(id) = fs::read(work.join("storage-key-id")) else { return Ok(true) };
        match fs::read(&marker) {
            // A previous attempt stopped after this step.
            Ok(current) if current != id => return Ok(false),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(io(e)),
        }
        // Vault secrets live inside their shared records. A second copy would
        // outlive the host or key it belongs to.
        let mut stored_elsewhere = HashSet::from([ProfileSecrets::file_name("vault", SECRET_SLOT)]);
        let mut omit = |slot: String| { stored_elsewhere.insert(ProfileSecrets::file_name("vault", &slot)); };
        for host in &mine.hosts {
            for kind in ["password", "telnet-password", "proxy-password", "totp-uri"] {
                omit(format!("host:{kind}:{}", host.id));
            }
        }
        for key in &mine.keys {
            omit(format!("key:{}:passphrase", key.id));
            omit(secret_seal::key_private_key_slot(&key.id));
        }
        for identity in &mine.identities {
            omit(format!("identity:password:{}", identity.id));
        }
        let from = work.join("credentials");
        if from.is_dir() {
            for entry in fs::read_dir(&from).map_err(io)? {
                let entry = entry.map_err(io)?;
                let target = self.new.join("credentials").join(entry.file_name());
                if !stored_elsewhere.contains(&*entry.file_name().to_string_lossy())
                    && !target.try_exists().map_err(io)?
                {
                    copy_file(&entry.path(), &target)?;
                }
            }
        }
        write_atomic(&marker, &id)?;
        Ok(true)
    }

    fn import_core(
        &self,
        source: &VaultRuntime,
        mine: SyncPayload,
        source_settings: &SettingsRuntime,
        target: &mut VaultRuntime,
        settings: &mut SettingsRuntime,
        skipped: &mut Vec<&'static str>,
    ) -> Result<(), DomainError> {
        let (unread, _) = FileVaultStore::desktop_unread_hosts(target.root_dir())?;
        let theirs = target.portable_collections(true, &unread)?;
        let expected = theirs.clone();
        let mut merged = merge(mine, theirs);
        // Chats live in their own database, whose recovery rules can refuse an
        // edit. That must not hold back hosts and keys.
        if target.replace_payload_if_chats_unchanged(merged.clone(), &expected).is_err() {
            merged.ai_sessions = None;
            merged.sync_meta = None;
            target.replace_payload(merged)?;
            skipped.push("AI chats");
        }

        let mut unreadable = false;
        let mut reseal = |raw: &str| source.unseal_ai_credential(raw)
            .and_then(|clear| target.seal_ai_credential(&clear));
        let mut providers = source_settings.settings().ai.providers.clone();
        for provider in &mut providers {
            if map_secrets(provider, &mut reseal).is_err() {
                unreadable = true;
                if let Some(row) = provider.as_object_mut() {
                    row.remove("apiKey");
                    row.remove("customHeaders");
                }
            }
        }
        let search = self.search_settings(source, source_settings, target, &mut unreadable)?;
        if unreadable {
            skipped.push("AI provider keys");
        }
        settings.adopt_native(source_settings, providers, search)
    }

    fn search_settings(
        &self,
        source: &VaultRuntime,
        settings: &SettingsRuntime,
        target: &VaultRuntime,
        unreadable: &mut bool,
    ) -> Result<Option<Value>, DomainError> {
        let Some(mut raw) = settings.settings().ai.extras.get("webSearchConfig").cloned() else {
            return Ok(None);
        };
        let Some(row) = raw.as_object_mut() else { return Ok(None) };
        let slot = row.remove("credentialSlot").and_then(|v| v.as_str().map(str::to_owned));
        let sealed = row.remove("apiKey").and_then(|v| v.as_str().map(str::to_owned)).filter(|s| !s.is_empty());
        let clear = match (slot, sealed) {
            (Some(id), _) => self.cloud_secret::<String>(source, &format!("ai-search/{id}")),
            (None, Some(text)) => source.unseal_ai_credential(&text).map(Some),
            _ => return Ok(Some(raw)),
        };
        match clear {
            Ok(Some(key)) => { row.insert("apiKey".into(), target.seal_ai_credential(&key)?.into()); }
            _ => *unreadable = true,
        }
        Ok(Some(raw))
    }

    /// These slots are named after the directory of the earlier profile.
    fn cloud_secret<T: serde::de::DeserializeOwned>(&self, source: &VaultRuntime, name: &str) -> Result<Option<T>, DomainError> {
        source.secrets.get_secret(&persistence::cloud_credentials_key(&self.old, name))?
            .map(|raw| serde_json::from_str(&raw).map_err(|e| DomainError::Storage(e.to_string())))
            .transpose()
    }

    fn import_history(&self, source: &VaultRuntime, target: &mut VaultRuntime) -> Result<(), DomainError> {
        let old = source.snapshot();
        let known: HashSet<String> = target.snapshot.connection_logs.iter().map(|log| log.id.clone()).collect();
        let mut logs: Vec<ConnectionLog> = old.connection_logs.iter()
            .filter(|log| !known.contains(&log.id)).cloned().collect();
        for log in &mut logs {
            if secret_seal::has_log_blob(log) {
                log.extras.remove(secret_seal::LOG_TERMINAL_DATA_BLOB_MARKER);
                log.terminal_data = secret_seal::read_log_blob(&self.old, &log.id);
            }
        }
        if !logs.is_empty() {
            target.edit_history(|rows| { rows.extend(logs); Ok(true) })?;
        }
        target.store.edit_snapshot(|latest| {
            let mut seen: HashSet<String> = latest.shell_history.iter().map(|row| row.id.clone()).collect();
            latest.shell_history.extend(old.shell_history.iter().filter(|row| seen.insert(row.id.clone())).cloned());
            latest.shell_history.sort_by_key(|row| std::cmp::Reverse(row.timestamp));
            let mut seen: HashSet<_> = latest.completion_history.iter()
                .map(|row| (row.host_id.clone(), row.os.clone(), row.command.clone())).collect();
            latest.completion_history.extend(old.completion_history.iter()
                .filter(|row| seen.insert((row.host_id.clone(), row.os.clone(), row.command.clone()))).cloned());
            // Seeing a rule here is not permission to open its port at startup.
            for id in &old.manual_forward_ids {
                if !latest.manual_forward_ids.contains(id) {
                    latest.manual_forward_ids.push(id.clone());
                }
            }
            Ok(())
        })
    }

    /// An account that is already set up in the shared profile stays in charge.
    fn import_sync(
        &self,
        source: &VaultRuntime,
        source_settings: &SettingsRuntime,
        device: &Arc<Device>,
        target: &VaultRuntime,
        settings: &mut SettingsRuntime,
    ) -> Result<(), DomainError> {
        let Some(sync) = DesktopSync::at(&self.new) else { return Ok(()) };
        if sync.master()?.is_some() || !sync.connections().is_empty() {
            return Ok(());
        }
        let file = self.old.join("checkpoints").join("sync-runtime-state.json");
        let saved: Value = match fs::read(&file) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| DomainError::Storage(e.to_string()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(io(e)),
        };
        if saved["masterKeyConfig"].is_null() {
            return Ok(());
        }
        let master = serde_json::from_value(saved["masterKeyConfig"].clone())
            .map_err(|_| DomainError::DecryptionFailed)?;
        let mut state = sync.state()?;
        for field in ["deviceId", "deviceName"] {
            if state[field].is_null() {
                state[field] = saved[field].clone();
            }
        }
        if !state["deviceId"].is_string() || !state["deviceName"].is_string() {
            return Err(DomainError::DecryptionFailed);
        }
        let connections: BTreeMap<String, Connection> =
            source_settings.local_ui("cloudProviderConnections").unwrap_or_default();
        let mut missed = false;
        for (id, mut connection) in connections {
            if netcatty_domain::models::is_plugin_cloud_provider_id(&id) {
                missed = true;
                continue;
            }
            let saved = self.cloud_secret::<SyncProviderCredentials>(source, &connection.credential_slot);
            let Ok(Some(credentials)) = saved else { missed = true; continue };
            // Without the last synchronized copy, the first exchange has to
            // compare both sides instead of trusting a version number.
            connection.last_version = None;
            connection.last_sync_ms = None;
            missed |= cloud_connections::save_connection(settings, target, &id, &credentials, connection, None).is_err();
        }
        if let Ok(Some(password)) = ProfileSecrets::new(device.clone(), "sync-unlock").get_secret(MASTER_PASSWORD) {
            missed |= sync.set_secret(MASTER_PASSWORD, &password).is_err();
        }
        // Written last: its presence marks a complete account.
        sync.save_state(&state, Some(&master))?;
        if missed { Err(DomainError::DecryptionFailed) } else { Ok(()) }
    }

    fn import_desktop_files(&self) -> Result<(), DomainError> {
        let root = &self.new;
        let object = |name: &str| -> Result<Option<serde_json::Map<String, Value>>, DomainError> {
            Ok(match read_json(&self.old.join(name))? { Some(Value::Object(map)) if !map.is_empty() => Some(map), _ => None })
        };
        if let Some(pins) = object("known_remote_desktop_certs.json")? {
            let current = FileVaultStore::desktop_remote_certs(root).transpose()?.flatten();
            let mut next: serde_json::Map<String, Value> = current.as_deref().map(serde_json::from_str)
                .transpose().map_err(|e| DomainError::Storage(e.to_string()))?.unwrap_or_default();
            next.extend(pins);
            FileVaultStore::save_desktop_remote_certs(root, current.as_deref(), Value::Object(next).to_string())?;
        }
        if let Some(folders) = object("remote_desktop_shared_folders.json")? {
            for (host, rows) in folders {
                FileVaultStore::save_desktop_shared_folders(root, &host, &rows)?;
            }
        }
        if FileVaultStore::desktop_remote_audit(root).transpose()?.flatten().is_none() {
            if let Some(Value::Array(rows)) = read_json(&self.old.join("remote_desktop_audit_log.json"))? {
                FileVaultStore::save_desktop_remote_audit(root, rows)?;
            }
        }
        Ok(())
    }

    fn import_files(&self) -> Result<(), DomainError> {
        for name in [
            "window-state.json", "ai-permission-grants.json", "temp-dir-pref.json",
            "host-browser-site-icons.json", "local-vault-backup-max-count",
        ] {
            let (from, to) = (self.old.join(name), self.new.join(name));
            if from.try_exists().map_err(io)? && !to.try_exists().map_err(io)? {
                copy_file(&from, &to)?;
            }
        }
        if let Some(layout) = read_json(&self.old.join("vault-nav-config.json"))? {
            FileVaultStore::save_desktop_nav(&self.new, &layout)?;
        }
        if FileVaultStore::desktop_sftp_transfer_center(&self.new)?.is_none() {
            if let Some(history) = read_json(&self.old.join("sftp-transfer-center.json"))? {
                FileVaultStore::save_desktop_sftp_transfer_center(&self.new, history.to_string())?;
            }
        }
        Ok(())
    }
}

fn import_file_passphrases(source: &VaultRuntime, target: &VaultRuntime) -> Result<(), DomainError> {
    let read = |vault: &VaultRuntime| -> Result<DefaultKeyPassphraseFile, DomainError> {
        Ok(vault.secrets.get_secret(SECRET_SLOT)?.map(|raw| serde_json::from_str(&raw))
            .transpose().map_err(|e| DomainError::Storage(e.to_string()))?.unwrap_or_default())
    };
    let old = read(source)?;
    if old.entries.is_empty() {
        return Ok(());
    }
    let mut next = read(target)?;
    next.entries.extend(old.entries);
    target.secrets.set_secret(SECRET_SLOT, &serde_json::to_string(&next).map_err(|e| DomainError::Storage(e.to_string()))?)
}

fn identifiers(payload: &SyncPayload) -> HashSet<String> {
    let mut ids = HashSet::new();
    ids.extend(payload.hosts.iter().map(|row| row.id.clone()));
    ids.extend(payload.keys.iter().map(|row| row.id.clone()));
    ids.extend(payload.identities.iter().map(|row| row.id.clone()));
    ids.extend(payload.proxy_profiles.iter().map(|row| row.id.clone()));
    ids.extend(payload.snippets.iter().map(|row| row.id.clone()));
    ids.extend(payload.notes.iter().map(|row| row.id.clone()));
    ids.extend(payload.port_forwarding_rules.iter().map(|row| row.id.clone()));
    ids.extend(payload.custom_groups.iter().cloned());
    ids.extend(payload.note_groups.iter().cloned());
    ids.extend(payload.group_configs.iter().map(|row| row.path.clone()));
    ids.extend(payload.browser_bookmarks.iter().flatten().map(|row| row.id.clone()));
    for rows in [&payload.monitor_panels, &payload.ai_sessions].into_iter().flatten() {
        ids.extend(rows.iter().filter_map(|row| row["id"].as_str().map(str::to_owned)));
    }
    ids
}

/// Keep everything from both applications. The native copy wins where both
/// changed the same record, because it is the one in daily use.
fn merge(mine: SyncPayload, mut theirs: SyncPayload) -> SyncPayload {
    // A deletion in the application left behind must not remove a live record.
    let live = identifiers(&mine);
    if let Some(meta) = &mut theirs.sync_meta {
        meta.deletions.retain(|row| !live.contains(&row.id));
    }
    let mut merged = merge_sync_payloads(None, &mine, &theirs, Default::default()).payload;
    merged = carry_forward_sync_deletions(&merged, &[&mine, &theirs], Utc::now().timestamp_millis(), None);
    let mut connected = HashMap::<&str, i64>::new();
    for host in mine.hosts.iter().chain(&theirs.hosts) {
        if let Some(at) = host.last_connected_at {
            let latest = connected.entry(host.id.as_str()).or_insert(at);
            *latest = at.max(*latest);
        }
    }
    for host in &mut merged.hosts {
        host.last_connected_at = connected.get(host.id.as_str()).copied();
    }
    // Trust decisions never travel through synchronization, so merge them here.
    // Several rows for one server are a dispute the user has to settle. Keep the
    // native rows as they are and add only servers this side does not know.
    let selector = |row: &KnownHost| normalize_known_host_key(&row.hostname, row.port, &row.key_type);
    let known: HashSet<_> = mine.known_hosts.iter().map(selector).collect();
    let mut ids = HashSet::new();
    merged.known_hosts = mine.known_hosts.into_iter()
        .chain(theirs.known_hosts.into_iter().filter(|row| !known.contains(&selector(row))))
        .filter(|row| ids.insert(row.id.clone()))
        .collect();
    let mut seen = HashSet::new();
    let mut ids = HashSet::new();
    merged.remote_desktop_certs = mine.remote_desktop_certs.into_iter().chain(theirs.remote_desktop_certs)
        .filter(|row| seen.insert((row.hostname.to_lowercase(), row.port, row.protocol.clone())) && ids.insert(row.id.clone()))
        .collect();
    merged.settings = None;
    merged.raw_settings_json = None;
    merged
}

fn read_json(path: &Path) -> Result<Option<Value>, DomainError> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map(Some).map_err(|e| DomainError::Storage(e.to_string())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io(e)),
    }
}

/// Only for the two folders this module creates under its own names.
fn remove_own_directory(path: &Path) -> Result<(), DomainError> {
    match fs::remove_dir_all(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(io(e)),
        _ => Ok(()),
    }
}

/// A file that changes while it is read gives a copy that never existed.
fn copy_file(from: &Path, to: &Path) -> Result<(), DomainError> {
    let before = fs::metadata(from).map_err(io)?;
    if !before.is_file() {
        return Ok(());
    }
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent).map_err(io)?;
    }
    // Keep the private file modes on Unix. The size Windows reports for its own
    // copy depends on a callback that not every implementation calls.
    #[cfg(unix)]
    let size = fs::copy(from, to).map_err(io)?;
    #[cfg(windows)]
    let size = std::io::copy(&mut fs::File::open(from).map_err(io)?, &mut fs::File::create(to).map_err(io)?).map_err(io)?;
    let after = fs::metadata(from).map_err(io)?;
    if size != before.len() || after.len() != before.len() || after.modified().ok() != before.modified().ok() {
        return Err(DomainError::Storage(format!("{} changed while it was copied", from.display())));
    }
    Ok(())
}

fn walk(from: &Path, to: &Path, file: &mut impl FnMut(&Path, &Path) -> Result<(), DomainError>) -> Result<(), DomainError> {
    let rows = match fs::read_dir(from) {
        Ok(rows) => rows,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(io(e)),
    };
    for entry in rows {
        let entry = entry.map_err(io)?;
        let kind = entry.file_type().map_err(io)?;
        let target = to.join(entry.file_name());
        if kind.is_dir() {
            walk(&entry.path(), &target, file)?;
        } else if kind.is_file() && entry.file_name() != "LOCK" {
            file(&entry.path(), &target)?;
        }
    }
    Ok(())
}

fn copy_tree(from: &Path, to: &Path) -> Result<(), DomainError> {
    walk(from, to, &mut copy_file)
}

fn copy_missing(from: &Path, to: &Path) -> Result<(), DomainError> {
    walk(from, to, &mut |from, to| if to.try_exists().map_err(io)? { Ok(()) } else { copy_file(from, to) })
}

/// Recordings can be large and are never edited in place, so both folders may
/// name the same file. Deleting one of the names leaves the other intact.
fn link_missing(from: &Path, to: &Path) -> Result<(), DomainError> {
    walk(from, to, &mut |from, to| {
        if to.try_exists().map_err(io)? {
            return Ok(());
        }
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent).map_err(io)?;
        }
        fs::hard_link(from, to).or_else(|_| copy_file(from, to))
    })
}

#[cfg(test)]
#[path = "native_import_tests.rs"]
mod tests;
