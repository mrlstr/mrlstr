// The Agents page: pairing requests, paired agents, pause, and recent audit
// events. Vanilla DOM, fully keyboard reachable; secrets (the Pairing Code
// and the Agent Token) live only in the DOM node that shows them and are
// removed on the next render of their card.

import {
  ipc,
  toIpcError,
  type AgentView,
  type GrantView,
  type IpcError,
  type PairingRequestView,
  type ServerStatus,
  type SpaceView,
} from "./ipc";

const POLL_MS = 2000;

function byId<T extends HTMLElement>(id: string): T {
  const element = document.getElementById(id);
  if (!element) throw new Error(`missing #${id}`);
  return element as T;
}

function el<K extends keyof HTMLElementTagNameMap>(
  tag: K,
  props: Partial<HTMLElementTagNameMap[K]> & { className?: string; text?: string } = {},
  children: (Node | string)[] = [],
): HTMLElementTagNameMap[K] {
  const node = document.createElement(tag);
  const { text, ...rest } = props;
  Object.assign(node, rest);
  if (text !== undefined) node.textContent = text;
  for (const child of children) node.append(child);
  return node;
}

function when(value: string): string {
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? value : date.toLocaleString();
}

export class AgentsPage {
  private status: ServerStatus | null = null;
  private spaces: SpaceView[] = [];
  private timer: number | null = null;
  private lastRequestIds = "";
  private announce = byId<HTMLDivElement>("live");

  async start(): Promise<void> {
    byId<HTMLButtonElement>("deny-all").addEventListener("click", () => this.denyAll());
    byId<HTMLButtonElement>("pause").addEventListener("click", () => this.togglePause());
    byId<HTMLButtonElement>("add-agent").addEventListener("click", () => this.toggleAddForm(true));
    byId<HTMLButtonElement>("add-cancel").addEventListener("click", () => this.toggleAddForm(false));
    byId<HTMLFormElement>("add-form").addEventListener("submit", (event) => this.createAgent(event));
    document.addEventListener("visibilitychange", () => this.schedule());
    try {
      this.status = await ipc.serverStatus();
      this.spaces = await ipc.spacesList();
    } catch (error) {
      this.showFatal(toIpcError(error));
      return;
    }
    this.renderStatus();
    await Promise.all([this.refreshRequests(), this.refreshAgents(), this.refreshAudit()]);
    this.schedule();
  }

  private get serving(): boolean {
    return this.status?.url !== null && this.status?.url !== undefined;
  }

  private schedule(): void {
    if (this.timer !== null) {
      window.clearTimeout(this.timer);
      this.timer = null;
    }
    if (document.visibilityState !== "visible") return;
    this.timer = window.setTimeout(async () => {
      await this.refreshRequests();
      this.schedule();
    }, POLL_MS);
  }

  private showFatal(error: IpcError): void {
    const status = byId<HTMLParagraphElement>("server-status");
    status.className = "status error";
    status.textContent =
      error.code === "UNAVAILABLE"
        ? "Open this page inside the Mr. Lister desktop window to manage agents."
        : `Agents are unavailable: ${error.message}`;
    for (const id of ["deny-all", "pause", "add-agent"]) byId<HTMLButtonElement>(id).disabled = true;
  }

  private renderStatus(): void {
    const status = byId<HTMLParagraphElement>("server-status");
    const pause = byId<HTMLButtonElement>("pause");
    const add = byId<HTMLButtonElement>("add-agent");
    if (!this.status) return;
    if (this.serving) {
      status.className = "status";
      status.replaceChildren(
        `Serving agents for ${this.status.profile} at `,
        el("code", { text: this.status.url ?? "" }),
        this.status.paused ? ". Agents are paused." : ".",
      );
    } else {
      status.className = "status observer";
      status.textContent = `Another Mr. Lister window owns agent connections. This window shows ${this.status.profile} read-only.`;
    }
    pause.textContent = this.status.paused ? "Resume agents" : "Pause agents";
    pause.setAttribute("aria-pressed", String(this.status.paused));
    pause.disabled = !this.serving;
    add.disabled = !this.serving;
    byId<HTMLButtonElement>("deny-all").disabled = !this.serving;
  }

  private async refreshStatus(): Promise<void> {
    try {
      this.status = await ipc.serverStatus();
      this.renderStatus();
    } catch (error) {
      this.showFatal(toIpcError(error));
    }
  }

