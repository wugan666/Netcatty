"use strict";

/**
 * Both functions below are also evaluated inside QuickJS from their source
 * text, so they must stay self-contained: no imports, no outer variables.
 */

/**
 * Value codec for the script boundary. Composite values are tagged arrays, so
 * script data can never be mistaken for a tag. It covers what structured clone
 * used to carry for script calls: undefined, non-finite numbers and RegExp.
 */
function createScriptValueCodec() {
  function encode(value) {
    if (value === undefined) return ["undefined"];
    if (value === null || typeof value === "string" || typeof value === "boolean") return value;
    if (typeof value === "number") {
      return Number.isFinite(value) ? value : ["number", String(value)];
    }
    if (value instanceof RegExp) return ["regexp", value.source, value.flags];
    if (Array.isArray(value)) return ["array", value.map(encode)];
    if (typeof value === "object") {
      return ["object", Object.keys(value).map((key) => [key, encode(value[key])])];
    }
    throw new TypeError(`Script API values cannot contain a ${typeof value}`);
  }

  function decode(value) {
    if (!Array.isArray(value)) return value;
    if (value[0] === "undefined") return undefined;
    if (value[0] === "number") return Number(value[1]);
    if (value[0] === "regexp") return new RegExp(value[1], value[2]);
    if (value[0] === "array") return value[1].map(decode);
    const result = {};
    for (const [key, entry] of value[1]) {
      // defineProperty keeps a "__proto__" key as plain data.
      Object.defineProperty(result, key, {
        value: decode(entry), configurable: true, enumerable: true, writable: true,
      });
    }
    return result;
  }

  return { encode, decode };
}

/** Builds the `nct` API inside QuickJS on top of four primitive host calls. */
function guestBootstrap(codec) {
  return (request, notify, read, complete) => {
    const pending = new Map();
    const encodeArgs = (args) => JSON.stringify(codec.encode(args));
    const call = (method, args = []) => {
      const requestId = request(method, encodeArgs(args));
      return new Promise((resolve, reject) => {
        pending.set(requestId, { resolve, reject });
      });
    };
    const tell = (method, args = []) => { notify(method, encodeArgs(args)); };
    const text = (value) => String(value ?? "");
    const sensitive = (options) => ({ sensitive: options?.sensitive === true });

    const session = {
      get connected() { return read("session", "connected"); },
      get name() { return read("session", "name"); },
      get hostname() { return read("session", "hostname"); },
      get username() { return read("session", "username"); },
      sleep: (ms) => call("session.sleep", [ms]),
      startLog: (path) => call("session.startLog", [path == null ? path : String(path)]),
      stopLog: () => call("session.stopLog"),
      disconnect: () => call("session.disconnect"),
    };
    const screen = {
      send: (value, options) => call("screen.send", [text(value), sensitive(options)]),
      sendLine: (value, options) => call("screen.sendLine", [text(value), sensitive(options)]),
      waitFor: (pattern, timeoutMs) => call("screen.waitFor", [pattern, timeoutMs]),
      waitForText: (value, timeoutMs) => call("screen.waitForText", [value, timeoutMs]),
      waitForRegex: (pattern, timeoutMs) => call("screen.waitForRegex", [pattern, timeoutMs]),
      waitForPrompt: (timeoutMs) => call("screen.waitForPrompt", [timeoutMs]),
      waitForAny: (patterns, timeoutMs) => call("screen.waitForAny", [patterns, timeoutMs]),
      getText: (startRow, endRow) => call("screen.getText", [startRow, endRow]),
      get currentRow() { return read("screen", "currentRow"); },
      get rows() { return read("screen", "rows"); },
      get cols() { return read("screen", "cols"); },
      clear: () => call("screen.clear"),
    };
    const dialog = {
      alert: (message) => call("dialog.alert", [text(message)]),
      confirm: (message) => call("dialog.confirm", [text(message)]),
      prompt: (message, defaultValue, options) => call("dialog.prompt", [
        text(message), text(defaultValue), sensitive(options),
      ]),
      form: (spec) => call("dialog.form", [spec]),
      select: (message, options, value) => call("dialog.select", [message, options, value]),
      radio: (message, options, value) => call("dialog.radio", [message, options, value]),
      checkbox: (message, checked) => call("dialog.checkbox", [message, checked]),
    };
    const progress = {
      start(label, total) { tell("progress.start", [label, total]); },
      set(current, detail) { tell("progress.set", [current, detail]); },
      step(detail) { tell("progress.step", [detail]); },
      done() { tell("progress.done"); },
    };

    globalThis.nct = {
      session,
      screen,
      dialog,
      progress,
      get version() { return read("runtime", "version"); },
      sleep: session.sleep,
      log(message) { tell("log", [text(message)]); },
    };
    globalThis.console = {
      log: (...args) => tell("console.log", [args.map((arg) => String(arg)).join(" ")]),
    };
    globalThis.SharedArrayBuffer = undefined;

    const fail = (error) => {
      const name = String(error?.name || "Error");
      const message = String(error?.message || error);
      const frames = typeof error?.stack === "string" ? error.stack : "";
      complete(JSON.stringify({ name, message, stack: `${name}: ${message}\n${frames}` }));
    };
    return {
      fail,
      watch(result) {
        Promise.resolve(result).then(() => complete(), fail);
      },
      settle(requestId, ok, encoded) {
        const entry = pending.get(requestId);
        if (!entry) return;
        pending.delete(requestId);
        const value = codec.decode(JSON.parse(encoded));
        if (ok) {
          entry.resolve(value);
          return;
        }
        const error = new Error(value?.message || "Script API request failed");
        error.name = value?.name || "Error";
        entry.reject(error);
      },
    };
  };
}

module.exports = { createScriptValueCodec, guestBootstrap };
