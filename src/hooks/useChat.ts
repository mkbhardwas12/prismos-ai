// useChat — Messages, intent processing, conversation history

import { useState, useRef, useEffect, useCallback } from "react";
import { invoke } from "@tauri-apps/api/core";
import type { AppSettings, Message, RefractiveResult, RefractionAlternative, CollaborationSummary, DebateSummary, IntentTransparency, ReviewRequest } from "../types";
import { detectAppRequest, detectDocRequest, detectFileRequest, generateAppProject, generateDocument, generateTextFile } from "../lib/docGen";
import { detectSceneRequest, generateScene } from "../lib/sceneGen";
import { detectSecurityRequest, genericSecurityPrompt, hardeningGuidePrompt, hardeningReview, hardeningTopic, investigate, maskSecrets, renderSecurityMarkdown, reportSlug, securityPrompt, securitySummary, type HardeningReport, type InvestigationReport } from "../lib/securityLane";
import { detectResearchRequest, runWebResearch, MAX_RESEARCH_URLS } from "../lib/research";
import { checkCitations, citationSummary, detectSourceResearch, explicitResearch, librarySources, rankPassages, renderResearchMarkdown, researchPrompt, researchQuestion, splitSources, type LibraryNode, type Passage, type ResearchSource } from "../lib/researchLane";
import { detectReviewRequest, formatReportMarkdown, type ReviewReportPayload } from "../lib/projectReview";
import { buildErrorMessage } from "../lib/errors";
import { collectArtifactContext } from "../lib/artifactContext";
import { issueAnswerReceipt, type ReceiptInput } from "../lib/receipts";
import { buildChatHistory } from "../lib/chatHistory";
import type { DriftReport } from "../types";
import { analysisPrompt, chartFileTitle, chooseChartSpec, datasetSummary, detectTabularAttachment, renderChartHtml, toAggregateSpec, wantsChart, type Series, type TableProfile } from "../lib/dataLane";

interface UseChatOptions {
  settings: AppSettings;
  onIntentProcessed: (agentUsed?: string, collaboration?: CollaborationSummary, debate?: DebateSummary | null) => void;
  clearLiveSteps: () => void;
  voiceEnabled: boolean;
  voiceSpeak: (text: string) => void;
  refreshSuggestions: (input: string, msgId: string) => Promise<void>;
}

/** Logs and config files can hold passwords and keys; mask them before anything is stored. */
const CONFIG_LIKE = /\.(?:log|ini|pfl|conf|cfg|ya?ml|xml|sql|env|properties|json)\b/i;

/** "Document" for one attachment, "3 sources" for several. */
function attachedLabel(documentText: string): string {
  const n = splitSources(documentText).length;
  return n > 1 ? `${n} sources` : "Document";
}

