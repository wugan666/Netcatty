import type { Host } from "./models";
import type { VaultImportResult } from "./vaultImport";

/**
 * Some imported hosts start a program on this computer as soon as the user
 * connects: command proxies, and local terminals with their own shell. An
 * import file can come from anyone, so these need an explicit confirmation.
 */
export type VaultImportLocalCommand = { label: string; command: string };

const MAX_LISTED_COMMANDS = 5;
const MAX_COMMAND_CHARS = 200;

export const getHostLocalCommand = (host: Host): string | undefined => {
  if (host.proxyConfig?.type === "command" && host.proxyConfig.command?.trim()) {
    return host.proxyConfig.command.trim();
  }
  if (host.protocol === "local" && (host.localShell || host.localShellArgs?.length)) {
    return [host.localShell ?? "", ...(host.localShellArgs ?? [])].join(" ").trim();
  }
  return undefined;
};

export const collectVaultImportLocalCommands = (hosts: Host[]): VaultImportLocalCommand[] =>
  hosts.flatMap((host) => {
    const command = getHostLocalCommand(host);
    return command ? [{ label: host.label || host.hostname, command }] : [];
  });

// Line breaks and invisible or direction-changing characters could make a
// command read differently from what would run.
const showHidden = (value: string): string => value.replace(/[\p{Cc}\p{Cf}\p{Zl}\p{Zp}]/gu, "\uFFFD");

const clip = (value: string, max: number): string => {
  const chars = Array.from(value);
  return chars.length > max ? `${chars.slice(0, max).join("")}… (+${chars.length - max})` : value;
};

/** Plain-text list for the confirmation dialog. */
export const formatVaultImportLocalCommands = (commands: VaultImportLocalCommand[]): string => {
  const lines = commands.slice(0, MAX_LISTED_COMMANDS).map(({ label, command }) => (
    `• ${clip(showHidden(label), 60)}: ${clip(showHidden(command), MAX_COMMAND_CHARS)}`
  ));
  if (commands.length > MAX_LISTED_COMMANDS) lines.push(`… (+${commands.length - MAX_LISTED_COMMANDS})`);
  return lines.join("\n");
};

/**
 * For imports nobody is there to confirm (the AI/MCP tool). A host is dropped
 * whole, together with hosts that jump through it: importing it without its
 * proxy or jump host would silently change how it connects.
 */
export const skipVaultImportLocalCommandHosts = (result: VaultImportResult): VaultImportResult => {
  const skippedIds = new Set(
    result.hosts.filter((host) => getHostLocalCommand(host)).map((host) => host.id),
  );
  if (skippedIds.size === 0) return result;
  for (let previousSize = 0; previousSize !== skippedIds.size;) {
    previousSize = skippedIds.size;
    for (const host of result.hosts) {
      if (host.hostChain?.hostIds.some((id) => skippedIds.has(id))) skippedIds.add(host.id);
    }
  }
  const hosts = result.hosts.filter((host) => !skippedIds.has(host.id));
  const skipped = result.hosts.filter((host) => skippedIds.has(host.id));
  const remainingGroups = new Set(hosts.map((host) => host.group));
  const skippedGroups = new Set(skipped.map((host) => host.group));
  return {
    ...result,
    hosts,
    groups: result.groups.filter((group) => remainingGroups.has(group) || !skippedGroups.has(group)),
    issues: [
      ...result.issues,
      ...skipped.map((host) => ({
        level: "warning" as const,
        message: `Skipped "${host.label || host.hostname}" because connecting to it runs a command on this computer. Import it from the Vault import dialog to review and confirm the command.`,
      })),
    ],
    stats: {
      ...result.stats,
      imported: Math.max(0, result.stats.imported - skipped.length),
      skipped: result.stats.skipped + skipped.length,
    },
  };
};
