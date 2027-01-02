/* Test-only server for the real page: its files with the live content policy, the reads that it starts with, and H.264 clips. */
import {execFileSync} from "node:child_process";
import {createHash} from "node:crypto";
import {mkdtempSync, readFileSync, rmSync} from "node:fs";
import http from "node:http";
import {tmpdir} from "node:os";
import {extname, join} from "node:path";
import {setTimeout as pause} from "node:timers/promises";
import {fileURLToPath} from "node:url";
import {projectSelector} from "../routes.js";
import {passesEdge} from "./edge.js";
import {RoundReads} from "./round-server.js";

const app = fileURLToPath(new URL("..", import.meta.url));
export const project = "project-one";
/** The policy of docs/server/web-client.md. A page that needs more than this fails here. */
const policy = "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self'; connect-src 'self'; img-src 'self'; media-src 'self'; "
  + "font-src 'self'; object-src 'none'; base-uri 'none'; form-action 'self'; frame-src 'none'; frame-ancestors 'none'; worker-src 'none'";
const types = {".mp4": "video/mp4", ".png": "image/png", ".gif": "image/gif"};

/** Whether ffmpeg can write the clips. */
export function encoder() {
  try {
    return execFileSync("ffmpeg", ["-v", "error", "-encoders"], {encoding: "utf8"}).includes("libx264");
  } catch {
    return false;
  }
}

/** A clip with other numbers: pictures per second, seconds and, for a big file, megabits per second. */
export function clip({rate = 24, seconds = 1, megabits = 0}) {
  const folder = mkdtempSync(join(tmpdir(), "checklist-takes-")), file = join(folder, "clip.mp4"), size = `${megabits}M`;
  const big = ["-vf", "noise=alls=60:allf=t", "-b:v", size, "-minrate", size, "-maxrate", size, "-bufsize", size];
  execFileSync("ffmpeg", ["-v", "error", "-f", "lavfi", "-i", `testsrc2=s=320x320:r=${rate}:d=${seconds}`, ...(megabits ? big : []), "-c:v", "libx264", "-preset", "ultrafast",
    "-pix_fmt", "yuv420p", "-movflags", "+faststart", file]);
  const bytes = readFileSync(file);
  rmSync(folder, {recursive: true});
  return bytes;
}

/** Clips like the waiting ones: 512 x 512, 8 frames, 8 frames per second, 1 second, no sound. A white bar in one of 8 columns names the frame. */
export function makeClips() {
  const folder = mkdtempSync(join(tmpdir(), "checklist-takes-"));
  const draw = (name, shade, ...options) => execFileSync("ffmpeg", ["-v", "error", "-f", "lavfi", "-i", "color=black:s=512x512:r=8:d=1", "-vf",
    `format=yuv420p,geq=lum='if(gte(X,N*64)*lt(X,N*64+64)*gte(Y,128)*lt(Y,384),235,${shade})':cb=128:cr=128`, ...options, join(folder, name)]);
  const video = ["-c:v", "libx264", "-pix_fmt", "yuv420p", "-g", "8", "-movflags", "+faststart"];
  draw("take.mp4", 50, ...video);
  draw("earlier.mp4", 110, ...video);
  draw("sheet.png", 170, "-frames:v", "1");
  const files = new Map(["take.mp4", "earlier.mp4", "sheet.png"].map(name => [name, readFileSync(join(folder, name))]));
  rmSync(folder, {recursive: true});
  files.set("text.mp4", Buffer.from("This is no clip.")).set("broken.png", Buffer.from("This is no picture."));
  const take = files.get("take.mp4"), pictures = take.indexOf("mdat") + 4;
  return files.set("damaged.mp4", Buffer.concat([take.subarray(0, pictures), Buffer.alloc(take.length - pictures, 0x65)]));
}

