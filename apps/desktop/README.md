# Mr. Lister desktop

Vanilla TypeScript and Vite inside a Tauri 2 shell. The shell starts the
loopback MCP server for the launch Profile (`--profile <name>`, else the
first Profile under `~/MrLister`) and exposes the Agents page: pairing
requests, paired agents and their Grants, pause, and recent Audit Events,
through twelve IPC commands listed in `src-tauri/src/commands.rs`.

From the repository root: `pnpm --filter @mrlstr/desktop tauri dev`.

To review the page without Tauri: `pnpm --filter @mrlstr/desktop dev`, then
open `http://localhost:1420/?mock` (add `&observer` for a second window that
does not own agent connections, `&flood` for a burst of pairing requests).

This application is covered by ../../LICENSE-FSL (FSL-1.1-MIT).