  private async refreshRequests(): Promise<void> {
    let requests: PairingRequestView[];
    try {
      requests = await ipc.pairingRequestsList();
    } catch {
      return;
    }
    const list = byId<HTMLUListElement>("pairing-list");
    const existing = new Map<string, HTMLLIElement>();
    for (const child of list.children) {
      const card = child as HTMLLIElement;
      if (card.dataset.requestId) existing.set(card.dataset.requestId, card);
    }
    // Cards being read (a revealed code) or edited (Grant choices) survive a
    // poll; only cards whose request changed state are rebuilt.
    const next: HTMLLIElement[] = [];
    for (const request of requests) {
      const card = existing.get(request.id);
      if (card && (card.dataset.reveal === "1" || card.dataset.state === request.state)) {
        next.push(card);
        existing.delete(request.id);
      } else {
        next.push(this.pairingCard(request));
      }
    }
    for (const card of existing.values()) {
      if (card.dataset.reveal === "1") next.unshift(card);
    }
    const ids = next.map((card) => card.dataset.requestId).join(",");
    const changed = ids !== this.lastRequestIds;
    this.lastRequestIds = ids;
    if (changed || next.length !== list.childElementCount) {
      list.replaceChildren(...next);
      byId<HTMLParagraphElement>("pairing-empty").hidden = next.length > 0;
      byId<HTMLButtonElement>("deny-all").hidden = requests.length === 0;
    }
    if (changed) {
      // A request that left the list may have completed pairing or been denied
      // elsewhere, so the Agents and audit sections are stale too.
      await Promise.all([this.refreshAgents(), this.refreshAudit()]);
    }
  }

  private pairingCard(request: PairingRequestView): HTMLLIElement {
    const card = el("li", { className: "card" });
    card.dataset.requestId = request.id;
    card.dataset.state = request.state;    const meta = el("p", { className: "meta" }, [
      el("span", { text: request.instance ? `Instance ${request.instance}` : "No instance" }),
      el("span", { text: request.client_hint ?? "No client details" }),
      el("span", { text: `Asked ${when(request.created)}` }),
      el("span", { text: `Expires ${when(request.expires)}` }),
    ]);
    card.append(
      el("header", {}, [
        el("span", { className: "name", text: request.name }),
        el("span", { className: "muted", text: request.state === "approved" ? "Approved, waiting for the code" : "Pending" }),
      ]),
      meta,
    );
    if (request.state === "pending") {
      const grants = this.grantChooser(`approve-${request.id}`, []);
      const approve = el("button", { type: "button", className: "primary", text: "Approve" });
      const deny = el("button", { type: "button", className: "danger", text: "Deny" });
      approve.disabled = deny.disabled = !this.serving;
      const error = el("p", { className: "error-text", hidden: true });
      approve.addEventListener("click", async () => {
        approve.disabled = true;
        try {
          const code = await ipc.pairingApprove(request.id, readGrants(grants));
          this.revealCode(card, request, code);
        } catch (failure) {
          error.textContent = toIpcError(failure).message;
          error.hidden = false;
          approve.disabled = false;
        }
      });
      deny.addEventListener("click", async () => {
        try {
          await ipc.pairingDeny(request.id);
          this.lastRequestIds = "";
          await this.refreshRequests();
        } catch (failure) {
          error.textContent = toIpcError(failure).message;
          error.hidden = false;
        }
      });
      card.append(
        el("fieldset", {}, [el("legend", { text: "Grant access to" }), grants]),
        el("div", { className: "actions" }, [approve, deny]),
        error,
      );
    }
    return card;
  }

  private revealCode(card: HTMLLIElement, request: PairingRequestView, code: string): void {
    const reveal = el("div", { className: "reveal" }, [
      el("p", {}, [`Give ${request.name} this Pairing Code. It is shown once.`]),
      el("p", { className: "code" }, [el("code", { text: code })]),
      el("button", { type: "button", text: "Done" }),
    ]);
    card.dataset.reveal = "1";
    card.replaceChildren(
      el("header", {}, [el("span", { className: "name", text: request.name })]),
      reveal,
    );
    this.announce.textContent = `Pairing Code for ${request.name}: ${code.split("").join(" ")}`;
    const done = reveal.querySelector("button");
    done?.focus();
    done?.addEventListener("click", async () => {
      // The code leaves the DOM now, whether or not the refresh succeeds.
      this.announce.textContent = "";
      card.remove();
      this.lastRequestIds = "";
      byId<HTMLButtonElement>("deny-all").focus();
      await this.refreshRequests();
    });
  }
  private async denyAll(): Promise<void> {
    try {
      await ipc.pairingDenyAll();
      for (const card of byId<HTMLUListElement>("pairing-list").querySelectorAll<HTMLLIElement>("[data-reveal]")) card.remove();
      this.lastRequestIds = "";
      await this.refreshRequests();
      this.announce.textContent = "Every pairing request was denied.";
    } catch (error) {
      this.announce.textContent = toIpcError(error).message;
    }
  }