export function useChat({
  settings,
  onIntentProcessed,
  clearLiveSteps,
  voiceEnabled,
  voiceSpeak,
  refreshSuggestions,
}: UseChatOptions) {
  const [messages, setMessages] = useState<Message[]>([]);
  // Mirrors the committed messages so handleIntent can read the conversation
  // as it was BEFORE the message being sent (setMessages is asynchronous).
  const messagesRef = useRef<Message[]>([]);
  useEffect(() => { messagesRef.current = messages; }, [messages]);
  const [isProcessing, setIsProcessing] = useState(false);
  const [processingPhase, setProcessingPhase] = useState<string>("");
  const [processingElapsed, setProcessingElapsed] = useState<number>(0);
  const [pendingIntent, setPendingIntent] = useState("");
  const conversationRef = useRef<HTMLDivElement>(null);
  const processingStartRef = useRef<number>(0);
  const processingTimerRef = useRef<ReturnType<typeof setInterval> | null>(null);

  // Stable ref for handleIntent so event listeners don't go stale
  const handleIntentRef = useRef<(input: string, imageData?: string, documentText?: string) => void>(() => {});

  // Load conversation history from Spectrum Graph on mount
  useEffect(() => {
    (async () => {
      try {
        const result = await invoke<string>("search_spectrum_nodes", {
          query: "conversation",
        });
        const nodes = JSON.parse(result) as Array<{
          id: string;
          label: string;
          content: string;
          created_at: string;
        }>;

        const restored: Message[] = [];
        for (const node of nodes.slice(0, 20).reverse()) {
          const parts = node.content.split("\n\nA: ");
          if (parts.length === 2) {
            const question = parts[0].replace(/^Q: /, "");
            restored.push({
              id: `hist-user-${node.id}`,
              role: "user",
              content: question,
              timestamp: new Date(node.created_at),
            });
            restored.push({
              id: `hist-ai-${node.id}`,
              role: "ai",
              content: parts[1],
              timestamp: new Date(node.created_at),
            });
          }
        }
        if (restored.length > 0) {
          setMessages(restored);
        }
      } catch {
        // No history — that's fine
      }
    })();
  }, []);

  // Auto-scroll on new messages
  useEffect(() => {
    if (conversationRef.current) {
      conversationRef.current.scrollTop = conversationRef.current.scrollHeight;
    }
  }, [messages]);

  // Listen for sidebar proactive clicks
  useEffect(() => {
    const fillHandler = (e: Event) => {
      const intent = (e as CustomEvent<string>).detail;
      if (intent) setPendingIntent(intent);
    };
    const processHandler = (e: Event) => {
      const intent = (e as CustomEvent<string>).detail;
      if (intent) handleIntentRef.current(intent);
    };
    window.addEventListener("prismos:fill-intent", fillHandler);
    window.addEventListener("prismos:process-intent", processHandler);
    return () => {
      window.removeEventListener("prismos:fill-intent", fillHandler);
      window.removeEventListener("prismos:process-intent", processHandler);
    };
  }, []);

  const clearConversation = useCallback(() => {
    setMessages([]);
  }, []);

  // ── Answer receipts (opt-in) ──
  // Issued after the answer is already displayed and patched onto the message
  // when the signature comes back, so chat latency is unchanged. Failures are
  // silent: a missing receipt is visible (no chip), a fake one would not be.
  const attachReceipt = useCallback((messageId: string, input: ReceiptInput) => {
    if (!settings.answerReceiptsEnabled) return;
    issueAnswerReceipt(input)
      .then((receipt) => {
        setMessages((prev) => prev.map((m) => (m.id === messageId ? { ...m, receipt } : m)));
      })
      .catch(() => { /* receipt unavailable — nothing to show */ });
  }, [settings.answerReceiptsEnabled]);

  async function handleIntent(input: string, imageData?: string, documentText?: string) {
    // Snapshot before the new user message is appended: it must never be part
    // of its own history.
    const previousMessages = messagesRef.current;
    const userMsg: Message = {
      id: crypto.randomUUID(),
      role: "user",
      content: documentText
        ? `📄 [${attachedLabel(documentText)} attached]\n${input}`
        : imageData
          ? `🖼️ [Image attached]\n${input}`
          : input,
      timestamp: new Date(),
    };
    setMessages((prev) => [...prev, userMsg]);
    setIsProcessing(true);
    processingStartRef.current = Date.now();
    setProcessingElapsed(0);
    processingTimerRef.current = setInterval(() => {
      setProcessingElapsed(Math.floor((Date.now() - processingStartRef.current) / 1000));
    }, 1000);
    clearLiveSteps();

    try {
      // Artifact intent takes priority over attachment analysis: an attached
      // document is source material for the requested file, not a different task.
      const requestedDocument = detectDocRequest(input);
      if (requestedDocument && !imageData && !detectReviewRequest(input)) {
        setProcessingPhase("Retrieving local source material…");
        const recent = messages.slice(-4).map((m) => `${m.role}: ${m.content}`).join("\n");
        const context = await collectArtifactContext(input, recent, documentText);
        const attachment = await generateDocument(requestedDocument, input, {
          model: settings.defaultModel || "mistral",
          ollamaUrl: null,
          maxTokens: settings.maxTokens || 4096,
          context,
          onPhase: setProcessingPhase,
        });
        const kindLabel = requestedDocument === "pptx" ? "PowerPoint presentation" : "Word document";
        const aiMsg: Message = {
          id: crypto.randomUUID(), role: "ai", timestamp: new Date(),
          content: `Created your ${kindLabel}: **${attachment.filename}**.\n\nSaved locally and drafted from available context; technical claims still require review.`,
          agent: requestedDocument === "pptx" ? "Presentation Builder" : "Document Writer", attachment,
        };
        setMessages((prev) => [...prev, aiMsg]);
        onIntentProcessed(aiMsg.agent);
        await refreshSuggestions(input, aiMsg.id);
        return;
      }
      // Research over the user's own sources (several attachments, or the local
      // library). "research … online" stays with the web lane further down.
      const sourceResearch = imageData ? null : detectSourceResearch(input, documentText || undefined);
      const researchMode = sourceResearch === "library" && detectResearchRequest(input) ? null : sourceResearch;
      // ── Security lane: investigate logs, harden configs, or a hardening plan ──
      // Deterministic first (indicators, timeline, ATT&CK patterns, config
      // checks with exact fixes); the model only explains and prioritises.
      // Logs and configs come here unless research is asked for by name.
      const securityMode = imageData || (researchMode && explicitResearch(input)) ? null : detectSecurityRequest(input, documentText || undefined);
      if (securityMode) {
        setProcessingPhase("Checking Ollama connection…");
        const ollamaOk = await invoke<boolean>("check_ollama_status", { ollamaUrl: settings.ollamaUrl || null });
        if (!ollamaOk) {
          throw new Error("Ollama is not running. Please start Ollama first: ollama serve");
        }
        const modelName = settings.defaultModel || "llama3.2";
        const ask = (prompt: string) => invoke<string>("query_ollama", {
          prompt,
          model: modelName,
          ollamaUrl: settings.ollamaUrl || null,
          maxTokens: settings.maxTokens || 4096,
        });
        const parts = documentText ? splitSources(documentText) : [];
        let agent: "Incident Investigator" | "Hardening Advisor" = "Hardening Advisor";
        let attachment: Message["attachment"];
        let body: string;
        let narrative: string;
        let label: string;
        let sourceNames: string[];
        if (securityMode === "harden" && parts.length > 1) {
          // Several config files: one review each, so a setting in one file never
          // shadows or duplicates another's.
          const sections: string[] = [];
          const narratives: string[] = [];
          const reports: string[] = [];
          for (const part of parts) {
            setProcessingPhase(`Checking ${part.name} line by line…`);
            const report = hardeningReview(part.text, part.name);
            setProcessingPhase(`Writing up ${part.name} with ${modelName}…`);
            const text = await ask(report ? securityPrompt(report, input) : genericSecurityPrompt(part.text, input));
            narratives.push(text);
            sections.push(`### ${part.name}\n\n${report ? `${securitySummary(report)}\n\n` : ""}${text}`);
            if (report) reports.push(renderSecurityMarkdown(report, text, modelName));
          }
          if (reports.length) {
            attachment = JSON.parse(await invoke<string>("create_text_file", { title: `hardening-${parts.length}-files`, ext: "md", content: reports.join("\n\n---\n\n") }));
          }
          body = sections.join("\n\n");
          narrative = narratives.join("\n\n");
          label = `🛡️ Hardening Review · ${parts.length} files`;
          sourceNames = parts.map((part) => part.name);
        } else {
          // Several logs are investigated together, so one timeline spans them all.
          const material = parts.length ? parts.map((part) => part.text).join("\n") : input.length > 300 ? input : "";
          const sourceName = parts.length === 1 ? parts[0].name : parts.length > 1 ? `${parts.length} logs` : material ? "pasted text" : "";
          let report: InvestigationReport | HardeningReport | null = null;
          let prompt: string;
          if (securityMode === "investigate" && material) {
            setProcessingPhase(`Investigating ${sourceName}: indicators, timeline, ATT&CK patterns…`);
            report = investigate(material, sourceName);
            prompt = securityPrompt(report, input);
            agent = "Incident Investigator";
            label = `🛡️ Incident Investigation · ${sourceName} · ${report.lines.toLocaleString()} lines`;
          } else if (material) {
            setProcessingPhase(`Checking ${sourceName} line by line…`);
            report = hardeningReview(material, sourceName);
            prompt = report ? securityPrompt(report, input) : genericSecurityPrompt(material, input);
            label = `🛡️ Hardening Review · ${sourceName}`;
          } else {
            const topic = hardeningTopic(input) ?? "linux";
            prompt = hardeningGuidePrompt(topic, input);
            label = `🛡️ Hardening Plan · ${topic}`;
          }
          setProcessingPhase(`Writing it up with ${modelName}…`);
          narrative = await ask(prompt);
          if (report) {
            const title = report.mode === "investigate" ? `investigation-${reportSlug(sourceName)}` : `hardening-${report.configType}`;
            attachment = JSON.parse(await invoke<string>("create_text_file", { title, ext: "md", content: renderSecurityMarkdown(report, narrative, modelName) }));
          }
          body = report ? `${securitySummary(report)}\n\n${narrative}` : narrative;
          sourceNames = parts.length ? parts.map((part) => part.name) : sourceName ? [sourceName] : [];
        }
        const secMsgId = crypto.randomUUID();
        const aiMsg: Message = {
          id: secMsgId,
          role: "ai",
          content: `${body}\n\n───\n${label} · ${modelName} · analysed on this machine, nothing uploaded${attachment ? " · full report saved" : ""}`,
          timestamp: new Date(),
          agent,
          attachment,
        };
        setMessages((prev) => [...prev, aiMsg]);
        attachReceipt(secMsgId, { question: input, answer: narrative, model: modelName, agent, sources: sourceNames });
        onIntentProcessed(agent);
        await refreshSuggestions(input, secMsgId);
        return;
      }

      // ── Research lane: several sources in, one cited synthesis out ──
      // Passages are chosen per source (BM25), the model must cite a passage
      // tag after every fact, and the answer is checked against them.
      let research: { question: string; sources: ResearchSource[]; passages: Passage[] } | null = null;
      if (researchMode) {
        const question = researchQuestion(input);
        let sources: ResearchSource[];
        // Secrets in attached configs or logs never reach the report or the graph.
        if (researchMode === "attachments") {
          sources = splitSources(documentText).map((s, i) => ({ id: `S${i + 1}`, name: s.name, text: maskSecrets(s.text), origin: "attachment" as const }));
        } else {
          setProcessingPhase("Searching your local library…");
          let nodes: LibraryNode[] = [];
          try {
            const parsed: unknown = JSON.parse(await invoke<string>("search_library_passages", { query: question, limit: 24 }));
            nodes = Array.isArray(parsed) ? (parsed as LibraryNode[]) : [];
          } catch {
            nodes = [];
          }
          sources = librarySources(nodes).map((s) => ({ ...s, text: maskSecrets(s.text) }));
        }
        const passages = rankPassages(question, sources);
        // The library has to hold real evidence; otherwise the question gets a normal answer below.
        const usable = researchMode === "attachments" ? passages.length > 0 : passages.some((p) => p.score > 0);
        if (usable) research = { question, sources, passages };
      }
      if (research) {
        const { question, sources, passages } = research;
        setProcessingPhase("Checking Ollama connection…");
        const ollamaOk = await invoke<boolean>("check_ollama_status", { ollamaUrl: settings.ollamaUrl || null });
        if (!ollamaOk) {
          throw new Error("Ollama is not running. Please start Ollama first: ollama serve");
        }
        const modelName = settings.defaultModel || "llama3.2";
        const resMsgId = crypto.randomUUID();
        const used = new Set(passages.map((p) => p.sourceId));
        setProcessingPhase(`Reading ${passages.length} passages from ${used.size} of ${sources.length} source${sources.length === 1 ? "" : "s"} with ${modelName}…`);
        const answer = await invoke<string>("query_ollama", {
          prompt: researchPrompt(question, sources, passages),
          model: modelName,
          ollamaUrl: settings.ollamaUrl || null,
          maxTokens: settings.maxTokens || 4096,
        });
        const check = checkCitations(answer, passages, sources);
        let attachment: Message["attachment"];
        try {
          attachment = JSON.parse(await invoke<string>("create_text_file", {
            title: `research-${reportSlug(question)}`,
            ext: "md",
            content: renderResearchMarkdown(question, answer, sources, passages, check, modelName),
          }));
        } catch {
          attachment = undefined; // the answer still stands without the saved report
        }
        const sourceLine = sources.map((s) => `**${s.id}** ${s.name}`).join(" · ");
        const aiMsg: Message = {
          id: resMsgId,
          role: "ai",
          content: `${answer.trim()}\n\nSources: ${sourceLine}\n\n───\n🔎 Research · ${sources.length} source${sources.length === 1 ? "" : "s"} · ${citationSummary(check)} · ${modelName} · on this machine, nothing uploaded${attachment ? " · full report saved" : ""}`,
          timestamp: new Date(),
          agent: "Researcher",
          attachment,
        };
        setMessages((prev) => [...prev, aiMsg]);
        attachReceipt(resMsgId, { question: input, answer, model: modelName, agent: "Researcher", sources: sources.map((s) => s.name) });
        if (sources.every((s) => s.origin === "attachment")) {
          // Remember the attachments for later questions (best-effort, one at a time: the graph is behind a mutex).
          sources.reduce<Promise<unknown>>(
            (chain, s) => chain.then(() => invoke("index_document_chunks", { text: s.text, source: s.name })).catch(() => {}),
            Promise.resolve(),
          );
        }
        onIntentProcessed("Researcher");
        await refreshSuggestions(input, resMsgId);
        return;
      }

      // ── Document analysis path: RAG-powered document analysis (Phase 6) ──
      const tabular = detectTabularAttachment(documentText);
      if (documentText && tabular) {
        // ── Data lane: CSV / XLSX → deterministic profile → explained by the model ──
        setProcessingPhase("Checking Ollama connection…");
        const ollamaOk = await invoke<boolean>("check_ollama_status", { ollamaUrl: settings.ollamaUrl || null });
        if (!ollamaOk) {
          throw new Error("Ollama is not running. Please start Ollama first: ollama serve");
        }
        setProcessingPhase(`Profiling ${tabular.name}…`);
        const profile = JSON.parse(await invoke<string>("profile_table", { text: documentText, name: tabular.name })) as TableProfile;
        const modelName = settings.defaultModel || "llama3.2";
        setProcessingPhase(`Analyzing ${profile.row_count.toLocaleString()} rows × ${profile.column_count} columns with ${modelName}…`);
        const answer = await invoke<string>("query_ollama", {
          prompt: analysisPrompt(profile, input),
          model: modelName,
          ollamaUrl: settings.ollamaUrl || null,
          maxTokens: settings.maxTokens || 4096,
        });

        let attachment: Message["attachment"];
        let chartNote = "";
        if (wantsChart(input)) {
          setProcessingPhase("Choosing a chart…");
          const spec = await chooseChartSpec(profile, input, { model: modelName, ollamaUrl: settings.ollamaUrl || null });
          const series = JSON.parse(await invoke<string>("aggregate_table", {
            text: documentText, name: tabular.name, specJson: JSON.stringify(toAggregateSpec(spec)),
          })) as Series;
          const html = renderChartHtml(spec, series, tabular.name);
          attachment = JSON.parse(await invoke<string>("create_text_file", { title: chartFileTitle(tabular.name, spec), ext: "html", content: html }));
          chartNote = ` · 📈 ${spec.type} chart (${series.points.length} points, no scripts)`;
        }

        const shape = `${profile.row_count.toLocaleString()} rows × ${profile.column_count} cols${profile.truncated ? " (first 200,000 read)" : ""}`;
        const metaLine = `\n\n───\n📊 Data Analysis · ${tabular.name}${profile.sheet ? ` · ${profile.sheet}` : ""} · ${shape} · ${modelName} · 100% local${chartNote}`;
        const dataMsgId = crypto.randomUUID();
        const aiMsg: Message = { id: dataMsgId, role: "ai", content: answer + metaLine, timestamp: new Date(), agent: "Data Analyst", attachment };
        setMessages((prev) => [...prev, aiMsg]);
        attachReceipt(dataMsgId, { question: input, answer, model: modelName, agent: "Data Analyst", sources: [tabular.name] });
        // The graph remembers the dataset's shape and statistics — not thousands of raw rows.
        invoke("index_document_chunks", { text: datasetSummary(profile), source: tabular.name }).catch(() => {});
        onIntentProcessed("Data Analyst");
        await refreshSuggestions(input, dataMsgId);
      } else if (documentText) {
        setProcessingPhase("Checking Ollama connection…");
        const ollamaOk = await invoke<boolean>("check_ollama_status", { ollamaUrl: settings.ollamaUrl || null });
        if (!ollamaOk) {
          throw new Error("Ollama is not running. Please start Ollama first: ollama serve");
        }

        const sourceMatch = documentText.match(/\[Document:\s*(.*?)\]/);
        const fileMatch = documentText.match(/\[File:\s*(.*?)\]/);
        const audioMatch = documentText.match(/\[Audio:\s*(.*?)\]/);
        const sourceName = sourceMatch?.[1] || fileMatch?.[1] || audioMatch?.[1] || "document";

        setProcessingPhase(`Chunking & indexing "${sourceName}"…`);
        const ragJson = await invoke<string>("rag_query", {
          documentText,
          query: input,
          source: sourceName,
        });
        const ragResult: { context: string; chunks_used: number; total_chunks: number; source: string; rag_used: boolean } = JSON.parse(ragJson);

        const docPrompt = ragResult.rag_used
          ? `The following are the most relevant sections from "${sourceName}" (${ragResult.chunks_used}/${ragResult.total_chunks} sections retrieved via RAG):\n\n---\n${ragResult.context}\n---\n\nUser request: ${input}`
          : `Here is a document for analysis:\n\n---\n${ragResult.context}\n---\n\nUser request: ${input}`;

        const modelName = settings.defaultModel || "llama3.2";
        setProcessingPhase(`Analyzing with ${modelName} (${ragResult.rag_used ? ragResult.chunks_used + " chunks" : "full doc"})…`);

        const docResponse = await invoke<string>("query_ollama", {
          prompt: docPrompt,
          model: modelName,
          ollamaUrl: settings.ollamaUrl || null,
          maxTokens: settings.maxTokens || 4096,
        });

        const ragBadge = ragResult.rag_used
          ? `RAG: ${ragResult.chunks_used}/${ragResult.total_chunks} chunks`
          : "Full document";
        const metaLine = `\n\n───\n${audioMatch ? "🎙️ Recording Analysis" : "📄 Document Analysis"} · ${sourceName} · ${ragBadge} · ${modelName} · 100% local`;

        const docMsgId = crypto.randomUUID();
        const aiMsg: Message = {
          id: docMsgId,
          role: "ai",
          content: docResponse + metaLine,
          timestamp: new Date(),
          agent: audioMatch ? "Meeting Scribe" : "Document Analyst",
        };
        setMessages((prev) => [...prev, aiMsg]);
        attachReceipt(docMsgId, { question: input, answer: docResponse, model: modelName, agent: aiMsg.agent!, sources: [sourceName] });

        // Index into the graph, then (opt-in) check the new text against what the
        // graph already believes. Both run after the answer is on screen.
        const storedText = CONFIG_LIKE.test(sourceName) ? maskSecrets(documentText) : documentText;
        invoke("index_document_chunks", { text: storedText, source: sourceName })
          .then(() => settings.driftAlertsEnabled
            ? invoke<string>("check_knowledge_drift", { text: storedText, source: sourceName, model: settings.defaultModel || null })
            : null)
          .then((json) => {
            if (!json) return;
            const report = JSON.parse(json) as DriftReport;
            if (report.conflicts.length === 0 && !report.skipped_reason) return;
            setMessages((prev) => prev.map((m) => (m.id === docMsgId ? { ...m, conflicts: report } : m)));
          })
          .catch(() => { /* indexing/drift are best-effort enrichments */ });
        onIntentProcessed("Document Analyst");
        await refreshSuggestions(input, docMsgId);

      } else if (imageData) {
        // ── Vision path: Smart Model Routing (Phase 6) ──
        setProcessingPhase("Checking Ollama connection…");
        const ollamaOk = await invoke<boolean>("check_ollama_status", { ollamaUrl: settings.ollamaUrl || null });
        if (!ollamaOk) {
          throw new Error("Ollama is not running. Please start Ollama first: ollama serve");
        }

        setProcessingPhase("Routing to vision model…");
        const routeJson = await invoke<string>("smart_route_model", {
          userModel: settings.defaultModel || "mistral",
          hasImage: true,
          hasDocument: false,
          ollamaUrl: settings.ollamaUrl || null,
        });
        const route: { model: string; auto_swapped: boolean; original_model: string; reason: string; is_vision: boolean } = JSON.parse(routeJson);

        setProcessingPhase(`Analyzing image with ${route.model}…`);
        const response = await invoke<string>("query_ollama_vision", {
          prompt: input,
          imageData,
          model: route.model,
          ollamaUrl: settings.ollamaUrl || null,
        });

        const routeBadge = route.auto_swapped
          ? `🔄 Auto-routed: ${route.original_model} → ${route.model}`
          : `Model: ${route.model}`;

        const aiMsg: Message = {
          id: crypto.randomUUID(),
          role: "ai",
          content: response + `\n\n───\n👁️ Vision · ${routeBadge} · 100% local`,
          timestamp: new Date(),
          agent: "Vision",
        };
        setMessages((prev) => [...prev, aiMsg]);
        onIntentProcessed("Vision");
        await refreshSuggestions(input, aiMsg.id);

      } else {
        // ── Project review path (gated, READ-ONLY) ──
        // "Review this project/codebase …" → metadata-only scan first, then an
        // explicit approval card. Nothing is read until the user approves;
        // nothing is EVER modified or deleted in the reviewed project.
        // Checked before doc-gen because review requests often say "create a report".
        const reviewReq = detectReviewRequest(input);
        if (reviewReq) {
          if (!reviewReq.path) {
            const askMsg: Message = {
              id: crypto.randomUUID(),
              role: "ai",
              content: "I can review an entire project — read-only, with approval gates — and produce a report. Which folder should I look at? Reply with the full path, e.g.:\n\n`review the project at ~/Documents/my-app`",
              timestamp: new Date(),
              agent: "Code Reviewer",
            };
            setMessages((prev) => [...prev, askMsg]);
            onIntentProcessed("Code Reviewer");
            return;
          }

          setProcessingPhase(`Scanning ${reviewReq.path} (metadata only)…`);
          const previewJson = await invoke<string>("scan_project_for_review", { path: reviewReq.path });
          const p = JSON.parse(previewJson) as {
            scan_id: string; root: string; project_name: string; total_files: number;
            candidate_files: number; total_candidate_bytes: number; llm_files: number;
            skipped_dirs: string[]; top_extensions: [string, number][]; truncated: boolean;
          };

          const review: ReviewRequest = {
            scanId: p.scan_id,
            root: p.root,
            projectName: p.project_name,
            totalFiles: p.total_files,
            candidateFiles: p.candidate_files,
            totalCandidateBytes: p.total_candidate_bytes,
            llmFiles: p.llm_files,
            skippedDirs: p.skipped_dirs,
            topExtensions: p.top_extensions,
            truncated: p.truncated,
            status: "pending",
          };
          const gateMsg: Message = {
            id: crypto.randomUUID(),
            role: "ai",
            content: `🔍 Scan of **${p.project_name}** complete — metadata only, no file contents read yet.\n\nApprove below to start the **read-only** review. I will not modify, create or delete anything in the project; the only output is a report saved to Downloads.`,
            timestamp: new Date(),
            agent: "Code Reviewer",
            reviewRequest: review,
          };
          setMessages((prev) => [...prev, gateMsg]);
          onIntentProcessed("Code Reviewer");
          return;
        }

        // ── Scene Builder — one short prompt → one offline 3D scene, opened ──
        // Before the App Builder: "a voxel pagoda garden" is one scene file on
        // the PrismOS Scene Kit, not a multi-file site without a graphics library.
        if (detectSceneRequest(input)) {
          setProcessingPhase("Checking Ollama connection…");
          const ollamaOk = await invoke<boolean>("check_ollama_status", { ollamaUrl: settings.ollamaUrl || null });
          if (!ollamaOk) {
            throw new Error("Ollama is not running. Please start Ollama first: ollama serve");
          }

          const sceneModel = settings.defaultModel || "mistral";
          const scene = await generateScene(input, {
            model: sceneModel,
            ollamaUrl: settings.ollamaUrl || null,
            onPhase: setProcessingPhase,
          });

          setProcessingPhase("Opening in your browser…");
          try {
            await invoke("open_generated_file", { path: scene.attachment.path, reveal: false });
          } catch {
            // Opening is a courtesy — the scene is on disk either way.
          }

          const st = scene.stats;
          const statsLine = `${st.tokens.toLocaleString()} tokens in ${Math.round(st.seconds)}s (${st.tokensPerSecond.toFixed(0)} tok/s)${st.passes > 1 ? ` across ${st.passes} passes` : ""}`;
          const caught = scene.fixed.length
            ? `\n\nSelf-check caught and fixed: ${scene.fixed.slice(0, 3).map((f) => (f.length > 140 ? `${f.slice(0, 137)}…` : f)).join("; ")}.`
            : "";
          const adjusted = scene.notes.length ? `\n\nPrismOS adjusted: ${scene.notes.join("; ")}.` : "";
          const flagged = scene.unresolved.length
            ? `\n\n⚠️ Still flagged after the fix pass: ${scene.unresolved.join("; ")}. If the page looks wrong, ask again or pick a stronger model in Settings.`
            : "";
          const aiMsg: Message = {
            id: crypto.randomUUID(),
            role: "ai",
            content: `🎨 Built **${scene.attachment.filename}** and opened it in your browser.\n\nWritten on this machine by ${sceneModel}: ${statsLine}. The scene kit and three.js are built into the file, so it works with Wi-Fi off.${caught}${adjusted}${flagged}\n\nWant a variation? Describe it in one line, e.g. *"a voxel pagoda garden at night with lanterns"*.\n\n───\n🎨 Scene Builder · generated locally · 100% private`,
            timestamp: new Date(),
            agent: "Scene Builder",
            attachment: scene.attachment,
          };
          setMessages((prev) => [...prev, aiMsg]);
          onIntentProcessed(aiMsg.agent);
          await refreshSuggestions(input, aiMsg.id);
          return;
        }

        // ── App Builder path — multi-file static web apps, built and opened ──
        if (detectAppRequest(input)) {
          setProcessingPhase("Checking Ollama connection…");
          const ollamaOk = await invoke<boolean>("check_ollama_status", { ollamaUrl: settings.ollamaUrl || null });
          if (!ollamaOk) {
            throw new Error("Ollama is not running. Please start Ollama first: ollama serve");
          }

          // Only earlier App Builder turns are context for a build: a follow-up
          // ("make the site darker") needs them, but an unrelated answer (an
          // incident report, a scene) just crowds the plan prompt.
          const recentContext = messages
            .filter((m) => m.agent === "App Builder" || (m.role === "user" && detectAppRequest(m.content)))
            .slice(-4)
            .map((m) => `${m.role === "user" ? "User" : "Assistant"}: ${m.content}`)
            .join("\n")
            .slice(-1600);

          const appResult = await generateAppProject(input, {
            model: settings.defaultModel || "mistral",
            ollamaUrl: settings.ollamaUrl || null,
            maxTokens: settings.maxTokens || 4096,
            context: recentContext || undefined,
            onPhase: setProcessingPhase,
          });
          const appInfo = appResult.info;

          setProcessingPhase("Opening in your browser…");
          try {
            await invoke("open_generated_file", { path: appInfo.entry_path, reveal: false });
          } catch {
            // Opening is a courtesy — the project is on disk either way.
          }

          const fileList = appInfo.files.map((f) => `  • ${f}`).join("\n");
          // Honest end-to-end checklist: what shipped vs what is left.
          const verdictIcon = { done: "✅", partial: "⚠️", missing: "❌" } as const;
          const checklist = appResult.features.length
            ? "\n\n**End-to-end check:**\n" +
              appResult.features
                .map((f) => {
                  const note = f.status !== "done" && f.note ? ` — ${f.note}` : "";
                  return `${verdictIcon[f.status]} ${f.name}${note}`;
                })
                .join("\n")
            : "";
          const leftover = appResult.features.filter((f) => f.status !== "done");
          const repairedLine = appResult.repairedCount
            ? `\n\n🔧 Self-check caught issues mid-build — auto-fixed ${appResult.repairedCount} file(s) before shipping.`
            : "";
          const sec = appResult.security;
          const securityLine = sec && (sec.fixed || sec.warnings.length)
            ? `\n\n🛡️ Secure-by-default: ${sec.fixed ? `added rel="noopener noreferrer" to ${sec.fixed} external link${sec.fixed > 1 ? "s" : ""}` : "no mechanical fixes needed"}${sec.warnings.length ? `; worth a look: ${sec.warnings.slice(0, 3).join("; ")}` : ""}.`
            : "";
          const followUp =
            (leftover.length
              ? `\n\n**Left to do:** ${leftover.map((f) => f.name).join(" · ")} — say *"add ${leftover[0].name.toLowerCase()}"* and I'll extend the project.`
              : appResult.features.length
                ? "\n\nEverything planned made it in."
                : "") + repairedLine + securityLine;
          const aiMsg: Message = {
            id: crypto.randomUUID(),
            role: "ai",
            content: `🚀 Built **${appInfo.name}** — ${appInfo.files.length} files, opened in your browser.\n\nProject folder: Downloads/prismos-apps\n${fileList}${checklist}${followUp}\n\nWant changes? Describe them and I'll rebuild. For a quick review, say *"read my screen and conclude"* with it open.\n\n───\n🛠️ App Builder · generated locally · 100% private`,
            timestamp: new Date(),
            agent: "App Builder",
          };
          setMessages((prev) => [...prev, aiMsg]);
          onIntentProcessed(aiMsg.agent);
          await refreshSuggestions(input, aiMsg.id);
          return;
        }

        // ── Generic file generation path (.html / .md / .txt / .csv / .json / .svg) ──
        const fileKind = detectFileRequest(input);
        if (fileKind) {
          setProcessingPhase("Checking Ollama connection…");
          const ollamaOk = await invoke<boolean>("check_ollama_status", { ollamaUrl: settings.ollamaUrl || null });
          if (!ollamaOk) {
            throw new Error("Ollama is not running. Please start Ollama first: ollama serve");
          }

          const recentContext = messages
            .slice(-4)
            .map((m) => `${m.role === "user" ? "User" : "Assistant"}: ${m.content}`)
            .join("\n")
            .slice(-1600);

          const attachment = await generateTextFile(fileKind, input, {
            model: settings.defaultModel || "mistral",
            ollamaUrl: settings.ollamaUrl || null,
            maxTokens: settings.maxTokens || 4096,
            context: recentContext || undefined,
            onPhase: setProcessingPhase,
          });

          const aiMsg: Message = {
            id: crypto.randomUUID(),
            role: "ai",
            content: `✅ Created **${attachment.filename}** and saved it to your Downloads folder.${fileKind === "html" ? " Double-click it to open in your browser." : ""}\n\n───\n📎 ${fileKind.toUpperCase()} · generated locally · 100% private`,
            timestamp: new Date(),
            agent: "File Writer",
            attachment,
          };
          setMessages((prev) => [...prev, aiMsg]);
          onIntentProcessed(aiMsg.agent);
          await refreshSuggestions(input, aiMsg.id);
          return;
        }

        // ── Research path — explore live data and conclude ──
        // Screen lane: zero network, local vision reads whatever is open.
        // Web lane: opt-in (Settings + Rust gate), fetches only named URLs.
        const research = detectResearchRequest(input);
        if (research) {
          // Open lane — pop the page in the user's real browser (the app
          // makes no network request; works even with Web Research off).
          if (research.mode === "open") {
            setProcessingPhase("Opening in your browser…");
            const host = await invoke<string>("open_url_in_browser", {
              url: research.urls[0],
            });
            const aiMsg: Message = {
              id: crypto.randomUUID(),
              role: "ai",
              content: `🌐 Opened **${host}** in your default browser. Once the page loads, say *"read my screen and conclude"* — zero network, and it works on script-heavy pages that plain fetching can't parse.`,
              timestamp: new Date(),
              agent: "Web Researcher",
            };
            setMessages((prev) => [...prev, aiMsg]);
            onIntentProcessed("Web Researcher");
            return;
          }

          if (research.mode === "screen") {
            setProcessingPhase("Reading your screen…");
            const resultJson = await invoke<string>("read_screen", {
              prompt: `${input}\n\nAfter describing the relevant on-screen information, end with a clear conclusion.`,
              ollamaUrl: settings.ollamaUrl || null,
            });
            const result: { context: string; model: string; auto_routed: boolean } =
              JSON.parse(resultJson);
            const aiMsg: Message = {
              id: crypto.randomUUID(),
              role: "ai",
              content: `${result.context}\n\n───\n🖥️ Screen Research · ${result.model} · 100% local`,
              timestamp: new Date(),
              agent: "Screen Reader",
            };
            setMessages((prev) => [...prev, aiMsg]);
            onIntentProcessed("Screen Reader");
            await refreshSuggestions(input, aiMsg.id);
            return;
          }

          // Web lane. Off by default — PrismOS stays offline unless opted in.
          if (!settings.webResearchEnabled) {
            const offMsg: Message = {
              id: crypto.randomUUID(),
              role: "ai",
              content: [
                "🌐 Web Research is **off** — PrismOS ships fully offline by default.",
                "",
                "Two ways to get live info:",
                "1. **Zero network:** open the page on your screen and ask me to *\"read my screen and conclude\"* — local vision only, nothing leaves your machine.",
                `2. **Opt in:** enable Settings → 🌐 Web Research, then re-send this with up to ${MAX_RESEARCH_URLS} links. HTTPS-only, and I fetch *only* the URLs you name — no search engine, no background traffic.`,
              ].join("\n"),
              timestamp: new Date(),
              agent: "Web Researcher",
            };
            setMessages((prev) => [...prev, offMsg]);
            onIntentProcessed("Web Researcher");
            return;
          }
          if (research.urls.length === 0) {
            const askMsg: Message = {
              id: crypto.randomUUID(),
              role: "ai",
              content: [
                `Web Research is on, but I need the addresses — I don't use a search engine (that would send your query to a third party). Paste up to ${MAX_RESEARCH_URLS} links, e.g.:`,
                "",
                "`research the latest from https://ollama.com/library/qwen3.8 and conclude`",
                "",
                "Add **\"explore\"** and I'll also follow the most relevant links found on those pages (in parallel, same protections). Everything I read gets indexed into your Spectrum Graph for future answers.",
                "",
                "Or open the page and ask me to *\"read my screen\"* — that lane uses zero network.",
              ].join("\n"),
              timestamp: new Date(),
              agent: "Web Researcher",
            };
            setMessages((prev) => [...prev, askMsg]);
            onIntentProcessed("Web Researcher");
            return;
          }

          setProcessingPhase("Checking Ollama connection…");
          const ollamaOk = await invoke<boolean>("check_ollama_status", { ollamaUrl: settings.ollamaUrl || null });
          if (!ollamaOk) {
            throw new Error("Ollama is not running. Please start Ollama first: ollama serve");
          }

          const result = await runWebResearch(input, research.urls, {
            model: settings.defaultModel || "mistral",
            ollamaUrl: settings.ollamaUrl || null,
            maxTokens: settings.maxTokens || 4096,
            explore: research.explore,
            onPhase: setProcessingPhase,
          });

          const sourceLines = result.pages
            .map((p, i) => `[${i + 1}] ${p.title} — ${p.url}`)
            .join("\n");
          const failNote = result.failures.length
            ? `\n⚠️ Could not fetch: ${result.failures.join("; ")}`
            : "";
          const exploredNote = result.explored
            ? ` (${result.explored} discovered by exploring links on your pages)`
            : "";
          const learnedNote = result.learnedChunks
            ? `\n🧠 Learned ${result.learnedChunks} chunk${result.learnedChunks > 1 ? "s" : ""} into your Spectrum Graph — future answers can draw on this.`
            : "";
          const aiMsg: Message = {
            id: crypto.randomUUID(),
            role: "ai",
            content: `${result.answer}\n\n───\n🌐 Web Research (opt-in) · ${result.pages.length} source${result.pages.length > 1 ? "s" : ""} fetched in parallel${exploredNote}\n${sourceLines}${failNote}${learnedNote}`,
            timestamp: new Date(),
            agent: "Web Researcher",
          };
          setMessages((prev) => [...prev, aiMsg]);
          onIntentProcessed("Web Researcher");
          await refreshSuggestions(input, aiMsg.id);
          return;
        }

        // ── Standard text path (Refractive Core pipeline) ──
        try {
          // This pipeline updates memory. Retrying it wholesale can repeat those
          // writes and silently switching pipelines/models hides the real error.
          const resultJson = await invoke<string>("refract_intent", {
            input,
            model: settings.defaultModel || "mistral",
            // Short-term memory: the last few exchanges, so follow-ups make sense.
            history: buildChatHistory(previousMessages),
          });
          const result: RefractiveResult = JSON.parse(resultJson);

          // Build a clean, minimal footer — no internal debug info
          const timeSec = result.processing_time_ms
            ? `${(result.processing_time_ms / 1000).toFixed(1)}s`
            : "";
          const metaLine = timeSec
            ? `\n\n───\n${timeSec} · local inference · factual claims not independently verified`
            : "";

          const aiContent = result.response + metaLine;
          const aiMsg: Message = {
            id: crypto.randomUUID(),
            role: "ai",
            content: aiContent,
            timestamp: new Date(),
            agent: result.agent_used,
            truncated: result.truncated === true,
            contextNodes: result.context_nodes,
            conversationId: result.conversation_id,
            userQuestion: input,
            transparency: {
              query_type: result.query_type || result.intent.intent_type || "Unknown",
              natural_band: result.natural_band || result.agent_used || "default",
              applied_band: result.applied_band || result.agent_used || "default",
              context_nodes_used: result.context_nodes?.length ?? 0,
              model_used: result.model_used || "local (routing not reported)",
              domain_detected: result.domain_detected || "General",
            },
          };
          setMessages((prev) => [...prev, aiMsg]);
          attachReceipt(aiMsg.id, {
            question: input,
            answer: result.response,
            model: result.model_used || settings.defaultModel || "mistral",
            agent: result.agent_used,
            context_node_ids: result.context_nodes ?? [],
          });

          if (voiceEnabled) {
            voiceSpeak(result.response);
          }

          onIntentProcessed(result.agent_used, result.collaboration ?? undefined, result.collaboration?.debate ?? null);

          // Alive Graph: auto-strengthen related edges
          try {
            const keywords = input.split(/\s+/).filter(w => w.length > 3).slice(0, 5);
            if (keywords.length > 0) {
              await invoke("strengthen_related_edges", { keywords });
            }
          } catch { /* non-critical */ }

          await refreshSuggestions(input, aiMsg.id);

          // ── Prism Refraction: generate alternative perspective in background ──
          // Non-blocking — fires after the primary response is already displayed.
          // The alternative appears as an expandable "See another perspective" option.
          generateRefractionAlternative(input, aiMsg.id);

        } catch (e) {
          setMessages((prev) => [...prev, buildErrorMessage(e, settings)]);
        }
      }
    } catch (err) {
      setMessages((prev) => [...prev, buildErrorMessage(err, settings)]);
    } finally {
      if (processingTimerRef.current) {
        clearInterval(processingTimerRef.current);
        processingTimerRef.current = null;
      }
      setIsProcessing(false);
      setProcessingPhase("");
      setProcessingElapsed(0);
    }
  }

  // Keep ref in sync so event listeners always call the latest handleIntent
  handleIntentRef.current = handleIntent;

  // ── Contextual Screen Awareness (Phase 7) ──
  // Captures the screen via Rust, sends to a local vision model, and injects
  // the extracted context into the conversation as if the user pasted it.
  async function handleScreenRead(userPrompt?: string) {
    const label = userPrompt?.trim() || "Summarize what I'm looking at";

    const userMsg: Message = {
      id: crypto.randomUUID(),
      role: "user",
      content: `🖥️ [Screen Read]\n${label}`,
      timestamp: new Date(),
    };
    setMessages((prev) => [...prev, userMsg]);
    setIsProcessing(true);
    processingStartRef.current = Date.now();
    setProcessingElapsed(0);
    processingTimerRef.current = setInterval(() => {
      setProcessingElapsed(Math.floor((Date.now() - processingStartRef.current) / 1000));
    }, 1000);
    clearLiveSteps();

    try {
      setProcessingPhase("Capturing screen…");

      const resultJson = await invoke<string>("read_screen", {
        prompt: label,
        ollamaUrl: settings.ollamaUrl || null,
      });

      const result: { context: string; model: string; auto_routed: boolean } =
        JSON.parse(resultJson);

      setProcessingPhase("");

      const metaLine = `\n\n───\n🖥️ Screen Read · ${result.model}${result.auto_routed ? " (auto-routed)" : ""} · 100% local`;
      const aiMsgId = crypto.randomUUID();
      const aiMsg: Message = {
        id: aiMsgId,
        role: "ai",
        content: result.context + metaLine,
        timestamp: new Date(),
        agent: "Screen Reader",
      };
      setMessages((prev) => [...prev, aiMsg]);

      if (voiceEnabled) {
        voiceSpeak(result.context);
      }

      onIntentProcessed("Screen Reader");
      await refreshSuggestions(label, aiMsgId);
    } catch (err) {
      setMessages((prev) => [...prev, buildErrorMessage(err, settings)]);
    } finally {
      if (processingTimerRef.current) {
        clearInterval(processingTimerRef.current);
        processingTimerRef.current = null;
      }
      setIsProcessing(false);
      setProcessingPhase("");
      setProcessingElapsed(0);
    }
  }

  // ── Prism Refraction — background alternative perspective generation ──
  // After the primary response is shown, this fires a background request
  // to generate an alternative from a contrasting cognitive band.
  async function generateRefractionAlternative(question: string, messageId: string) {
    try {
      const resultJson = await invoke<string>("generate_refraction_alternative", {
        question,
        model: settings.defaultModel || "mistral",
      });
      const alt: RefractionAlternative = JSON.parse(resultJson);
      setMessages((prev) =>
        prev.map((m) => (m.id === messageId ? { ...m, refractionAlternative: alt } : m))
      );
    } catch (e) {
      // Non-critical — if refraction fails, the primary response is still there.
      console.warn("[Refraction] Alternative generation failed:", e);
    }
  }

  // ── Prism Refraction — user selects preferred cognitive band ──
  // When the user clicks "Prefer this style", we signal the backend
  // to reinforce that band in the cognitive profile.
  async function selectRefractionPreference(band: string) {
    try {
      await invoke("select_refraction_preference", { band });
    } catch (e) {
      console.warn("[Refraction] Preference signal failed:", e);
    }
  }

  // ── Response Feedback — closed-loop learning ──
  // When a user clicks 👍 or 👎, this sends the signal to the Spectrum Graph
  // so edge weights are adjusted and good answers become few-shot examples.
  async function submitFeedback(messageId: string, rating: "good" | "bad") {
    const msg = messages.find((m) => m.id === messageId);
    if (!msg || msg.role !== "ai") return;

    const ratingValue = rating === "good" ? 1 : -1;

    try {
      await invoke("submit_response_feedback", {
        conversationId: msg.conversationId || "",
        question: msg.userQuestion || "",
        response: msg.content,
        rating: ratingValue,
        contextNodes: msg.contextNodes || [],
        model: settings.defaultModel || "mistral",
      });

      // Update local message state with feedback
      setMessages((prev) =>
        prev.map((m) => (m.id === messageId ? { ...m, feedback: rating } : m))
      );
    } catch (e) {
      console.error("[Feedback] Failed to submit:", e);
    }
  }

  // ── Project Review approval gates ──
  // Approve: consumes the scan_id (one-shot token) and runs the read-only review.
  async function approveProjectReview(messageId: string) {
    const msg = messages.find((m) => m.id === messageId);
    const review = msg?.reviewRequest;
    if (!review || review.status !== "pending") return;

    setMessages((prev) =>
      prev.map((m) =>
        m.id === messageId && m.reviewRequest
          ? { ...m, reviewRequest: { ...m.reviewRequest, status: "approved" } }
          : m,
      ),
    );

    setIsProcessing(true);
    processingStartRef.current = Date.now();
    setProcessingElapsed(0);
    processingTimerRef.current = setInterval(() => {
      setProcessingElapsed(Math.floor((Date.now() - processingStartRef.current) / 1000));
    }, 1000);
    clearLiveSteps();
    setProcessingPhase(`Reviewing ${review.projectName} (read-only)…`);

    try {
      const reportJson = await invoke<string>("run_project_review", {
        scanId: review.scanId,
        model: settings.defaultModel || null,
      });
      const report = JSON.parse(reportJson) as ReviewReportPayload;

      const aiMsg: Message = {
        id: crypto.randomUUID(),
        role: "ai",
        content: formatReportMarkdown(report),
        timestamp: new Date(),
        agent: "Code Reviewer",
        attachment: {
          path: report.report_docx_path,
          filename: report.report_docx_filename,
          kind: "docx",
        },
      };
      setMessages((prev) => [...prev, aiMsg]);
      onIntentProcessed("Code Reviewer");
    } catch (err) {
      setMessages((prev) => [...prev, buildErrorMessage(err, settings)]);
    } finally {
      if (processingTimerRef.current) {
        clearInterval(processingTimerRef.current);
        processingTimerRef.current = null;
      }
      setIsProcessing(false);
      setProcessingPhase("");
      setProcessingElapsed(0);
    }
  }

  // Decline: discards the pending scan server-side; nothing was ever read.
  async function declineProjectReview(messageId: string) {
    const msg = messages.find((m) => m.id === messageId);
    const review = msg?.reviewRequest;
    if (!review || review.status !== "pending") return;

    try {
      await invoke("cancel_project_review", { scanId: review.scanId });
    } catch {
      // State cleanup is best-effort; the scan_id is one-shot anyway.
    }
    setMessages((prev) =>
      prev.map((m) =>
        m.id === messageId && m.reviewRequest
          ? { ...m, reviewRequest: { ...m.reviewRequest, status: "declined" } }
          : m,
      ),
    );
  }

  return {
    messages,
    isProcessing,
    processingPhase,
    processingElapsed,
    pendingIntent,
    setPendingIntent,
    conversationRef,
    handleIntent,
    handleScreenRead,
    clearConversation,
    submitFeedback,
    selectRefractionPreference,
    approveProjectReview,
    declineProjectReview,
  };
}

// Error-card construction lives in src/lib/errors.ts (buildErrorMessage) so it
// can be unit-tested without dragging in the Tauri runtime — wrong blame in an
// error card is itself a bug class (a Screen Recording denial once rendered as
// "model not available").
