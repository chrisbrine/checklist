# Identity and authentication

One installation has one owner principal, several owner devices at most, and independently
enrolled agents and machines. Treat a display profile, native thread ID, role, client header,
Mac user name or TLS client as an observation until the matching issuer verifies it. No public
registration is enabled.

## Owner devices

1. In the signed Mac app, the owner chooses the HTTPS origin and checks the server
   ID with the operator. The app first generates a non-exportable P-256 Secure Enclave
   signing key, with device-only Keychain access and required user presence. Show the
   SHA-256 fingerprint of the 65-byte SEC1 public key in the signed app. Fail when
   hardware or policy cannot meet the key requirement. Do not export a key backup.
2. For the first pairing, the operator uses `checklist admin pair-owner` on the
   owner-only server admin socket. Verify the full fingerprint directly with the
   owner at the device through an independent trusted channel. The operator
   approves that exact fingerprint and purpose for this installation, incarnation
   and authority epoch. Only then issue a random one-use 256-bit code, valid 10 min.
   A requester holding the code cannot pick or replace the key. An existing owner
   device authorizes additional devices with a signed `POST /v1/auth/owner/enrollments`
   approval of the exact key and purpose. Signed `POST /v1/auth/issuers/{id}/key-approvals`
   handles successor keys. Every successor signing or transport key requires its own approved
   fingerprint, issuer, generation and purpose. For repair without a live owner
   device use the offline recovery below.
3. The app calls `POST /v1/auth/owner/pair/challenge` and
   `POST /v1/auth/owner/pair/finish`. Check the presented fingerprint against the
   trusted approval at both steps. Verify possession of the approved key and bind
   the proof to the exact approval, role, audience, issuer/generation and server.
   Lock the installation's owner-enrollment state and approval row. Recheck
   initial-owner absence where needed, authority epoch, expiry, scope, exact key
   and unused challenge/code. Register the device and consume approval, challenge
   and code in the same transaction. Simultaneous first finishes allow one
   winner. Successor keys are unusable before proof and atomic activation.
   Keep the saved refresh credential in the signed app's Keychain access group.
