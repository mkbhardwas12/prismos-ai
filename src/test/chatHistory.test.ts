import { describe, expect, it } from "vitest";
import { buildChatHistory } from "../lib/chatHistory";
import type { Message } from "../types";

let n = 0;
const msg = (role: Message["role"], content: string): Message => ({ id: `m${n++}`, role, content, timestamp: new Date(0) });
const user = (c: string) => msg("user", c);
const ai = (c: string) => msg("ai", c);

describe("buildChatHistory", () => {
  it("returns an empty history for an empty conversation", () => {
    expect(buildChatHistory([])).toEqual([]);
  });

  it("strips the UI footer and the backend evidence suffix from answers", () => {
    const answer = "Light becomes sugar.\n\n---\nEvidence status: unvalidated model draft · checks.\n\n───\n1.2s · local inference · factual claims not independently verified";
    expect(buildChatHistory([user("How does photosynthesis work?"), ai(answer)])).toEqual([
      { role: "user", content: "How does photosynthesis work?" },
      { role: "assistant", content: "Light becomes sugar." },
    ]);
  });

  it("removes attachment markers from user turns", () => {
    const history = buildChatHistory([
      user("📄 [Document attached]\nsummarize this"), ai("A summary."),
      user("📄 [3 sources attached]\ncompare them"), ai("A comparison."),
      user("🖼️ [Image attached]\nwhat is this?"), ai("A cat."),
    ]);
    expect(history.filter((t) => t.role === "user").map((t) => t.content)).toEqual(["summarize this", "compare them", "what is this?"]);
  });

  it("ignores system messages and drops turns that end up empty", () => {
    const history = buildChatHistory([
      msg("system", "⚠️ Unable to process your intent."),
      user("first"), ai("\n\n───\n1.0s · local inference"),
      user("second"), msg("system", "notice"), ai("second answer"),
    ]);
    expect(history).toEqual([{ role: "user", content: "second" }, { role: "assistant", content: "second answer" }]);
  });

  it("caps turns by characters on code-point boundaries", () => {
    const history = buildChatHistory([user("é".repeat(700)), ai("🦀".repeat(1300))]);
    expect(Array.from(history[0].content)).toHaveLength(601);
    expect(history[0].content.endsWith("é…")).toBe(true);
    expect(Array.from(history[1].content)).toHaveLength(1201);
    expect(history[1].content.endsWith("🦀…")).toBe(true);
    const exact = "x".repeat(600);
    expect(buildChatHistory([user(exact), ai("ok")])[0].content).toBe(exact);
  });

  it("keeps complete pairs only: no leading answer, no trailing question, later of two questions", () => {
    const history = buildChatHistory([ai("orphan"), user("q1"), user("q1b"), ai("a1"), ai("extra"), user("pending")]);
    expect(history).toEqual([{ role: "user", content: "q1b" }, { role: "assistant", content: "a1" }]);
  });

  it("keeps the 3 most recent exchanges, oldest first", () => {
    const messages: Message[] = [];
    for (let i = 1; i <= 5; i++) messages.push(user(`q${i}`), ai(`a${i}`));
    const history = buildChatHistory(messages);
    expect(history.map((t) => t.content)).toEqual(["q3", "a3", "q4", "a4", "q5", "a5"]);
    expect(history.map((t) => t.role)).toEqual(["user", "assistant", "user", "assistant", "user", "assistant"]);
  });
});
