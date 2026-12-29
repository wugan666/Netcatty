//! Take over the settings of the earlier native profile. Field encryption and
//! the vault itself are handled by `vault_runtime::native_import`.
use super::*;
use serde_json::Value;

const LOCK_FIELDS: [&str; 4] = [
    "appLockTimeoutMinutes", "appLockTimeout", "systemUnlockEnabled", "systemUnlockAutoPromptEnabled",
];

/// Add records only the shared profile knows, without changing the others.
fn add_missing(rows: &mut Vec<Value>, more: &[Value]) {
    for row in more {
        if row["id"].is_string() && !rows.iter().any(|old| old["id"] == row["id"]) {
            rows.push(row.clone());
        }
    }
}

impl SettingsRuntime {
    /// Returns whether the shared profile was open and is now locked.
    pub(in crate::runtime) fn adopt_native_lock(&mut self, old: &Self) -> Result<bool, DomainError> {
        if self.is_app_lock_configured() || !old.is_app_lock_configured() {
            return Ok(false);
        }
        self.update_lock(|env| {
            env.settings.app_lock_enabled = true;
            env.app_lock_verifier = old.envelope.app_lock_verifier.clone();
            for field in LOCK_FIELDS {
                match old.envelope.settings.extras.get(field) {
                    Some(value) => env.settings.extras.insert(field.into(), value.clone()),
                    None => env.settings.extras.remove(field),
                };
            }
            Ok(())
        })?;
        Ok(true)
    }

    pub(in crate::runtime) fn adopt_native(
        &mut self,
        old: &Self,
        providers: Vec<Value>,
        search: Option<Value>,
    ) -> Result<(), DomainError> {
        // An agent entry with details the native client cannot show is
        // refused as a whole. The other settings do not depend on it.
        self.adopt_native_fields(old, &providers, &search, true)
            .or_else(|_| self.adopt_native_fields(old, &providers, &search, false))
    }

    fn adopt_native_fields(
        &mut self,
        old: &Self,
        providers: &[Value],
        search: &Option<Value>,
        agents: bool,
    ) -> Result<(), DomainError> {
        self.try_update_envelope(|env| {
            let shared = std::mem::replace(&mut env.settings, old.envelope.settings.clone());
            let next = &mut env.settings;
            next.app_lock_enabled = shared.app_lock_enabled;
            let mut keep = |field: &str| match shared.extras.get(field) {
                Some(value) => { next.extras.insert(field.into(), value.clone()); }
                None => { next.extras.remove(field); }
            };
            LOCK_FIELDS.iter().for_each(|field| keep(field));
            if old.envelope.settings.extras.get("syncPrefs").is_none() {
                keep("syncPrefs");
            }
            next.ai.providers = providers.to_vec();
            add_missing(&mut next.ai.providers, &shared.ai.providers);
            if next.ai.active_provider_id.is_none() {
                next.ai.active_provider_id = shared.ai.active_provider_id.clone();
                next.ai.active_model_id = shared.ai.active_model_id.clone();
            }
            let mut restore = |field: &str, value: Option<Value>| match value {
                Some(value) => { next.ai.extras.insert(field.into(), value); }
                None => { next.ai.extras.remove(field); }
            };
            restore("webSearchConfig", search.clone().or_else(|| shared.ai.extras.get("webSearchConfig").cloned()));
            if !agents {
                restore("externalAgents", shared.ai.extras.get("externalAgents").cloned());
            }
            add_missing(&mut next.custom_terminal_themes, &shared.custom_terminal_themes);
            for (name, value) in &old.envelope.local_ui {
                // Sign-ins are imported on their own, with their secrets.
                if name != "cloudProviderConnections" && name != "desktopSyncSource" {
                    env.local_ui.insert(name.clone(), value.clone());
                }
            }
            Ok(())
        })?;
        Ok(())
    }

    pub(in crate::runtime) fn adopt_native_layout(&mut self, old: &Self) -> Result<(), DomainError> {
        if let Some(layout) = old.panel_preset()? {
            self.save_panel_preset(Some(&layout))?;
        }
        if let Some(position) = old.panel_position()? {
            self.set_panel_position(&position)?;
        }
        let tabs = old.load_session_restore()?;
        if self.restore_previous_session() && !tabs.tabs.is_empty() {
            self.publish_session_base(tabs)?;
        }
        Ok(())
    }
}
