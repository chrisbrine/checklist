/* The desktop bridge transports bytes as standard base64 inside its JSON frames. */
const encoder = new TextEncoder();

async function toUint8Array(body) {
  if (body == null) return new Uint8Array(0);
  if (typeof body === "string") return encoder.encode(body);
  if (body instanceof Uint8Array) return body;
  if (ArrayBuffer.isView(body)) return new Uint8Array(body.buffer, body.byteOffset, body.byteLength);
  if (body instanceof ArrayBuffer) return new Uint8Array(body);
  if (typeof body?.arrayBuffer === "function") return new Uint8Array(await body.arrayBuffer());
  throw new TypeError("Unsupported upload body");
}

/** Encode UTF-8 strings, TypedArrays, ArrayBuffers, or Blobs/Files to standard base64. */
export async function encodeBytesBase64(body) {
  const bytes = await toUint8Array(body);
  const parts = [];
  for (let offset = 0; offset < bytes.length; offset += 0x8000) {
    parts.push(String.fromCharCode(...bytes.subarray(offset, offset + 0x8000)));
  }
  return btoa(parts.join(""));
}

function decodeBytes(value) {
  if (typeof value !== "string") throw new TypeError("Invalid binary response");
  if (Uint8Array.fromBase64) return Uint8Array.fromBase64(value, {lastChunkHandling: "strict"});
  const decoded = atob(value);
  const bytes = new Uint8Array(decoded.length);
  for (let i = 0; i < bytes.length; i++) bytes[i] = decoded.charCodeAt(i);
  return bytes;
}

export function toResponse(result) {
  const binary = Object.hasOwn(result, "bytes_base64");
  const headers = {"Content-Type": result.type ?? (binary ? "application/octet-stream" : "application/json")};
  if (result.etag) headers.ETag = result.etag;
  const body = binary ? decodeBytes(result.bytes_base64) : result.body ?? null;
  return new Response(body, {status: result.status, headers});
}
