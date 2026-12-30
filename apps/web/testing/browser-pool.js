/* Test-only client for the shared headless Chromium browser pool (CL-1017). */
import {spawn} from "node:child_process";
import {createHash} from "node:crypto";
import {closeSync, openSync, readFileSync, statSync, unlinkSync, writeSync} from "node:fs";
import {createConnection} from "node:net";
import {availableParallelism, tmpdir} from "node:os";
import {join} from "node:path";
import {fileURLToPath} from "node:url";

const HOST_SCRIPT = fileURLToPath(new URL("./browser-pool-host.js", import.meta.url));
const sleep = ms => new Promise(done => setTimeout(done, ms));

function poolShardCount() {
  const configured = Number(process.env.CHECKLIST_BROWSER_POOL_SHARDS);
  if (Number.isInteger(configured) && configured >= 1) return Math.min(configured, 8);
  return Math.max(1, Math.min(4, Math.floor(availableParallelism() / 4) || 1));
}

export function isPidAlive(pid) {
  if (!Number.isInteger(pid) || pid <= 1) return false;
  try {
    process.kill(pid, 0);
    return true;
  } catch (err) {
    return err?.code === "EPERM";
  }
}

function poolPaths(browser, parentPid, shard) {
  const uid = process.getuid?.() ?? 0;
  const hash = createHash("sha256").update(browser).digest("hex").slice(0, 12);
  const base = join(tmpdir(), `checklist-bpool-${uid}-${parentPid}-${shard}-${hash}`);
  return {socketPath: `${base}.sock`, lockPath: `${base}.lock`};
}

function sendSocketCommand(socketPath, command, timeoutMs = 1500) {
  return new Promise((done, fail) => {
    const conn = createConnection(socketPath);
    let data = "";
    const timer = setTimeout(() => {
      conn.destroy();
      fail(new Error("pool socket timeout"));
    }, timeoutMs);
    timer.unref();
    conn.on("connect", () => conn.write(`${command}\n`));
    conn.on("data", chunk => { data += chunk.toString(); });
    conn.on("end", () => { clearTimeout(timer); done(data.trim()); });
    conn.on("error", err => { clearTimeout(timer); fail(err); });
  });
}

function openLease(socketPath, timeoutMs = 1500) {
  return new Promise((done, fail) => {
    const conn = createConnection(socketPath);
    let buf = "";
    let settled = false;
    const timer = setTimeout(() => {
      if (settled) return;
      settled = true;
      conn.destroy();
      fail(new Error("pool lease timeout"));
    }, timeoutMs);
    timer.unref();
    conn.on("connect", () => conn.write("LEASE\n"));
    conn.on("data", chunk => {
      if (settled) return;
      buf += chunk.toString();
      const nl = buf.indexOf("\n");
      if (nl === -1) return;
      settled = true;
      clearTimeout(timer);
      try {
        const parsed = JSON.parse(buf.slice(0, nl));
        if (parsed && typeof parsed.wsUrl === "string") {
          done({wsUrl: parsed.wsUrl, release: () => { try { conn.end(); } catch {} }});
          return;
        }
      } catch {}
      conn.destroy();
      fail(new Error("invalid pool lease reply"));
    });
    conn.on("error", err => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      fail(err);
    });
  });
}

async function tryLease(socketPath) {
  try {
    return await openLease(socketPath);
  } catch {
    return null;
  }
}

async function queryPool(socketPath) {
  try {
    const reply = await sendSocketCommand(socketPath, "GET");
    const parsed = JSON.parse(reply);
    if (parsed && typeof parsed.wsUrl === "string") return parsed;
  } catch {}
  return null;
}

function tryClearStaleLock(lockPath, socketPath) {
  try {
    const raw = readFileSync(lockPath, "utf8").trim();
    const pid = Number(raw);
    if (Number.isInteger(pid) && pid > 1 && !isPidAlive(pid)) {
      try { unlinkSync(lockPath); } catch {}
      try { unlinkSync(socketPath); } catch {}
      return true;
    }
    const ageMs = Date.now() - statSync(lockPath).mtimeMs;
    if (ageMs > 20_000) {
      try { unlinkSync(lockPath); } catch {}
      try { unlinkSync(socketPath); } catch {}
      return true;
    }
  } catch {}
  return false;
}

