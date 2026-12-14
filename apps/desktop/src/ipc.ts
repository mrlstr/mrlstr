// The twelve Agents page commands as typed wrappers over Tauri invoke. In a
// plain browser (screenshot review, Vite dev without Tauri) `window.__TAURI_INTERNALS__`
// is absent and callers get an "UNAVAILABLE" IpcError.

export interface IpcError {
  code: string;
  message: string;
}

export interface GrantView {
  space_id: string;
  level: string;
}

export interface AgentView {
  id: string;
  name: string;
  instance: string | null;
  client_hint: string | null;
  created: string;
  last_used: string | null;
  revoked_at: string | null;
  grants: GrantView[];
}

export interface PairingRequestView {
  id: string;
  name: string;
  instance: string | null;
  client_hint: string | null;
  created: string;
  expires: string;
  state: "pending" | "approved";
}

export interface SpaceView {
  id: string;
  name: string;
  slug: string;
  read_only: boolean;
}

export interface AuditView {
  at: string;
  agent: string | null;
  tool: string | null;
  code: string;
  space: string | null;
  path: string | null;
  count: number;
}

export interface ServerStatus {
  url: string | null;
  paused: boolean;
  profile: string;
}

type Invoke = <T>(command: string, args?: Record<string, unknown>) => Promise<T>;

declare global {
  interface Window {
    __TAURI_INTERNALS__?: { invoke: Invoke };
  }
}

export function isIpcError(value: unknown): value is IpcError {
  return (
    typeof value === "object" &&
    value !== null &&
    typeof (value as IpcError).code === "string" &&
    typeof (value as IpcError).message === "string"
  );
}

export function toIpcError(value: unknown): IpcError {
  if (isIpcError(value)) return value;
  return { code: "INTERNAL", message: value instanceof Error ? value.message : String(value) };
}

async function call<T>(command: string, args?: Record<string, unknown>): Promise<T> {
  const internals = window.__TAURI_INTERNALS__;
  if (!internals) {
    throw { code: "UNAVAILABLE", message: "Mr. Lister is not running inside its desktop window" } satisfies IpcError;
  }
  try {
    return await internals.invoke<T>(command, args);
  } catch (error) {
    throw toIpcError(error);
  }
}

export const ipc = {
  agentsList: () => call<AgentView[]>("agents_list"),
  pairingRequestsList: () => call<PairingRequestView[]>("pairing_requests_list"),
  spacesList: () => call<SpaceView[]>("spaces_list"),
  pairingApprove: (request_id: string, grants: GrantView[]) =>
    call<string>("pairing_approve", { request_id, grants }),
  pairingDeny: (request_id: string) => call<void>("pairing_deny", { request_id }),
  pairingDenyAll: () => call<void>("pairing_deny_all"),
  agentCreate: (name: string, instance: string | null, grants: GrantView[]) =>
    call<string>("agent_create", { name, instance, grants }),
  agentRevoke: (agent_id: string) => call<void>("agent_revoke", { agent_id }),
  agentSetGrants: (agent_id: string, grants: GrantView[]) =>
    call<void>("agent_set_grants", { agent_id, grants }),
  agentsPause: (paused: boolean) => call<void>("agents_pause", { paused }),
  auditRecent: (limit: number) => call<AuditView[]>("audit_recent", { limit }),
  serverStatus: () => call<ServerStatus>("server_status"),
};
