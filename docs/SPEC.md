# astro-api SPEC

## Deployment and routes

Deploy the `astro-api` Pod in the `astro-router` namespace. User requests arrive through the HTTPS ingress. Select the upstream internal Service for the registered `server_id`.

| External request | Internal destination | Permission |
| --- | --- | --- |
| `GET /api/me` | `astro-api` caller discovery | Valid bearer credential |
| `POST /api/servers` | `astro-api` starts a provisioning operation through the Kubernetes API | Cluster-level `servers:create` |
| `GET /api/{server}/status` · `/players` · `/saves` | The selected `astro-checker` read API | View the server |
| `POST /api/{server}/start` · `/stop` | The `astro-router control` server lifecycle API | Operate the server |
| `GET /api/{server}/ip-acl` · `POST /api/{server}/ip-acl/entries` · `DELETE /api/{server}/ip-acl/entries/{entry_id}` · `PUT /api/{server}/ip-acl/mode` | The `astro-router control` static UDP source policy API | Operate the server |
| `POST /api/{server}/actions` | The selected `astro-checker` game command API | Operate the server |
| `GET /api/{server}/operations/{id}` | Operation lookup in `astro-api`, the router controller, or the checker | Verify operation scope and apply the owner's read permission |

The public operation ID is an owner prefix and a canonical lowercase UUID. The prefix is `checker-`, `router-` or `api-`. Preserve the user, server, and request type scope when handling or forwarding `Idempotency-Key`. Use verified identity and role information to determine permissions and ignore arbitrary user or role claims in request headers. The API accepts bearer credentials only. Add CSRF validation before introducing cookie sessions.

Distinguish `401` for unauthenticated requests, `403` for denied access, `404` for unregistered servers or operations, and `503` for upstream failures. Start and stop on a dynamically provisioned server return `404` when the caller has no grant for it. Validate the target server ID, allowed HTTP method, and path. Accept upstream URLs and Compose paths only from configuration. Verify the identity and permissions of internal checker callers as well.

### Public compatibility for 1.x

