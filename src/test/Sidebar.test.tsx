// PrismOS-AI — Sidebar Component Tests

import { describe, it, expect, vi } from "vitest";
import { render, screen, fireEvent, act } from "@testing-library/react";
import Sidebar from "../components/Sidebar";
import type { Agent, SpectrumNode, GraphStats } from "../types";

const mockAgents: Agent[] = [
  { id: "orchestrator", name: "Orchestrator", role: "coordinator", status: "Idle", description: "Routes tasks" },
  { id: "reasoner", name: "Reasoner", role: "analysis", status: "Processing", description: "Analyzes" },
];

const mockNodes: SpectrumNode[] = [
  {
    id: "n-1", label: "Test Node", content: "content", node_type: "concept",
    layer: "core", access_count: 1, last_accessed: "", created_at: "", updated_at: "", connections: [],
  },
];

const mockStats: GraphStats = {
  nodes: 10,
  edges: 5,
};

const defaultProps = {
  currentView: "chat" as const,
  onNavigate: vi.fn(),
  agents: mockAgents,
  nodes: mockNodes,
  graphStats: mockStats,
};

/** Helper: render inside act() so ProactivePanel's async useEffect settles */
async function renderSidebar(overrides = {}) {
  await act(async () => {
    render(<Sidebar {...defaultProps} {...overrides} />);
  });
}

describe("Sidebar", () => {
  it("renders the PrismOS-AI logo/icon", async () => {
    await renderSidebar();
    expect(screen.getByRole("img", { name: /prism/i })).toBeInTheDocument();
  });

  it("renders navigation items", async () => {
    await renderSidebar();
    // Should have navigation buttons for chat, graph, settings, etc.
    const buttons = screen.getAllByRole("button");
    expect(buttons.length).toBeGreaterThanOrEqual(3);
  });

  it("calls onNavigate when a nav item is clicked", async () => {
    const onNavigate = vi.fn();
    await renderSidebar({ onNavigate });
    // First button is the hamburger menu — skip it; click a sidebar-item nav button
    const navButtons = document.querySelectorAll<HTMLButtonElement>(".sidebar-item");
    expect(navButtons.length).toBeGreaterThan(0);
    fireEvent.click(navButtons[0]); // Click the first nav item (Daily Dashboard — not the active one)
    expect(onNavigate).toHaveBeenCalled();
  });

  it("highlights the current view", async () => {
    await renderSidebar({ currentView: "chat" });
    // The active nav item should have an active class or aria-current
    const activeItem = document.querySelector(".active, .nav-active, [aria-current]");
    expect(activeItem).toBeTruthy();
  });

  it("displays graph stats in the sidebar", async () => {
    await renderSidebar();
    // Stats are rendered somewhere — check for nodes or edges text
    const statsSection = document.querySelector(".sidebar");
    expect(statsSection).toBeTruthy();
    expect(statsSection!.textContent).toMatch(/node|edge|knowledge/i);
  });

  it("keeps agents in the Insights drawer, closed until opened", async () => {
    localStorage.removeItem("prismos.sidebar.insightsOpen");
    await renderSidebar();
    const toggle = screen.getByRole("button", { name: /Insights/ });
    expect(toggle).toHaveAttribute("aria-expanded", "false");
    expect(screen.queryByText(/Orchestrator|Reasoner/)).not.toBeInTheDocument();
    await act(async () => {
      fireEvent.click(toggle);
    });
    expect(toggle).toHaveAttribute("aria-expanded", "true");
    expect(screen.getAllByText(/Orchestrator|Reasoner/).length).toBeGreaterThan(0);
    // ...and remembers it was opened
    expect(localStorage.getItem("prismos.sidebar.insightsOpen")).toBe("1");
    localStorage.removeItem("prismos.sidebar.insightsOpen");
  });

  it("uses plain names and shows the real version", async () => {
    await renderSidebar();
    for (const name of ["Chat", "Today", "Memory", "Library", "Timeline", "Sandbox", "Settings"]) {
      expect(screen.getByRole("button", { name: new RegExp(`^${name}`) })).toBeInTheDocument();
    }
    expect(document.querySelector(".sidebar-version")!.textContent).toMatch(/^v\d+\.\d+\.\d+/);
  });

  it("'See all' counts exactly the list the Library shows and opens the Library", async () => {
    localStorage.setItem("prismos.sidebar.insightsOpen", "1");
    const onNavigate = vi.fn();
    const many: SpectrumNode[] = Array.from({ length: 12 }, (_, i) => ({
      ...mockNodes[0], id: `m-${i}`, label: i < 2 ? `chat ${i}` : `Memory ${i}`,
    }));
    await renderSidebar({ nodes: many, onNavigate, graphStats: { nodes: 5000, edges: 9 } });
    // 2 of the 12 are placeholder-looking and hidden from "recent", but the
    // Library lists all 12, so the count must say 12 (not 10, not 5000).
    const more = screen.getByRole("button", { name: "See all 12 in Library" });
    fireEvent.click(more);
    expect(onNavigate).toHaveBeenCalledWith("spectrum");
    localStorage.removeItem("prismos.sidebar.insightsOpen");
  });
});
