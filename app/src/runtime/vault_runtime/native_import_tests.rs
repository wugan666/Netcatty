use super::*;
use netcatty_domain::models::CloudSyncPayloadEntityKey;
use std::process::Command as Process;

fn host(id: &str, label: &str) -> Host {
    serde_json::from_value(json!({
        "id":id, "label":label, "hostname":format!("{id}.invalid"), "port":22, "username":"user",
        "protocol":"ssh", "tags":[], "os":"linux", "createdAt":1
    })).unwrap()
}

fn deleted(kind: CloudSyncPayloadEntityKey, id: &str) -> SyncPayload {
    let mut payload = SyncPayload::default();
    payload.sync_meta = Some(serde_json::from_value(json!({
        "schemaVersion":1, "generatedAt":1, "localChanged":false,
        "deletions":[{"entityType":kind, "id":id, "deletedAt":1}]
    })).unwrap());
    payload
}

fn labels(payload: &SyncPayload) -> BTreeMap<String, String> {
    payload.hosts.iter().map(|h| (h.id.clone(), h.label.clone())).collect()
}

fn files(root: &Path) -> BTreeMap<PathBuf, (Vec<u8>, std::time::SystemTime)> {
    let mut found = BTreeMap::new();
    walk(root, root, &mut |path, _| {
        found.insert(path.to_owned(), (fs::read(path).unwrap(), fs::metadata(path).unwrap().modified().unwrap()));
        Ok(())
    }).unwrap();
    found
}

#[test]
fn merge_keeps_both_sides_and_prefers_the_native_copy() {
    let mut mine = SyncPayload { hosts: vec![host("both", "native"), host("mine", "mine")], ..Default::default() };
    let mut theirs = SyncPayload { hosts: vec![host("both", "electron"), host("theirs", "theirs")], ..Default::default() };
    mine.hosts[0].last_connected_at = Some(5);
    theirs.hosts[0].last_connected_at = Some(9);
    theirs.hosts[1].last_connected_at = Some(3);
    let merged = merge(mine, theirs);
    assert_eq!(labels(&merged), BTreeMap::from([
        ("both".into(), "native".into()), ("mine".into(), "mine".into()), ("theirs".into(), "theirs".into()),
    ]));
    let at = |id: &str| merged.hosts.iter().find(|h| h.id == id).unwrap().last_connected_at;
    assert_eq!((at("both"), at("mine"), at("theirs")), (Some(9), None, Some(3)));
}

#[test]
fn merge_respects_native_deletions_but_not_electron_ones() {
    let hosts = || SyncPayload { hosts: vec![host("a", "a")], ..Default::default() };
    let gone = || deleted(CloudSyncPayloadEntityKey::Hosts, "a");
    let removed = merge(gone(), hosts());
    assert!(removed.hosts.is_empty());
    // A later synchronization must not bring it back either.
    assert_eq!(removed.sync_meta.unwrap().deletions[0].id, "a");
    let kept = merge(hosts(), gone());
    assert_eq!(kept.hosts.len(), 1);
    assert!(kept.sync_meta.is_none_or(|meta| meta.deletions.is_empty()));
}

#[test]
fn merge_keeps_the_native_trust_decision_for_the_same_server() {
    let key = |id: &str, host: &str, value: &str| -> netcatty_domain::models::KnownHost {
        serde_json::from_value(json!({
            "id":id, "hostname":host, "port":22, "keyType":"ssh-ed25519", "publicKey":value, "discoveredAt":1
        })).unwrap()
    };
    let mine = SyncPayload { known_hosts: vec![key("1", "Server", "native")], ..Default::default() };
    let theirs = SyncPayload { known_hosts: vec![key("2", "server", "electron"), key("3", "other", "electron")], ..Default::default() };
    let merged = merge(mine, theirs);
    let keys: Vec<_> = merged.known_hosts.iter().map(|k| (k.id.as_str(), k.public_key.as_str())).collect();
    assert_eq!(keys, [("1", "native"), ("3", "electron")]);

    // An unresolved dispute must stay one, or a changed key would look trusted.
    let mine = SyncPayload { known_hosts: vec![key("1", "a", "x"), key("2", "[A]", "y")], ..Default::default() };
    assert_eq!(merge(mine, Default::default()).known_hosts.len(), 2);
}

#[test]
fn only_an_unimported_native_profile_is_pending() {
    let temp = tempfile::tempdir().unwrap();
    let (old, new) = (temp.path().join("old"), temp.path().join("new"));
    fs::create_dir_all(&old).unwrap();
    fs::create_dir_all(&new).unwrap();
    let find = || Import::find(old.clone(), new.clone(), Arc::new(MemorySecretStore::default())).unwrap().is_some();
    assert!(!find());
    fs::write(old.join("settings.json"), "{}").unwrap();
    assert!(find());
    fs::write(new.join(MARKER), "{}").unwrap();
    assert!(!find());
}

