/* Test-only: the reads that the web edge lets through. It answers any other path under /v1/ with 404 by itself, and no log of the gateway or the
 * server shows that. The rules are those of matcher `@api` in Fleet stacks/checklist/web-active.caddy.tmpl. Change both together: a new query name
 * of the page that only stands here works in every test and never on the live site (CL-877). */
const allowed = [
  /^\/v1\/(web\/session|projects|workspace\/bootstrap)$/,
  /^\/v1\/events(\?cursor=[A-Za-z0-9_-]+)?$/,
  /^(\/v1|\/v1\/projects\/p1_([0-9a-f]{2})+)\/tickets(\?(?:limit=[1-9][0-9]{0,2}|cursor=[A-Za-z0-9_-]+|text=[^&]*|filter=[A-Za-z0-9_-]+|facets=none|ids=[^&]+)(&(?:limit=[1-9][0-9]{0,2}|cursor=[A-Za-z0-9_-]+|text=[^&]*|filter=[A-Za-z0-9_-]+|facets=none|ids=[^&]+))*)?$/,
  /^\/v1\/projects\/p1_([0-9a-f]{2})+\/triages(\?(?:limit=[1-9][0-9]{0,2}|cursor=[A-Za-z0-9_-]+|triage_id=[^&]*)(&(?:limit=[1-9][0-9]{0,2}|cursor=[A-Za-z0-9_-]+|triage_id=[^&]*))*)?$/,
  /^\/v1\/projects\/p1_([0-9a-f]{2})+\/epics(\?(?:limit=[1-9][0-9]{0,2}|cursor=[A-Za-z0-9_-]+)(&(?:limit=[1-9][0-9]{0,2}|cursor=[A-Za-z0-9_-]+))*)?$/,
  /^\/v1\/projects\/p1_([0-9a-f]{2})+(\/(policy|taxonomy)|\/requests\/(?:[A-Za-z0-9_~!$&'()+,;=:@.-]|%20|%[89A-F][0-9A-F])+)?$/,
  /^\/v1\/projects\/p1_([0-9a-f]{2})+\/tickets\/(?:[A-Za-z0-9_~!$&'()+,;=:@.-]|%20|%[89A-F][0-9A-F])+(\/(attempts|review|relations|attachments)(\?(?:limit=[1-9][0-9]{0,2}|cursor=[A-Za-z0-9_-]+)(&(?:limit=[1-9][0-9]{0,2}|cursor=[A-Za-z0-9_-]+))*)?)?$/,
  /^\/v1\/projects\/p1_([0-9a-f]{2})+\/history(\?(?:limit=[1-9][0-9]{0,2}|cursor=[A-Za-z0-9_-]+|task_id=[^&]*)(&(?:limit=[1-9][0-9]{0,2}|cursor=[A-Za-z0-9_-]+|task_id=[^&]*))*)?$/,
  /^\/v1\/workspace(\?(?:surface=requests|project_id=[^&]*|owner_inbox_status=[^&]*|owner_inbox_kind=media|text=[^&]*|limit=[1-9][0-9]{0,2}|cursor=[A-Za-z0-9_-]+)(&(?:surface=requests|project_id=[^&]*|owner_inbox_status=[^&]*|owner_inbox_kind=media|text=[^&]*|limit=[1-9][0-9]{0,2}|cursor=[A-Za-z0-9_-]+))*)?$/,
  /^\/v1\/agents\/roster(\?(?:project_id=[^&]*|include_quiet=(true|false)|limit=[1-9][0-9]{0,2}|cursor=[A-Za-z0-9_-]+)(&(?:project_id=[^&]*|include_quiet=(true|false)|limit=[1-9][0-9]{0,2}|cursor=[A-Za-z0-9_-]+))*)?$/,
  /^\/v1\/agents(\?(?:project_id=[^&]*|machine_id=[^&]*|include_ended=(true|false)|limit=[1-9][0-9]{0,2}|cursor=[A-Za-z0-9_-]+)(&(?:project_id=[^&]*|machine_id=[^&]*|include_ended=(true|false)|limit=[1-9][0-9]{0,2}|cursor=[A-Za-z0-9_-]+))*)?$/,
  /^\/v1\/agents\/(?:[A-Za-z0-9_~!$&'()+,;=:@.-]|%20|%[89A-F][0-9A-F])+\/received(\?(?:project_id=[^&]*|limit=[1-9][0-9]{0,2}|cursor=[A-Za-z0-9_-]+)(&(?:project_id=[^&]*|limit=[1-9][0-9]{0,2}|cursor=[A-Za-z0-9_-]+))*)?$/,
  /^\/v1\/agents\/(?:[A-Za-z0-9_~!$&'()+,;=:@.-]|%20|%[89A-F][0-9A-F])+\/received\?(project_id=p1_([0-9a-f]{2})+&message_id=[^&]+|message_id=[^&]+&project_id=p1_([0-9a-f]{2})+)$/,
  /^\/v1\/projects\/p1_([0-9a-f]{2})+\/media\/types([?](?:limit=[1-9][0-9]{0,2}|cursor=[A-Za-z0-9_-]+)(&(?:limit=[1-9][0-9]{0,2}|cursor=[A-Za-z0-9_-]+))*)?$/,
  /^\/v1\/projects\/p1_([0-9a-f]{2})+\/media\/rounds([?](?:type_id=[^&]*|state=(live|earlier|draft|open|closed|canceled|archived)|limit=[1-9][0-9]{0,2}|cursor=[A-Za-z0-9_-]+)(&(?:type_id=[^&]*|state=(live|earlier|draft|open|closed|canceled|archived)|limit=[1-9][0-9]{0,2}|cursor=[A-Za-z0-9_-]+))*)?$/,
  /^\/v1\/projects\/p1_([0-9a-f]{2})+\/media\/rounds\/(?:[A-Za-z0-9_~!$&'()+,;=:@.-]|%20|%[89A-F][0-9A-F])+([?](?:(directions|tickets)=[A-Za-z0-9_-]+)(&(?:(directions|tickets)=[A-Za-z0-9_-]+))*)?$/,
  /^\/v1\/projects\/p1_([0-9a-f]{2})+\/media\/rounds\/(?:[A-Za-z0-9_~!$&'()+,;=:@.-]|%20|%[89A-F][0-9A-F])+\/items([?](?:filter=[A-Za-z0-9_-]+|limit=[1-9][0-9]{0,2}|cursor=[A-Za-z0-9_-]+)(&(?:filter=[A-Za-z0-9_-]+|limit=[1-9][0-9]{0,2}|cursor=[A-Za-z0-9_-]+))*)?$/,
  /^\/v1\/projects\/p1_([0-9a-f]{2})+\/media\/rounds\/(?:[A-Za-z0-9_~!$&'()+,;=:@.-]|%20|%[89A-F][0-9A-F])+\/counts([?](?:filter=[A-Za-z0-9_-]+|item_id=[^&]*)(&(?:filter=[A-Za-z0-9_-]+|item_id=[^&]*))*)?$/,
  /^\/v1\/projects\/p1_([0-9a-f]{2})+\/media\/rounds\/(?:[A-Za-z0-9_~!$&'()+,;=:@.-]|%20|%[89A-F][0-9A-F])+\/items\/(?:[A-Za-z0-9_~!$&'()+,;=:@.-]|%20|%[89A-F][0-9A-F])+$/,
  /^\/v1\/projects\/p1_([0-9a-f]{2})+\/media\/rounds\/(?:[A-Za-z0-9_~!$&'()+,;=:@.-]|%20|%[89A-F][0-9A-F])+\/items\/(?:[A-Za-z0-9_~!$&'()+,;=:@.-]|%20|%[89A-F][0-9A-F])+\/examples([?](?:match=[A-Za-z0-9_-]+|limit=[1-9][0-9]{0,2}|cursor=[A-Za-z0-9_-]+)(&(?:match=[A-Za-z0-9_-]+|limit=[1-9][0-9]{0,2}|cursor=[A-Za-z0-9_-]+))*)?$/,
];

/** Whether the edge passes this path with its query on to the gateway. */
export const passesEdge = path => path.length <= 16384 && allowed.some(rule => rule.test(path));