The [v0.3.0 OpenAPI document](https://github.com/astroneer-cluster/astro-api/blob/v0.3.0/docs/openapi.yaml) is the starting point for the 1.x static management contract. The [current schema](openapi.yaml) makes existing response headers and error bodies explicit. For each documented method and path, keep the bearer requirement, grants, accepted inputs, response codes, field types, nullability, required fields and operation ID prefixes. Use `Cache-Control: no-store` on every response and `WWW-Authenticate: Bearer` on 401. Errors return only a JSON `code`. New and replayed submissions use a relative `Location` for the same server and operation. Lookups return 200 even for failed operations. A foreign operation remains indistinguishable from a missing operation.

The 1.x contract covers caller discovery, static server status, players, saves, actions, lifecycle, checker and router operation lookups, and all four static UDP policy routes. The optional provisioning intake, `api-` operation results, dynamic server lifecycle and provisioning workers remain experimental. Keep the existing discovery fields, including preassigned grants and `cluster_permissions`, even with intake disabled. Private service routes and the checker's Unix socket have separate contracts.

[astroctl](https://github.com/astroneer-cluster/astroneeer-cluster/blob/main/cli/src/contract.ts) and management clients can ignore new optional fields on open response objects. Older checker responses may omit `fps_history` and `last_saved_at`. Keep strict [policy objects](https://github.com/astroneer-cluster/astroneeer-cluster/blob/main/cli/src/acl-policy.ts), caller discovery and error objects closed. Before changing one of these, coordinate with the cluster owner, publish a versioned opt-in contract alongside the old one, test both client generations and document migration before retiring the old contract in a major version.

Run `python3 tests/openapi.py` with PyYAML, jsonschema and Rust installed in a checkout containing the v0.3.0 commit. CI compares the documented routes and shapes with that baseline and checks real API responses from the local mTLS fixtures against the current schemas. The regression examples reject a missing route, changed permission, removed field and newly required field, and accept a new optional field on an open object. The checks use synthetic credentials and no live cluster.

### Authenticated caller discovery

Use `GET /api/me` over the management HTTPS ingress to verify an operator-provisioned bearer credential. The gateway authenticates exactly one `Authorization` header and derives the response from the verified caller. Caller-provided identity, permission and target headers have no effect.

```json
{
  "actor": "operator",
  "cluster_permissions": ["servers:create"],
  "servers": {"factory": "operate", "second": "view"}
}
```

Return `200` with these three fields. Use `[]` when the caller lacks the create grant and `{}` when the caller has no server grants. The map includes grants preassigned to future servers. Provisioning availability, server registration and game readiness are determined by their respective routes. Caller discovery uses the gateway's local credential configuration and makes zero requests to Kubernetes, the checker or router.

Missing, duplicate and invalid credentials return `401` with `WWW-Authenticate: Bearer` and `{"code":"unauthenticated"}`. Unsupported methods return `405` with `Allow: GET`. All responses carry `Cache-Control: no-store`. Each management request checks its own required grant. [OpenAPI reference](openapi.yaml)

### Lifecycle gateway

Enable router integration with the optional `router_control` configuration object. Supply `url` as a private HTTPS origin such as `https://astro-router-control.astro-router.svc:8443`. Supply `tls` with absolute paths to `ca_file`, `cert_file`, and `key_file` for the dedicated router control CA and client identity. Use independent trust for the router and checker connections. Omitting `router_control` keeps checker management usable and returns `503` for otherwise authorized lifecycle requests.

For `POST /api/{server}/start` and `POST /api/{server}/stop`, require an operate grant, an empty body, and one `Idempotency-Key` of 1 to 128 visible ASCII characters without spaces. Reject a body or an invalid key with `400`. Send the corresponding request to `/servers/{server}/start` or `/servers/{server}/stop` using the verified actor, permission and server headers, and the validated key. An unavailable checker does not affect lifecycle forwarding. Use a three-second deadline, 64 KiB response limit, dedicated client identity, fixed internal path, and no redirects, proxies or automatic retries.

Verify that a successful router response has the expected server, action and canonical `router-<uuid>` operation ID. Return `202` for new or active work, `200` for a terminal replay, and a relative public `Location`. Send authorized router operation lookups with the full owner-prefixed ID to the control API. On lookup, verify both the returned server and operation ID. Apply current view permission and preserve the router's original-actor or joined-actor rule. Return `404` for an invalid, absent, unauthorized or foreign reference, `409` when the lifecycle transition conflicts with current work or maintenance, and `503` for an unavailable backend or malformed response. Expose only the documented fields and stable reason codes.

A dynamic lifecycle operation that fails because a bound claim no longer matches its recorded ownership has the stable reason `resource_conflict`. Operation lookup returns the recorded failed operation with `200`.

### Static UDP source policy

The [four HTTPS routes](openapi.yaml) manage the game listener even while the world is stopped. They require compatible [router control](https://github.com/astroneer-cluster/astro-router/issues/42) and follow the [integrated contract](https://github.com/astroneer-cluster/astroneeer-cluster/blob/main/docs/SPEC.md#ip-acl-management). The player whitelist and HTTPS management permissions are independent.

Authenticate exactly one bearer credential before resolving the path against the static registry. Require the selected server's `operate` grant for every request, including the address list. A dynamic registration or a preassigned grant alone cannot supply a static target. Reject query strings and public `X-Astro-Actor`, `X-Astro-Permission` or `X-Astro-Server-Id` headers. Send the verified actor, `operate` and the registered server ID in those headers over the lifecycle gateway's private mTLS connection. Use the same deadline, response limit and redirect, proxy and retry restrictions. Construct the internal path by replacing `/api/{server}` with `/servers/{server}` on the configured router origin. Forward only validated inputs. These routes require no checker, Kubernetes or game connection.

| Method and suffix under `/api/{server}/ip-acl` | Request |
| --- | --- |
| `GET` | Empty body. Read the current policy and application status. |
| `POST /entries` | JSON object with `cidr` and optional `expires_at`. |
| `DELETE /entries/{entry_id}` | Empty body. Use a canonical lowercase hyphenated UUID from this server's list. |
| `PUT /mode` | JSON object with `mode` equal to `open` or `allowlist`. |

Use `application/json` with optional UTF-8 charset for JSON requests. Reject unknown or repeated fields and bodies over 4096 bytes. Accept four decimal IPv4 octets without leading zeros, optionally followed by a decimal prefix from 1 through 32 without leading zeros. A bare address means `/32`. Mask host bits and return canonical network CIDRs. Reject IPv6 and `/0`. Omit `expires_at` or use null for permanent access. Otherwise supply a future UTC RFC 3339 timestamp with whole seconds and a trailing `Z`. Router control checks expiry against its clock. Expired entries remain visible and count toward the limit of 256 unique CIDRs until removed.

Each mutation requires one lifecycle-format `Idempotency-Key` and one strong `If-Match` value. Build the quoted value from the current response's `binding_id` and `desired_revision`, separated by a colon. Omit ETag because acknowledgement status can change independently. Reject wildcards, weak tags and multiple values. The binding is a canonical lowercase hyphenated UUID for the listener assignment. Revisions are positive integers through 9007199254740991. Use a new key for each new intent. For an ambiguous result, retry with the same key, precondition and request. Router control checks replay before applying the revision precondition or checking for expired or removed entries. It retains up to 512 accepted requests per binding for 24 hours, scoped to the actor and key. An exact replay of the normalized request returns the current status at its resulting revision without a second edit. A superseded result returns `412`. A different request using the same key returns `409`. A same-mode update records the request without advancing the revision.

For example, add a source to the existing allowlist at revision 6.

```http
POST /api/factory/ip-acl/entries HTTP/1.1
Host: astro.example.test
Authorization: Bearer <token>
Content-Type: application/json
Idempotency-Key: fixture-add
If-Match: "11111111-1111-4111-8111-111111111111:6"

{"cidr":"203.0.113.7"}
```

An accepted change awaiting relay acknowledgement returns `202`.

```json
{
  "server_id": "factory",
  "binding_id": "11111111-1111-4111-8111-111111111111",
  "listener_port": 8777,
  "mode": "allowlist",
  "entries": [
    {"entry_id": "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa", "cidr": "203.0.113.7/32", "expires_at": null}
  ],
  "desired_revision": 7,
  "applied_revision": null,
  "status": "pending"
}
```

Return `200` for a successful read. For mutations return `200` only for `applied` and `202` for `pending` or `failed`. Poll the same GET route. Only `applied` with equal revisions confirms relay acknowledgement of the desired policy. Use null for `applied_revision` while pending or failed. An empty allowlist denies game UDP. For unsupported paths such as Playit or legacy listeners without managed policies, return `200` on GET with `status` set to `unsupported`, the registered listener port, empty entries and null binding, mode and revisions. Reject writes to those paths.

Validate the router's status, server ID, listener port, binding, revisions, mode and entry list before returning the documented fields. Check that a mutation returns the requested binding and advances the precondition revision by one, allowing an unchanged revision for a same-mode update. Verify that an added CIDR and expiry are present, a removed entry is absent and a mode change matches the requested mode. Treat mismatched or malformed upstream results as unavailable. Use `Cache-Control: no-store` for every response. Keep source addresses, credentials, keys and raw upstream errors out of logs and metrics. Return errors as a JSON object containing only `code`.

| HTTP status | Code and condition |
| --- | --- |
| `400` | `invalid_acl_request` for malformed input or `invalid_idempotency_key` for a missing, duplicate or invalid key. |
| `401` | `unauthenticated` with a bearer challenge. |
| `403` | `forbidden` for insufficient server grants. |
| `404` | `not_found` for an unknown static server or missing entry. |
| `405` | `method_not_allowed` with the route's allowed method. |
| `409` | `idempotency_conflict` for a different request with a retained key, `acl_conflict` for duplicate CIDRs or a full list, or `acl_unsupported` for an unsupported write. |
| `412` | `stale_revision` for an obsolete binding or revision, including a superseded replay. |
| `413` | `payload_too_large` for an oversized body. |
| `428` | `precondition_required` for a missing `If-Match`. |
| `503` | `upstream_unavailable` for absent router configuration, unavailable storage, exhausted replay capacity, transport failure or invalid control responses. |

Exercise all four paths against two static servers and an mTLS router fixture. Verify zero upstream calls for missing or duplicate credentials, viewer access, another server's operator, forged delegation and malformed inputs. Test normalized CIDRs, expired entries, stale and conflicting writes, lost responses, unsupported paths, and pending, failed and acknowledged policies. Verify a stopped game's policy remains editable and wrong-server, oversized and unavailable responses expose no policy data. Check the same request and response examples against the integrated fixture and OpenAPI schema.

### Configuration and status

Start `astro-api serve --config /etc/astro-api/config.json` on the private listener behind the HTTPS ingress. Use the lowercase DNS-label server ID rules below, including the reserved name `servers`.

The deployment provides a private `listen` address such as `0.0.0.0:8080`, `checker_tls` with `ca_file`, `cert_file`, and `key_file`, a `servers` list of `{ "id": "factory", "checker_url": "https://factory-checker.astro-servers.svc:8444" }`, and a `callers` list of `{ "id": "operator", "token_file": "/etc/astro-api/tokens/operator", "permissions": { "factory": "operate" } }`. Use HTTPS origins for `checker_url` and absolute paths for the mounted TLS and credential files. Use unique server IDs, caller IDs and credentials. `view` permits status queries and `operate` includes `view`. An omitted server grant denies access.

Within each caller's `permissions` object, each decoded server ID must occur exactly once if granted. Reject a repeated key before binding the listener, even when the grants agree or the JSON spellings differ only by escapes. Report an invalid configuration without echoing the input. Different callers can hold grants for the same server. With provisioning configured, a caller can also hold a grant for a future server.

Authenticate a single `Authorization: Bearer <token>` header. The operator provisions each token with at least 256 bits of randomness and mounts it into the Pod using a Secret. Token files contain 32 to 256 ASCII bearer-token characters with an optional final newline. Never accept caller or permission headers from the public request. Load and validate configuration and credentials at startup. Roll the Pod to apply credential or grant changes.

Send an mTLS request to `/status` on the registered checker's management listener. Verify its TLS certificate using the configured checker CA and present the API's dedicated client certificate. Send the verified caller ID as `X-Astro-Actor`, the registered grant as `X-Astro-Permission`, and the server ID as `X-Astro-Server-Id`. A caller ID has 1 to 128 characters from `A-Z`, `a-z`, `0-9`, `.`, `_`, `:`, `@`, and `-`. Construct the request from configuration and authorization context. Use a three-second deadline and a 64 KiB body limit. Disable redirects and proxy discovery.

Use the checker's `Status` JSON schema in the [OpenAPI reference](openapi.yaml), including the local observation, world, and separate external connectivity state. Validate the response and its server ID. Preserve the documented fields and omit unrecognized fields. An invalid, oversized or unavailable upstream response returns a generic `503`. Authenticate before checking registration and grants. Return `401` with a bearer challenge for a missing or invalid credential, `404` for an unknown server and `403` for a known server with no grant. Status and error responses use `Cache-Control: no-store`.

Pass through `fps_history` and `last_saved_at` of the checker. Both are absent with checker v0.1.0. The history covers 3600 seconds with at most 12 recent occupied samples. Expose only typed fields. An invalid history returns `503`.

### Checker reads and game actions

Resolve checker reads, game actions, and checker operation lookups against the static registry first. For a dynamic server, read and validate its live, nondeleting `AstroneerServer` registration before checking the caller's explicit per-server grant. Once the registration records `resourcesPrepared=true`, resolve its checker at `https://{server}-checker.astro-servers.svc:8444` using the validated server ID. The create capability and registration creator identity grant access to provisioning operations only. An absent or deleting registration returns `404`. A registry read failure, invalid registration, unprepared workload or unavailable checker returns `503`. A registered server without the required grant returns `403` for reads and actions. Operation lookup hides insufficient permission with `404`. An authorized caller can inspect a prepared checker while the create operation is still in progress.

Route `GET /api/{server}/players` and `GET /api/{server}/saves` to the corresponding checker routes with the server's `view` or `operate` grant. Project only the documented player and save fields. Bound those response bodies to 512 KiB. Use the existing status timeout and a 64 KiB response limit for status and operations. Disable redirects and automatic upstream retry for management calls.

Require the `operate` grant and exactly one `Idempotency-Key` header of 1 to 128 visible ASCII characters without spaces on `POST /api/{server}/actions`. For a dynamic server, verify successful provisioning before forwarding any action. Return `409 provisioning_incomplete` while provisioning is pending, running or failed. The gate follows the per-server permission check and applies only to action submissions. Accept only the JSON action schemas from the OpenAPI reference and enforce a 4096-byte request limit. Reject invalid input with `400` and oversized input with `413`. Send only the typed action and the verified actor, grant, server ID and idempotency key. The checker validates game arguments and persists execution. Map its known idempotency conflict to `409` and unavailable results to `503` without relaying internal errors. Return `202` for accepted work and `200` for an identical replay as reported by the checker.

Construct the public operation ID as `checker-<uuid>` using the checker's canonical lowercase hyphenated UUID. Include `server_id`, `operation_id` and `state` in the acceptance and replay body. Set a relative `Location` to `/api/{server}/operations/{id}`. For lookup, resolve a single owner from the public ID and pass the bare UUID to the registered checker's `/operations/{id}`. Require current view on the server and the original submitting actor. Return `404` for an invalid, absent, foreign or unauthorized reference. `router-<uuid>` identifies a lifecycle operation and `api-<uuid>` a provisioning operation. Verify the returned UUID equals the requested UUID. Lookup adds `action`, `updated_at` and a nullable reason code. Filter internal or unrecognized reason values. These responses and errors use `Cache-Control: no-store`.

## Dynamic server provisioning

The K3s provisioning API accepts a JSON object containing only `server_id`. Use a lowercase DNS label of 1–40 characters that starts with a letter and ends with an alphanumeric character. Allow hyphens internally. The ID is immutable, cluster-unique across existing and dynamically provisioned servers, and excludes the reserved name `servers`. Require an `Idempotency-Key` of 1–128 visible ASCII characters with no spaces on every create request.

```http
POST /api/servers
Content-Type: application/json
Idempotency-Key: create-factory-001

{"server_id":"factory"}
```

Create the namespaced `AstroneerServer` record in `astro-servers` before returning an accepted operation. Store the initiating identity, the idempotency key fingerprint, the immutable request, the `api-<UUID>` operation ID, and the operation's status. Kubernetes enforces uniqueness by server ID. After a conflict or ambiguous API response, look up that record and compare the stored identity and request fingerprint. The same authenticated caller, server ID, and key with the same request replays the recorded operation. An existing server or operation owned by another request returns a generic conflict. Keep the idempotency and operation records for the lifetime of the server registration.

### Durable intake integration

Enable the intake through an optional `provisioning` configuration object with the approved `template_revision`. Assign the `servers:create` capability through the caller's `cluster_permissions` list. Use the Kubernetes API's projected CA and rotating ServiceAccount token. The shipped provisioning overlays set `allow_new_registrations`, `reserve_endpoints` and `reconcile_servers` to false. The other profiles omit `provisioning`. Keep it off until the checks in [cluster #8](https://github.com/astroneer-cluster/astroneeer-cluster/issues/8) pass.

`provisioning.allow_new_registrations` defaults to true when this configuration object is present. Set it to false to pause new registrations. A new request then returns `503`. The API can still replay an existing request without writes and report its operation through the existing lookup route.

Use the [AstroneerServer v1alpha1 contract](https://github.com/astroneer-cluster/astroneeer-cluster/blob/main/docs/SPEC.md#astroneerserver-v1alpha1). Read or create only namespaced registrations. Verify the returned namespace, name, registration UID, immutable request fields and operation ID before returning a success response. Project a newly accepted record with no status as pending at `reserve_endpoint`. A retry reuses the stored template revision and original reference even after deployment changes. A read endpoint resolves the named registration independently of the checker or router. It grants access only to the creator with current create permission or a caller holding view on the target server. A preassigned grant to a valid server ID never creates a registration or upstream.

The intake fixture must exercise an unknown or legacy server ID, malformed requests, missing and duplicate idempotency headers, insufficient cluster permission, same-request contention, different-actor conflicts, and a persisted create whose response was lost. Restart the API between the original receipt and lookup. Verify the creator can poll before the checker exists, an explicitly granted viewer can poll, and lookup for the wrong server or operation returns `404`. Verify privileged lifecycle submits for a still-provisioning registration return `409` without calling the router. Confirm that no Secret, key digest, internal operation detail or raw Kubernetes response is returned.

| Create response | Meaning |
| --- | --- |
| `202 Accepted` | A new operation was recorded or a matching operation is still active. |
| `200 OK` | A matching operation has reached `succeeded` or `failed`. |
| `400 Bad Request` | Malformed JSON, unknown fields, an invalid server ID, or a missing or invalid idempotency key. |
| `401 Unauthorized` · `403 Forbidden` | Authentication or the check of the create permission failed. |
| `409 Conflict` | The server ID already belongs to another request or an existing registration. |
| `503 Service Unavailable` | A transient error prevented the API from confirming durable acceptance. Retry with the original key and payload. |

The `202` and `200` create responses return the operation and use `Location: /api/{server}/operations/{id}`. For an `api-<UUID>` ID, authorize the lookup using the original creator's current `servers:create` permission or the caller's per-server view permission. Resolve the operation using both the server ID and operation ID. An operation belonging to a different server returns `404`. The authorized lookup returns `200` and the current operation even before the game Pod or checker Service exists.

Include `server_id`, `operation_id`, `state` and `stage`. Report `pending` when the request is durably accepted, `running` during reconciliation, and `succeeded` or `failed` when the operation ends. Include `endpoint` once reserved, with `ipv4` and a numeric UDP `port` between 1 and 65535. Version 1 assignments retain port 8777. Include `error.code` on failure and omit credentials and raw Kubernetes errors. Report external game join verification in `external_join`, which starts as `unverified`.

```http
HTTP/1.1 202 Accepted
Content-Type: application/json
Location: /api/factory/operations/api-550e8400-e29b-41d4-a716-446655440000

{
  "server_id": "factory",
  "operation_id": "api-550e8400-e29b-41d4-a716-446655440000",
  "state": "pending",
  "stage": "reserve_endpoint",
  "external_join": "unverified"
}
```

### Provisioning stages

| Stage | Required result |
| --- | --- |
| `reserve_endpoint` | Reserve a preconfigured ingress IPv4/UDP endpoint and its relay listener slot. The first full profile reuses an allocated Playit UDP port at every hop. Direct v1 uses `8777/UDP`. The API updates the precreated `astro-route-reservations` ConfigMap using a `resourceVersion` check so concurrent replicas cannot assign the same slot twice. |
| `prepare_resources` | Apply the approved cluster template for a StatefulSet at zero replicas, a headless Service, an internal game UDP Service, a checker ClusterIP Service, and per-server configuration and persistent storage. The StatefulSet template contains the game and checker containers. |
| `install_route` | Wait for `GET /servers/{id}` on the router controller to report `route.state=installed` for the expected `route.revision`. The route maps the reserved relay slot to that server's game Service. |
| `start_server` | Request `POST /servers/{id}/start` on the router controller with the installed `route_revision` in the JSON request and a stable idempotency key derived from the create operation. Poll the router operation and complete provisioning after the router confirms the expected route and fresh readiness from the current Pod's checker. |

#### Endpoint reservation

Read and validate the named ConfigMap according to the [shared inventory v1 contract](https://github.com/astroneer-cluster/astroneeer-cluster/blob/main/docs/SPEC.md#endpoint-reservation-inventory-v1). Supply the server ID and UID from a verified registration and the remaining time from its durable operation deadline. Return the original binding for a matching owner, even when the pool is full. Otherwise acquire the lowest free slot with a conditional update and preserve unrelated ConfigMap data. After an update conflict or an uncertain reply, reread the inventory before attempting another write. Malformed or unavailable inventory never counts as exhausted capacity.

Accept the shared [inventory v2 contract](https://github.com/astroneer-cluster/astroneeer-cluster/blob/main/docs/design/playit-endpoint-v2.md). Validate unique public IPv4 and port pairs, listeners, origins, Playit tunnel IDs, and registration owners. Require one UDP port across the Playit public endpoint, origin Service, relay listener, game Service, game Pod, and advertised endpoint. Calculate the route revision for the inventory version using the shared fixture. Return a confirmed binding for a matching server ID and UID before attempting allocation. Report an ownership conflict for a conflicting server ID or UID.

Publish the approved Playit slot IDs in `provisioning.playit_slots` after the approved inventory migration and router compatibility checks. A missing or empty list keeps v2 allocation disabled. A nonempty list restricts new allocation to v2 when the reservation worker is enabled. Every configured ID must identify a Playit slot in the inventory. Choose the lexicographically first free approved slot, write its owner using the existing ConfigMap resourceVersion check, and reread it before confirming. Report `no_ingress_slot` only when all approved slots are occupied in a validated inventory. With an empty list, existing v1 conditional allocation remains compatible.

For full Direct v1 provisioning, specify the approved `provisioning.direct_slots` instead of `playit_slots`. A nonempty `direct_slots` list requires v1 inventory and restricts new allocation to the configured IDs, which must all exist in the inventory. Before making a new claim, reject an approved pool with unspecified, loopback, multicast or limited broadcast IPv4 addresses without writing the inventory. Keep confirmed ownership on retry, including when the approved pool is full. Use the same versioned write and confirmation as Playit. Supply at most one nonempty provider list. With both lists empty, the reservation-only worker retains its legacy behavior.

The reconciliation worker calls the reservation component with its scoped ServiceAccount. It persists the confirmed endpoint and route revision in the registration before proceeding and resolves the template and existing resources from the same registration UID.

Run reconciliation outside the HTTP request. Persist progress in the server record and use stable resource names and ownership checks so API replicas can resume an interrupted operation safely. A bounded terminal failure preserves the registration, endpoint reservation, and any created volumes and resources for operator diagnosis. Public start or stop requests return `409` while provisioning is active. A failed provisioning operation requires operator recovery before the server enters normal lifecycle management. Deletion, slot release, and public provisioning retry are outside this contract.

Bind the `astro-api` ServiceAccount in `astro-router` to a namespaced Role in `astro-servers`. Limit workload creation to the approved template through admission policy. Use cluster-managed configuration for images, ServiceAccounts, volumes, ports, namespaces, and Secret references. Do not expose those settings in the public request. The router controller owns changes to `statefulsets/scale` after initial resource creation. [Integrated provisioning contract](https://github.com/astroneer-cluster/astroneeer-cluster/blob/main/docs/SPEC.md#dynamic-server-provisioning)

#### Reservation worker

The optional provisioning field `reserve_endpoints` starts the background worker. It defaults to false. Without `reconcile_servers`, the worker only reserves endpoints. When enabled, its ServiceAccount needs namespaced registration list and status patch permissions as well as the named reservations ConfigMap permissions. HTTP acceptance and lookup use the existing durable intake and do not perform worker actions.

The worker polls paginated namespaced registrations. It processes a current, nondeleting registration only when its validated identity includes a UID and resource version. Before any slot reservation for a registration with no status, the worker conditionally records running at reserve_endpoint with a deadline fifteen minutes from the first recorded observation. Competing replicas reread the stored deadline on conflict. Each reservation attempt is bounded by the remaining deadline and a three-second retry window. A transient or ambiguous result is retried from a fresh read, using the same registration UID. The worker never changes a slot that belongs to another registration.

On confirmed reservation the worker conditionally publishes the matching public endpoint and route revision at prepare_resources. It keeps resourcesPrepared false and externalJoin unverified. It reports resource_conflict or no_ingress_slot when those outcomes are confirmed. After expiry, it reads the inventory without allocating and records provisioning_timeout with any matching durable endpoint and revision. An unavailable confirmation leaves status unchanged so the worker can check again. A terminal reservation timeout without an endpoint or revision stays eligible for a read-only check. That check can attach a later confirmed assignment for the same UID while preserving the failure, deadline and stage. An absent assignment causes no status update. It uses JSON Patch test operations for the registration UID and current resourceVersion before replacing the status through its subresource. Failed or ambiguous status updates are followed by a fresh list observation. The background task exits when the API shuts down. With `reconcile_servers`, the same worker continues with the later stages.

Keep registration deletion outside the worker's permissions. Before enabling the worker, enforce an operator deletion fence. Quiesce reservation and provisioning writers before an operator deletes or retires a registration. A slot for a deleted UID remains owned until the separate orphan recovery or drain procedure verifies its route and workload state. A new object with the same name cannot claim that slot or receive the stale registration's status.

#### Resource preparation

`provisioning.reconcile_servers` defaults to false. Enable it only with `reserve_endpoints`, a nonempty `playit_slots` or `direct_slots` list, `router_control`, and an absolute `template_file` path. The mounted template bundle contains a `revision` and ordered `resources`: the server ConfigMap, headless Pod Service, game Service, checker Service and zero-replica StatefulSet. Resolve the bundle by the revision recorded on the registration. Until multiple revisions can be loaded together, drain active operations before rotating the mounted bundle. The API substitutes only `${SERVER_ID}`, `${UID}`, `${IPV4}` and `${PORT_TEXT}` in JSON strings. A complete `${PORT}` string becomes the integer public and Pod port. A complete `${GAME_SERVICE_PORT}` string becomes the integer `gameServicePort` from the assignment. Direct v1 uses `8777/UDP` for the public endpoint and game Pod even when the private game Service uses another port. The API checks the resulting resource kinds, names, identity labels and namespace, and fail-closed cluster admission enforces the full approved workload policy.

Confirm the same owner, ingress provider, public endpoint and route revision from the inventory before preparing. Check any `saved-{id}-0` claim for the current registration labels, live identity, expected storage class and specification. A missing claim is expected before first scale. Create or reread each named object, use a matching returned specification and UID labels as evidence, and report `resource_conflict` for unowned or differing objects. A create denial reports `admission_denied`. Reconcile partial progress by reading the same names. The API has no update, delete, scale or Secret access. Read the issuer's `{id}-checker-ready` ConfigMap and verify `registrationUid`, `secretName`, `dnsName` and the certificate `notAfter` before publishing `running/install_route` and `resourcesPrepared=true` together on `/status`. Temporary reads or pending certificate issuance retry within the original deadline.

#### Route installation and first start

Reconfirm the same assignment before advancing either stage. The worker calls router control over configured private mTLS using the dedicated `astro-provisioner` actor and `operate` delegation. That actor is reserved from public credentials. `GET /servers/{id}` must identify the same server and registration UID and report `route.state=installed` with the expected revision before advancing to `running/start_server`. A rejected or inconsistent revision maps to `route_rejected`. Configuration, transport or partial route acknowledgement that has yet to converge retries within the persisted deadline.

Before submitting first start, recheck the installed route and issued certificate marker. Send only `{"route_revision":"<revision>"}` and the deterministic `Idempotency-Key: provision-start:<api-operation-id>`. Verify the router receipt identifies the server, registration UID, route revision and start operation. An ambiguous response repeats that exact request. Write its canonical `router-<UUID>` as the internal `startupOperationId` in status. Continue with `GET /operations/{id}` once the ID is durable, and never request a replacement start for a missing or failed stored operation. Map confirmed router conflict, rejection and timeout to the same stable failure codes. Router control owns conditional scale and claim identity.

After a successful router operation, retrieve fresh server status again. Require `observed_state=ready`, the current Pod and claim UIDs, checker `checked_at` later than `game_started_at`, and the same installed route and registration. Only then write `succeeded/start_server`, preserving the original operation, revision and deadline. Public operation lookup retains its existing shape and `external_join=unverified`. Status or completion write ambiguity is resolved by rereading the registration and continuing with its persisted stage and operation ID.

## Source boundaries and verification

The `domain` defines server IDs, permissions, operations, reservations and status. The `application` selects the destination and runs provisioning intake, reservation and reconciliation. The `adapters` hold Axum, bearer authentication, internal HTTPS and the Kubernetes client. Tests with mock checkers verify isolation between servers, authentication failures and forwarding. Provisioning tests must cover concurrent creation, replay after an ambiguous Kubernetes response, endpoint exhaustion, resume after API restart, and lookup without a checker. Verify in an isolated cluster that the API ServiceAccount can create only the approved resources and that the router controller scales the intended StatefulSet.

## Image publication

Publish `ghcr.io/astroneer-cluster/astro-api` through GitHub Actions from this repository. Pull requests to main and pushes to main run Rust checks and native Linux amd64 and arm64 image builds without publishing. Run the container's `--help` entry point and check the service identity.

A version tag such as `v0.1.0` on reviewed main history publishes that tag after both smoke tests and Rust checks pass. A manual build on main may publish `sha-<full commit>` for an image-only request. Verify the index digest, both platforms and their source revisions. Preserve existing version tags on retry and fail on conflicts or indeterminate registry errors. Report anonymous pull access separately.

For a release, publish English GitHub Release notes after image verification. Include operator-facing changes, tagged and digest-pinned pulls, source and verification links, and remaining limitations. Resume partial releases without duplicating or overwriting published artifacts. Publication does not deploy workloads.