  private grantChooser(prefix: string, current: GrantView[]): HTMLDivElement {
    const container = el("div", { className: "grants" });
    const template = byId<HTMLTemplateElement>("grant-row");
    for (const space of this.spaces) {
      const row = template.content.firstElementChild?.cloneNode(true) as HTMLDivElement;
      const check = row.querySelector<HTMLInputElement>(".grant-check")!;
      const level = row.querySelector<HTMLSelectElement>(".grant-level")!;
      const name = row.querySelector<HTMLSpanElement>(".grant-name")!;
      check.id = `${prefix}-${space.id}`;
      check.value = space.id;
      name.textContent = space.read_only ? `${space.name} (read-only files)` : space.name;
      level.setAttribute("aria-label", `Level for ${space.name}`);
      const existing = current.find((grant) => grant.space_id === space.id);
      if (existing) {
        check.checked = true;
        level.disabled = false;
        if (existing.level === "propose") {
          // Propose cannot be chosen here yet; keep it rather than silently
          // turning it into Write when another Space is edited.
          level.prepend(el("option", { value: "propose", text: "Propose (current)" }));
        }
        level.value = existing.level;
      }      if (space.read_only) {
        level.value = "read";
      }
      check.addEventListener("change", () => {
        level.disabled = !check.checked;
      });
      container.append(row);
    }
    return container;
  }

  private toggleAddForm(open: boolean): void {
    const form = byId<HTMLFormElement>("add-form");
    const button = byId<HTMLButtonElement>("add-agent");
    form.hidden = !open;
    button.setAttribute("aria-expanded", String(open));
    if (open) {
      byId<HTMLDivElement>("add-spaces").replaceChildren(this.grantChooser("add", []));
      byId<HTMLInputElement>("agent-name").focus();
    } else {
      form.reset();
      button.focus();
    }
  }

  private async createAgent(event: SubmitEvent): Promise<void> {
    event.preventDefault();
    const form = byId<HTMLFormElement>("add-form");
    const name = byId<HTMLInputElement>("agent-name").value.trim();
    const instance = byId<HTMLInputElement>("agent-instance").value.trim();
    const grants = readGrants(byId<HTMLDivElement>("add-spaces"));
    const submit = form.querySelector<HTMLButtonElement>('button[type="submit"]')!;
    submit.disabled = true;
    try {
      const token = await ipc.agentCreate(name, instance || null, grants);
      this.toggleAddForm(false);
      await this.refreshAgents();
      this.revealToken(name, token);
    } catch (error) {
      form.querySelector(".error-text")?.remove();
      form.append(el("p", { className: "error-text", text: toIpcError(error).message }));
    } finally {
      submit.disabled = false;
    }
  }

  private revealToken(name: string, token: string): void {
    const url = this.status?.url ?? "<url>";
    const snippet = `claude mcp add --transport http mrlstr ${url} --header "Authorization: Bearer ${token}"`;
    const reveal = el("li", { className: "card reveal" }, [
      el("header", {}, [el("span", { className: "name", text: `Agent Token for ${name}` })]),
      el("p", { text: "Copy it now. Mr. Lister does not keep it, and this card goes away when you close it." }),
      el("pre", {}, [el("code", { text: snippet })]),
      el("div", { className: "actions" }, [
        el("button", { type: "button", text: "Done" }),
      ]),
    ]);
    const list = byId<HTMLUListElement>("agent-list");
    list.prepend(reveal);
    const done = reveal.querySelector("button")!;
    done.focus();
    done.addEventListener("click", () => {
      reveal.remove();
      byId<HTMLButtonElement>("add-agent").focus();
    });
    this.announce.textContent = `Agent ${name} created. Its token is on screen.`;
  }

  private async refreshAgents(): Promise<void> {
    let agents: AgentView[];
    try {
      agents = await ipc.agentsList();
    } catch (error) {
      this.showFatal(toIpcError(error));
      return;
    }
    const list = byId<HTMLUListElement>("agent-list");
    const keep = [...list.children].filter((child) => child.classList.contains("reveal"));
    const live = agents.filter((agent) => agent.revoked_at === null);
    const revoked = agents.filter((agent) => agent.revoked_at !== null);
    list.replaceChildren(...keep, ...[...live.reverse(), ...revoked.reverse()].map((agent) => this.agentCard(agent)));
    byId<HTMLParagraphElement>("agents-empty").hidden = agents.length > 0;
  }

