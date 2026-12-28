use super::*;
use crate::runtime::workspace_runtime::RestoredWorkspace;
use netcatty_domain::models::settings::{
    RestoredLocalShell, SessionNetworkTarget, SessionRestoreTab, SessionSshTransport,
};
use netcatty_terminal::SplitWorkspaceView;
use netcatty_transport::ssh::SshClientConnection;
use std::collections::BTreeMap;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum TerminalCopyAction {
    Copy,
    Duplicate,
    NewWindow,
}

fn snapshot_pane(
    session: &netcatty_terminal::TerminalSessionEntity,
    spec: &TerminalLaunchSpec,
) -> SessionRestoreTab {
    let inferred_target = session.network_target.as_ref()
        .filter(|_| matches!(spec, TerminalLaunchSpec::Local(_)));
    let selected_port = match spec {
        TerminalLaunchSpec::Ssh(s) => Some(s.port),
        TerminalLaunchSpec::Telnet(s) => Some(s.port),
        TerminalLaunchSpec::Mosh(s) => Some(s.port),
        TerminalLaunchSpec::EternalTerminal(s) => Some(s.et_port),
        _ => inferred_target.and_then(|target| target.port),
    };
    let local = match spec {
        TerminalLaunchSpec::Local(cfg) if inferred_target.is_none() => crate::runtime::local_shell::snapshot(cfg),
        _ => RestoredLocalShell::default(),
    };
    SessionRestoreTab {
        desktop_companion: None,
        require_fresh_connection: session.require_fresh_connection,
        ephemeral_host: session.ephemeral_host,
        serial_config: match spec {
            TerminalLaunchSpec::Serial(config) => Some(crate::runtime::serial_device::snapshot(config)),
            _ => None,
        },
        network_target: session.network_target.clone().or_else(|| spec.network_target()),
        ssh_transport: session.ssh_transport.clone(),
        tab_id: session.session_id.clone(),
        protocol: if inferred_target.is_some() { "ssh" } else { spec.protocol_badge() }.to_owned(),
        title: session.label.clone(),
        host_id: session.host_id.clone(),
        address: Some(session.address.clone()),
        distro: session.distro.clone(),
        last_cwd: session.cwd.clone(),
        selected_port,
        local,
    }
}

/// One command that a new tab runs over an existing session's connection.
pub(in crate::shell) struct SessionCommand {
    pub command: String,
    pub title: String,
}

impl SessionCommand {
    fn apply(&self, spec: TerminalLaunchSpec) -> Option<TerminalLaunchSpec> {
        let mut spec = match spec {
            TerminalLaunchSpec::Mosh(config) => TerminalLaunchSpec::Ssh(*config.ssh?),
            TerminalLaunchSpec::EternalTerminal(config) => TerminalLaunchSpec::Ssh(*config.ssh?),
            other => other,
        };
        match &mut spec {
            TerminalLaunchSpec::Local(config) => config.startup_command = Some(self.command.clone()),
            TerminalLaunchSpec::Ssh(config) => {
                config.startup_command = Some(self.command.clone());
                config.startup_command_is_session_override = true;
            }
            _ => return None,
        }
        Some(spec)
    }
}

/// Whether this launch runs one command instead of a plain login shell. A tab
/// restored after a restart is a plain shell again, so its host rules apply.
pub(in crate::shell) fn runs_session_command(spec: &TerminalLaunchSpec) -> bool {
    matches!(spec, TerminalLaunchSpec::Ssh(config) if config.startup_command_is_session_override)
}

mod active_tab;
mod snapshot;
mod restore;

#[cfg(test)]
#[path = "workspace_restore_tests.rs"]
mod workspace_restore_tests;

#[cfg(all(test, feature = "ui-tests", unix))]
mod active_tab_tests;