/** Still pictures of 1024 x 1024 pixels or another size, and more than one megabyte, like the ones that agents hand in. Each has its own shade. */
export function makeStills(names, size = "1024x1024") {
  const folder = mkdtempSync(join(tmpdir(), "checklist-stills-"));
  const files = new Map(names.map((name, at) => {
    const file = join(folder, `${at}.png`), color = ["0x7a3b2e", "0x2e5a7a", "0x3f7a2e", "0x7a6a2e", "0x5a2e7a"][at % 5];
    execFileSync("ffmpeg", ["-v", "error", "-f", "lavfi", "-i", `color=${color}:s=${size}`, "-vf", `drawgrid=w=128:h=128:t=6:c=white@0.4,noise=alls=${14 + at}:allf=u`,
      "-frames:v", "1", file]);
    return [name, readFileSync(file)];
  }));
  rmSync(folder, {recursive: true});
  return files;
}

/** One row of the page. `files` holds `{name, candidate, reference}`. */
export function row(id, files, clips, fields = {}) {
  return {id, project_id: project, task_id: null, revision: "1", form_revision: "1", kind: "media", target_id: `target-${id}`, round_id: "round",
    title: `Take ${id}`, status: "open", blocking: false, created_at: "2026-12-22T12:00:00Z",
    originals: files.map((file, place) => ({reference_id: `${id}-${place}`, version: "1", sha256: createHash("sha256").update(clips.get(file.name) ?? "").digest("hex"),
      filename: file.name, size: String(clips.get(file.name)?.length ?? 9), candidate: file.candidate ?? null, reference: file.reference ?? null})), ...fields};
}

/** Pin the verified package before opening the test server. No request path reaches the filesystem. */
export function releaseAssets(folder, source) {
  execFileSync("python3", ["-B", join(app, "asset_manifest.py"), "--verify", folder, "--source", source]);
  const manifest = JSON.parse(readFileSync(join(folder, "asset-manifest.json")));
  return new Map(manifest.files.map(({path, media_type, sha256}) => {
    const bytes = readFileSync(join(folder, path));
    if (createHash("sha256").update(bytes).digest("hex") !== sha256) throw new Error(`Changed web asset: ${path}`);
    return [path, {bytes, type: media_type}];
  }));
}

/** Like the gateway: at most 8 MiB for a range. `speed` is in bytes for each millisecond, and nothing more comes after `stall` bytes of the file. */
async function sendRange(request, response, bytes, type, {speed, stall}) {
  const range = /^bytes=(\d+)-(\d*)$/.exec(request.headers.range ?? ""), headers = {"content-type": type, "cache-control": "no-store", "accept-ranges": "bytes"};
  const start = Number(range?.[1] ?? 0), end = Math.min(Number(range?.[2] || bytes.length), range ? start + 8 * 1024 * 1024 - 1 : bytes.length, bytes.length - 1);
  response.writeHead(range ? 206 : 200, {...headers, "content-length": end - start + 1, ...(range ? {"content-range": `bytes ${start}-${end}/${bytes.length}`} : {})});
  if (!speed) return response.end(bytes.subarray(start, end + 1));
  for (let at = start; at <= end && !response.destroyed; at += speed * 20) {
    if (at >= stall) return undefined;
    response.write(bytes.subarray(at, Math.min(at + speed * 20, end + 1)));
    await pause(20);
  }
  return response.end();
}

/** The state of a server that answers at once. */
export const calm = () => ({rows: [], refuse: () => null, delay: 0, limit: Infinity, speed: 0, stall: Infinity, broken: Infinity, isSignedOut: false, media: [], late: 0, most: 0, full: 0, probes: 0, types: "1", refused: [], isListRefused: false, held: null, epics: [], units: null, asked: 0, version: 1, rounds: null, reads: [], views: [], failsReads: null, failsOnce: null, moreTypes: [], pageRows: undefined, examplePlaces: undefined});

