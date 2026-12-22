// The node list the UI keeps in memory and reloads after every message.
//
// It is every graph node except raw document passages (`doc_chunk`),
// superseded passages (`doc_chunk_retired`) and legacy generated cards
// (`suggestion`). Those stay in the graph: passages open from their document
// in the Library, through search, and by id (`get_spectrum_node`).
// `get_spectrum_nodes` still returns the complete list for anything that
// needs it; the per-message refresh must not.

import { invoke } from "@tauri-apps/api/core";
import type { SpectrumNode } from "../types";

export const MEMORY_NODES_COMMAND = "get_spectrum_memory_nodes";

export async function loadMemoryNodes(): Promise<SpectrumNode[]> {
  const parsed: unknown = JSON.parse(await invoke<string>(MEMORY_NODES_COMMAND));
  return Array.isArray(parsed) ? (parsed as SpectrumNode[]) : [];
}

/** Index of a passage node id (`…-chunk-{n}`), or null for any other id. */
export function passageIndex(id: string): number | null {
  const match = /-chunk-(\d+)$/.exec(id);
  return match ? Number(match[1]) : null;
}
