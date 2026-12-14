// Dev-only stand-in for the Tauri IPC so the page can be reviewed in a plain
// browser (`pnpm dev`, then open /?mock). Never bundled into a release: main.ts
// imports it under `import.meta.env.DEV` only.

import type { AgentView, AuditView, PairingRequestView, ServerStatus, SpaceView } from "./ipc";

const now = Date.now();
const iso = (offsetMs: number) => new Date(now + offsetMs).toISOString();

export function installMock(): void {
  const spaces: SpaceView[] = [
    { id: "01JF0000000000000000000HOME", name: "Home", slug: "home", read_only: false },
    { id: "01JF0000000000000000000WORK", name: "Work", slug: "work", read_only: false },
    { id: "01JF000000000000000000FUTUR", name: "Archive", slug: "archive", read_only: true },
  ];
  const status: ServerStatus = {
    url: new URLSearchParams(location.search).has("observer") ? null : "http://127.0.0.1:47123/mcp",
    paused: false,
    profile: "Personal",
  };
  const agents: AgentView[] = [
    {
      id: "01JF00000000000000000AGENT1",
      name: "Claude Code",
      instance: "laptop",
      client_hint: "Claude Code 2.1",
      created: iso(-86_400_000 * 3),
      last_used: iso(-120_000),
      revoked_at: null,
      grants: [
        { space_id: spaces[0].id, level: "write" },
        { space_id: spaces[1].id, level: "propose" },
      ],
    },
    {
      id: "01JF00000000000000000AGENT2",
      name: "Scout",
      instance: null,
      client_hint: null,
      created: iso(-86_400_000 * 9),
      last_used: null,
      revoked_at: iso(-3_600_000),
      grants: [],
    },
  ];
  const flood = new URLSearchParams(location.search).has("flood");
  const requests: PairingRequestView[] = Array.from({ length: flood ? 12 : 1 }, (_, n) => ({
    id: `req-${n}`,
    name: flood ? `Impostor ${n + 1}` : "Claude Code",
    instance: n % 2 === 0 ? "desk" : null,
    client_hint: n % 3 === 0 ? "Claude Code 2.1 on Windows" : null,
    created: iso(-n * 15_000),
    expires: iso(600_000 - n * 15_000),
    state: "pending",
  }));
  const audit: AuditView[] = [
    { at: iso(-60_000), agent: agents[0].id, tool: "delete_items", code: "CONFIRM_REQUIRED", space: spaces[0].id, path: null, count: 2 },
    { at: iso(-900_000), agent: null, tool: null, code: "401", space: null, path: null, count: 7 },
  ];
  let counter = 0;
  const invoke = async <T>(command: string, args: Record<string, unknown> = {}): Promise<T> => {
    const refuse = () => {
      if (status.url === null) {
        throw { code: "DISABLED", message: "another Mr. Lister window owns agent connections" };
      }
    };
    switch (command) {
      case "server_status":
        return status as T;
      case "spaces_list":
        return spaces as T;
      case "agents_list":
        return agents as T;
      case "pairing_requests_list":
        // A late arrival, so polling has something to reconcile against.
        if (new URLSearchParams(location.search).has("late") && counter++ === 2) {
          requests.push({ id: "req-late", name: "Late Agent", instance: null, client_hint: null, created: iso(0), expires: iso(600_000), state: "pending" });
        }
        return requests as T;
      case "audit_recent":
        return audit as T;
      case "pairing_approve": {
        refuse();
        const index = requests.findIndex((request) => request.id === args.request_id);
        if (index < 0) throw { code: "PAIRING", message: "the request is unknown, denied, expired, or already completed" };
        requests[index] = { ...requests[index], state: "approved" };
        return "482913" as T;
      }
      case "pairing_deny": {
        refuse();
        const index = requests.findIndex((request) => request.id === args.request_id);
        if (index >= 0) requests.splice(index, 1);
        return undefined as T;
      }
      case "pairing_deny_all":
        refuse();
        requests.splice(0);
        return undefined as T;
      case "agent_create": {
        refuse();
        const grants = args.grants as AgentView["grants"];
        if (!args.name) throw { code: "VALIDATION", message: "name must be 1 to 64 printable characters" };
        agents.push({
          id: `01JF0000000000000000000NEW${counter++}`,
          name: String(args.name),
          instance: (args.instance as string | null) ?? null,
          client_hint: null,
          created: iso(0),
          last_used: null,
          revoked_at: null,
          grants,
        });
        return "mrl_01JF0000000000000000000NEW0_SECRETSECRETSECRETSECRETSECRETSECRETSECRETSECRETSECR" as T;
      }
      case "agent_revoke": {
        refuse();
        const agent = agents.find((entry) => entry.id === args.agent_id);
        if (agent) agent.revoked_at = iso(0);
        return undefined as T;
      }
      case "agent_set_grants": {
        refuse();
        const agent = agents.find((entry) => entry.id === args.agent_id);
        if (agent) agent.grants = args.grants as AgentView["grants"];
        return undefined as T;
      }
      case "agents_pause":
        refuse();
        status.paused = Boolean(args.paused);
        return undefined as T;
      default:
        throw { code: "INTERNAL", message: `unknown command ${command}` };
    }
  };
  window.__TAURI_INTERNALS__ = { invoke };
}
