"use strict";

/**
 * Runs one automation script inside QuickJS (compiled to WebAssembly).
 *
 * node:vm is not a security boundary: any host object that reaches the script
 * (an API function, or just the error from a rejected `import()`) leads back to
 * the host `Function` constructor and from there to `process`. QuickJS has its
 * own heap and no Node APIs, and only strings, numbers and booleans cross over.
 */
const { newQuickJSWASMModuleFromVariant } = require("quickjs-emscripten-core");
const quickJsVariant = require("@jitl/quickjs-singlefile-cjs-release-sync").default;
const { parentPort } = require("node:worker_threads");
const { createScriptValueCodec, guestBootstrap } = require("./scriptGuestApi.cjs");

if (!parentPort) {
  throw new Error("Script execution worker requires a parent port");
}

const GUEST_MEMORY_LIMIT_BYTES = 64 * 1024 * 1024;
const GUEST_STACK_LIMIT_BYTES = 512 * 1024;

const codec = createScriptValueCodec();
const pendingRequests = new Set();
let quickJs = null;
let guest = null;
let nextRequestId = 1;
let finished = false;
let started = false;
let heartbeat = null;
let heartbeatTimer = null;
let runtimeSnapshot = null;
let maxPendingHostRequests = 128;
let maxLogNotifications = 512;
let maxTotalNotifications = 20_000;
let logNotificationCount = 0;
let totalNotificationCount = 0;

function beat() {
  if (heartbeat) Atomics.store(heartbeat, 0, BigInt(Date.now()));
}

function updateSnapshot(snapshot) {
  if (!snapshot || typeof snapshot !== "object") return;
  if (snapshot.session && typeof snapshot.session === "object") {
    Object.assign(runtimeSnapshot.session, snapshot.session);
  }
  if (snapshot.screen && typeof snapshot.screen === "object") {
    Object.assign(runtimeSnapshot.screen, snapshot.screen);
  }
}

function callHost(method, args) {
  if (finished) throw new Error("Script execution finished");
  if (pendingRequests.size >= maxPendingHostRequests) {
    throw new Error(
      `Script exceeded the ${maxPendingHostRequests} pending host request limit`,
    );
  }
  const requestId = nextRequestId++;
  parentPort.postMessage({ type: "rpc", requestId, method, args });
  pendingRequests.add(requestId);
  return requestId;
}

function notifyHost(method, args = []) {
  if (finished) return;
  totalNotificationCount += 1;
  if (totalNotificationCount > maxTotalNotifications) {
    throw new Error(`Script exceeded the ${maxTotalNotifications} notification limit`);
  }
  if (method === "log" || method === "console.log") {
    logNotificationCount += 1;
    if (logNotificationCount > maxLogNotifications) {
      throw new Error(`Script exceeded the ${maxLogNotifications} log notification limit`);
    }
  }
  parentPort.postMessage({ type: "notify", method, args });
}

function finish(message) {
  if (finished) return;
  finished = true;
  clearInterval(heartbeatTimer);
  parentPort.postMessage(message);
}

