// Only the native desk can advertise control names. No caller supplies a route or proposal body.
const identifier = /^[a-z][a-z0-9_]{0,63}$/;
const uuid = /^[\da-f]{8}-(?:[\da-f]{4}-){3}[\da-f]{12}$/i;
const statuses = new Set(["ready", "saved", "pending", "recorded", "cancelled", "stale", "refused"]);
const encoder = new TextEncoder();
const bytes = value => encoder.encode(value).length;
const record = value => value && typeof value === "object" && !Array.isArray(value);
const named = value => typeof value === "string" && identifier.test(value);

function check(ok) {
  if (!ok) throw new Error("This administration page changed. Reload it before continuing.");
}

function exact(value, keys) {
  return record(value) && Object.keys(value).length === keys.length && keys.every(key => Object.hasOwn(value, key));
}

function controls({drafts, proposals}) {
  check(Array.isArray(proposals) && proposals.length <= 128 && proposals.every(named));
  check(new Set(proposals).size === proposals.length);
  check(record(drafts) && Object.keys(drafts).length <= 128);
  for (const [name, limits] of Object.entries(drafts)) {
    check(named(name) && record(limits) && Object.keys(limits).length > 0 && Object.keys(limits).length <= 32);
    for (const [key, limit] of Object.entries(limits)) {
      check(named(key) && Number.isInteger(limit) && limit > 0 && limit <= 32768);
    }
    Object.freeze(limits);
  }
  Object.freeze(drafts);
  Object.freeze(proposals);
}

function decode(reply, area, previous) {
  check(reply?.schema === "1" && reply.area === area);
  check(typeof reply.snapshot === "string" && uuid.test(reply.snapshot) && reply.snapshot !== previous);
  check(typeof reply.payload === "string" && bytes(reply.payload) <= 262144);
  const payload = JSON.parse(reply.payload);
  check(exact(payload, ["display", "drafts", "proposals", "status", "message"]));
  check(record(payload.display) && statuses.has(payload.status));
  check(typeof payload.message === "string" && bytes(payload.message) <= 1024);
  controls(payload);
  return Object.freeze({...payload, version: reply.snapshot});
}

function encode(values, limits) {
  check(limits && exact(values, Object.keys(limits)));
  const fields = Object.create(null);
  for (const [key, limit] of Object.entries(limits)) {
    const value = values[key];
    check(typeof value === "string" && bytes(value) <= limit);
    fields[key] = value;
  }
  const text = JSON.stringify(fields);
  check(bytes(text) <= 65536);
  return text;
}

/** A fresh port per mount. Closing one synchronously invalidates every retained callback. */
export function adminBridge(area, desktop, failure, history = {}) {
  let current = null, pending = null, closed = false;
  async function send(kind, fields) {
    check(!closed && !pending);
    current = null;
    try {
      pending = desktop.request(kind, {area, schema: "1", ...fields});
      let reply = await pending;
      check(!closed);
      // A declined Mac offer is not a receipt. Read again without replaying the proposal.
      if (kind === "admin_propose" && reply?.offered === "native") {
        pending = desktop.request("admin_read", {area, schema: "1"});
        reply = await pending;
        check(!closed);
      }
      current = decode(reply, area, history.version);
      history.version = current.version;
      return current;
    } catch {
      if (!closed) failure("failed");
      throw new Error("The app could not confirm the result. Check the result before trying again.");
    } finally {
      pending = null;
    }
  }
  function offered(version, name) {
    check(current && version === current.version && named(name));
    return current;
  }
  const port = Object.freeze({
    area,
    read: () => send("admin_read", {}),
    async draft(snapshot, control, values) {
      const {drafts} = offered(snapshot, control);
      check(Object.hasOwn(drafts, control));
      return send("admin_draft", {snapshot, control, values: encode(values, drafts[control])});
    },
    async propose(snapshot, control) {
      check(offered(snapshot, control).proposals.includes(control));
      return send("admin_propose", {snapshot, control});
    },
  });
  return {port, close() {
    closed = true;
    current = null;
    return pending;
  }};
}