/** The lists of the page: Needs You is empty, and Media review has the rows. `state.types` null is a server that does not count reviews yet. */
function workspace(url, state) {
  const rows = url.searchParams.get("owner_inbox_kind") === "media" ? state.rows : [], counts = rows !== state.rows ? {} : state.rounds ? new RoundReads(state).waiting() : state.types !== null
    ? {review_count: String(new Set(rows.map(item => item.round_id)).size), review_type_count: state.types} : {};
  return {data: {schema_version: 1, project_id: url.searchParams.has("project_id") ? project : null, parent_id: null, has_more: false, next_cursor: null, rows,
    open_count: String(rows.length), snoozed_count: "0", answered_count: "0", ...counts}};
}

/** One page of 50 of a list. A cursor belongs to `state.version`, and gives null after a change. */
function listPage(url, rows, state) {
  const [given, page = "0"] = (url.searchParams.get("cursor") ?? "").split("-"), first = Number(page) * 50, more = first + 50 < rows.length;
  state.asked += 1;
  return given && given !== `v${state.version}` ? null : {rows: rows.slice(first, first + 50), has_more: more, next_cursor: more ? `v${state.version}-${Number(page) + 1}` : null};
}

/** The Epics by their titles. */
function epicPage(url, state) {
  const page = listPage(url, state.epics, state);
  return page && {schema_version: 1, project_id: project, parent_id: null, ...page, rows: page.rows.map(title => (
    {id: title, project_id: project, key: title, title, summary: "", revision: "1", archived: false, status: "active", ticket_count: "1"}))};
}

/** The tickets as `state.units` has them: Triages with all their members first, then the loose tickets. */
function ticketPage(url, state) {
  const page = listPage(url, state.units, state);
  if (!page) return null;
  const {rows: units, ...cursor} = page, count = String(state.units.filter(unit => unit.kind === "ticket").length);
  return {schema_version: 1, tickets_page: {project_id: url.pathname === "/v1/tickets" ? null : project, ...cursor, units, facets: {statuses: [], tags: [], epics: [], triages: []},
    counts: {scoped: count, matched: count, categories: []}}};
}

/** Every file that the page can ask for: those of the waiting list, of all rounds, and of the past approved examples. */
function originalsOf(state) {
  const items = (state.rounds ?? []).flatMap(round => round.items);
  return [...state.rows.flatMap(row => row.originals), ...items.flatMap(item => [...item.files, ...(item.examples ?? []).filter(Boolean).flatMap(example => example.originals)])];
}

/** Serves the page. `state.rounds` are the rounds of the project, and null stands for a server that does not know them. While `state.held` is a list, each read of the reviews waits in it as a function that answers. `state.change()` tells it that a review of the project changed, `state.units` the units of the ticket lists, which are refused without it, `state.asked` counts their pages and those of the Epics, `state.refused` are the /v1/ paths that the edge did not let through, `state.rows` are the waiting takes, `state.refuse(id)` a status for an original or "drop", `state.delay` its milliseconds,
 * `state.limit` how many answers may run at a time, `state.full` how many were refused for that, and `state.probes` counts reads of the projects.
 * `state.speed` and `state.stall` slow the answers down. Nothing from the byte `state.broken` on is ever sent, and `state.late` counts the requests
 * for that part. `state.isSignedOut` ends the session. */