function createGuest() {
  const runtime = quickJs.newRuntime();
  runtime.setMemoryLimit(GUEST_MEMORY_LIMIT_BYTES);
  runtime.setMaxStackSize(GUEST_STACK_LIMIT_BYTES);
  const context = runtime.newContext();

  const toHandle = (value) => {
    if (typeof value === "string") return context.newString(value);
    if (typeof value === "number") return context.newNumber(value);
    if (typeof value === "boolean") return value ? context.true : context.false;
    return context.undefined;
  };
  // Exceptions thrown here are rebuilt by QuickJS as guest errors.
  const expose = (name, fn) => context.newFunction(name, (...handles) => (
    toHandle(fn(...handles.map((handle) => context.typeof(handle) === "string" ? context.getString(handle) : context.dump(handle))))
  ));

  const hostFunctions = [
    expose("request", (method, args) => callHost(String(method), codec.decode(JSON.parse(args)))),
    expose("notify", (method, args) => notifyHost(String(method), codec.decode(JSON.parse(args)))),
    expose("read", (scope, key) => (
      Object.hasOwn(runtimeSnapshot[scope], key) ? runtimeSnapshot[scope][key] : undefined
    )),
    expose("complete", (error) => {
      finish(error === undefined
        ? { type: "completed" }
        : { type: "failed", error: JSON.parse(error) });
    }),
  ];
  const factory = context.unwrapResult(context.evalCode(
    `(${guestBootstrap.toString()})((${createScriptValueCodec.toString()})())`,
    "netcatty-script-api.js",
  ));
  const bridge = context.unwrapResult(
    context.callFunction(factory, context.undefined, ...hostFunctions),
  );
  factory.dispose();
  for (const handle of hostFunctions) handle.dispose();
  const settle = context.getProp(bridge, "settle");
  const watch = context.getProp(bridge, "watch");
  const fail = context.getProp(bridge, "fail");
  bridge.dispose();

  const call = (fn, ...handles) => {
    const result = context.callFunction(fn, context.undefined, ...handles);
    for (const handle of handles) handle.dispose();
    context.unwrapResult(result).dispose();
    // A runaway promise chain blocks here; the parent watchdog then sees a
    // stale heartbeat and terminates this worker.
    if (!finished) context.unwrapResult(runtime.executePendingJobs());
  };

  return {
    run(source, filename) {
      const result = context.evalCode(source, filename);
      if (result.error) call(fail, result.error);
      else call(watch, result.value);
    },
    settle(requestId, ok, value) {
      call(settle, toHandle(requestId), toHandle(ok), toHandle(JSON.stringify(codec.encode(value))));
    },
  };
}

function failRun(error) {
  finish({
    type: "failed",
    error: {
      name: error?.name || "Error",
      message: error?.message || String(error),
      stack: typeof error?.stack === "string" ? error.stack : undefined,
    },
  });
}

parentPort.on("message", (message) => {
  if (message?.type === "start") {
    if (started) return;
    started = true;
    run(message.config);
    return;
  }
  if (message?.type === "snapshot") {
    updateSnapshot(message.snapshot);
    return;
  }
  if (message?.type !== "rpc-result") return;
  if (finished || !pendingRequests.delete(message.requestId)) return;
  updateSnapshot(message.snapshot);
  try {
    guest.settle(message.requestId, message.ok, message.ok ? message.value : message.error);
  } catch (error) {
    failRun(error);
  }
});

function run(config) {
  maxPendingHostRequests = Math.max(1, Number(config.maxPendingHostRequests) || 128);
  maxLogNotifications = Math.max(1, Number(config.maxLogNotifications) || 512);
  maxTotalNotifications = Math.max(
    maxLogNotifications,
    Number(config.maxTotalNotifications) || 20_000,
  );
  heartbeat = new BigInt64Array(config.heartbeatBuffer);
  const heartbeatIntervalMs = Math.max(2, Number(config.heartbeatIntervalMs) || 10);
  runtimeSnapshot = {
    runtime: { version: String(config.version || "0.0.0") },
    session: {
      connected: Boolean(config.snapshot?.session?.connected),
      name: String(config.snapshot?.session?.name || ""),
      hostname: String(config.snapshot?.session?.hostname || ""),
      username: String(config.snapshot?.session?.username || ""),
    },
    screen: {
      currentRow: Number(config.snapshot?.screen?.currentRow) || 0,
      rows: Number(config.snapshot?.screen?.rows) || 24,
      cols: Number(config.snapshot?.screen?.cols) || 80,
    },
  };
  heartbeatTimer = setInterval(beat, heartbeatIntervalMs);
  beat();
  try {
    guest.run(config.source, config.filename || "netcatty-script.js");
  } catch (error) {
    failRun(error);
  }
}

newQuickJSWASMModuleFromVariant(quickJsVariant).then((module) => {
  quickJs = module;
  // Built before "ready" so engine startup never counts against the script's
  // synchronous execution budget.
  guest = createGuest();
  parentPort.postMessage({ type: "ready" });
}).catch((error) => {
  // Surface as a worker "error" event so the parent reports a failed start.
  setImmediate(() => { throw error; });
});