  private agentCard(agent: AgentView): HTMLLIElement {
    const card = el("li", { className: agent.revoked_at ? "card revoked" : "card" });
    const spaceName = (id: string) => this.spaces.find((space) => space.id === id)?.name ?? id;
    const grantsText =
      agent.grants.length === 0
        ? "No Spaces granted"
        : agent.grants.map((grant) => `${spaceName(grant.space_id)}: ${grant.level}`).join(", ");
    card.append(
      el("header", {}, [
        el("span", { className: "name", text: agent.instance ? `${agent.name} (${agent.instance})` : agent.name }),
        el("span", { className: "muted", text: agent.revoked_at ? `Revoked ${when(agent.revoked_at)}` : "Active" }),
      ]),
      el("p", { className: "meta" }, [
        el("span", { text: `Created ${when(agent.created)}` }),
        el("span", { text: agent.last_used ? `Last used ${when(agent.last_used)}` : "Never used" }),
        ...(agent.client_hint ? [el("span", { text: agent.client_hint })] : []),
      ]),
      el("p", { className: "grants-text", text: grantsText }),
    );
    if (!agent.revoked_at) {
      const edit = el("button", { type: "button", text: "Change access" });
      const revoke = el("button", { type: "button", className: "danger", text: "Revoke" });
      edit.disabled = revoke.disabled = !this.serving;
      edit.setAttribute("aria-expanded", "false");
      const error = el("p", { className: "error-text", hidden: true });
      edit.addEventListener("click", () => {
        const open = card.querySelector(".panel");
        if (open) {
          open.remove();
          edit.setAttribute("aria-expanded", "false");
          return;
        }
        const chooser = this.grantChooser(`edit-${agent.id}`, agent.grants);
        const save = el("button", { type: "button", className: "primary", text: "Save access" });
        save.addEventListener("click", async () => {
          try {
            await ipc.agentSetGrants(agent.id, readGrants(chooser));
            await this.refreshAgents();
            this.announce.textContent = `Access for ${agent.name} updated.`;
          } catch (failure) {
            error.textContent = toIpcError(failure).message;
            error.hidden = false;
          }
        });
        card.append(el("div", { className: "panel" }, [chooser, el("div", { className: "actions" }, [save])]));
        edit.setAttribute("aria-expanded", "true");
        chooser.querySelector<HTMLInputElement>("input")?.focus();
      });
      revoke.addEventListener("click", async () => {
        if (!window.confirm(`Revoke ${agent.name}? Its token stops working at once.`)) return;
        try {
          await ipc.agentRevoke(agent.id);
          await this.refreshAgents();
          this.announce.textContent = `${agent.name} was revoked.`;
        } catch (failure) {
          error.textContent = toIpcError(failure).message;
          error.hidden = false;
        }
      });
      card.append(el("div", { className: "actions" }, [edit, revoke]), error);
    }
    return card;
  }

  private async togglePause(): Promise<void> {
    if (!this.status) return;
    try {
      await ipc.agentsPause(!this.status.paused);
      await this.refreshStatus();
      this.announce.textContent = this.status?.paused ? "Agents are paused." : "Agents resumed.";
    } catch (error) {
      this.announce.textContent = toIpcError(error).message;
    }
  }

  private async refreshAudit(): Promise<void> {
    let events;
    try {
      events = await ipc.auditRecent(50);
    } catch {
      return;
    }
    const body = byId<HTMLTableElement>("audit-table").querySelector("tbody")!;
    body.replaceChildren(
      ...events.map((event) =>
        el("tr", {}, [
          el("td", { text: when(event.at) }),
          el("td", { text: event.agent ?? "unknown" }),
          el("td", { text: event.tool ?? "" }),
          el("td", { text: event.code }),
          el("td", { text: String(event.count) }),
        ]),
      ),
    );
    byId<HTMLTableElement>("audit-table").hidden = events.length === 0;
    byId<HTMLParagraphElement>("audit-empty").hidden = events.length > 0;
  }
}

function readGrants(container: HTMLElement): GrantView[] {
  return [...container.querySelectorAll<HTMLDivElement>(".grant-row")]
    .filter((row) => row.querySelector<HTMLInputElement>(".grant-check")!.checked)
    .map((row) => ({
      space_id: row.querySelector<HTMLInputElement>(".grant-check")!.value,
      level: row.querySelector<HTMLSelectElement>(".grant-level")!.value,
    }));
}