4. To answer a request, issue a direction, record an owner approval/verdict or exercise
   another owner mutation, the app renders the specific action and target. It obtains a
   challenge from `POST /v1/auth/owner/challenges`, authenticates the owner locally, and
   submits the request with the signature. This includes `agent_rule_changes`, device and
   machine grants, explicit waivers, human work commands, and destructive operations.
   A server-issued challenge expires in 120 seconds. Combining ordinary changes through
   an existing atomic bulk command requires one signature over the exact whole selection.
   The same `owner_command` proof signs an exact-recipient owner note and
   **Start in T3**. For a note it binds the recipient generation and optional
   ticket. For a start it binds the ticket revision, exact machine and T3
   project, and the displayed binding's digest. That digest commits to the
   approved environment, verified workspace identity, provider and instance,
   and model. Compare it at admission and under the launch fence before
   dispatch. See [Start in T3](api.md#t3-code-host-adapter). A host result
   records host provenance. Drafts and navigation use no owner signature.

Pairing claims key possession. A bare public key proves no Apple hardware attestation.
Production trusts independently confirmed device fingerprints and the signed app's key creation controls.
An authorized operator with control of the server or its database is inside the system trust
boundary. Audit restore and recovery separately.

## Signed request format

Use RFC 8785 JCS, UTF-8, SHA-256 and P-256 ECDSA. Wire public keys use the 65-byte
uncompressed SEC1 point (base64url without padding). Wire signatures are 64-byte fixed-width
big-endian r||s, base64url without padding. Swift converts the representation once.
Sign creditable owner actions over this closed object:

```json
{
  "v": 1,
  "purpose": "owner_command",
  "server_id": "<id>",
  "incarnation": "<id>",
  "origin": "https://checklist.example",
  "issuer_id": "<device id>",
  "issuer_generation": "1",
  "challenge_id": "<id>",
  "challenge_nonce": "<base64url>",
  "expires_at": "<server RFC3339 UTC time>",
  "method": "human_request_answer",
  "project_id": "<id or null>",
  "command_id": "<uuid>",
  "payload_sha256": "<lowercase hex>"
}
```

Use the same envelope for pair/refresh and machine attestations with distinct purpose and
method constants. The pairing digest binds the exact approved fingerprint, key purpose,
approval ID, scope, audience, issuer/generation and displayed installation identity. For a command, the digest is the API's canonical logical
command digest. It covers all target revisions and immutable target hashes, including
question and form revisions. A changed path, body, project, generation, challenge or server
breaks verification. The app signs the envelope message once via a SHA-256 ECDSA API
(equivalently verify the SHA-256 prehash). Reject duplicate JSON keys. Encode signed
revision/generation strings within the envelope as decimal without leading zeroes. A null
project is JSON null.

Use headers `Checklist-Device-Id`, `Checklist-Challenge-Id` and `Checklist-Signature` on
the command. Mint the command ID before requesting the owner challenge.
New execution also needs the [command admission proof](api.md#command-identity-and-recovery)
for the signed ID. The owner signature proves authority for the signed action.
Reject role, actor, human-origin or device claims included as command data.
Read the challenge, verifier, grant and generations under lock. Consume the challenge at
new command admission. Store the challenge ID, key ID, fingerprint, exact digest and
signature as immutable provenance. For a lost reply, the original authenticated issuer can
read the command receipt. A valid new challenge for the identical command can also recover
the receipt. A used or expired signature can never admit writes. A replay can never become
a second authorization. Human response messages and approval events derive actor/origin
from the verified owner admission. Project the existing wire origin `human_ui` and
human source where the Swift contract requires them. Internally distinguish a new
verified proof from imported legacy owner provenance. Agent apply-answer commands consume the exact persisted
owner answer under the existing rules and record their own agent origin.

## Machines and sessions

- Generate the machine attestor in the trusted host first. The signed owner
  `POST /v1/auth/machines/enrollments` approves the independently verified fingerprint,
  exact attestation purpose, machine identity, provider allowlist and workspace grants.
  Issue a one-use 256-bit code, valid 10 min, for that approval.
- Enter the code through authenticated, private no-echo broker input over a
  peer-checked admin channel. Keep it in broker memory through pairing, then
  discard it. The host calls `POST /v1/auth/machines/pair/challenge` with approval
  ID, code and the proposed SEC1 public key. Match the key fingerprint to the exact
  approved fingerprint, and verify unused code, purpose, grant scope and authority
  epoch. Return the approval ID, challenge ID, 32-byte nonce, expiry, binding digest,
  canonical origin, server ID, incarnation, approved machine issuer ID and target
  generation. The nonce is base64url without padding. Expiry is the earlier of
  120 s after issuance and approval expiry. The challenge is bound to that
  approval, exact fingerprint, purpose, scope, machine audience and target generation.
  It issues no access credential and does not consume the approval.
- Finish with `POST /v1/auth/machines/pair`, presenting the same approval ID, code
  and public key and the signed envelope with purpose `machine_pair`, method
  `POST /v1/auth/machines/pair`, null project, and the pairing binding digest.
  Supply a fresh command UUID in that envelope. Lock the approval, challenge and
  target binding, then recheck expiry, scope, incarnation, epoch, exact key,
  approval/challenge association and signature. Consume challenge and approval/code
  atomically with activation and issuance of machine-only credentials. Two simultaneous
  finishes allow one winner. For rotation use the same phases with the signed
  successor-key approval, its target generation and the successor private key.
  Activation fences the former generation and tokens. A copied code alone cannot
  substitute a different key.
- Keep session credentials with a trusted broker. Each shim request arrives over
  broker-controlled IPC with OS peer proof and a channel assigned to the exact
  verified provider conversation. A mutually untrusted conversation cannot read
  the broker's memory, credentials or descriptor, signal/debug its process,
  connect to that channel or write its authoritative identity record. Use distinct
  UID/process and filesystem boundaries with validated PID/start time, executable,
  supervision lineage and cgroup or equivalent isolation. A common UID and a 0600
  file, environment variable, PID, user-editable rollout or shared writable registry
  alone cannot establish that property. If no trustworthy attribution or isolation
  is available, publish diagnostics only. Never hand the agent the bearer.
- For Claude Code CLI use the trusted supervisor's observation of the actual Claude
  provider conversation lifecycle, process, workspace and verified child link.
  For Codex CLI use the actual supervised Codex app-server/CLI conversation lifecycle,
  session and rollout binding plus process/workspace. The trusted supervisor owns
  the binding records and capture channel outside the workload's write boundary;
  any provider path or registry writable by an agent is corroboration only. Qualify
  the observed provider source and writer boundary for each pinned build. Sibling
  conversations in one workload must still prove per-conversation isolation.
- For T3, the enrolled machine host runs `t3 thread start --json` or
  `t3 thread show --json --messages 0` inside the pinned `t3code` container.
  Match the host response to the approved environment, project/workspace and
  Codex or Claude provider. That response establishes the native thread ID.
  It does not identify the calling MCP process on its own. The broker must
  also verify the actual backing provider conversation and bind its shim
  channel to that same thread through trusted host-owned evidence. An agent,
  a browser link or a shared mount supplies no identity proof. If this binding
  or per-thread isolation is unavailable, use an independently verified
  provider session where supported, with MCP pickup and no T3 authority.
  Use the existing enrollment challenge and native conversation binding.
  Keep the CLI's host administration context outside agent access.
  See [the adapter and version checks](api.md#t3-code-host-adapter).
- The machine requests a one-use challenge from `POST /v1/auth/agents/challenge`.
  Its trusted broker presents the signed, single-use 60 s attestation to
  `POST /v1/auth/agents/enroll`. Bind provider identity, native conversation/subagent,
  verified workspace root, machine generation, roles, server and challenge.
  Effective authority is the intersection of machine, workspace, session and project
  grants. Delegation or a planned assignee cannot add a grant.
- `native_conversations` assigns a canonical session to the verified provider
  conversation under its issuer lineage. Machine-key rotation retains the lineage.
  Rebinding to a new machine requires independent proof of the same conversation
  and a trusted approval linking the lineage. Lock that row and prior/current
  binding, update the link and bump the authorization generation. Reconcile any
  current Triage in the same transaction; verified resume keeps at most one
  orchestration and refreshes its generation where the source permits. Never
  create a second eligible session for the same attested conversation, or merge
  on a raw thread name. An unprovable rebind remains fenced and diagnostic-only.
- The local Mac host checks signed provider processes and independently verified
  native scope. A confirmed closure requires proof of both the exact process and
  applicable registry entry being gone. Shared hosts or missing evidence yield
  unknown. Attested rebind never revives a retired claim.
- Machine delivery leases bind target, machine and native generation. Recheck lease,
  generation and grant immediately before durably admitting each external effect.
  Only the intended session acknowledges. An expired lease after dispatch admission
  reconciles that attempt. Reissue only after verified no-effect or provider
  idempotency for the same exact intent. A missing result leaves unknown and pickup.
  Re-enrollment alone never clears uncertainty. Native Codex creation requires a
  real supported host result. Preserve prepared/unavailable/refused/failed states.

## Installation-wide orchestrator designation

Preserve the existing Checklist-wide designation as separate from a project Triage.
The signed owner may use the existing designate/revoke command. A native worker may
apply the exact latest complete owner answer to the current form through
`orchestrator_designation_apply_answer`. Use the current [answer parser and evidence checks](../mcp-contract.md#checklist-orchestrator-cl-532).
Check owner proof and matching history in this incarnation, original requester and
workspace, current enrollment generation, and intervening revocation/replacement.
Record the application with agent provenance. Lock the installation designation head
and keep revision, confirmation, grant ID and last revocation even with no active
designation. The worker's home project and the exact answer/request project can
differ. Bind the response to its request, project and owner proof under that same lock.
Reject an answer preceding a revocation or newer conflicting confirmation, including
after import. Keep the designation generation separate from ordinary project grants. An active designation permits worker actions
in explicitly selected projects, including archived projects, under each project's
policy. The worker's original root still determines unqualified resolution.
Revocation fences designation-derived grants, cursors, delivery and claim credentials,
without dropping ordinary workspace grants or laundering stopped-work evidence.
Migration or recovery restores prior designations as history; a new owner action
must establish authority in the new installation.

## Backup retention consent

`backup_retention_apply_answer` uses the existing request and answer parser. In the
transaction that locks the installation retention settings, recheck the applicant's
current project grant and the exact request, response and current form revision.
Require the latest complete owner response and its persisted `human_request_answer`
proof admitted for this server and incarnation. Check that the proof covers that
exact response and form and that no newer rule supersedes it. Projected
`human_ui` is a wire label. An imported or pre-restore response remains visible
as history and returns `answer_from_other_installation` in the existing
backup-retention refusal envelope, even after a signed destination rebind. Apply
only the single rule stated in the response and record the applying agent as actor.
The rule can become active through a fresh signed answer followed by apply or
through a separately signed owner Settings write. Destination approval and rule
approval are distinct decisions.

## Credentials and recovery

Use opaque 256-bit random access and refresh tokens. Prefix by audience and carry a random
lookup ID. Store a keyed SHA-256 verifier and key version only. Check current grants and
generations on every request. Access TTL is 10 minutes. Refresh rotates atomically at
`POST /v1/auth/token/refresh`. Refresh has a 7-day idle limit and a 30-day absolute limit
for agents, 30-day idle and 90-day absolute for device and machine issuers. Refresh
rotation reuses the identical session binding. Use a single-flight refresh client. A lost
refresh response requires fresh native enrollment or owner/device reauthentication. A
spent token used again outside that recovery route fences its family. Keep revoked
verifiers until the maximum associated token lifetime. Issue no acceptance of an expired
credential because an MCP or SSE stream remains open.

Request a refresh challenge from `POST /v1/auth/token/challenge` by presenting the current
refresh token. The challenge grants no access and binds the issuer, token family and
refresh proof. Owner refresh requires device proof (using a separately registered device
transport key if background refresh is needed). Owner mutation still uses the user-presence
key. Machine refresh requires its attestor proof. Native agent refresh requires a current
host attestation. Keep access and refresh in the trusted broker under the isolation
above. An inherited private FD may carry the authenticated channel only inside an
isolated process tree. Never embed a token in provider MCP config, process arguments, app
links, project data or migration output. The Mac owner refresh credential stays in
Keychain. Linux machine keys are owned by the trusted host UID with equivalent private
storage. Restrict logs and core dumps for processes handling credentials.

Owner-signed revocation at `POST /v1/auth/issuers/{id}/revoke` bumps device, machine or
session generation and expires its access/refresh family. Project-grant revocation at
`POST /v1/auth/project-grants/{project_id}/{issuer_id}/revoke` advances that grant's
generation and invalidates authority under it. Recheck before COMMIT, before each bounded streamed
send and before the external-effect fence. For file transfers, both the object edge
and the client-facing proxy check current issuer and applicable grant generations
before each bounded downstream send. On revocation or failed recheck, stop both hops
and discard pending data within the [transfer buffer bound](objects.md#serving-path).
Keep the exact hold until durable end proof or the conservative deadline.
A request already handed to the provider
keeps its observed in-flight outcome. The remote server has no native process registry
of its own. Owner recovery requires both the restricted local operator socket and
proof of the offline recovery signing key registered at initial setup. Keep only the
recovery public key on the server and keep the private key with the owner off host.
The proof binds this installation, a fresh recovery challenge and the exact new owner
key and purpose. In one transaction bump authority epoch, revoke all old owner device
generations and token families, retire pending approvals/challenges, activate the
proved replacement key and record recovery. Loss of both authorities requires a
separately authorized installation recovery and fresh grants, with no online takeover
path. Database recovery follows the authoritative-primary fence in [cache](cache.md).
Rotate incarnation and verifier/cursor keys and every previous active authorization.
Re-pair and re-enroll. Keep
historical signatures and public verification keys as audit evidence without granting
authority to an old key.

[Apple Secure Enclave](https://developer.apple.com/documentation/security/protecting-keys-with-the-secure-enclave)
and [RFC 8785](https://www.rfc-editor.org/rfc/rfc8785), checked 1 December 2026.
