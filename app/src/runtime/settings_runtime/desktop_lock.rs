//! Both clients use the installed app lock. Ordinary settings saves never publish it.
use super::*;
use serde_json::Value;

pub(super) fn omit_from_settings(json: &mut Value) {
    if let Some(map) = json.as_object_mut() {
        map.remove("appLockVerifier");
    }
    if let Some(settings) = json["settings"].as_object_mut() {
        for key in [
            "appLockEnabled",
            "appLockTimeoutMinutes",
            "appLockTimeout",
            "systemUnlockEnabled",
            "systemUnlockAutoPromptEnabled",
        ] {
            settings.remove(key);
        }
    }
}

fn bad() -> DomainError {
    DomainError::Storage("The original Netcatty app lock cannot be read.".into())
}
fn read(path: &Path) -> Result<Value, DomainError> {
    netcatty_domain::FileVaultStore::desktop_lock_record(path.parent().ok_or_else(bad)?)
}
#[cfg(test)]
pub(super) fn load(path: &Path, env: &mut SettingsDiskEnvelope) -> Result<Value, DomainError> {
    load_guarded(path, None, env)
}

/// `guard` is the verifier this app saved last. A lock file that is missing,
/// unreadable, switched off or carries another password was not changed here, so
/// the saved password still applies. Returns the file's content for `save`.
pub(super) fn load_guarded(
    path: &Path,
    guard: Option<Value>,
    env: &mut SettingsDiskEnvelope,
) -> Result<Value, DomainError> {
    let parse = |v: &Value| serde_json::from_value::<AppLockVerifier>(v.clone()).ok().filter(AppLockVerifier::valid);
    let Some((guard, expected)) = guard.and_then(|v| parse(&v).map(|parsed| (v, parsed))) else {
        let raw = read(path)?;
        apply(&raw, env)?;
        return Ok(raw);
    };
    // Null marks a file that cannot be read and may be replaced.
    let raw = read(path).unwrap_or(Value::Null);
    if raw["enabled"] == true && parse(&raw["passwordVerifier"]).as_ref() == Some(&expected) {
        apply(&raw, env)?;
    } else {
        let mut locked = raw.clone();
        locked["enabled"] = true.into();
        locked["passwordVerifier"] = guard;
        apply(&locked, env)?;
    }
    Ok(raw)
}

