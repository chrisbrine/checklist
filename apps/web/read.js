const pageBytes = 4 * 1024 * 1024;

export class AccessRequired extends Error {}
export class CursorReset extends Error {}

export async function readPage(path, signal) {
  const response = await fetch(path, {signal, credentials: "same-origin", cache: "no-store", redirect: "error"});
  const type = response.headers.get("content-type")?.split(";", 1)[0].trim().toLowerCase();
  if (!response.ok || type !== "application/json" || !response.body) {
    await response.body?.cancel();
    if (response.status === 401 || response.status === 403) throw new AccessRequired();
    if (response.status === 409) throw new CursorReset();
    throw new Error("Read failed");
  }

  const reader = response.body.getReader();
  const decoder = new TextDecoder("utf-8", {fatal: true});
  const chunks = [];
  let bytes = 0;
  try {
    while (true) {
      const {value, done} = await reader.read();
      if (done) break;
      bytes += value.byteLength;
      if (bytes > pageBytes) throw new Error("Page exceeds byte limit");
      chunks.push(decoder.decode(value, {stream: true}));
    }
    chunks.push(decoder.decode());
    return chunks.join("");
  } catch (error) {
    try { await reader.cancel(); } catch { /* The stream may already be closed or aborted. */ }
    throw error;
  } finally {
    reader.releaseLock();
  }
}
