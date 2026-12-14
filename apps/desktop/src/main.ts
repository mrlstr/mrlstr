import "./styles.css";
import { AgentsPage } from "./agents";

async function boot(): Promise<void> {
  if (import.meta.env.DEV && new URLSearchParams(location.search).has("mock")) {
    const { installMock } = await import("./mock");
    installMock();
  }
  await new AgentsPage().start();
}

void boot();