fn apply(raw: &Value, env: &mut SettingsDiskEnvelope) -> Result<(), DomainError> {
    let enabled = raw["enabled"].as_bool().ok_or_else(bad)?;
    if !enabled && !raw["passwordVerifier"].is_null() {
        return Err(bad());
    }
    env.settings.app_lock_enabled = enabled;
    env.app_lock_verifier = if enabled {
        let verifier: AppLockVerifier =
            serde_json::from_value(raw["passwordVerifier"].clone()).map_err(|_| bad())?;
        if !verifier.valid() {
            return Err(bad());
        }
        Some(verifier)
    } else {
        None
    };
    let minutes = raw["timeoutMinutes"]
        .as_u64()
        .or_else(|| raw["timeoutMinutes"].as_str()?.trim().parse().ok())
        .filter(|v| matches!(v, 0 | 1 | 5 | 15 | 30 | 60))
        .unwrap_or(15);
    let system = enabled && raw["systemUnlockEnabled"] == true;
    let extras = &mut env.settings.extras;
    extras.remove("appLockTimeout");
    extras.insert("appLockTimeoutMinutes".into(), minutes.into());
    extras.insert("systemUnlockEnabled".into(), system.into());
    extras.insert(
        "systemUnlockAutoPromptEnabled".into(),
        (system && raw["systemUnlockAutoPromptEnabled"] == true).into(),
    );
    Ok(())
}
pub(super) fn save(
    path: &Path,
    original: &Value,
    env: &SettingsDiskEnvelope,
) -> Result<(), DomainError> {
    let mut raw = original.clone();
    let enabled = env.settings.app_lock_enabled;
    if enabled != env.app_lock_verifier.is_some() {
        return Err(bad());
    }
    let minutes = env
        .settings
        .extras
        .get("appLockTimeoutMinutes")
        .and_then(Value::as_u64)
        .unwrap_or(15);
    let verifier = serde_json::to_value(&env.app_lock_verifier).map_err(|_| bad())?;
    let extras = &env.settings.extras;
    for key in ["systemUnlockEnabled", "systemUnlockAutoPromptEnabled"] {
        let value = enabled && extras.get(key).and_then(Value::as_bool) == Some(true);
        if value || raw.get(key).is_some() {
            raw[key] = value.into();
        }
    }
    raw["enabled"] = enabled.into();
    raw["timeoutMinutes"] = minutes.into();
    if let (Some(old), Some(new)) = (
        raw["passwordVerifier"].as_object_mut(),
        verifier.as_object(),
    ) {
        old.extend(new.clone());
    } else {
        raw["passwordVerifier"] = verifier;
    }
    if &raw == original {
        return Ok(());
    }
    let bytes = serde_json::to_vec(&raw).map_err(|_| bad())?;
    if bytes.len() >= 8192 {
        return Err(bad());
    }
    write_atomic_checked(path, &bytes, || {
        read(path).map_or(original.is_null(), |v| &v == original)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn deleting_or_editing_the_lock_file_does_not_unlock() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().canonicalize().unwrap().join("app-lock-settings.json");
        let fixture: Value = serde_json::from_slice(include_bytes!("../electron/lock_fixture.json")).unwrap();
        let guard = fixture["passwordVerifier"].clone();
        let expected: AppLockVerifier = serde_json::from_value(guard.clone()).unwrap();
        let mut other = fixture.clone();
        other["passwordVerifier"] = serde_json::to_value(
            WebCryptoCompatibleCrypto.create_app_lock_verifier("attacker", SyncConstants::PBKDF2_ITERATIONS).unwrap(),
        ).unwrap();
        let tampered = [
            None,
            Some(br#"{"enabled":false}"#.to_vec()),
            Some(b"not json".to_vec()),
            Some(other.to_string().into_bytes()),
        ];
        for content in tampered {
            let _ = fs::remove_file(&path);
            if let Some(content) = &content {
                fs::write(&path, content).unwrap();
            }
            let mut env = SettingsDiskEnvelope::default();
            let original = load_guarded(&path, Some(guard.clone()), &mut env).unwrap();
            assert!(env.settings.app_lock_enabled, "{content:?}");
            assert!(env.app_lock_verifier.as_ref() == Some(&expected), "{content:?}");
            // Saving any lock setting repairs the file.
            save(&path, &original, &env).unwrap();
            let mut repaired = SettingsDiskEnvelope::default();
            load(&path, &mut repaired).unwrap();
            assert!(repaired.app_lock_verifier.as_ref() == Some(&expected), "{content:?}");
        }
        // Without a saved verifier the file alone decides, as before.
        fs::remove_file(&path).unwrap();
        let mut env = SettingsDiskEnvelope::default();
        load_guarded(&path, None, &mut env).unwrap();
        assert!(!env.settings.app_lock_enabled);
    }

    #[test]
    fn shared_lock_is_not_replaced_by_other_settings() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp
            .path()
            .canonicalize()
            .unwrap()
            .join("app-lock-settings.json");
        let raw = include_bytes!("../electron/lock_fixture.json");
        fs::write(&path, raw).unwrap();
        let mut env = SettingsDiskEnvelope::default();
        let original = load(&path, &mut env).unwrap();
        assert!(env.settings.app_lock_enabled);
        assert_eq!(env.settings.extras["appLockTimeoutMinutes"], 5);
        save(&path, &original, &env).unwrap();
        assert!(fs::read(&path).unwrap() == raw);
        env.settings
            .extras
            .insert("appLockTimeoutMinutes".into(), 0.into());
        save(&path, &original, &env).unwrap();
        let changed = read(&path).unwrap();
        assert_eq!(changed["timeoutMinutes"], 0);
        assert!(changed["passwordVerifier"] == original["passwordVerifier"]);
        env.settings.app_lock_enabled = false;
        env.app_lock_verifier = None;
        assert!(save(&path, &original, &env).is_err());
        assert!(read(&path).unwrap() == changed);
        save(&path, &changed, &env).unwrap();
        assert!(read(&path).unwrap()["passwordVerifier"].is_null());
        assert!(!load(&path, &mut env).unwrap()["enabled"].as_bool().unwrap());
        fs::write(&path, br#"{"enabled":true}"#).unwrap();
        assert!(load(&path, &mut env).is_err());
    }

    /// The installed profile belongs to the whole process, so every launch is its own.
    #[test]
    #[ignore = "uses the system credential store: run in an isolated session"]
    fn the_shared_profile_keeps_its_lock_after_the_file_is_deleted() {
        use crate::runtime::settings_runtime::SettingsRuntime;
        const STEP: &str = "NETCATTY_TEST_LOCK_GUARD";
        if let Ok(step) = std::env::var(STEP) {
            netcatty_domain::FileVaultStore::connect_installed_desktop().unwrap();
            let mut rt = SettingsRuntime::open_default().unwrap();
            let root = rt.root_dir().to_path_buf();
            let file = netcatty_domain::FileVaultStore::desktop_lock_path(&root).unwrap();
            let guard = || netcatty_domain::FileVaultStore::desktop_lock_guard(&root).unwrap();
            match step.as_str() {
                "set" => {
                    rt.set_app_lock_password("secret").unwrap();
                    // As left by a version without the second copy.
                    netcatty_domain::FileVaultStore::save_desktop_lock_guard(&root, None).unwrap();
                    assert!(guard().is_none());
                    rt.protect_lock_file().unwrap();
                    assert!(guard().is_some());
                    fs::remove_file(file).unwrap();
                }
                "locked" => {
                    assert!(rt.is_app_lock_configured());
                    assert!(rt.verify_app_lock_password("secret") && !rt.verify_app_lock_password("x"));
                    assert!(rt.clear_app_lock("x").is_err());
                    rt.clear_app_lock("secret").unwrap();
                    assert!(guard().is_none());
                }
                _ => assert!(!rt.is_app_lock_configured()),
            }
            return;
        }
        let home = tempfile::tempdir().unwrap();
        for step in ["set", "locked", "off"] {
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