#[test]
fn backup_is_complete_and_never_replaced() {
    let temp = tempfile::tempdir().unwrap();
    let (old, new) = (temp.path().join("old"), temp.path().join("new"));
    fs::create_dir_all(&old).unwrap();
    fs::write(old.join("vault.json"), "{}").unwrap();
    for (name, text) in [
        ("Local Storage/leveldb/000005.ldb", "table"), ("IndexedDB/app/1.log", "chats"),
        ("Local State", "key"), ("app-lock-settings.json", "lock"), ("Cache/large", "cache"),
        ("netcatty-gpui/vault.json", "portable"),
    ] {
        let path = new.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    // Left behind by an attempt that stopped halfway.
    fs::create_dir_all(new.join(PARTIAL)).unwrap();
    fs::write(new.join(PARTIAL).join("stale"), "").unwrap();
    let import = Import::find(old, new.clone(), Arc::new(MemorySecretStore::default())).unwrap().unwrap();
    import.backup().unwrap();
    let saved = new.join(BACKUP);
    let names: Vec<_> = files(&saved).into_keys().map(|p| p.strip_prefix(&saved).unwrap().to_str().unwrap().replace('\\', "/")).collect();
    assert_eq!(names, ["IndexedDB/app/1.log", "Local State", "Local Storage/leveldb/000005.ldb", "app-lock-settings.json"]);
    assert!(!new.join(PARTIAL).exists());
    fs::write(new.join("Local State"), "changed by the import").unwrap();
    import.backup().unwrap();
    assert_eq!(fs::read_to_string(saved.join("Local State")).unwrap(), "key");
}

#[test]
fn an_unreadable_native_key_stops_before_the_shared_profile_changes() {
    let temp = tempfile::tempdir().unwrap();
    let (old, new) = (temp.path().join("old"), temp.path().join("new"));
    fs::create_dir_all(&new).unwrap();
    seed_native(&old, Arc::new(MemorySecretStore::default()));
    let before = files(&old);
    // The system credential store no longer has the profile key.
    let import = Import::find(old.clone(), new.clone(), Arc::new(MemorySecretStore::default())).unwrap().unwrap();
    assert!(import.run().is_err());
    assert!(failed());
    assert!(files(&new).is_empty());
    assert_eq!(files(&old), before);
}

const PASSWORD: &str = "native-host-fixture";
const PRIVATE_KEY: &str = "native-private-key-fixture";
const API_KEY: &str = "native-api-fixture";
const SEARCH_KEY: &str = "native-search-fixture";
const GIST_TOKEN: &str = "native-gist-fixture";
const SYNC_PASSWORD: &str = "native sync password";
const LOCK_PASSWORD: &str = "native lock password";

fn open_native(root: &Path, keychain: Arc<dyn SecretStore>) -> (VaultRuntime, Arc<Device>) {
    let device = Device::new(root.to_owned(), keychain);
    let vault = VaultRuntime::open_with_provider_keys(
        FileVaultStore::with_device(root.to_owned(), device.clone()),
        Arc::new(ProfileSecrets::new(device.clone(), "vault")),
        Arc::new(ProfileSecrets::new(device.clone(), "ai")),
    ).unwrap();
    (vault, device)
}

/// Written through the same code as every earlier native release.
fn seed_native(root: &Path, keychain: Arc<dyn SecretStore>) {
    fs::create_dir_all(root).unwrap();
    let (mut vault, device) = open_native(root, keychain);
    let mut payload = SyncPayload { hosts: vec![host("both", "native"), host("mine", "mine")], ..Default::default() };
    payload.hosts[1].password = Some(PASSWORD.into());
    payload.keys = vec![serde_json::from_value(json!({
        "id":"key", "label":"key", "type":"ED25519", "privateKey":PRIVATE_KEY, "publicKey":"public",
        "source":"imported", "category":"key", "created":1, "passphrase":"native-passphrase", "savePassphrase":true
    })).unwrap()];
    payload.custom_groups = vec!["native group".into()];
    payload.ai_sessions = Some(vec![json!({
        "id":"chat", "title":"native chat", "agentId":"catty", "scope":{"type":"terminal","targetId":"mine"},
        "messages":[{"id":"m","role":"user","content":"hello","timestamp":1}], "createdAt":1, "updatedAt":2
    })]);
    vault.replace_payload(payload).unwrap();
    let log: ConnectionLog = serde_json::from_value(json!({
        "id":"log", "hostId":"mine", "hostLabel":"mine", "hostname":"mine.invalid", "username":"user", "protocol":"ssh",
        "startTime":1000, "endTime":2000, "localUsername":"me", "localHostname":"pc", "saved":true,
        "terminalData":"native replay"
    })).unwrap();
    vault.edit_history(|rows| { rows.push(log); Ok(true) }).unwrap();
    vault.secrets.set_secret(SECRET_SLOT, &json!({"entries":{"~/.ssh/id":"file passphrase"}}).to_string()).unwrap();

    let slot = Uuid::new_v4();
    vault.store_cloud_credentials(&format!("ai-search/{slot}"), &SEARCH_KEY).unwrap();
    let api = vault.seal_ai_credential(API_KEY).unwrap();
    let mut settings = SettingsRuntime::open_in_dir(root.to_owned()).unwrap();
    settings.update_settings(|s| {
        s.terminal_font_size = 19.;
        s.terminal_settings.auto_upload_clipboard_image_on_paste = false;
        s.ai.providers = vec![json!({"id":"provider", "name":"Provider", "enabled":true, "apiKey":api})];
        s.ai.extras.insert("webSearchConfig".into(), json!({
            "providerId":"tavily", "enabled":true, "apiHost":"https://search.invalid", "maxResults":5, "credentialSlot":slot
        }));
    }).unwrap();
    let credentials = SyncProviderCredentials {
        github_token: GIST_TOKEN.into(), github_gist_id: "gist".into(), ..Default::default()
    };
    cloud_connections::save_connection(&mut settings, &vault, "github", &credentials, Connection::default(), None).unwrap();
    let mut sync = crate::runtime::sync_runtime::SyncRuntime::new(root.join("checkpoints"));
    sync.unlock_master_key(SYNC_PASSWORD).unwrap();
    ProfileSecrets::new(device.clone(), "sync-unlock").set_secret(MASTER_PASSWORD, SYNC_PASSWORD).unwrap();
    ProfileSecrets::new(device, "managed-fixture").set_secret("login", "agent login").unwrap();
    settings.set_app_lock_password_with_iterations(LOCK_PASSWORD, 100_000).unwrap();
    for (name, text) in [("recordings/one.webm", "video"), ("plugins/demo/plugin.json", "{}")] {
        fs::create_dir_all(root.join(name).parent().unwrap()).unwrap();
        fs::write(root.join(name), text).unwrap();
    }
    fs::write(root.join("known_remote_desktop_certs.json"), json!({"rdp:mine.invalid:3389":{"fingerprintSha256":"aa"}}).to_string()).unwrap();
}

fn seed_shared() {
    FileVaultStore::connect_installed_desktop().unwrap();
    let mut vault = VaultRuntime::open_default().unwrap();
    let mut payload = SyncPayload { hosts: vec![host("both", "electron"), host("theirs", "theirs")], ..Default::default() };
    payload.hosts[1].password = Some("electron-host-fixture".into());
    payload.ai_sessions = Some(vec![json!({
        "id":"their-chat", "title":"electron chat", "agentId":"catty", "scope":{"type":"terminal"},
        "messages":[], "createdAt":1, "updatedAt":1
    })]);
    vault.replace_payload(payload).unwrap();
    let key = vault.seal_ai_credential("electron-api-fixture").unwrap();
    SettingsRuntime::open_default().unwrap().update_settings(|s| {
        s.terminal_font_size = 11.;
        s.ai.providers = vec![json!({"id":"their-provider", "name":"Theirs", "enabled":true, "apiKey":key})];
    }).unwrap();
}

fn verify(electron: bool) {
    let root = netcatty_domain::profile_directory::profile_directory().unwrap();
    let vault = VaultRuntime::open_default().unwrap();
    assert!(vault.shares_desktop());
    let payload = vault.payload_for_export(false).unwrap();
    let mut expected = BTreeMap::from([("both".to_owned(), "native".to_owned()), ("mine".into(), "mine".into())]);
    if electron { expected.insert("theirs".into(), "theirs".into()); }
    assert_eq!(labels(&payload), expected);
    let password = |id: &str| payload.hosts.iter().find(|h| h.id == id).unwrap().password.clone();
    assert_eq!(password("mine").as_deref(), Some(PASSWORD));
    if electron { assert_eq!(password("theirs").as_deref(), Some("electron-host-fixture")); }
    assert_eq!(payload.keys[0].private_key, PRIVATE_KEY);
    assert_eq!(payload.keys[0].passphrase.as_deref(), Some("native-passphrase"));
    assert!(payload.custom_groups.contains(&"native group".into()));
    let chats: BTreeSet<_> = payload.ai_sessions.unwrap().iter().map(|c| c["id"].as_str().unwrap().to_owned()).collect();
    assert_eq!(chats.len(), if electron { 2 } else { 1 });
    assert!(chats.contains("chat"));
    assert_eq!(vault.snapshot.connection_logs.len(), 1);
    assert_eq!(vault.load_connection_log_terminal_data("log").as_deref(), Some("native replay"));
    assert!(vault.secrets.get_secret(SECRET_SLOT).unwrap().unwrap().contains("file passphrase"));

    let settings = SettingsRuntime::open_default().unwrap();
    assert_eq!(settings.settings().terminal_font_size, 19.);
    assert!(!settings.settings().terminal_settings.auto_upload_clipboard_image_on_paste);
    let key = |id: &str| {
        let row = settings.settings().ai.providers.iter().find(|p| p["id"] == id).unwrap();
        vault.unseal_ai_credential(row["apiKey"].as_str().unwrap()).unwrap()
    };
    assert_eq!(key("provider"), API_KEY);
    if electron { assert_eq!(key("their-provider"), "electron-api-fixture"); }
    let search = crate::runtime::web_search::config(settings.settings());
    assert_eq!(crate::runtime::web_search::key(&vault, &search).unwrap().as_deref(), Some(SEARCH_KEY));
    assert!(settings.verify_app_lock_password(LOCK_PASSWORD));
    assert!(FileVaultStore::desktop_password_required().unwrap());

    let sync = DesktopSync::at(&root).unwrap();
    assert!(sync.master().unwrap().is_some());
    assert_eq!(sync.get_secret(MASTER_PASSWORD).unwrap().as_deref(), Some(SYNC_PASSWORD));
    let connections = cloud_connections::list(&settings);
    let saved: SyncProviderCredentials = vault.cloud_credentials(&connections["github"].credential_slot).unwrap().unwrap();
    assert_eq!(saved.github_token, GIST_TOKEN);
    assert_eq!(ProfileSecrets::current("managed-fixture").get_secret("login").unwrap().as_deref(), Some("agent login"));
    assert!(FileVaultStore::desktop_remote_certs(&root).unwrap().unwrap().unwrap().contains("mine.invalid"));
    assert_eq!(fs::read_to_string(root.join("recordings/one.webm")).unwrap(), "video");
    assert!(root.join("plugins/demo/plugin.json").is_file());
    // The vault secret now lives in its record. No second copy may remain.
    let slot = ProfileSecrets::file_name("vault", "host:password:mine");
    assert!(!root.join("credentials").join(slot).exists());
    let marker: Value = serde_json::from_slice(&fs::read(root.join(MARKER)).unwrap()).unwrap();
    assert_eq!(marker["skipped"], json!([]));
    assert!(!root.join(WORK).exists());
}

fn system_keychain() -> Arc<dyn SecretStore> {
    Arc::new(KeyringSecretStore::with_service("netcatty-gpui.local.v1"))
}

/// The shared profile belongs to the whole process, so every launch is its own.
#[test]
#[ignore = "uses the system credential store: run in an isolated session"]
fn moves_a_native_profile_into_the_installed_one() {
    const STEP: &str = "NETCATTY_TEST_NATIVE_IMPORT";
    if let Ok(step) = std::env::var(STEP) {
        let old = netcatty_domain::profile_directory::previous_native_directory().unwrap();
        match step.as_str() {
            "native" => seed_native(&old, system_keychain()),
            "electron" => seed_shared(),
            "import" | "import-only" => {
                let before = files(&old);
                let import = pending().unwrap().unwrap();
                import.backup().unwrap();
                FileVaultStore::connect_installed_desktop().unwrap();
                import.run().unwrap();
                verify(step == "import");
                let mut after = files(&old);
                after.retain(|path, _| before.contains_key(path));
                assert_eq!(after, before);
                assert!(pending().unwrap().is_none());
            }
            "reopen" | "reopen-only" => {
                assert!(pending().unwrap().is_none());
                FileVaultStore::connect_installed_desktop().unwrap();
                verify(step == "reopen");
            }
            "interrupt" => {
                let new = netcatty_domain::profile_directory::profile_directory().unwrap();
                fs::remove_file(new.join(MARKER)).unwrap();
            }
            _ => unreachable!(),
        }
        return;
    }
    for steps in [
        &["native", "electron", "import", "reopen", "interrupt", "import", "reopen"][..],
        &["native", "import-only", "reopen-only"][..],
    ] {
        let home = tempfile::tempdir().unwrap();
        let program = if cfg!(windows) {
            // Windows ignores these variables. A portable copy has its own data.
            fs::create_dir_all(home.path().join("data")).unwrap();
            fs::create_dir_all(home.path().join("resources")).unwrap();
            fs::write(home.path().join("resources/netcatty-package"), "").unwrap();
            let program = home.path().join("netcatty-test.exe");
            fs::copy(std::env::current_exe().unwrap(), &program).unwrap();
            program
        } else {
            std::env::current_exe().unwrap()
        };
        for step in steps {
            let mut child = Process::new(&program);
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
