import {applicationFetch, host} from "./host.js";
import {ownerAllowed, ownerEndpoint} from "./owner-actions.js";
import {readBoundedBytes, readPage, writeText} from "./read.js";
import {hexDigest, textEncoder} from "./web-helpers.js";

const uuid = /^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/;
const digest = /^[0-9a-f]{64}$/;
const invalid = "The export did not match its receipt. No files were saved.";

function checkedId(id) {
  if (typeof id !== "string" || !uuid.test(id)) throw new Error("Check the backup or export ID.");
  return id;
}

export async function verifiedBackup(work, id, expected) {
  const {path} = ownerEndpoint("backup_get", null, {backup_id: checkedId(id)});
  const {data} = await work.app.run(work.lane, async signal => JSON.parse(await readPage(path, signal)));
  if (data?.backup_id !== id || data.status !== "complete" || !data.verified_at ||
      !digest.test(data.manifest_sha256) || (expected !== undefined && data.manifest_sha256 !== expected)) {
    throw new Error("Checklist could not verify this backup. Check the backup receipt again.");
  }
  return data;
}

export async function createBackup(work) {
  const {result} = await work.send("backup_create", null, {});
  if (!digest.test(result?.manifest_sha256)) throw new Error("The backup receipt has no valid manifest.");
  return verifiedBackup(work, result.backup_id, result.manifest_sha256);
}

export async function currentProject(work, args, project) {
  const {result} = await work.send("export_project", project, args);
  if (result?.project?.id !== project) throw new Error(invalid);
  return {name: "Checklist-project.json", data: new Blob([JSON.stringify(result, null, 2)], {type: "application/json"})};
}

// USTAR keeps the Mac export's exact manifest and part files together in one browser download.
function appendFile(archive, name, bytes) {
  const header = new Uint8Array(512);
  const write = (offset, text) => header.set(textEncoder.encode(text), offset);
  write(0, name);
  write(100, "0000600\0" + "0000000\0" + "0000000\0");
  write(124, bytes.length.toString(8).padStart(11, "0"));
  write(136, "00000000000");
  write(148, "        0");
  write(257, "ustar\0" + "00");
  write(148, header.reduce((sum, value) => sum + value, 0).toString(8).padStart(6, "0") + "\0 ");
  archive.push(header, bytes, new Uint8Array((512 - bytes.length % 512) % 512));
}

function partsFor(bytes, project, receipt) {
  const index = JSON.parse(new TextDecoder("utf-8", {fatal: true}).decode(bytes));
  if (index.format !== "portable_export" || index.version !== 1 || index.project_id !== project ||
      index.export_id !== receipt.export_id || !Array.isArray(index.parts) || index.parts.length !== receipt.part_count) {
    throw new Error(invalid);
  }
  const seen = new Set([receipt.manifest_id]);
  return index.parts.map(({id, sha256, bytes}) => {
    if (seen.has(checkedId(id)) || !Number.isSafeInteger(bytes) || bytes < 0 ||
        !Array.isArray(sha256) || sha256.length !== 32 || !sha256.every(byte => Number.isInteger(byte) && byte >= 0 && byte <= 255)) {
      throw new Error(invalid);
    }
    seen.add(id);
    return {id, size: bytes, sha256: hexDigest(new Uint8Array(sha256))};
  });
}

async function download(work, project, receipt, part) {
  if (work.closed || !ownerAllowed(work.app, project)) throw new Error("Export canceled.");
  const {path} = ownerEndpoint("backup_part", project, {
    export_id: checkedId(receipt.export_id), part_id: checkedId(part.id), manifest_sha256: receipt.manifest_sha256,
  });
  return work.app.run(work.lane, async signal => {
    const response = await host().fetch(path, {...applicationFetch, signal});
    if (!response.ok) await writeText(response, path, signal);
    const bytes = await readBoundedBytes(response, part.size ?? 16 * 1024 * 1024, signal);
    if ((part.size != null && bytes.length !== part.size) ||
        hexDigest(await crypto.subtle.digest("SHA-256", bytes)) !== part.sha256) throw new Error(invalid);
    signal.throwIfAborted();
    return bytes;
  });
}

export async function portable(work, {backup_id}, project) {
  await verifiedBackup(work, backup_id);
  const {result} = await work.send("backup_export", project, {format_version: 1}, {backup_id});
  if (!digest.test(result.manifest_sha256)) throw new Error(invalid);
  const manifest = await download(work, project, result, {id: result.manifest_id, sha256: result.manifest_sha256});
  const archive = [];
  appendFile(archive, "manifest.json", manifest);
  for (const part of partsFor(manifest, project, result)) {
    appendFile(archive, part.id + ".json", await download(work, project, result, part));
  }
  if (!ownerAllowed(work.app, project)) throw new Error("Export canceled.");
  archive.push(new Uint8Array(1024));
  return {name: "Checklist-export-" + result.export_id + ".tar", data: new Blob(archive, {type: "application/x-tar"})};
}
