// PrismOS-AI — App shell: the per-message refresh reloads the memory list
// (get_spectrum_memory_nodes), never the complete node list.

import { describe, it, expect, vi, beforeEach } from "vitest";
import { render, screen, act, waitFor, fireEvent } from "@testing-library/react";
import { invoke } from "@tauri-apps/api/core";

vi.mock("../components/MainView", () => ({
  default: ({ onIntentProcessed }: { onIntentProcessed: () => void }) => (
    <button onClick={() => onIntentProcessed()}>simulate message</button>
  ),
}));
vi.mock("../components/Sidebar", () => ({
  default: ({ nodes }: { nodes: unknown[] }) => <div>sidebar has {nodes.length} nodes</div>,
}));

import App from "../App";

const memory = [
  { id: "a", label: "A", content: "a", node_type: "note", layer: "context", access_count: 0,
    last_accessed: "", created_at: "", updated_at: "", connections: [] },
];

describe("App node refresh", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    localStorage.setItem("prismos-onboarding-done", "1");
    vi.mocked(invoke).mockImplementation(async (cmd: string) => {
      if (cmd === "get_spectrum_memory_nodes") return JSON.stringify(memory);
      if (cmd === "get_active_agents" || cmd === "get_proactive_suggestions") return "[]";
      if (cmd === "get_graph_stats") return JSON.stringify({ nodes: 9, edges: 0 });
      if (cmd === "check_ollama_status") return false as unknown as string;
      return "{}";
    });
  });

  it("loads and refreshes the memory list, never get_spectrum_nodes", async () => {
    await act(async () => { render(<App />); });
    await waitFor(() => expect(screen.getByText("sidebar has 1 nodes")).toBeInTheDocument(), { timeout: 3000 });
    const memoryCalls = () => vi.mocked(invoke).mock.calls.filter(([cmd]) => cmd === "get_spectrum_memory_nodes").length;
    const before = memoryCalls();
    expect(before).toBe(1);

    await act(async () => { fireEvent.click(screen.getByText("simulate message")); });
    await waitFor(() => expect(memoryCalls()).toBe(before + 1));
    expect(vi.mocked(invoke).mock.calls.some(([cmd]) => cmd === "get_spectrum_nodes")).toBe(false);
  });
});
