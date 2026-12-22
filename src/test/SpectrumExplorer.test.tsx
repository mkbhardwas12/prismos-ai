// PrismOS-AI — Library (SpectrumExplorer) tests: memories list, documents and
// their passages, and search hits that are not in the memory list.

import { describe, it, expect, vi, beforeEach } from "vitest";
import { render, screen, fireEvent, waitFor, act } from "@testing-library/react";
import SpectrumExplorer from "../components/SpectrumExplorer";
import { invoke } from "@tauri-apps/api/core";
import type { SpectrumNode, SpectrumEdge } from "../types";

function node(id: string, label: string, node_type: string, content = `${label} body`): SpectrumNode {
  return {
    id, label, content, node_type, layer: "knowledge", access_count: 0,
    last_accessed: "2026-01-01T00:00:00Z", created_at: "2026-01-01T00:00:00Z",
    updated_at: "2026-01-01T00:00:00Z", connections: [],
  };
}

function edge(id: string, source_id: string, target_id: string, relation: string): SpectrumEdge {
  return {
    id, source_id, target_id, relation, weight: 0.9, momentum: 0, reinforcements: 0,
    last_reinforced: "2026-01-01T00:00:00Z", created_at: "2026-01-01T00:00:00Z",
  };
}

const DOC = "docsrc-abc";
const documentNode = node(DOC, "📄 handbook.md", "document", "Source: handbook.md\nChunks: 3");
const note = node("note-1", "Meeting note", "note");
const memory = [documentNode, note];

const passages: Record<string, SpectrumNode> = {
  [`${DOC}-chunk-0`]: node(`${DOC}-chunk-0`, "📄 handbook.md [chunk 1/3]", "doc_chunk", "first passage text"),
  [`${DOC}-chunk-1`]: node(`${DOC}-chunk-1`, "📄 handbook.md [chunk 2/3]", "doc_chunk", "second passage text"),
  [`${DOC}-chunk-2`]: node(`${DOC}-chunk-2`, "📄 handbook.md [chunk 3/3]", "doc_chunk", "third passage text"),
};

const connectionsById: Record<string, SpectrumEdge[]> = {
  [DOC]: [
    edge("e2", DOC, `${DOC}-chunk-2`, "has_chunk"),
    edge("e0", DOC, `${DOC}-chunk-0`, "has_chunk"),
    edge("e1", DOC, `${DOC}-chunk-1`, "has_chunk"),
    edge("e9", DOC, "note-1", "mentions"),
  ],
  [`${DOC}-chunk-1`]: [
    edge("e1", DOC, `${DOC}-chunk-1`, "has_chunk"),
    edge("n1", `${DOC}-chunk-0`, `${DOC}-chunk-1`, "next_chunk"),
  ],
};

function mockBackend() {
  vi.mocked(invoke).mockImplementation(async (cmd: string, raw?: unknown) => {
    const args = raw as Record<string, unknown> | undefined;
    if (cmd === "get_node_connections") return JSON.stringify(connectionsById[String(args?.nodeId)] ?? []);
    if (cmd === "get_spectrum_node") return JSON.stringify(passages[String(args?.id)] ?? null);
    if (cmd === "search_spectrum_nodes") return JSON.stringify([passages[`${DOC}-chunk-2`]]);
    return "{}";
  });
}

async function renderExplorer() {
  await act(async () => {
    render(<SpectrumExplorer nodes={memory} stats={{ nodes: 5, edges: 4 }} onDataChanged={vi.fn()} />);
  });
}

describe("SpectrumExplorer (Library)", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    mockBackend();
  });

  it("says truthfully what the list holds", async () => {
    await renderExplorer();
    expect(screen.getByText(/Listing 2 memories of 5 graph nodes/)).toBeInTheDocument();
    expect(screen.getByText(/passages and old suggestion cards are not listed/)).toBeInTheDocument();
  });

  it("shows a document's passages as a count and opens each passage by id", async () => {
    await renderExplorer();
    await act(async () => { fireEvent.click(screen.getByText("📄 handbook.md")); });
    expect(await screen.findByText("3 passages")).toBeInTheDocument();
    // Passages are not shown as dangling ids, and other links keep their label.
    expect(screen.queryByText(/docsrc-a\.\.\./)).not.toBeInTheDocument();
    expect(screen.getByText("Connections (1)")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "→ Meeting note" })).toBeInTheDocument();
    const buttons = screen.getAllByRole("button", { name: /^Passage \d$/ }).map((b) => b.textContent);
    expect(buttons).toEqual(["Passage 1", "Passage 2", "Passage 3"]);

    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Passage 2" })); });
    expect(invoke).toHaveBeenCalledWith("get_spectrum_node", { id: `${DOC}-chunk-1` });
    await waitFor(() => expect(screen.getByText("second passage text")).toBeInTheDocument());
    // From the passage, its document (in the list) and the previous passage are openable.
    expect(screen.getByRole("button", { name: "→ 📄 handbook.md" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "→ Passage 1" })).toBeInTheDocument();

    // Back to the document without another backend fetch of the node itself.
    vi.mocked(invoke).mockClear();
    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "→ 📄 handbook.md" })); });
    expect(vi.mocked(invoke).mock.calls.some(([cmd]) => cmd === "get_spectrum_node")).toBe(false);
    expect(await screen.findByText("3 passages")).toBeInTheDocument();
  });

  it("selects a search hit that is not in the memory list", async () => {
    await renderExplorer();
    fireEvent.change(screen.getByLabelText("Search knowledge graph"), { target: { value: "third" } });
    await act(async () => { fireEvent.keyDown(screen.getByLabelText("Search knowledge graph"), { key: "Enter" }); });
    expect(await screen.findByText(/Found 1 result/)).toBeInTheDocument();
    await act(async () => { fireEvent.click(screen.getByText("📄 handbook.md [chunk 3/3]")); });
    expect(screen.getByRole("heading", { name: "📄 handbook.md [chunk 3/3]" })).toBeInTheDocument();
    expect(screen.getAllByText("third passage text").length).toBeGreaterThan(0);
    expect(invoke).toHaveBeenCalledWith("get_node_connections", { nodeId: `${DOC}-chunk-2` });
  });

  it("reports a passage that no longer exists instead of failing silently", async () => {
    connectionsById[DOC].push(edge("e7", DOC, `${DOC}-chunk-7`, "has_chunk"));
    try {
      await renderExplorer();
      await act(async () => { fireEvent.click(screen.getByText("📄 handbook.md")); });
      await act(async () => { fireEvent.click(await screen.findByRole("button", { name: "Passage 8" })); });
      expect(await screen.findByText(/no longer in your graph/)).toBeInTheDocument();
    } finally {
      connectionsById[DOC].pop();
    }
  });
});
