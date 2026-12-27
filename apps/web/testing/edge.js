/* Test-only: the reads that the web edge lets through. It answers any other path under /v1/ with 404 by itself, and no log of the gateway or the
 * server shows that. The rules are those of matcher `@api` in Fleet stacks/checklist/web-active.caddy.tmpl. Change both together: a new query name
 * of the page that only stands here works in every test and never on the live site (CL-877). */
const ASCII_TARGET = /^[!-~]+$/;
const B64 = "(?:(?:[A-Za-z0-9_-]{4})*(?:[A-Za-z0-9_-][AQgw]|[A-Za-z0-9_-]{2}[AEIMQUYcgkosw048])|(?:[A-Za-z0-9_-]{4})+)";
const SEG = "(?:[A-Za-z0-9_~!$&'()+,;=:@.-]|%20|%[89A-F][0-9A-F])+";
const PROJ = "p1_([0-9a-f]{2})+";
const LIM = "(?:[1-9]|[1-4][0-9]|50)";
const CUR = "[A-Za-z0-9_-]+";
const SINCE = "[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}(?::|%3[Aa])[0-9]{2}(?::|%3[Aa])[0-9]{2}(?:[.][0-9]{1,9})?Z";
const OV_SURF = "(?:overview|project_counts|needs_pickup|needs_review|needs_active|needs_quiet|needs_recovery|recent_reviews|completed_since)";
const q = (...parts) => `([?](?:${parts.join("|")})(&(?:${parts.join("|")}))*)?$`;
const re = body => new RegExp(body);

const allowed = [
  /^\/v1\/(web\/session|projects|workspace\/bootstrap)$/,
  /^\/v1\/events(\?cursor=[A-Za-z0-9_-]+)?$/,
  /^(\/v1|\/v1\/projects\/p1_([0-9a-f]{2})+)\/tickets(\?(?:limit=[1-9][0-9]{0,2}|cursor=[A-Za-z0-9_-]+|text=[^&]*|filter=[A-Za-z0-9_-]+|facets=none|ids=[^&]+)(&(?:limit=[1-9][0-9]{0,2}|cursor=[A-Za-z0-9_-]+|text=[^&]*|filter=[A-Za-z0-9_-]+|facets=none|ids=[^&]+))*)?$/,
  re(`^/v1/projects/${PROJ}(/(policy|taxonomy)|/requests/${SEG})?$`),
  re(`^/v1/projects/${PROJ}[?]more=1$`),
  re(`^/v1/projects/${PROJ}[?]view=info$`),
  re(`^/v1/projects/${PROJ}/requests/${SEG}[?]more=1$`),
  re(`^/v1/projects/${PROJ}/tickets/${SEG}(/(attempts|review|relations|attachments)${q("limit=[1-9][0-9]{0,2}", `cursor=${CUR}`)})?$`),
  re(`^/v1/projects/${PROJ}/batches/${SEG}([?]members=${CUR})?$`),
  re(`^/v1/projects/${PROJ}/(tickets/${SEG}/(health|submissions/${SEG})|messages/${SEG})$`),
  /^\/v1\/workspace(\?(?:surface=requests|project_id=[^&]*|owner_inbox_status=[^&]*|owner_inbox_kind=media|text=[^&]*|limit=[1-9][0-9]{0,2}|cursor=[A-Za-z0-9_-]+)(&(?:surface=requests|project_id=[^&]*|owner_inbox_status=[^&]*|owner_inbox_kind=media|text=[^&]*|limit=[1-9][0-9]{0,2}|cursor=[A-Za-z0-9_-]+))*)?$/,
  re(`^/v1/agents/${SEG}/received${q("project_id=[^&]*", "limit=[1-9][0-9]{0,2}", `cursor=${CUR}`)}`),
  re(`^/v1/agents/${SEG}/received[?](project_id=${PROJ}&message_id=[^&]+|message_id=[^&]+&project_id=${PROJ})$`),
  /^\/v1\/integrations(\?(?:limit=(?:[1-9]|[1-4][0-9]|50)(?:&cursor=[A-Za-z0-9_-]+)?|cursor=[A-Za-z0-9_-]+(?:&limit=(?:[1-9]|[1-4][0-9]|50))?))?$/,
];

