import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

const source = readFileSync(new URL("./useVaultImportHandlers.ts", import.meta.url), "utf8");

test("useVaultImportHandlers stays below the UI layer", () => {
  assert.doesNotMatch(source, /from ["'].*components\//);
  assert.doesNotMatch(source, /from ["'].*\/toast["']/);
  assert.match(source, /notify: VaultImportNotifier/);
  assert.match(source, /from ["']\.\/vaultImportOptions["']/);
});

test("useVaultImportHandlers confirms local commands before anything is saved", () => {
  const confirmAt = source.indexOf('window.confirm(t("vault.import.localCommands.confirm"');
  assert.ok(confirmAt > 0);
  assert.ok(confirmAt < source.indexOf('stage: "saving"'));
});
