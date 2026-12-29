# Identity and authentication

One installation has one owner principal, several owner devices at most, and independently
enrolled agents and machines. Treat a display profile, native thread ID, role, client header,
Mac user name or TLS client as an observation until the matching issuer verifies it. No public
registration is enabled.

## Browser identities and owner proof

The web client uses `https://checklist-web.nalgrove.home.arpa`. Its host-only session cookie is isolated
from native `checklist.nalgrove.home.arpa:8443`. Native ingress discards all
`Cookie` headers, including Fleet's parent-domain Authelia cookie, and keeps
cookies out of logs. The gateway's verified private API bridge and
`Audience::Browser` select the separate browser router on the existing TLS listener.
The operator uses the [root-only local socket](web-client.md#local-reader-operator)
to approve or revoke `browser_reader` issuers. Per owner direction (29 December 2026;
CL-1032), `browser_reader` issuers hold no separate per-project `project_grants` rows
and derive identical full owner project visibility directly from `checklist.projects`,
matching desktop `owner_device` issuers.
Pairing and refresh prove possession of `browser_gateway_signing` (P-256).
The audience constraint belongs to `auth_tokens`. Token families bind the issuer,
epoch, incarnation and revocation state. [Browser reader authority](web-client.md#milestone-1--browser-reader-enrollment-and-authority)

When enabled on both the gateway and server, [basic browser writes](web-client.md#routes-and-grants)
use the Authelia session, an origin check, CSRF protection and live active project checks.
The gateway signs the request and the service records `browser_authelia_session`
as the proof. [Exact replay](web-client.md#gateway-signing-and-exact-replay)
can recover a receipt after a lost reply. These grants cover answering, snoozing
or canceling a human request and sending a note or message. They grant no
integration setup or check authority.

## Owner devices

1. For first pairing, use the signed app at the verified HTTPS origin and confirm
   the server ID with the operator. The app creates a non-exportable P-256 Secure Enclave
   signing key with device-only access and the private-key-usage flag. The app shows the
   SHA-256 fingerprint of the 65-byte SEC1 public key. The owner directed on 4 December 2026
   that key creation and signing run without Touch ID, passwords or any user-presence prompt.
   The app disables interaction and fails if the Secure Enclave cannot use the key.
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
   The signed app keeps one owner device record per server installation under
   `~/Library/Application Support/<bundle ID>/OwnerPrivate/`. The record holds the
   refresh credential and CryptoKit's sealed Secure Enclave key representation.
   Only this Mac's Secure Enclave can use the representation. Any program running under
   the owner's Mac account can read the record and use the key, the same account-level
   exposure as the legacy Mac service and [CL-374](../database-storage.md#agent-installation-credentials-cl-374).
   The app refuses a record whose bundle ID, data root or installation differs. The
   directory is mode 0700 and the file is mode 0600. The app opens each path component
   without following links, atomically replaces the file, flushes the file and directory,
   and reads the saved value back. An origin pin requires explicit confirmation before
   accepting a replacement. The app uses no Keychain API or provisioning profile.
4. After pairing, the app reconnects automatically with the saved refresh credential and
   owner key. If the refresh credential is absent or rejected, the registered key can
   complete owner reauthentication. During cutover, promotion registers the prepared device
   with its pinned key. The operator's hidden app command verifies the destination,
   reauthenticates that device and saves its first refresh credential before normal use.
5. The Secure Enclave key signs only while the Mac is unlocked. When access expires behind
   the lock screen, the app requests no challenge. It waits, then renews access after unlock.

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
- The signed `machine` object may carry
  `host: {"computer_id":"<stable host UUID>","name":"<computer name>","platform":"macos"}`.
  A Linux enrollment uses `"linux"`. Use the same UUID when approving
  separate machine issuers on one physical host. Pairing records the approved
  host data with the issuer. A later approval for the same host can update its
  display name. The host record changes no credential, grant or workspace
  checks.
- The trusted machine can report the same host object in the optional
  `Checklist-Host` request header. Encode its UTF-8 JSON with unpadded base64url.
  Send one header, at most 4,096 bytes, on the machine's
  `POST /v1/auth/token/refresh` finish, `POST /v1/auth/agents/enroll` finish
  (including project setup), or `GET /v1/host/deliveries/hints` connection.
  The server verifies the current machine generation through the route's
  existing proof before recording the report. Invalid metadata gives 400.
  An agent or owner credential cannot report as a machine.
- The first machine report associates an issuer with a physical computer.
  Later reports can update its display name. A different computer UUID or
  platform gives 409. An owner-signed association can move an issuer to another
  computer. Repeated reports with the same association and name add no history.
  A change records the reporting issuer and generation and has no effect on
  credential, session, grant or workspace authority.
- On macOS the supervisor reads `scutil --get ComputerName` and uses the
  app's OwnerPrivate computer UUID from protected installation provisioning.
  The Fleet launcher uses the Linux host's pretty name, falling back to its
  static name, and derives an opaque UUID from its machine ID. The raw machine
  ID stays on the host.
- For an existing live machine, sign `POST /v1/auth/issuers/{issuer_id}/host`
  over `{issuer_id,host}`. The HTTP body is `{host}` and uses the same
  physical host object as enrollment. Sign
  `POST /v1/auth/computers/{computer_id}/rename` over `{computer_id,name}`
  and send `{name}`. Both operations are installation-scoped. They record
  owner-attributed display history for changes and preserve the machine's
  authority. Use the same approved computer UUID for issuers on one host.
- Sign `POST /v1/auth/issuers/{issuer_id}/grants` over
  `{issuer_id,capabilities}` and send `{capabilities}`. Sort the distinct
  explicit capability names before signing. `["full"]` is the sole
  reserved expansion value. An empty list removes capabilities. The
  operation replaces caps on existing live scopes and keeps the original
  host attestation, issuer generation and session. Interactive agent
  authorization uses the new ceiling at the next call. A replacement to
  `["full"]` on a worker session with full session and workspace grants
  also gives the reviewer and orchestrator roles. Child, role,
  workspace permission and protected native-report checks still apply.
  Replacing a grant fences separately signed evidence that bound its old
  generation, including an owner workspace proof.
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
  the observed provider source and writer boundary for each pinned build. Pin each
  conversation's process generation and MCP endpoint and verify channel ownership
  at use. A sibling must be unable to use the target's endpoint or descriptor or
  write its protected launch record. A shared writer leaves the channel
  diagnostic-only, including when a signed app host serves both conversations.
- For T3, the enrolled machine host runs `t3 thread start --json` or
  `t3 thread show --json --messages 0` inside the pinned `t3code` container.
  Match the host response to the approved environment, project/workspace and
  Codex or Claude provider. That response establishes the native thread ID.
  It does not identify the calling MCP process on its own. The broker must
  also verify the actual backing provider conversation and bind its shim
  channel to that same thread through trusted host-owned evidence. An agent,
  a browser link or a shared mount supplies no identity proof. If this binding
  or per-thread isolation is unavailable, use an independently verified
  provider session where supported. Label authenticated MCP pickup as an app-level
  fallback with no T3 authority.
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
  Use the already paired machine credential inside the trusted broker.
  Keep observations on the machine side of the enrolled conversation channel.
  The server ties the native installation, conversation UUID, workspace scope
  and canonical session to the current machine, project, recipient generation
  and grant. Before each dispatch Codex verifies the enrolled PID and start
  time, its signing identity and the on-disk executable. Claude pins the socket
  path, device and inode during enrollment and verifies them during dispatch,
  along with kernel peer UID/PID, process start time, signed executable and
  registry scope. A registry file or payload identity alone grants no
  authority. Windows of host uncertainty keep the original note available
  through its exact scoped inbox.
- Machine delivery leases bind target, machine and native generation. Recheck the
  dispatch machine's grant and the live lease before admitting an external effect.
  Each routed copy records the recipient's effective project grant generation and,
  for a designated route, the designation ID and generation. Lock and recheck that
  exact authority and the active recipient generation before recording the effect
  intent. A copy with missing or stale authority cannot receive a new effect permit.
  A Claude reply needs the recipient's ordinary `message_send` write authority
  at invitation and at receipt.
  Only the intended session acknowledges. An expired lease after dispatch admission
  reconciles that attempt. Reissue only after verified no-effect or provider
  idempotency for the same exact intent. A missing result leaves unknown and pickup.
  Re-enrollment alone never clears uncertainty. Native Codex creation requires a
  real supported host result. Preserve prepared/unavailable/refused/failed states.

Use the pinned HTTPS origin and incarnation for the Checklist server, the enrolled
machine for the runner, and broker observations for the provider and approved
workspace. Record T3 environment details only from a protected binding to the
backing conversation. Agent-supplied names, paths and URLs carry reported
provenance and never participate in enrollment or routing.

**Native conversation proof.** The Linux 6A launchers and verified T3 backing CLIs use `isolated` proof. The paired Mac may use `app_level` proof. Both levels use the existing agent authority and grant checks. App-level proof requires the exact native conversation, a live audit-token-bound Checklist shim with Hardened Runtime, an approved signed app lineage and a verified workspace. Claude Desktop requires a single holder of the provider-side MCP endpoint. The Codex app verifies the thread of each call on a potentially shared MCP connection. A native delivery route may issue one fixed proof message under the current machine and workspace grant. The server binds a sealed 32-byte nonce to the candidate, exact native target, delivery attempt, server incarnation and grant generations for at most 60 seconds. Keep plaintext and the opening key in trusted server and broker control. The broker may attest the response only after that candidate returns the sealed value on the verified MCP channel and the route supplies matching delivery evidence. Validate and consume the nonce atomically with session enrollment.

Delivery evidence records its transport outcome separately from proof of receipt and message acknowledgment. A copied value, caller-selected identity, endpoint ownership alone or ambiguous provider target grants no authority. A separately qualified isolated launch can enroll with the existing attestation and receive messages by authenticated MCP pickup when native delivery is unavailable. For app-level proof, the owner location record must identify the proof level, method, server origin, paired Mac, provider, signed app build, approved workspace root device and inode, and worker generation. Show the level in the Agents roster and `session_list`. `reported_location` keeps any provider-reported UUID, name or path separate. Reported fields supply no enrollment or routing authority.

A Claude Desktop broker derives the canonical conversation UUID from the native installation and protected worker PID, credentials, start time and kernel PID version. A new shim can prove the same live worker again. A worker re-exec changes its PID version and cannot resume that binding. Each proof target carries the derived generation and must match the attested canonical binding. The provider-reported UUID stays separate. CLI providers use the conversation ID from their protected launch frame.

The machine signature covers the optional `signed_location` in the proof
target. The location supplies the verified Desktop application's code-directory
hash (`app_cdhash`) and the workspace root device and inode as decimal strings.
The server checks those workspace numbers against the approved root fingerprint
and saves the location with `proof_level=app_level` in the same transaction as
nonce consumption and enrollment. Existing targets can omit the field. An
app-level session needs a signed location again on reconnect.

A reported Claude UUID can be associated with at most one live worker generation across the installation. A valid proof that collides with the current holder consumes its challenge and appends a receipt to the contender project's owner-only history. Roster records show refusal receipts for the incumbent and any existing contender within a 16 KiB field budget. Project history keeps each receipt. A contender without an existing session receives no session. Confirmed closure releases the live constraint. The original report remains tied to its own generation in history.

Recheck the live binding and current grants on refresh, at dispatch and before every executing send or retry, including after the shim acknowledges dispatch. This also covers broker-owned upload reserve, transfer, commit and registration writes. End admission on peer loss, revocation, failed binding, re-exec, PID reuse or loss of the route's required single-holder evidence. Recover uncertain results using the original command ID and fresh proof of the same canonical conversation. Native closure requires independent process and registry evidence.

A malicious process running as the owner's macOS user can tamper with an app-level session. The legacy Mac service has the same exposure.
Claude Desktop app-level authority is scoped to the top-level worker, including
MCP calls it delegates. The proof grants no independently attested subagent identity.

### Mac broker control

The installed app may be user-owned. The root supervisor executes only the
protected, signature- and digest-verified CLI copy. For pairing it accepts a
direct Unix connection from the installing UID and GID at
`/Library/ChecklistMachine/pairing.sock`. Resolve the live signing guest from
the connection's audit token. Require the exact Checklist app Developer ID
requirement, Hardened Runtime, valid undebugged code, and the sole reciprocal
socket holder. Recheck the token and holder after parsing the approval and
before the pair finish. A bundle path supplies no live peer authority.

The signed app retains its own socket through the result and sends one JSON
line containing `approval_id` and `code`. The supervisor records the original
approval and finish command IDs before sending a consume-capable request.
Failures before that boundary leave the receiver available. A definitive refusal
can accept a fresh approval. An uncertain finish remains fenced for
reconciliation. Persist credentials before acknowledgment. The same root
process holds the lease while it switches to workload admission.

The machine hint stream checks the current machine bearer and generation. Hint
cursors are encrypted and bound to the machine, authority epoch and store
incarnation. They survive same-generation bearer renewal. A hint grants no
lease or effect permit. Recheck the exact recipient, delivery grant and local
native process before using the ordinary relay gates.

A hint names a queued note at most 1 hour old with no `reply_to`. An owner
note qualifies with or without a ticket. An agent note qualifies when it has a
ticket, or when it has no ticket and the sender named this exact session as the
recipient (`recipient_role='recipient'`). A ticketless agent note routed by
role, such as a Triage note to its orchestrator, gets no hint and stays in the
inbox. The desktop claim and the inactive-recipient sender notice use the same
agent-note rule.


The signed supervisor gives the private `host` process an enrolled root and
its current canonical session, project and recipient generation. It supplies
the original host PID and process start time. Claude also receives the
verified workspace path and the broker-owned callback listener descriptor.
The broker binds the provider once while the native root can be verified and
keeps the original registration for later lifecycle observations. The
supervisor sends `dispatch` on the existing delivery pass and `lifecycle` when
it observes a lifecycle change. There is no dispatch timer. The broker
accepts Claude callbacks on the pinned listener, rejects unrelated kernel
peers before reading and uses the receipts from its own dispatches.

The separate machine-host template stays disabled. The enabled Mac supervisor
runs the pairing receiver before workload admission. The signed supervisor
must supply the private control socket and protected per-conversation binding
before a proof message can run. In Claude pending mode the shim handles MCP setup and
offers only `checklist_conversation_proof`. The initial list triggers one delivery
attempt. The broker requires a successful pinned relay write, the exact sealed
value on the same shim, and a fresh supervisor check before signing. The
supervisor checks isolation again and writes the admission byte after the server
enrolls the binding. The shim then advertises the normal catalog. Pending mode
expires within 60 seconds and ends on control or conversation loss, an invalid
proof call or failed verification. A lost proof-backed refresh requires a fresh
channel and native proof.

For Claude Desktop, the supervisor samples the shim's kernel audit token and
checks its PID, start time, PID version and live code. The signed Claude worker
and Desktop lineage must satisfy the live Apple code-signing requirement for
Team `Q6L2SF6YDW`. The Desktop worker and shim must own reciprocal MCP stdio
endpoints and have the same verified workspace root. Before requesting a
nonce, the supervisor connects to the pinned relay endpoint and verifies
the kernel peer. Delivery rechecks the endpoint and live binding. Claude Code
CLI on the Mac requires its own native proof path.

The Codex app uses `app_level` proof with binding `host_thread_meta`
in the location record and `session_list`. The shim's parent lineage must
pass live signing for Team `2DC432GLL2` and the existing audit-token and
PID-version checks. The machine host uses the exact-thread CL-413 queue
route to deliver one challenge. The response must carry the same thread in
the host's `params._meta.threadId` on the verified Checklist MCP channel.
Queue acceptance records a transport outcome. Enrollment requires the matching
response and atomic nonce consumption. The Codex binding records the signed
app-server build and its kernel process generation. The canonical conversation
ID remains the Codex thread UUID. Claude Desktop records `exclusive_stdio`.

The pinned Codex core writes `threadId` from its current session into the
request metadata, separately from model-generated arguments. The app-server's
direct tool-call handler writes the ID of the loaded thread. The pinned
runtime can share MCP connections negotiated under MCP 2026-07-28. Each call
must select its enrolled session on the machine using its own thread ID.
A missing, invalid or unenrolled thread ID refuses the call before it acts.
Selecting a second enrolled thread leaves the first thread's grants bound to
its own session. Software running as the same macOS user can call the shim
directly, as with the legacy Mac service. Sources checked 4 December 2026.
[Model dispatch](https://github.com/openai/codex/blob/3bfb8fc4d7cc324c5b7cbe30557317ba59fdfbd9/codex-rs/core/src/mcp_tool_call.rs#L597-L634) ·
[Direct dispatch](https://github.com/openai/codex/blob/3bfb8fc4d7cc324c5b7cbe30557317ba59fdfbd9/codex-rs/app-server/src/request_processors/mcp_processor.rs#L795-L872) ·
[Connection pool](https://github.com/openai/codex/blob/3bfb8fc4d7cc324c5b7cbe30557317ba59fdfbd9/codex-rs/codex-mcp/src/connection_pool.rs#L555-L568) ·
[Upstream regression](https://github.com/openai/codex/blob/3bfb8fc4d7cc324c5b7cbe30557317ba59fdfbd9/codex-rs/core/tests/suite/rmcp_client.rs#L2793-L2801)

A new Codex thread calls `service_info` to start proof. The supervisor checks
the loaded root thread and its approved workspace before issuing a nonce. It
runs the CL-413 queue command under the verified nonroot user's UID, GID and
home. An inactive, unreadable or ineligible target receives a refusal. The
proof route does not open a thread. A busy queue or uncertain queue write
cannot admit the thread. The supervisor holds one pending proof per native
thread across shims until admission, cancellation or expiry. A missing,
mismatched, expired or replayed proof cannot consume another thread's
challenge.

The shared shim keeps proof available after enrollment. Normal tool calls
select only the thread from that call's host metadata, with independent
enrollment, source workspace, refresh and command state for each thread.
The broker refreshes the selected thread on demand and keeps its command
recovery state through credential rotation. It requires fresh proof when
that thread loses enrollment. Canceling proof or refresh affects only the
selected thread. Discovery without thread metadata returns bootstrap
tools and cached tool definitions, each the current definition of the newest
admission (CL-568). It uses no session credentials. A proof
becomes available for tool dispatch only after the broker loads the scoped
catalog. Each executing request checks its selected binding and grant again.
Ordinary desktop dispatch and lifecycle reporting require
verified enrollment and their respective triggers. The Linux debug fixture
keeps its separate loopback installation and recorded provider facts.

### Mac Codex exec

A root-owned Checklist supervisor can run one fresh local stock Codex exec
workload using `mac-supervisor --codex-exec`. The supervisor must already
have the bound server installation and its paired machine credential. Set
`cli_installation` in protected Mac provisioning to the native installation
of one approved `codex_cli` workspace grant. Provision the pinned OpenAI-signed
Codex 0.173.0 Apple Silicon executable as `/Library/ChecklistMachine/codex`.
The supervisor checks its executable digest before spawning and checks live
signature, hardening, UID, GID and exact process generation before admission.

Redirect a local prompt file to the supervisor's standard input. The supervisor starts
stock `codex exec` with a fresh ephemeral thread and the scoped Checklist
stdio entry passed through `-c`. It refuses resume, fork and remote modes by
constructing the launch itself. It runs as the granted nonroot user with a
read-only model sandbox. It reads the initial `thread.started` on its private
output pipe. The signed Checklist shim must be the direct child of that native
process, hold both reciprocal exclusive MCP pipe endpoints, and use the same
kernel-observed workspace directory as the protected grant.
The supervisor admits that same shim in process to preserve its kernel audit
generation through enrollment.

Every tool call must carry the observed root thread in the host-authored
`params._meta.threadId`. A missing, invalid or different thread closes the
channel. Enrollment, dispatch and renewal recheck the live launch and grant.
The supervisor reports the observed native thread ID after the bounded run.
Service receipts separately establish which reads actually ran.

[Codex 0.173.0 exec startup](https://github.com/openai/codex/blob/rust-v0.173.0/codex-rs/exec/src/lib.rs#L1234-L1266) ·
[Codex 0.173.0 tool metadata](https://github.com/openai/codex/blob/rust-v0.173.0/codex-rs/core/src/mcp_tool_call.rs#L1528-L1542)

Start the broker with `action.kind=desktop` after native enrollment. Pass
the `BrokerBinding` from the attested enrollment, project ID, canonical
session ID and recipient generation with the provider fields. Wait for
`ready: true` after the broker verifies the original launch. Send one
`dispatch` or `lifecycle` command and read its reply before sending the
next command. Keep the same connection for lifecycle observations after
the original process exits.
For a legacy generation-bound Claude Desktop registration, provide the original
provider `reported_uuid` in the private host record. The broker matches the
signed process to the canonical generation and the native registry to the
reported UUID. Dispatch and closure use the canonical server target. The
new app-level binding uses supervised MCP after enrollment. The separate
desktop registration has no live shim witness and refuses that binding.

### Codex ticket handoff

Use the enrolled worker's existing project, workspace and command grants for
`codex_thread_start` and `session_attach_task`. A worker may attach only its own
verified session generation. Attaching creates a context link and leaves
assignment and claim authority as they were.

The initiating conversation calls its own `codex_app.create_thread` in the
enrolled workspace. Its desktop enrollment must qualify for the existing
machine observation edge and attest `codex_handoff_report` under a current
workspace, machine and session grant. The broker attests this capability only
after qualifying a protected reply for the specific operation on the installed
host. Only the trusted desktop broker submits a result.
Correlate the protected host reply to the exact authorized invocation, request
reference, source conversation and bound workspace before forwarding the host
UUID. An agent argument, prompt reference, registry entry or user-writable
rollout alone cannot prove creation. The server validates the exact machine,
root installation, conversation, project and current attested generation on the
existing machine observation route. A provider timeout or malformed success
leaves the effect unresolved.

`task_handoff_prepare` uses the signed owner-device command proof. Its command
UUID is a correlation reference. A distinct native observation must prove the
owner submitted the specific draft through Codex's owner input, in the approved
workspace grant and revision bound at preparation, and identify the thread
returned by that operation. A copied
reference, opened URL or ordinary self-attachment provides no such proof. The
trusted desktop broker sends the observation after enrolling the new root.
Recheck the current preparation, attempt and ticket under the project work
fence before recording the observation. Qualify the protected host evidence
source for the installed provider version before using it.

The private broker strips the report capability from a supplied enrollment
and adds it only after a fresh challenge on the protected create-reply
connection. The connection must belong to the exact signed Codex executable
and original launch. The broker matches a reply to the authorized request,
attempt, ticket and workspace. It matches an owner Send to the original
preparation and the enrolled root that received the native owner input.
Qualification and event reads each have a five-second limit. After
preparation, an absent or mismatched event leaves the effect unresolved.

The protected event contract is exercised by fixtures. The checkout contains
no verified installed Codex emitter for the protected create reply or the
draft-specific owner input event. The composer with owner Send remains an
app-level handoff fallback when the broker cannot qualify the source. It
supplies no conversation delivery proof.

The installed supervisor must establish both the enrollment qualification
connection and the desktop reporting connection for the same provider
operation and workspace. The reporting connection must carry the native
result, and the `handoff` control command must supply the independently
retained request and attempt or preparation reference. A successful
qualification exchange by itself supplies no handoff receipt.

### Isolated Linux CLI broker

The CLI adapter covers one root conversation per provider process. The trusted
supervisor owns the launch, native commands and startup JSON stream on its
protected standard I/O pipes. It assigns a distinct unprivileged UID and a
root-owned cgroup v2 leaf to each conversation. Keep that allocation exclusive
until all its processes exit. The supervisor controls the provider configuration,
launch environment and MCP entry. It reports all root conversations allocated to
the process, including any sibling already started there. The broker requires
exactly the one captured conversation. Before issuing any command that could
start, load or resume a second root, the supervisor must close the control
connection and wait for the broker to exit. It must close the connection if it
loses exclusive control of the provider input or cannot account for the roots.
Shared process hosts and unverified native children operate in diagnostics mode.
The container host (next section) is the one exception: it has its own scopes and
proof level, and it states a wider trust domain.

### Container host

Owner decision, 8 December 2026: ordinary Claude Code, Codex and Gemini
(Antigravity) sessions in a named Fleet container get a verified channel from a
root host service on the container host. The scopes are `claude_container`,
`codex_container` and `gemini_container`. The proof level is `container_host`,
and the roster label ends with ` · Container proof`.

Trust domain: all processes with the container's UID in one container are one
domain. The level proves the container (kernel PID namespace and cgroup read by
host root), the direct provider parent of the shim, the stdio pipes or Unix stream
sockets between them,
the provider's own conversation ID and an owner-approved workspace. It does not
separate two sessions in the same container against a hostile process in that
container, does not isolate workspaces that several containers share, and does not
pin the provider executable. The stdio holder check reads the descriptor tables at
admission and before each dispatch. It does not see a short-lived copy between two
checks: a process with the container's UID can use `ptrace` or `pidfd_getfd` on
the provider or the shim. That process is inside the accepted trust domain.

The holder check reads only the processes of the calling container and the host
service itself. The host lists the container's PIDs from the `cgroup.procs` files
of its Docker scope (`/sys/fs/cgroup/system.slice/docker-<id>.scope`) and of the
scope's child cgroups. It keeps a listed PID only while the process is still in the
container's PID namespace or in that cgroup tree, so a reused PID is not read. One
pass checks every stdio object of the channel, and it reads each descriptor table
once (threads that share a table count once). It skips an open file or folder whose
path is longer than 4,096 bytes, which the kernel cannot show (`ENAMETOOLONG`), after
it checked that the descriptor is no pipe and no socket. Limit: the check does not read
processes outside the container. Such a process can hold a descriptor of the
container in these ways. A process inside the container passes it out, which is
inside the accepted trust domain. A host root process takes it, and the host is
trusted. A host process with the container's UID (1000) takes it with `ptrace` or
`pidfd_getfd`, when the Yama `ptrace_scope` setting allows that. The
`checklist-launcher` container (`pid: host` and `SYS_PTRACE`) can do the same.
These two are not a new hole: each can already `ptrace` the provider and send
requests as the provider. Another container has its own PID namespace: it cannot
`ptrace` or `pidfd_getfd` a process of this container. A process that the
container starts after the PID list is read is seen at the next check, as with a
full `/proc` scan.

Each container provider has its own machine issuer, approved by the owner's signed
machine enrollment with `*_container` workspace scopes. Revoking that issuer ends
new enrollments for that container provider. The signed Mac app approves that
enrollment with `--approve-container-machine <intent-sha256> <owner-issuer> <epoch>`
(Fleet `approve.py --container`). It uses the same `ChecklistMachineApprovalPermits`
permit and stdin socket as `--approve-machine`. The app accepts exactly one provider (`claude`, `codex` or `gemini`), 1 to 32
workspaces with distinct `id` and `root_ref`, and binding scope
`<provider>_container` on every workspace. The workspace fields, permission and
capability checks are those of `--approve-machine`. The app refuses mixed
providers, mixed scopes and `_cli` or `_desktop` scopes. `--approve-machine` and
`--approve-mac-machine` refuse a container scope. The host reads the Claude
session ID from the transcript that holds the exact
`_meta["claudecode/toolUseId"]` of the current call. Antigravity (Gemini) proves
its conversation UUID from the single `<uuid>.db` descriptor held open under the
process's resolved `--gemini-dir`/`--app-data-dir` `conversations/` directory,
verified against the contained regular file by device and inode. Direct
`codex exec` and `codex review` use the provider's held rollout. These direct
routes use the provider's kernel working directory. All container paths open
beneath the process root with no symlink resolution.

A Codex issuer may opt in with `codex_shared_app_server: true`. The default is
false. The host classifies the Codex parent before looking up a workspace.
Only `codex exec`, its `e` alias, and `codex review` use the direct route.
Other Codex modes require the shared route. This includes the interactive
CLI, which can open the Agents overview on its embedded app-server. With the
switch off, the host refuses these modes with `CODEX_SHARED_MODE_DISABLED`.
When the switch is on, the host matches the verified shim's kernel working
directory to one approved root by device and inode, regardless of the parent's
working directory. A shim outside the approved roots can complete MCP discovery
and read a local connection diagnostic. It gets no enrollment or workspace data.

Each executing call on this route requires a canonical `_meta.threadId`. One
regular rollout in the app-server's open descriptor table must match that thread.
The contained path and held descriptor must have the same device and inode.
The session record must name the thread. The latest `turn_context.cwd` must
match the shim's approved workspace. If the rollout has no turn context, the
check uses `session_meta.cwd`. The check allows up to 4,096 descriptors, a 1 MiB header, a 128 MiB backward
chunked scan and a 1,500 ms scan budget. Recheck verifies the same held
descriptor and inode, refuses truncation or in-place overwrites, and scans any
concurrently appended bytes to confirm no mismatched `turn_context` was written.
An unreadable held rollout can also block proof for another thread on the same
app-server, because the host cannot rule out a second matching session record.
The caller's session and turn metadata give no authority.

The container UID can write rollout records, as it can write Claude transcripts.
One container is one trust domain, so that UID can alter records used for another
session in the same container. The host checks only the admitted parent's held
rollout and opens its path beneath that container's root. A rollout held only
by a process in another container supplies no proof.

On a pooled channel, the host uses one enrollment per thread in that channel's
root. It repeats the proof before enrollment, refresh, staging, and each server
send or retry. A fresh thread with no held rollout gets `CODEX_ROLLOUT_MISSING`
and a prompt to retry after the first turn. Other refusals include
`CODEX_THREAD_REQUIRED`, `AMBIGUOUS_SESSION`, `CODEX_WORKSPACE_MISMATCH` and
`CODEX_ROLLOUT_UNPROVEN`.

For a Claude call the host reads at most 32,768 entries of the project's transcript
folder and of each subagent folder in it. A larger folder refuses every call with
`TRANSCRIPT_LIMIT`, because an unread entry could hold the same call (CL-878). A new
conversation in that folder is refused too. Raise `MAX_DIR_ENTRIES`, or archive old
transcripts with the owner's word.

A pooled channel holds up to 64 conversation enrollments. When an identified
new caller reaches that limit, the host takes one bounded inventory of rollout
names still held by the pinned provider. The channel returns detached entries
without channel-local operations or replay receipts to the existing issuer
cache for authenticated resume. This leaves server claims, grants and history
intact. Held rollouts, including deleted targets still open, keep their slots.
Detached entries also keep their slots while they retain retryable writes,
unexpired local attachment or icon replay receipts (bounded to 300 seconds and
pruned on release checks and restores) or source-capture state. If no slot can
be reclaimed or the inventory is unavailable, the broker refuses before
dispatch and logs the exact occupied slot breakdown (`held=N, detached_replay=M`
or `rollout inventory unavailable`) in the container-host journal without
exposing paths or secrets. The inventory supplies no authority for enrollment
or dispatch.

When channel capacity or a workspace binding, enrollment or catalog failure
prevents dispatch for an identified caller, the broker returns
`CHECKLIST_UNAVAILABLE` with a `details.diagnostic_id`. The operator can use
this ID to find the failed stage in the container-host journal. Deadline
and machine-store I/O failures retain their existing reply paths.
The journal distinguishes a failed local proof recheck from an upstream HTTP
refusal and includes a failed cached attempt when the fresh attempt also fails.
The shim requests a tool catalog reload after each reply that the broker marks
because the tools that `tools/list` gives changed: the first enrollment on a channel
that has not listed, a later enrollment that grows, shrinks, or changes a tool
definition, or a lost enrollment (revocation or capacity eviction). An `isError`
reply that still enrolled or evicted is marked too, and the shim strips the mark
before it writes the reply (see the MCP contract's tool catalog). When the client
cancels an in-flight call (including `project_workspace_bind`), the broker replies
with `-32800` (`REQUEST_CANCELLED`), which the shim drops; the broker holds the
pending change and marks the next delivered call reply if the listed tools still
differ, unless a `tools/list` serves the current tools first. When a cancel reaches
the broker after it already sent the reply (a `tools/list` included), the shim
dropped that reply, so the broker clears its announced list and marks the next
delivered call reply even when the list did not change, unless a `tools/list` runs
first (which can send one extra notice). Both the Mac broker in Local mode (which
never marks) and container channels start with a one-shot first-call fallback: the
first non-error `tools/call` reply triggers one reload notice and clears the
fallback (`tools/list` and unmarked `isError` calls do not). On a container channel,
a broker mark on or before that first successful call consumes the fallback so no
second notice follows; when the first successful call carries no mark (the usual
case when `tools/list` already matched the first enrollment), the channel still gets
that one extra reload notice, and later unmarked calls get none.

The Linux container host can include its configured current shim SHA-256 after an
`UNKNOWN_SHIM` refusal (CL-563). The CLI accepts that pin only from the
kernel-identified root peer outside the container PID namespace. It verifies the
different protected installed executable against the pin and executes that open
file with the same process, parent and stdio. The replacement goes through
normal host admission and refreshes its tool catalog when definitions change.
If a mutating command loses its reply during host reconnect, callers reconcile
via `command_status` with the original `command_id` before any retry so the
command applies at most once. Refusals (`UNKNOWN_SHIM`, `UNKNOWN_PROCESS`,
`NO_WORKSPACE`, `FOLDER_ROUTE_CHANGED`, `HOST_BUSY`, `EXTRA_HOLDER`,
`WRONG_*`) and reconnect timeouts emit actionable stderr guidance naming the
next step without bypassing executable or parent-chain checks. An already closed
provider MCP client still needs its native runtime to reopen it.

#### Late Claude proof (CL-820)

The host proves a Claude call by the transcript line that holds its `tool_use` ID.
Claude Code starts a tool as soon as its block of the message is complete, and writes
the lines of the message only when the whole message is complete. When a long text or
more tool calls follow in the same message, the line comes many seconds after the call.

- The broker answers such a call with a refusal that carries the internal mark
  `checklist_proof_pending`. The front end removes the mark, keeps the call, goes on
  with the other calls of the channel, and asks again every 100 ms. With more than four
  calls it asks less often for each, so a channel makes at most about 40 looks a second.
  Each look reads only what is new in the recent transcripts.
- The wait ends 45 s after the first look, or 1 s before the call's own 60 s window
  ends. The client then gets `NO_SESSION_ID`, and nothing was sent to the server.
- One channel lets 64 calls with 4 MiB together wait, and keeps at most 256 searches, those of
  cancelled calls included. One more call gets its answer from a single look.
- The proof itself is the same as before. After 8 s the conversation that the channel
  proved last may stand in once, and only if every other recent transcript is older. No
  later look repeats that try.
- A late proof counts only after a new recheck of the channel, before the enrollment and
  the dispatch.
- Calls that wait have no order among them. When the lines of one message arrive, the
  call whose next look comes first is sent first. A client that needs an order waits for
  the reply to the first call before it sends the second.
- A restart of the host loses the calls that wait. They were never sent to the server, and
  the client gets no reply to them. It has to send them again after its own timeout.
- The host logs each refusal as `conversation proof refused` with the code, the
  provider, the container, the time that the call waited and the reason. This includes the
  refusals of the front end: no room for one more call that waits, no time left for one
  more look, or a time that ended while other calls ran. A call that got
  `CHECKLIST_UNAVAILABLE` or `HOST_UNAVAILABLE` on the channel has one such line under the
  name `call refused`, also when an operating error stopped its proof. Its reason is a fixed
  text for each code, because the text of a reply can come from the server; the line before
  it names what failed. A proof that took 8 s or longer is logged as
  `conversation proof came late`.

Codex needs no wait. It opens its rollout file before the first call of a turn, and the
proof reads the open file and no line of the call.

#### Channel recovery (CL-742)

A transient fault on a long-lived container channel refuses at most the calls that
it touches. It does not close the provider's stdio, and recovery never skips a check.
Before CL-742 one fault closed the channel, and the provider saw `Transport closed`
for the rest of its turn.

- **Reply writes.** The shim writes each reply and `list_changed` notice within the
  rest of the request window or 10 s from the moment the reply is ready, whichever
  ends later. A timeout reply to a request that used its whole window still reaches
  a client that reads late. Only a client that reads nothing for that whole budget
  ends the shim, because a frame cut off part way would corrupt every later reply.
  This applies to every `checklist mcp` shim, on the Mac and in the container host.
- **Rechecks.** A refusal of the channel itself (`EXTRA_HOLDER`, `UNKNOWN_PROCESS`,
  `FOLDER_ROUTE_CHANGED` and the other codes that are not `HOST_UNAVAILABLE`)
  latches, and the broker closes the channel with that code as before. An operating
  error (`HOST_UNAVAILABLE`) does not latch: a holder scan that ran out of time,
  unreadable kernel state, or an overdue or panicked recheck. The call that waited on
  it gets `HOST_UNAVAILABLE` with a prompt to retry, and the call is not sent. The
  next call starts a fresh recheck; only a passing one verifies the channel again,
  and the late result of an overdue recheck never does. At most one recheck runs at a
  time: an overdue one keeps the slot until it ends, and calls in the meantime get
  `HOST_UNAVAILABLE` at once. While the operating error lasts, every call is refused
  with no dispatch, each within its own bound, and the channel serves again as soon as
  one recheck passes, with no new conversation or turn. During a dispatch, the native
  proof step runs one fresh recheck after an operating error before it fails, so one
  slow scan does not revoke an enrollment.
- **Broker connections.** The shim front end and the broker talk over a socket pair
  inside the host. An exchange can lose the broker: no reply by the end of the
  window, or a broken pair. The shim then answers that call with
  `CHECKLIST_UNAVAILABLE`, or with the unknown outcome of a write that may have been
  dispatched (reconcile it with `command_status`). It drops the pair and takes a new
  one before the next call, and sends a `list_changed` notice after that reply. The
  broker serves one connection at a time, and only the newest. A new connection
  starts with no enrollment. Its first call rechecks the channel and proves its
  conversation again. It then resumes the enrollment that the old connection returned
  to the session cache, or enrolls afresh, all before any dispatch. The channel ends
  with its broker only after a latched refusal, or when the provider closes its stdio.
  The shim then has 1 s to deliver the refusal reply to the provider. Before CL-742 a
  lost exchange made every later call answer `BROKER_REQUIRED` until the channel
  closed.
- **Connections that the broker ends.** The broker may end a connection right after a
  reply without a refusal, for example after a dispatch acknowledgment that came too
  late. It closes its end before that reply reaches the shim. Before each call, the
  shim asks the kernel, without waiting, whether the broker end of its pair closed. If
  it did, the shim takes a new pair and sends the call there, so the call does not fail
  first (CL-791). That call proves and enrolls its conversation again, as above.
- **Checks that outlive a connection.** What the stdio side takes from its channel
  stays in force while the shim waits for a new connection, and the new connection
  refreshes it before its first call is sent. A shared Codex channel keeps checking
  each raw frame for a duplicate `_meta.threadId` (`-32700`), also for frames that
  arrive during the call that reconnects. An `attachment_read` byte call keeps the
  attachment budget instead of the 60 s tool timeout.
- **Holder scans.** A holder pass that runs out of its 750 ms budget resumes once,
  with a new budget, at the first process that it did not finish. Each process is
  read in full before it counts. A holder outside a rule still refuses at once
  (`EXTRA_HOLDER`), and a missing required holder still refuses after the last
  process. A scan that runs out of time twice is an operating error, never a pass.
  The Linux machine broker's Codex holder scan resumes in the same way.
- **Journal.** Each connection to the host ends with one of these lines (CL-830):
  - `channel ended: its client closed it` is the normal end.
  - `channel ended: its client left (<error>)`: the client left while the host read a
    request or wrote a reply. This is no refusal.
  - `the recheck of a channel refused <CODE>; it closes`: the channel changed. A client
    that leaves during a call can end this way too, because the host cannot tell a
    holder that is gone from one that changed. A recheck that ends after the channel
    refuses nothing and has no such line.
  - `refused <CODE>`: the host did not admit the connection, or it ended the channel. For
    `HOST_BUSY` the line before names the limit: `no free place in admission` or
    `no free channel place`. For `HOST_UNAVAILABLE` the line before names the reason:
    `channel ended: <error>`, `operating error at <file>:<line>`, `holder check failed`,
    `sock_diag peer query failed`, or a recheck that panicked, passed too late or still
    runs. A recheck that still ran when the client left can log its reason after the end.
    Without a refusal after it, that line belongs to none.
  - `thread 'checklist-channel' ... panicked at <file>:<line>`: a fault of the host. The
    shim gets no reply line and connects again.

  A lost broker connection logs
  `broker connection ended (<error>); the next call connects again`, and the
  front end logs `Checklist broker connected again`. A pair that the broker ended
  after a reply first logs `Checklist broker closed the channel; connecting again`.

#### Linked T3 worktrees (CL-572)

Supported container host and CLI releases (`checklist-container-host.service`
and `/shared/bin/checklist`, verified live on Nalgrove on 17 December 2026)
resolve a linked Git worktree back to its approved repository when `.git` is a
valid `gitdir:` file whose reciprocal backlink matches the worktree's device
and inode. Each T3 worktree conversation enrolls under its own distinct session
identity and keeps the verified project grant without borrowing another
conversation's session or crossing into other projects (including projects that
share ticket keys). Unrelated shell processes and read-only CLI channels remain
isolated from the native worktree MCP channel. Limitation: when a linked
worktree lives outside `/workspaces/` (such as `/home/agent/.t3/worktrees/...`),
identity and project grants work (`repo_bound = true`), while
`git_capture_allowed` stays `false` because the directory is outside the
`/workspaces/` mount, so `work_source_capture` and workspace file staging remain
scoped to `/workspaces/...`.

#### Project scope for a container worker

After enrollment, the owner can approve the existing grant replacement
operation for each issuer. The signed Mac maintenance command accepts
`--replace-grants ISSUER --all-projects CAPABILITY...` to include current
and future active projects, or `--bound-projects` in the same position to
withdraw that broad access. Omitting both preserves the current scope.
The owner must sign the exact sorted capability list and, when selected,
the `all_projects` boolean in the same grant permit. The app checks both
against the receipt. Project reach and allowed actions are independent.
Choose explicit worker capabilities for a worker. A project grant alone
does not bind a directory or enable source capture.

#### Container folder binding (CL-586)

An enrolled container worker calls `project_workspace_bind` with the UUID of
a project it can access. The root broker obtains the folder from the provider's
checked kernel cwd, or the shim cwd and verified rollout for shared Codex. It
opens the top-level `/workspaces/<slug>` directory beneath the process root
without symlinks and checks its device and inode against the admitted cwd.
The broker sends those coordinates through the machine-authenticated
`POST /v1/auth/container-workspaces` route. The agent supplies only the project
UUID. No owner proof or feature switch applies to the bind.

The server serializes enrollment, binding and revocation. It reuses the
creator's CL-585 workspace grant when present and stores ordinary per-issuer
workspace grants for other providers, propagating a newly attached folder
machine grant to existing active sessions on that machine via
`add_container_session_projects` (revoking the folder immediately revokes both
folder-bound and propagated cross-project access). Issuers in the same
container resolve the same folder to the same project.

##### What identifies a bound folder (CL-1027)

A binding outlives its container and a restart of the host. The root broker
reads these facts from one open descriptor of the folder; no container user can
set them:

- the container name in the host's root-only configuration;
- a digest of the host's `/etc/machine-id`, never the ID itself;
- the file system's own ID, never its device number;
- the kernel's file handle of the folder, which holds the inode and its
  generation;
- the folder's birth time.

The server stores their digest as `workspace_grants.folder_key` and the path as
`folder_path`. A folder fits its binding only when both are the same. The
binding's name (`root_ref`) and `root_fingerprint` still come from the Docker
ID, the device and the inode at the time of the bind. They never change, because
conversations attested them and an older host still looks for them.

The rules, in this order:

1. A binding that the owner revoked blocks the folder for every issuer in the
   container, for every project and for earlier conversations. When the key is
   missing on one side, the same path, or a fingerprint of the same path, device
   and inode, is enough to block. A revoked binding without a key blocks only
   its own issuer and the issuers that it signs for, because nothing else shows
   that they share the folder.
2. Bindings with this key, or with the name of the live container, decide. When
   they name more than one project, the folder is not bound (`ambiguous`).
   When the key fits but the path does not, the folder is not bound
   (`not_recognised`), and the binding of the new path does not count either.
3. A binding from before migration 070267 has no key. It gets the key without a
   new bind when its name fits, or when all of this holds: it belongs to this
   issuer, or to one that signs for it in the same container; its fingerprint
   shows the same path, device and inode; and the folder was born before the
   binding's first conversation. The folder of that time is then the present one.
   Two such bindings of different projects are refused until a bind names one.
4. Everything else is not bound. No rule picks the newest or the first binding.

A fact that is missing or different costs one new bind and never gives a grant,
also in the live container: when the binding has a key and the host reads none,
the name alone does not count. Only a host from before CL-1027 keeps the rule of
the name. A bind of a moved or replaced folder to the same project moves the
issuer's existing row, so rows do not pile up. Old rows that fit nothing stay,
because they can also carry the issuer's access to the project.

A binding that is not live gives nothing, but the folder stays with its project:

| What happened | What a question answers | What a bind does |
| --- | --- | --- |
| The owner revoked the folder | `revoked` | `CONFLICT` for every project |
| The project was archived | `project_closed` | `FORBIDDEN` for this project, `CONFLICT` for another that the caller can reach. The binding is back when the project is |
| The owner took the project from this issuer, and a sibling keeps it | `project_closed`. The conversation works on its home workspace | `FORBIDDEN` for this project, `CONFLICT` for another that the caller can reach |
| The issuer was revoked and paired again, or a backup was restored | `binding_ended` when the new issuer can reach the project, else `project_closed` | Works for the same project, `CONFLICT` for another |

A restored backup revokes every binding at the exact moment of its issuer's
revocation. The owner's revocation has another moment. That is how the server
tells them apart, so a folder that the owner revoked before the backup stays
blocked. A restore with a program from before this rule left two different
moments; its folders count as revoked by the owner.

A backup does not know what the owner revoked after it. Such a folder is
`binding_ended` after the restore and takes a bind to its project again. The
owner cannot revoke an ended binding (`NOT_FOUND`): after a restore, somebody
binds the folder first, then the owner revokes it again.

A conversation goes on with the binding that it enrolled with, in its own
session, when that binding fits the folder. An ended or revoked conversation
does not come back.

Limits:

- Root on the host and holders of the issuer keys are trusted.
- A revocation blocks the folder, not the path. An agent with access to the
  project can make a new folder at the same path and bind it.
- The folder's project cannot be changed: a bind to another project returns
  `CONFLICT` as soon as one binding fits the folder, also one without a key that
  is only proven, and whether or not a conversation asked before. Before CL-1027
  a recreated container ended that by accident.
- The owner has no command that releases a folder. The way out is a new folder:
  rename the old one, make a new top-level folder at the old path, move the
  contents into it, start a conversation there and bind it. After a revocation,
  ask the owner first.
- A new folder in the live container can get the inode number of a bound folder
  that was removed. When it has another path or project, its bind returns
  `CONFLICT`, because the old name is taken. The same way out works.
- One sibling that has the binding and signs is enough. When none of them signs,
  for example because its credentials are missing on the host, the answer is
  `FORBIDDEN`.
- A file system without an ID or without file handles gives no key, for example
  an overlay. The bind reply then has `lasting: false`, and the binding ends with
  the container.
- The server trusts the host's machine credential for these facts, as it did for
  the folder coordinates before.

Before the service extends a folder grant to another issuer, it verifies a
signature from the issuer that holds the grant. The root broker signs with peer
issuer keys configured for the same admitted Docker container and Checklist
installation. The signature covers the request, the folder's name, path and
lasting facts, and both issuer generations. The service also refuses when the
issuers have different recorded physical hosts.

`project_workspace_bind` returns `bound: true`, `binding_mode` (`configured` or
`dynamic_folder`), `lasting`, `current_session_rebound: false` and `next_step`
alongside `project_id`, `configured` and `root_ref`. The binding conversation
keeps its enrollment; new conversations in the folder pick up
`binding_source="folder"`, file reservations and `work_source_capture`.

##### What an agent reads without a binding (CL-1027)

`project_resolve`, `service_info`, `work_claim` and `work_submit_prepare` carry a
`folder_binding` block when the conversation sits in a bindable folder and did
not enroll with its binding: `state`, `path`, `message` and `next_steps`. A
refusal of `work_claim`, `work_submit_prepare`, `work_submit` or
`work_source_capture` carries it in `error.details.folder_binding`, and its text
ends with the same words, when the missing binding can explain it:
`FILE_ACCESS_REQUIRED`, `SOURCE_ATTESTATION_REFUSED`, or `INVALID_INPUT` for
`evidence_manifest.source_capture`. Other refusals, such as a stale revision,
keep only their own words.

| `state` | Meaning | What helps |
| --- | --- | --- |
| `not_bound` | No binding fits. | `project_workspace_bind`, then a new conversation |
| `not_recognised` | The folder was moved, replaced or restored. | The same two steps |
| `ambiguous` | Bindings of several projects fit. | The same two steps; `CONFLICT` when both have the key |
| `binding_ended` | The agent service was connected again or lost the project, or a backup was restored. | The same two steps with the same project |
| `bound_for_new_conversations` | Bound, but this conversation enrolled before. | A new conversation |
| `project_closed` | The project is archived or closed to this agent. | The owner, or a new folder for another project |
| `revoked` | The binding was revoked. | The owner; with the owner's consent a new folder |
| `conversation_ended` | Checklist ended this conversation or its access. | A new conversation |

A conversation that enrolled with a binding of the folder and cannot go on with
it gets `FOLDER_BINDING_LOST` with the same block. Sending the call again does
not help.

##### Older hosts and servers

The host sends the facts in `folder.lasting`. A host from before CL-1027 omits
them and keeps the rule of the Docker ID. A server from before CL-1027 refuses
the field with `INVALID_INPUT`; the host then asks once more without it.

The broker checks all provider configurations for its container and refuses
a bind when the directory is an approved workspace or a verified linked Git
checkout of one. Such directories keep their configured routing. The service
also refuses conflicting dynamic bindings and revoked folders. Existing
conversations keep their original enrollment. New conversations in eligible
folders check the server before using the fallback.

Before every executable call (tool calls, dispatch and file staging; a cached
`tools/list` reply is not rechecked), a channel reruns the route selection a
fresh conversation would get (exact workspace, approved prefix, linked
checkout, then fallback). It requires the route it was admitted with: the same
approved workspace, the same observed checkout and the same repo binding. A
dynamically bound channel also requires its folder to stay bindable under every
provider configuration in the container. So a route change stops a channel at
its next executable call instead of letting it keep acting for its old project,
and a dynamic binding never shares a directory with an approved route. This
catches:

- a dynamically bound folder that has become an approved workspace or linked
  checkout for any provider in the container, for example after
  `git worktree repair`;
- an approved or linked route whose link went stale, including a conversation
  opened in a subdirectory of the checkout;
- a checkout relinked from one approved repository to another.

The request fails with `FOLDER_ROUTE_CHANGED`, and new conversations take the
current route. The check is per channel. In a shared Codex app-server channel,
conversations that share it are stopped together. Recover by starting a new
conversation in the folder. Restarting the Checklist MCP server alone does not
move an existing conversation to another workspace.

Approvals of different providers can disagree about one directory. For
example, one provider approves `/workspaces/x` exactly, while another
provider's approved repository `/workspaces/y` has `/workspaces/x` as a linked
Git worktree. Both routes come from the owner's own approvals, so the host
keeps both (owner direction, 13 December 2026). A conversation of each
provider acts for its own route's project, and each can stage files from that
directory. The host adds no refusal for this. A dynamic binding is never one of
these routes: the bind is refused, and a live dynamic channel stops, once any
provider approves or links the folder.

The host reports the conflict instead. When it admits a channel, it runs the
route selection for every provider configuration in the container with the
channel's cwd. When the checkout routes (exact, prefix or linked; the fallback
is not a checkout route) select different approved workspaces, the host
writes one line to its journal and serves the channel as usual:

```text
checklist-container-host: route conflict container=<container> dir=<cwd> routes=<issuer>:<exact|prefix|linked>:<approved workspace>,...; each provider keeps its route (CL-606)
```

The line names the directory, and each issuer with its route kind and approved
workspace. The host compares approved workspaces, not projects, so two approved
workspaces bound to the same project also produce the line. Read-only CLI
channels keep their own rule and refuse such a directory. To end the conflict,
change one provider's approved workspaces in the host configuration.

The host runs as the systemd unit `checklist-container-host.service`. Read its
route conflict lines on the host with:

```sh
journalctl -u checklist-container-host.service --grep 'route conflict'
```

The owner also sees each conflict without the journal (CL-626). When a provider
whose own configured workspace participates in the conflict (`repo_bound` and
listed in `routes`) enrolls a conversation, the host sends the conflict once per
reporting workspace with that issuer's machine credential and configured binding
(`POST /v1/auth/container-route-conflicts`, body: `binding`, `container`, `dir`
and `routes`, each route with `issuer`, `kind` and `workspace`). An uninvolved
provider on its fallback workspace does not file the conflict. The server checks
that the authenticated machine issuer appears in `routes`, that `binding` belongs
to that machine on an active project, that `container` and each `issuer` fit in
128 bytes, and that `dir` and each `workspace` are absolute paths of at most
1024 bytes (at most 16 routes). It keeps each conflict as one notice per target
project:

- The notice is a non-blocking human request without a ticket, requester
  "Checklist container host", in the project of the reporting route's approved
  workspace. It appears on the owner's Needs You list with the title
  "Container route conflict: <dir>", and its explanation names the container,
  the directory and each route. Because it has no ticket, request detail offers
  only snooze/unsnooze and cancel (never answer actions).
- `service_info` lists the open notices of the caller's bound project under
  `host_diagnostics.route_conflicts` (at most 20, newest first): `request_id`,
  `created_at`, `kind` `route_conflict`, `container`, `dir` and `routes`.
- The notice ID is `route-conflict:<SHA-256>` of the target `project_id`, the
  container, the directory and the sorted route set (which names each
  participating machine issuer). Lookup and deduplication are scoped to
  `(project_id, id)`: a repeated report for the same project, from any
  participating provider or after a host restart, keeps that project's one
  notice and returns `recorded: false` with its own project and state, without
  disclosing or suppressing another project or host. When providers route the
  same directory to approved workspaces in two different projects, each project
  gets its own notice in Needs You and `service_info`. A changed route set is a
  new notice. The server retains at most 64 open route-conflict notices per
  project (past that cap, new reports return `recorded: false` with state
  `capped` until existing notices are dismissed); the host also sends each
  reporting workspace and route set once per process (remembering at most 256),
  and past either bound only the journal line remains.
- Dismiss the notice with the owner's ordinary cancel action on the request.
  A dismissed notice stays dismissed for that project: the same route set is not
  shown again.
- The report changes no route, grant or binding, and both routes keep working.
  A failed or slow send (5-second limit) writes
  `checklist-container-host: route conflict notice not sent: <reason>` to the
  journal and the channel serves as usual; a later channel sends it again.

Limits:

- A request that passed its last check can still finish against the old route.
  The check runs before each call, not during it, so the next request fails.
- A route conflict is detected only when a conversation is admitted in that
  directory, and the notice is sent only when one enrolls on its configured
  route. The host has no command that scans for conflicts without a
  conversation.
- A cached `tools/list` reply is not rechecked. Only executable calls are.

To revoke a dynamic folder, use the signed owner command
`POST /v1/auth/container-workspaces/{id}/revoke` with the binding's
`root_ref` as `id` and body `{"project_id":"<uuid>"}`. Request an owner challenge
with that method template and project UUID. The signed arguments include both
`project_id` and `root_ref`. A successful receipt reports `revoked_grants`.
Revocation fences every issuer's grant for that folder, also when their rows have
other names but the same `folder_key` (CL-1027), and retains the revoked rows so
automatic discovery cannot recreate the binding. That holds after the container
was recreated and for earlier conversations. New conversations there use their
issuer's configured fallback.

#### T3 wake

Owner direction, 8 December 2026: “yes, build the T3 wake route”. The root
container host can wake an existing enrolled Claude or Gemini (Antigravity)
thread in `t3code`. It checks the admitted parent's start time, UID and full
Docker ID before and after reading `T3CODE_THREAD_ID`. It checks the live
registration and process again after `t3 thread show --json --messages 0`. The
show result must match the ID and the expected T3 provider instance
(`claudeAgent` for Claude, `antigravity` for Gemini). An archived, settled or
snoozed thread refuses. A Codex app-server serves multiple threads and is out of
scope.

The host runs `/usr/local/bin/t3` inside the pinned container as UID 1000. It
uses a 20-second Docker deadline and an inner timeout. T3 gets the pointer on
stdin. Its only variable text is a validated ticket key from the server. The
host logs IDs and outcome codes. It keeps container output and note text out of
the log. The process and T3 checks are separate from the send. A thread or
provider can change between them. The admitted process can name another eligible
T3 thread in the same container. The host checks the process's full Docker ID
and runs T3 inside that pinned container, so the selector cannot target a
different container.

The container hint needs a `wake` object with `delivery_id`,
`recipient_generation`, `created_at` (RFC 3339) and an optional `ticket_key`.
The current two-ID hint still supports inbox pickup and inactive-target
notices. It supplies no wake authority on its own. The host rejects notes
created at or before host startup, older than one hour or dated in the future.
It checks age again just before send. It allows one attempt per thread every
300 seconds and keeps one outstanding wake per thread. An inbox read or
acknowledgment of the original delivery or a carried copy clears it, even if
pickup arrives during send. A new generation for the recipient session also
clears it. The host keeps the limits in memory. A restart clears them and sets
a new activation cutoff. Notes created at or before the cutoff never wake.
An earlier T3 queue item may remain. The host logs the T3 outcome and leaves
the delivery's acknowledgment state intact. T3 command success proves CLI
acceptance only.

Source capture registration: the server accepts `source_capture_register` from a
`claude_container`, `codex_container` or `gemini_container` session whose provider matches the scope.
The signature must come from the container issuer's current machine attestation
key, as for a native machine. The capture record stores `binding_scope` and
`proof_level` `container_host`, and review shows that level. The accepted trust
domain is the same: the capture attests repository state that any process with
the container's UID could write.

The host offers `work_source_capture` to eligible container workers when the unit
capabilities, Landlock ABI 3 or later, and trusted `/usr/bin/git` are available.
The host finds the workspace's bind mount through Docker and checks that the
pinned host directory and the admitted container directory have the same device
and inode. The provider UID must own the pinned host directory. A mismatch in
ownership gives `SOURCE_PATH_OUTSIDE_SCOPE`. Git runs with explicit `--git-dir`,
which can bypass Git's usual ownership check. The host makes its own check
before it starts the helper.

The host checks the provider's real and effective UID and GID at admission and
at staging. All four IDs must match the UID and GID in the host configuration.
The helper drops to those configured IDs and keeps only the configured GID as
its supplementary group. It runs host Git in an empty network namespace under
Landlock. At ABI 4 or later Landlock also denies TCP
bind and connect. At ABI 6 or later it scopes signals and abstract Unix sockets.
`ProtectHome=yes` hides the host's home and user runtime directories.
The host bounds the helper's runtime and kills its process group at the deadline.
The source helper and each Git child inherit a 2 GiB hard address-space limit.
Source capture streams file contents and holds the path catalog and Git output
in memory. The host reserves one archive slot through file close, including
upload. It separately reserves two staged file slots through file close.
Root signs the report with the issuer's attestation key and binds the proof to the
issuer identity and generation from the current credentials. The helper does
not receive the key. A flaw in host Git could still let
repository input execute code with the restricted provider UID inside the Git
sandbox.

File scope reservations (CL-805): for `work_claim`, `work_scope_adjust`,
`work_checkpoint`, `work_delegate`, `work_takeover` and `batch_prepare`, the
container host resolves each requested path against the verified workspace root
in both the host and container mount namespaces and signs coordinates under the
verified `physical_root` (from `/proc/self/mountinfo` and the container's
`mountinfo`). Non-frozen calls accept project-relative paths, paths inside the
admitted container workspace path (`/workspaces/<slug>`), and Checklist-returned
canonical paths under the verified `physical_root` when `physical_root` and the
container workspace path are distinct non-overlapping absolute roots (never `/`
or an ancestor of the container workspace). Frozen calls (`batch_claim`,
`work_handoff_accept`, `work_child_accept`) continue to match `physical_root`
only. Every resolved selector still passes segment validation (refusing empty,
`.` and `..` segments), `openat2` containment (`RESOLVE_BENEATH`,
`RESOLVE_NO_MAGICLINKS`, `RESOLVE_NO_XDEV`) and `(dev, ino)` matching in both
namespaces, container-only symlink expansion (`aliases`), mount-shadow refusal
and double-checked mount stability. Paths outside the approved workspace,
sibling-prefix paths, symlink escapes, mount shadows and unapproved host roots
refuse with `FILE_ACCESS_REQUIRED` and a static `next_step` without exposing
host paths.

The host keeps the machine state of each issuer in
`/var/lib/checklist-container-host/<issuer>/machine.json`. It skips an issuer
folder that has no `machine.json`: that issuer stays in diagnostics mode, and the
other issuers keep their channels. A `machine.json` that exists but is not private
or does not parse does not stop the service: the host logs the error, the other
issuers serve, and connections for that issuer refuse with `HOST_UNAVAILABLE`
until the file is right. The host opens the store of an issuer when a
connection for that issuer arrives, so a first pairing takes effect at the next
connection with no service restart. A new pairing of an issuer that the host has
already opened needs the service stopped before the new pairing and started
after it. A running host refuses to write a rotated credential over a new file:
it writes only when every field other than `machine_credentials` still equals the
file it opened. Admission permits are shared out by container: at most 4 of the
16 permits go to one container (by the Docker ID in the peer's cgroup). Host
peers, peers whose process ended before the host read its cgroup, and peers in a
cgroup that is not a Docker scope share one more key of 4 permits. So one
container can take at most 8 of the 16 permits (its own 4 and the 4 of the shared
key), and a connect loop in one container cannot keep the other containers out. A
refused connection keeps its permit until the host's answer ends. After the reply
line the host reads what the shim sent for at most 1 second in total (200 ms per
read), so a slow peer cannot hold a host thread or descriptor longer. The workspace paths in the host configuration
and in the issuer's `machine.json` must be the same; a path in only one of them
gets no binding.

The Claude adapter requires the exact Claude Code 2.1.304 or 2.1.334
`system/init` frame from the actual stream-json launch. Its session ID must
match the supervisor's `--session-id`. The Codex adapter accepts the pinned
0.166.0-alpha.5.1 app-server, and accepts 0.173.0 only with the captured request
and its matching reply for the exact root thread. The Linux `codex exec`
proof remains pinned to 0.166.0-alpha.5.1. The reported path
must name that thread's rollout within the assigned profile's `sessions`
directory. Launch Codex app-server with only its standard I/O listener
(`app-server --listen stdio://`). The broker matches the captured rollout profile
to the launch's `CODEX_HOME`. For Claude it reads the launch's
`CLAUDE_CONFIG_DIR`. Workspace logs, provider environment IDs and writable
indexes cannot supply a conversation binding.

Provision `installation.json` in the parent of the canonical provider profile.
The file and its ancestors must be root-owned with no group or other write
permission and no symlinks. Assign the stable `native_installation` label in
this record and keep it across resumes. Also record `provider`, the absolute
`profile` and `executable_sha256`. The broker finds this record from the
verified launch's profile. It refuses a binding whose label, provider, profile
or executable hash disagrees with the record.

The supervisor starts `checklist provider-host` with a private root peer socket
on stdin. It gives the broker the provider PID, pinned executable SHA-256,
workload UID, accepted shim FD, captured native event, the
`allocated_conversations` array of native root UUIDs and the approved binding.
The same private frame supplies the pinned installation, HTTPS origin, optional
CA and the previously paired 5B machine credential and attestor. Keep this
socket open and silent after the private frame for the channel lifetime.
Before reading it, the broker sets and verifies Linux dumpability is disabled
and sets both core size limits to zero. Any failure prevents the read.
The broker verifies the protected executables, kernel PID/start identity,
direct launch lineage, exact working directory, UID, privilege state and
cgroup. The shared Linux broker interface provides these checks and a verified
channel reader to adapters after they independently establish native identity
and isolation. Linux `SO_PEERPIDFD` pins the connection peer. Per-read
`SCM_CREDENTIALS` require the original sender even
if a conversation passes the descriptor to another process.
Before an executing send or retry, the broker checks the same pinned process
generation, connected endpoint and sole descriptor holder. This includes the
final enrollment, first-project setup and agent refresh POSTs after their HTTPS
challenge replies, command admission and dispatch, and each staged upload
request. The legacy Linux broker inventories the endpoint again after the
supervisor replies. A lost binding closes the channel. The supervisor must
place the broker where it can enumerate all possible holders and keep the
allocation isolated between observations. An incomplete inventory refuses
execution.

Configure the native MCP process as
`checklist provider-channel <private-socket-path> <canonical-origin>`.
The root-owned channel socket accepts only the isolated shim allocated to it.
The bridge disables dumpability before opening the connection and enters the
ordinary stdio shim in the same process with a close-on-exec descriptor. The
catalog has only diagnostics if there is no verified channel.
The broker uses the same native launch check for admission, renewal and
dispatch. File staging still checks authority at the file-access boundary.
An unrecoverable refresh closes the channel for fresh supervisor provisioning.

Use provider names `claude` and `codex` with workspace scopes `claude_cli`
and `codex_cli` respectively. Approve the workspace fingerprint as SHA-256
of canonical JSON `["checklist-cli-workspace-v1", root_ref, device, inode]`,
where device and inode are decimal strings from the canonical root directory.
The provider, shim and approved root must resolve to that directory identity.
Replacing the directory requires a new approved workspace binding. This
fingerprint is workspace identity for enrollment. Exact source capture remains
the separate machine capture workflow.

For source capture, the Linux broker rechecks the 6A conversation observation
before and after capture. It pins the approved directory descriptor and opens
each source file by its full relative path from that descriptor in one
`openat2` lookup. The lookup refuses symlink traversal and mount crossings.
The broker reads literal link text from a pinned link descriptor. The workload provides only
request-relative selections. The Linux host pins the workspace from the verified
launch observation. The capture helper writes to an anonymous mode-0600 file
and rewinds it for transfer. Closing its last descriptor releases the stage.
The broker keeps the attestation signer outside the conversation channel. The Git capture
requires a standalone repository with an in-root `.git` directory. It refuses
external Git configuration, escaping or unresolved links, cross-mount paths
and unsupported entries. Its inventory uses repository ignore rules, including
`.git/info/exclude`.

Sign the source report digest in the [existing proof envelope](#signed-request-format)
with purpose `source_capture`, method `source_capture_register`, the command
admission UUID in both ID fields and the base64url value after `v1.` in the
admission proof as the nonce. The envelope binds the configured installation
and origin, current machine key and project. Expiry is a UTC whole-second
timestamp up to 60 seconds ahead. The server verifies the exact admission
and checks the live agent, machine, workspace, claim, revisions and published
object before recording the receipt. The agent bearer alone cannot attest
capture.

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
Server admission for a foreign Human Request is limited to `human_request_create`
and `orchestrator_designation_apply_answer`. The target project owns the command,
removal fence and receipt. Admission locks the current home grant, checks the
worker role and method capability, and rechecks the exact designation ID and
generation it observed. The answer still requires the original requester and
the matching signed response. Receipt reads recheck the current scoped authority.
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

## Scheduled backup principal

The server-internal setup principal `service:backup-schedule` admits only the
installation-wide `backup_create`, and only when `backup_interval_hours` is set.
No HTTP or MCP route can act as it. Its operation-authority receipt has the kind
`setup` and the current authority epoch; an epoch rotation refuses a queued run.
The private worker runs a `setup` binding only for this principal and method.
Restore, prune, export and retention consent stay with the owner.

## External integration principals and credentials (`CL-751`, `CL-754`)

- **Service principals:** Internal service principals `service:integration-check` (automatic global checks) and `service:integration-<provider>` (Draft ticket intake and external activity notes) are strictly server-internal; no HTTP or MCP route can impersonate them or mint `human_ui`.
- **Credential isolation & one-use staging:** Plaintext tokens and GitHub App private keys never enter MCP arguments, `checklist.commands`, PostgreSQL plaintext columns, command receipts, portable exports, browser projections or logs.
  - `POST /v1/integrations/credentials/stage` (`Cache-Control: no-store`, excluded from `checklist.commands`) accepts owner-signed or trusted broker requests, forwards the payload to `checklist-integration-edge` over the HMAC-authenticated private internal bridge (encrypted under `integration_key_file`), and returns a 5-minute single-use `credential_handle` bound to `(server_id, incarnation, caller_principal, provider_id)`.
  - CLI setup (`checklist integration connect <provider> --token-stdin` and `checklist integration edit <connection_id> --replace-token-stdin`) reads token bytes from stdin into zeroized memory, stages them via `POST /v1/integrations/credentials/stage`, and submits only `credential_handle`.
  - Vault references (`setup_method: "vault_reference"`, `vault_secret_name`) pass only the secret name; `checklist-integration-edge` resolves the secret value in memory using its own machine identity.
  - MCP tool calls to `integration_*` and `external_item_*` run a recursive raw-credential pre-scan before admission, persistence or logging and refuse token-shaped arguments with HTTP `400 INTEGRATION_CREDENTIAL_IN_MCP_ARG`.
- **Authority matrix:**
  - **Installation-wide changes.** Connecting, editing or disconnecting an account, saving the interval and starting a global check require the owner, a designated Checklist orchestrator (CL-532), or an agent with a write grant for that action on at least one unarchived project with `agent_rule_changes=allowed` (CL-933). Otherwise the service returns HTTP `403 INTEGRATION_OWNER_OR_ORCHESTRATOR_REQUIRED`.
  - **Account scope.** An agent using project grants to edit or disconnect an account must have that permission in every project with a non-removed link to the account. With no such links, only the agent that created the account can manage it through project grants.
  - **Project link writes.** `integration_link_create`, `integration_link_edit` and `integration_link_remove` require the signed owner or an agent with a project write grant for that action and `agent_rule_changes=allowed`.
  - **Link preview.** The owner can preview a link. An agent needs a project read grant for `integration_link_preview`. A designated Checklist orchestrator can preview with that read grant even when the project limits rule changes to the owner. For other agents, that restriction returns HTTP `403 HUMAN_CHANNEL_REQUIRED`.
  - **Owner-only routes** (`integration_links_resume` and `POST /v1/integrations/app-flow/start`): excluded from the agent MCP catalog and refuse non-owner callers with HTTP `403 HUMAN_CHANNEL_REQUIRED`. After restore, all links stay `paused_restore` until owner-signed `integration_links_resume`.
  - **Project check trigger & item links** (`integration_check_start` `scope="project"`, `external_item_link`, `external_item_unlink`): require owner authority or a live project write grant; actors are derived strictly from the authenticated caller.
  - **Gitea webhook nudge** (`POST /v1/integrations/webhooks/gitea/{link_id}`): authenticated by constant-time `X-Gitea-Signature` HMAC-SHA256 over the raw body (no bearer token), refuses invalid or missing signatures with HTTP `401 INTEGRATION_WEBHOOK_SIGNATURE_INVALID`, discards the body, and starts or joins a per-project check run.
  - **Browser access.** The private gateway exposes `GET /v1/integrations` with `projects_read`. The response omits secrets and setup metadata. Scoped ticket reads also include source badges and external item cards. Browser credentials cannot configure integrations, launch checks, call client queries or commands, or authorize webhooks. See the [browser contract](../external-integrations.md#75-browser-read-only-contract-cl-757).

See [external integrations](../external-integrations.md#7-setup-routes-credential-handling-mcp-tools-and-ui-contract).

## Credentials and recovery

For CL-552, restore or authority-epoch recovery also fences browser reader
families and pending registrations/challenges. Require fresh explicit approval
and enrollment before browser access returns. Preserve historical credential,
key and proof records for verification. [Browser migration and restore gate](../../deploy/nalgrove/README.md#browser-migration-grants-and-qualification)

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

Owner reauthentication issues a short-lived challenge without the lost credential.
Finishing requires the registered owner signing key. The two client routes and their issuance
limits are in the [deployment route set](api.md#deployment-route-set).

Request a refresh challenge from `POST /v1/auth/token/challenge` by presenting the current
refresh token. The challenge grants no access and binds the issuer, token family and
refresh proof. The Mac signs owner refresh and owner mutations with its registered,
prompt-free signing key. Machine refresh requires its attestor proof. Native agent refresh requires a current
host attestation. Keep access and refresh in the trusted broker under the isolation
above. An inherited private FD may carry the authenticated channel only inside an
isolated process tree. Never embed a token in provider MCP config, process arguments, app
links, project data or migration output. The Mac owner refresh credential stays in the
private file described under [Owner devices](#owner-devices).
Linux machine keys are owned by the trusted host UID with equivalent private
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

### Legacy receipt linkage

A private continuity verifier signs the destination release and incarnation,
legacy snapshot and incarnation, exact legacy principal, intended destination
principal and a short expiry. The current owner device or host attestation key
signs acceptance of the same statement. The importer checks current issuer
and key generation while holding the admission fence. Worker linkage also
requires the canonical historical session to match the verified provider,
native installation, conversation and subagent, with a newer authorization
generation and a current project and workspace grant. Concurrent or conflicting
alias bindings require reconciliation when their receipt IDs overlap.

The link grants access to the matched historical command namespace through
ordinary scoped authorization. It creates no token, grant, claim, provider
dispatch or verified owner provenance. The original accepted UUID remains
reserved when proof is absent.