const uniqueRules = [
  {re: re(`^/v1/projects[?](?:state=archived|cursor=${CUR})(&(?:state=archived|cursor=${CUR}))?$`), unique: ["state", "cursor"]},
  {re: re(`^/v1/projects/${PROJ}/triages${q("limit=[1-9][0-9]{0,2}", `cursor=${CUR}`, "triage_id=[^&]*", "state=(current|past|all)", "text=[^&]*")}`), unique: ["limit", "cursor", "triage_id", "state", "text"]},
  {re: re(`^/v1/projects/${PROJ}/epics${q("limit=[1-9][0-9]{0,2}", `cursor=${CUR}`, "epic_id=[^&]*", "text=[^&]*", "archived=(true|false)")}`), unique: ["limit", "cursor", "epic_id", "text", "archived"]},
  {re: re(`^/v1/projects/${PROJ}/history${q("limit=[1-9][0-9]{0,2}", `cursor=${CUR}`, "task_id=[^&]*", "triage_id=[^&]*", "kind=(event|message)")}`), unique: ["limit", "cursor", "task_id", "triage_id", "kind"], xor: ["task_id", "triage_id"]},
  {re: re(`^/v1/projects/${PROJ}/requests/${SEG}(/answers${q(`limit=${LIM}`, `cursor=${CUR}`)}|/files[?](?:(?:limit=${LIM}|cursor=${CUR})&){0,2}kind=(submitted|earlier_request|earlier_review)(?:&(?:limit=${LIM}|cursor=${CUR})){0,2}|/recipients[?](?:(?:limit=${LIM}|cursor=${CUR})&){0,2}answer=[^&;]+(?:&(?:limit=${LIM}|cursor=${CUR})){0,2})$`), unique: ["limit", "cursor"]},
  {re: re(`^/v1/projects/${PROJ}/tickets/${SEG}/attachments[?](?:limit=${LIM}|cursor=${CUR}|more=1)(&(?:limit=${LIM}|cursor=${CUR}|more=1)){0,2}$`), unique: ["limit", "cursor", "more"]},
  {re: re(`^/v1/projects/${PROJ}/triages/${SEG}(/stays([?](?:state=(current|past)|limit=${LIM}|cursor=${CUR})(&(?:state=(current|past)|limit=${LIM}|cursor=${CUR})){0,2})?|/batches([?](?:limit=${LIM}|cursor=${CUR})(&(?:limit=${LIM}|cursor=${CUR}))?)?)$`), unique: ["state", "limit", "cursor"]},
  {re: re(`^/v1/projects/${PROJ}/tickets/${SEG}/(requests|submissions|sources|earlier-files)([?](?:limit=${LIM}|cursor=${CUR})(&(?:limit=${LIM}|cursor=${CUR}))?)?$`), unique: ["limit", "cursor"]},
  {re: re(`^/v1/projects/${PROJ}/messages/${SEG}/deliveries([?](?:limit=${LIM}|cursor=${CUR})(&(?:limit=${LIM}|cursor=${CUR}))?)?$`), unique: ["limit", "cursor"]},
  {re: re(`^/v1/workspace/activity${q(`project_id=${PROJ}`, "text=[^&;]*", `limit=${LIM}`, `cursor=${CUR}`)}`), unique: ["project_id", "text", "limit", "cursor"]},
  {re: re(`^/v1/workspace/overview[?](?:surface=${OV_SURF}|project_id=${PROJ}|since=${SINCE}|limit=${LIM}|cursor=${CUR})(&(?:surface=${OV_SURF}|project_id=${PROJ}|since=${SINCE}|limit=${LIM}|cursor=${CUR}))*$`), unique: ["surface", "project_id", "since", "limit", "cursor"], overview: true},
  {re: re(`^/v1/workspace/overview/summary${q(`project_id=${PROJ}`, "text=[^&;]*", `limit=${LIM}`, `cursor=${CUR}`)}`), unique: ["project_id", "text", "limit", "cursor"]},
  {re: re(`^/v1/agents/roster${q("project_id=[^&]*", "include_quiet=(true|false)", "view=work", "limit=[1-9][0-9]{0,2}", `cursor=${CUR}`)}`), unique: ["project_id", "include_quiet", "view", "limit", "cursor"]},
  {re: re(`^/v1/agents${q("project_id=[^&]*", "machine_id=[^&]*", "include_ended=(true|false)", "view=work", "limit=[1-9][0-9]{0,2}", `cursor=${CUR}`)}`), unique: ["project_id", "machine_id", "include_ended", "view", "limit", "cursor"]},
];

const PFX = `^/v1/projects/${PROJ}/media`;
const mediaRules = [
  {re: re(`${PFX}/types${q("limit=[1-9][0-9]{0,2}", `cursor=${CUR}`)}`)},
  {re: re(`${PFX}/rounds${q("type_id=[^&]*", "state=(live|earlier|draft|open|closed|canceled|archived)", "limit=[1-9][0-9]{0,2}", `cursor=${CUR}`)}`)},
  {re: re(`${PFX}/rounds/${SEG}([?](?:directions|tickets)=${CUR})?$`)},
  {re: re(`${PFX}/rounds/${SEG}/items${q(`filter=${B64}`, "limit=[1-9][0-9]{0,2}", `cursor=${CUR}`)}`), bounded: ["filter", 10923]},
  {re: re(`${PFX}/rounds/${SEG}/counts${q(`filter=${B64}`, "item_id=[^&;]*")}`), bounded: ["filter", 10923]},
  {re: re(`${PFX}/rounds/${SEG}/items/${SEG}$`)},
  {re: re(`${PFX}/rounds/${SEG}/items/${SEG}/examples${q(`match=${B64}`, "limit=[1-9][0-9]{0,2}", `cursor=${CUR}`)}`), bounded: ["match", 2731]},
];

const queryParts = path => (path.includes("?") ? path.slice(path.indexOf("?") + 1).split("&") : []);

const singleBounded = (path, [name, max]) => {
  const hits = queryParts(path).filter(part => part.startsWith(`${name}=`));
  return hits.length <= 1 && (hits.length === 0 || hits[0].length - name.length - 1 <= max);
};

function passesUnique(path, {re: pattern, unique, xor, overview}) {
  if (!pattern.test(path)) return false;
  const parts = queryParts(path);
  if (unique.some(name => parts.filter(part => part.startsWith(`${name}=`)).length > 1)) return false;
  if (xor && xor.every(name => parts.some(part => part.startsWith(`${name}=`)))) return false;
  if (overview) {
    const surface = parts.find(part => part.startsWith("surface="))?.slice(8);
    if (!surface) return false;
    const has = name => parts.some(part => part.startsWith(`${name}=`));
    if (surface === "overview") return !has("limit") && !has("cursor");
    if (surface === "completed_since") return has("since");
    return !has("since");
  }
  return true;
}

/** Whether the edge passes this path with its query on to the gateway. */
export const passesEdge = path =>
  ASCII_TARGET.test(path) &&
  Buffer.byteLength(path, "utf8") <= 16384 &&
  (allowed.some(rule => rule.test(path))
    || uniqueRules.some(rule => passesUnique(path, rule))
    || mediaRules.some(r => r.re.test(path) && (!r.bounded || singleBounded(path, r.bounded))));
