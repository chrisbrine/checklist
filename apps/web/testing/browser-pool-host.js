/* Test-only supervisor for a shared headless Chromium process across Node test workers (CL-1017).
 * Tracks active tab leases over its Unix socket and exits cleanly as soon as:
 *   1. SHUTDOWN is requested (used by every-test.js),
 *   2. the parent test runner PID exits, or
 *   3. all leases have closed and no new tab arrives for the idle window (handles standalone `node -e`). */
import {spawn} from "node:child_process";
import {mkdtempSync, rmSync, unlinkSync} from "node:fs";
import {createServer} from "node:net";
import {tmpdir} from "node:os";
import {join} from "node:path";
import {isPidAlive} from "./browser-pool.js";

function parseArgs(argv) {
  const out = {};
  for (const arg of argv) {
    const match = /^--([a-z-]+)=(.*)$/.exec(arg);
    if (match) out[match[1]] = match[2];
  }
  return out;
}

const args = parseArgs(process.argv.slice(2));
const parentPid = Number(args["parent-pid"]);
const browser = args.browser;
const socketPath = args.socket;
const lockPath = args.lock || "";
const managed = args.managed === "1";
const idleMs = Number(args["idle-ms"] || (managed ? 0 : 1200));
const bootGraceMs = Number(args["boot-grace-ms"] || (managed ? 0 : 15_000));

if (!browser || !socketPath || !Number.isInteger(parentPid) || parentPid <= 1) {
  process.exit(2);
}

const folder = mkdtempSync(join(tmpdir(), "checklist-browser-pool-"));
let child = null;
let server = null;
let shuttingDown = false;
let activeLeases = 0;
let everLeased = false;
let idleTimer = null;
let bootTimer = null;

function safeUnlink(file) {
  if (!file) return;
  try { unlinkSync(file); } catch {}
}

function clearBootTimer() {
  if (bootTimer) { clearTimeout(bootTimer); bootTimer = null; }
}

function armBootTimer() {
  clearBootTimer();
  if (!managed && bootGraceMs > 0 && !everLeased) {
    bootTimer = setTimeout(() => {
      if (!everLeased && activeLeases === 0) void shutdown(0);
    }, bootGraceMs);
    bootTimer.unref();
  }
}

function resetIdleTimer() {
  if (idleTimer) { clearTimeout(idleTimer); idleTimer = null; }
  if (idleMs > 0 && activeLeases === 0 && everLeased) {
    idleTimer = setTimeout(() => {
      if (activeLeases === 0) void shutdown(0);
    }, idleMs);
    idleTimer.unref();
  }
}

async function shutdown(code = 0) {
  if (shuttingDown) return;
  shuttingDown = true;
  clearInterval(watchdog);
  clearBootTimer();
  if (idleTimer) clearTimeout(idleTimer);
  if (server) { try { server.close(); } catch {} }
  safeUnlink(socketPath);
  safeUnlink(lockPath);
  if (child && child.exitCode === null && !child.killed) {
    const gone = new Promise(done => child.once("exit", done));
    try { child.kill("SIGTERM"); } catch {}
    const timer = setTimeout(() => {
      if (child && child.exitCode === null) { try { child.kill("SIGKILL"); } catch {} }
    }, 1500);
    timer.unref();
    await Promise.race([gone, new Promise(done => setTimeout(done, 2500))]);
    clearTimeout(timer);
  }
  rmSync(folder, {recursive: true, force: true, maxRetries: 5});
  process.exit(code);
}

const watchdog = setInterval(() => {
  if (!isPidAlive(parentPid)) void shutdown(0);
}, 150);
watchdog.unref();

process.on("SIGTERM", () => { void shutdown(0); });
process.on("SIGINT", () => { void shutdown(0); });

child = spawn(browser, [
  "--headless",
  "--no-sandbox",
  "--mute-audio",
  "--disable-background-timer-throttling",
  "--disable-renderer-backgrounding",
  "--disable-backgrounding-occluded-windows",
  "--remote-debugging-port=0",
  `--user-data-dir=${folder}`,
  "--window-size=1280,900",
  "about:blank",
], {stdio: ["ignore", "ignore", "pipe"]});

const wsUrl = await new Promise((done, fail) => {
  let stderr = "";
  const onExit = code => fail(new Error(`Shared Chromium exited early (${code}): ${stderr.slice(0, 400)}`));
  child.once("exit", onExit);
  child.stderr.on("data", chunk => {
    stderr += chunk.toString();
    const match = /ws:\/\/\S+/.exec(stderr);
    if (match) {
      child.off("exit", onExit);
      done(match[0]);
    }
  });
}).catch(async () => {
  await shutdown(1);
});

child.once("exit", () => {
  if (!shuttingDown) void shutdown(0);
});

safeUnlink(socketPath);
server = createServer(conn => {
  let buf = "";
  let leased = false;
  const release = () => {
    if (!leased) return;
    leased = false;
    activeLeases = Math.max(0, activeLeases - 1);
    resetIdleTimer();
  };
  conn.on("close", release);
  conn.on("error", release);
  conn.on("data", chunk => {
    buf += chunk.toString();
    if (!buf.includes("\n")) return;
    const cmd = buf.trim();
    if (cmd === "SHUTDOWN") {
      conn.end("OK\n", () => { void shutdown(0); });
    } else if (cmd === "LEASE") {
      leased = true;
      everLeased = true;
      clearBootTimer();
      activeLeases += 1;
      resetIdleTimer();
      conn.write(`${JSON.stringify({wsUrl, browser, pid: child.pid})}\n`);
    } else {
      conn.end(`${JSON.stringify({wsUrl, browser, pid: child.pid})}\n`);
    }
  });
});

server.on("error", () => { void shutdown(1); });
server.listen(socketPath, armBootTimer);
