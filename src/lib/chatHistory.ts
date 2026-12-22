// Short-term conversation memory for the ordinary chat path.
// Pure: turns the visible messages into a small, well-formed history that is
// sent with the next refract_intent call. The backend cleans it again.

import type { ChatTurn, Message } from "../types";
import { answerTextOf } from "./receipts";

export const USER_TURN_CHARS = 600;
export const ASSISTANT_TURN_CHARS = 1200;
export const MAX_HISTORY_TURNS = 6;

/** Backend suffix added to every refract answer (langgraph_workflow.rs). */
const EVIDENCE_SUFFIX = "\n\n---\nEvidence status:";

/** Leading attachment marker added by handleIntent to the user message. */
const ATTACHMENT_MARKER = /^(?:📄 \[(?:Document|\d+ sources) attached\]|🖼\uFE0F? \[Image attached\])[^\S\n]*(?:\n|$)/u;

/** Cut to at most `max` characters (code points), marking a cut with "…". */
function capChars(text: string, max: number): string {
  const chars = Array.from(text);
  return chars.length > max ? `${chars.slice(0, max).join("")}…` : text;
}

function cleanUser(content: string): string {
  return content.trim().replace(ATTACHMENT_MARKER, "").trim();
}

function cleanAssistant(content: string): string {
  let text = answerTextOf(content);
  const evidence = text.lastIndexOf(EVIDENCE_SUFFIX);
  if (evidence !== -1) text = text.slice(0, evidence);
  return text.trim();
}

/**
 * Build the history for the next ordinary chat message from the messages that
 * were on screen BEFORE it: oldest first, strictly user → assistant pairs,
 * at most the 3 most recent exchanges, each turn capped (600 / 1200 chars).
 */
export function buildChatHistory(messages: Message[]): ChatTurn[] {
  const pairs: [ChatTurn, ChatTurn][] = [];
  let pendingUser: ChatTurn | null = null;

  for (const m of messages) {
    if (m.role === "user") {
      const content = cleanUser(m.content);
      // Two user turns in a row: the later one is what the next answer replied to.
      if (content) pendingUser = { role: "user", content: capChars(content, USER_TURN_CHARS) };
    } else if (m.role === "ai") {
      const content = cleanAssistant(m.content);
      if (content && pendingUser) {
        pairs.push([pendingUser, { role: "assistant", content: capChars(content, ASSISTANT_TURN_CHARS) }]);
        pendingUser = null;
      }
    }
    // "system" messages (errors, notices) never enter the history.
  }

  return pairs.slice(-(MAX_HISTORY_TURNS / 2)).flat();
}
