# astro-api PRD

## Goal

Give operators and management UIs one HTTPS address for provisioning and managing multiple servers. Authenticate public requests, authorize cluster-level provisioning, and forward per-server requests to the internal checker or router control API.

| ID | Requirement | Acceptance criteria |
| --- | --- | --- |
| A-1 | Authenticate users and check per-server permissions. | Return `401` for unauthenticated requests and `403` when the user lacks permission. Handle read and management permissions separately. |
| A-2 | Select servers using the `/api/{server}/…` path. | Requests for `factory` go to its own checker without reaching the `second` checker. Resolve only registered server IDs from the path. |
| A-3 | Support server control and in-game management requests. | Requests to start a stopped server reach the router control API without a checker connection. An existing game command operation can be retrieved by ID. |
| A-4 | Provide a single public management entry point. | Accept external connections at the HTTPS entry point and keep the checker and router control APIs on the internal network. |
| A-5 | Provision a new game server from an authenticated request. | Only a caller with `servers:create` can create a server. One accepted request reserves a unique IPv4/UDP endpoint and provisions one StatefulSet with a game container, a checker container, and its own persistent world storage in `astro-servers`. The first full profile uses a preallocated Playit UDP port end to end. Direct v1 uses `8777/UDP`. |
| A-6 | Track provisioning as a durable operation. | Operators can poll the accepted operation before a checker is available. Retries and concurrent API replicas use the same operation and resources. Success requires an installed UDP route and fresh local readiness. Report external game join verification independently. |
| A-7 | Let CLI and UI users verify their credential and see their grants. | Return the authenticated actor, per-server grants and cluster creation grant from a single read. A missing, invalid or duplicate credential receives a bearer challenge. The query succeeds with a valid token when game servers are stopped. |

All requirements are implemented. The K3s management deployment uses A-1 through A-4 and A-7. Provisioning (A-5 and A-6) is optional and passed isolated single-node tests. The shipped K3s profiles keep it off until the remaining checks in [cluster #8](https://github.com/astroneer-cluster/astroneeer-cluster/issues/8) pass.
