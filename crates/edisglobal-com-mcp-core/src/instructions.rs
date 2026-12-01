//! Инструкции агенту: что умеет сервер и как им пользоваться.

/// Текст, отдаваемый MCP-клиенту в instructions сервера.
pub const SERVER_INSTRUCTIONS: &str = "\
MCP server for the EDIS Global hosting cabinet (edisglobal.com). The cabinet has two \
APIs, both covered by this server: the Management API (KVM VPS power, OS images and \
ISOs, reinstall, traffic pool, VNC, reverse DNS, webhooks) and the Order API (account \
services, plans, locations, balance, ordering).

Toolsets:
- `power`: VPS power state, on, off, hard and soft reset;
- `install`: OS images and ISOs, reinstall (wipes data), disk replacement via \
an uploaded qcow2, mount/unmount ISO, custom ISO;
- `vps`: details, CPU and traffic usage, console screenshot, hardware config;
- `traffic`: global traffic pool size, hydration log, auto-hydration, traffic assignment;
- `dns`: reverse DNS (PTR) records;
- `settings`: VNC access and traffic webhooks;
- `order`: account services, plans, locations, billing cycles, payment methods, \
balance; ordering, upgrade, cancel and standard IP change;
- `looking-glass`: public network diagnostics from EDIS nodes (quick ping, TCP \
port check, MTR, traceroute); no authentication, works on any access level.

Notes for the agent:
- The server runs read-only by default. Write and destructive tools appear only \
when the profile access level is raised; missing tools are a sign the level is \
too low, not a malfunction.
- Destructive tools (`kvm-reinstall`, `kvm-replace-disk`, `ptr-delete`, \
`hooks-delete`, `order-create`, `order-upgrade`, `order-cancel`, \
`order-ip-change`) require `confirm: true` in the arguments. Without \
it nothing is executed: ask the user before confirming. EDIS has no sandbox: \
`order-create`, `order-upgrade`, `order-cancel` and `order-ip-change` create or \
change real orders, invoices and live services.
- Every `kvm-*` and `ptr-*` tool needs `kvm_id` — take it from `order-services` \
(the `kvm_id` field). The session is opened automatically and re-authenticated \
when it expires; `api_host` is resolved client-side.
- `lg-*` tools run from a Looking Glass node: pass `node` (a hostname from \
`lg-locations`; default node is used when omitted). They are read-only and \
free of credentials.
- IP arguments of `ptr-*` tools are JSON-encoded: an array for get and delete, \
an object mapping IPs to hostnames for set.
- `order-*` tools take no credentials: the server injects them from the profile.
- Power actions change the VPS state immediately: confirm the intent with the \
user before resetting or powering off a server.
- Errors are returned as `isError` results without credentials; a rejected login \
means the credentials in `edisglobal-com-mcp ui` should be re-entered.
";