function spawnHost(browser, parentPid, socketPath, lockPath, managed) {
  const host = spawn(
    process.execPath,
    [
      HOST_SCRIPT,
      `--parent-pid=${parentPid}`,
      `--browser=${browser}`,
      `--socket=${socketPath}`,
      `--lock=${lockPath}`,
      `--managed=${managed ? "1" : "0"}`,
    ],
    {detached: true, stdio: "ignore"},
  );
  host.unref();
  return host.pid;
}

async function waitForPool(socketPath, deadline) {
  while (Date.now() < deadline) {
    const info = await queryPool(socketPath);
    if (info) return info;
    await sleep(40);
  }
  return null;
}

function leaseFromEnv(browser) {
  const raw = process.env.CHECKLIST_BROWSER_POOL_WS;
  const bin = process.env.CHECKLIST_BROWSER_POOL_BIN;
  if (!raw || (bin && bin !== browser)) return null;
  const urls = raw.split(",").filter(Boolean);
  return urls.length ? {wsUrl: urls[process.pid % urls.length], release: () => {}} : null;
}

function tryClaimLockAndSpawn(browser, parentPid, socketPath, lockPath) {
  let lockFd = null;
  try {
    lockFd = openSync(lockPath, "wx");
    const hostPid = spawnHost(browser, parentPid, socketPath, lockPath, false);
    writeSync(lockFd, `${hostPid ?? process.pid}\n`);
    closeSync(lockFd);
    return "spawned";
  } catch (err) {
    if (lockFd !== null) { try { closeSync(lockFd); } catch {} }
    if (err?.code !== "EEXIST") return "fatal";
    return tryClearStaleLock(lockPath, socketPath) ? "retry" : "contended";
  }
}

async function leaseOrSpawnShard(browser, parentPid, socketPath, lockPath) {
  const deadline = Date.now() + 15_000;
  for (let attempt = 0; attempt < 2 && Date.now() < deadline; attempt += 1) {
    const claimed = tryClaimLockAndSpawn(browser, parentPid, socketPath, lockPath);
    if (claimed === "fatal") return null;
    if (claimed === "retry") continue;
    const lease = (await waitForPool(socketPath, deadline)) ? await tryLease(socketPath) : null;
    if (lease) return lease;
    if (!tryClearStaleLock(lockPath, socketPath)) break;
  }
  return null;
}

/** Acquire a leased connection to a shared headless Chromium instance. */
export async function acquireBrowser(browser) {
  if (process.env.CHECKLIST_BROWSER_POOL === "0") return null;
  const fromEnv = leaseFromEnv(browser);
  if (fromEnv) return fromEnv;
  const parentPid = process.ppid;
  if (!Number.isInteger(parentPid) || parentPid <= 1) return null;
  const {socketPath, lockPath} = poolPaths(browser, parentPid, process.pid % poolShardCount());
  return (await tryLease(socketPath)) ?? leaseOrSpawnShard(browser, parentPid, socketPath, lockPath);
}

/** Start a managed Chromium pool owned by the current parent runner (used by every-test.js). */
export async function startManagedPool(browser, count = poolShardCount()) {
  if (!browser || process.env.CHECKLIST_BROWSER_POOL === "0") return null;
  const shards = Math.max(1, Math.min(count, 8));
  const handles = await Promise.all(Array.from({length: shards}, async (_, shard) => {
    const {socketPath, lockPath} = poolPaths(browser, process.pid, shard);
    try { unlinkSync(socketPath); } catch {}
    try { unlinkSync(lockPath); } catch {}
    const hostPid = spawnHost(browser, process.pid, socketPath, lockPath, true);
    const info = await waitForPool(socketPath, Date.now() + 15_000);
    return info ? {socketPath, lockPath, hostPid, info} : null;
  }));
  const live = handles.filter(Boolean);
  if (!live.length) return null;
  return {
    wsUrls: live.map(h => h.info.wsUrl),
    browser,
    async close() {
      await Promise.all(live.map(async ({socketPath, lockPath, hostPid, info}) => {
        try { await sendSocketCommand(socketPath, "SHUTDOWN", 2500); } catch {}
        const end = Date.now() + 3000;
        while (Date.now() < end && (isPidAlive(info.pid) || isPidAlive(hostPid))) {
          await sleep(30);
        }
        if (isPidAlive(info.pid)) { try { process.kill(info.pid, "SIGKILL"); } catch {} }
        if (isPidAlive(hostPid)) { try { process.kill(hostPid, "SIGKILL"); } catch {} }
        try { unlinkSync(socketPath); } catch {}
        try { unlinkSync(lockPath); } catch {}
      }));
    },
  };
}