export async function servePage(packageFolder, clips, source = app) {
  const assets = releaseAssets(packageFolder, source), state = {...calm(), active: 0};
  const json = (response, body) => response.writeHead(200, {"content-type": "application/json", "cache-control": "no-store"}).end(JSON.stringify(body));
  const projects = [{id: project, selector: projectSelector(project), name: "Project one", tickets_readable: true, revision: "1"}];
  const media = (request, response, id) => {
    const file = originalsOf(state).find(original => original.reference_id === id);
    const first = Number(/^bytes=(\d+)/.exec(request.headers.range ?? "")?.[1] ?? 0);
    const bytes = file?.bytes ?? clips.get(file?.filename);
    state.media.push(id);
    if (first >= state.broken) state.late += 1;
    if (state.active >= state.limit) {
      state.full += 1;
      return void response.writeHead(429).end();
    }
    state.most = Math.max(state.most, state.active += 1);
    response.on("close", () => { state.active -= 1; });
    setTimeout(() => {
      const status = !file ? 404 : first >= state.broken ? 503 : state.refuse(id);
      if (status === "drop") {
        response.writeHead(200, {"content-type": "video/mp4", "content-length": bytes.length}).write(bytes.subarray(0, bytes.length - 400));
        return void setTimeout(() => response.destroy(), 50);
      }
      if (status) return response.writeHead(status).end();
      return void sendRange(request, response, bytes, types[extname(file.filename)] ?? "application/octet-stream", state);
    }, state.delay);
  };
  const list = (response, data) => (data ? json(response, {data}) : response.writeHead(409, {"content-type": "application/json"}).end('{"error":{"code":"CURSOR_RESET"}}'));
  const unknown = response => response.writeHead(404, {"content-type": "application/json"}).end('{"error":{"code":"NOT_FOUND"}}');
  const tickets = (response, url) => (state.units ? list(response, ticketPage(url, state)) : unknown(response));
  const answers = {
    "/v1/web/session": response => json(response, {data: {csrf_token: "A".repeat(43)}}),
    "/v1/workspace/bootstrap": response => json(response, {data: {projects}, events_covered: true, event_cursor: "frontier"}),
    "/v1/projects": response => {
      state.probes += 1;
      json(response, {data: {projects, has_more: false}});
    },
    "/v1/events": response => {
      response.writeHead(200, {"content-type": "text/event-stream"}).write("event: ready\nid: r\ndata: {}\n\n");
      state.change = (projection = "needs_you", more = {}) => response.write(`event: change\nid: c\ndata: ${JSON.stringify({project_id: project, projection, ...more})}\n\n`);
    },
    "/v1/workspace": (response, url) => json(response, workspace(url, state)),
    [`/v1/projects/${projectSelector(project)}/epics`]: (response, url) => list(response, epicPage(url, state)),
    [`/v1/projects/${projectSelector(project)}/tickets`]: tickets,
    "/v1/tickets": tickets,
  };
  const asset = (response, name) => {
    const file = assets.get(name);
    if (!file) return response.writeHead(404).end();
    return response.writeHead(200, {"content-type": file.type, "cache-control": "no-store", "content-security-policy": policy,
      "x-content-type-options": "nosniff"}).end(file.bytes);
  };
  /** The edge lets only known paths through, and a test can take a list away. */
  const isStopped = (url, address) => url.pathname.startsWith("/v1/") && (!passesEdge(address) || (state.isListRefused && url.searchParams.has("owner_inbox_kind")));
  const rounds = (response, url) => {
    const found = state.rounds && new RoundReads(state).answer(url);
    if (!found) return unknown(response);
    return response.writeHead(found.status, {"content-type": "application/json", "cache-control": "no-store"}).end(JSON.stringify(found.body));
  };
  const answer = (request, response) => {
    const url = new URL(request.url, "http://localhost"), path = url.pathname, original = path.startsWith(`/v1/web/projects/${projectSelector(project)}/media/`);
    if (original) return media(request, response, decodeURIComponent(path.split("/").at(-1)));
    if (state.isSignedOut && path.startsWith("/v1/")) return response.writeHead(401, {"content-type": "application/json"}).end('{"error":{"code":"UNAUTHENTICATED"}}');
    if (isStopped(url, request.url)) {
      state.refused.push(request.url);
      return response.writeHead(404).end();
    }
    if (path.startsWith("/v1/") && state.read?.(request, response, url)) return;
    if (answers[path]) return answers[path](response, url);
    return path.startsWith("/v1/") ? rounds(response, url) : asset(response, path.slice(1) || "index.html");
  };
  const server = http.createServer((request, response) => {
    if (state.held && request.url.includes("owner_inbox_kind")) return void state.held.push(() => answer(request, response));
    return answer(request, response);
  });
  await new Promise(done => server.listen(0, "127.0.0.1", done));
  return {state, origin: `http://127.0.0.1:${server.address().port}`, close: () => { server.closeAllConnections(); server.close(); }};
}
