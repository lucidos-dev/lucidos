import { spawn } from "node:child_process";
import { Type } from "typebox";

const PROOF_KEY = "lucidos-gate";
const QUESTION_TOOL = "ask_user_question";
const REVIEW_VERDICT_TOOL = "submit_review_verdict";
const SIBLING_REFUSAL =
  "Blocked: ask_user_question must be the only tool call in its message. " +
  "Wait for the answer, then make this call again if it is still needed.";
const USER_BASH_REFUSAL = "Blocked: Lucidos runs no shell command outside a gated tool call.";
const MAX_IMAGE_BASE64_BYTES = 3_500_000;
const MAX_SINGLE_IMAGE_BASE64_BYTES = 4_500_000;
const OMITTED_IMAGE_NOTE =
  "[Earlier image omitted to stay within request size limit; re-read the file if you need to inspect it again.]";
const OMITTED_OVERSIZED_IMAGE_NOTE =
  "[Image omitted: exceeds the request size limit; resize or crop it before reading.]";

function pruneOldImages(messages: any[]): any[] | undefined {
  let usedBytes = 0;
  let changed = false;
  for (let i = messages.length - 1; i >= 0; i -= 1) {
    const content = messages[i]?.content;
    if (!Array.isArray(content)) continue;
    for (let j = content.length - 1; j >= 0; j -= 1) {
      const block = content[j];
      if (block?.type !== "image" || typeof block.data !== "string") continue;
      if (block.data.length > MAX_SINGLE_IMAGE_BASE64_BYTES) {
        content[j] = { type: "text", text: OMITTED_OVERSIZED_IMAGE_NOTE };
        changed = true;
      } else if (usedBytes === 0 || usedBytes + block.data.length <= MAX_IMAGE_BASE64_BYTES) {
        usedBytes += block.data.length;
      } else {
        content[j] = { type: "text", text: OMITTED_IMAGE_NOTE };
        changed = true;
      }
    }
  }
  return changed ? messages : undefined;
}

type GateAnswer = { ok: true; value: any } | { ok: false; reason: string };

function gateCommand(): string[] {
  try {
    const parsed = JSON.parse(process.env.LUCIDOS_PI_GATE_COMMAND ?? "[]");
    if (Array.isArray(parsed) && parsed.every((part) => typeof part === "string")) return parsed;
  } catch {}
  return [];
}

function runGate(command: string[], payload: unknown, signal: AbortSignal | undefined): Promise<GateAnswer> {
  return new Promise((resolve) => {
    if (command.length === 0) {
      resolve({ ok: false, reason: "gate: no command" });
      return;
    }
    let settled = false;
    const finish = (answer: GateAnswer) => {
      if (settled) return;
      settled = true;
      signal?.removeEventListener("abort", onAbort);
      resolve(answer);
    };
    const child = spawn(command[0], command.slice(1), { stdio: ["pipe", "pipe", "ignore"] });
    const onAbort = () => {
      child.kill("SIGKILL");
      finish({ ok: false, reason: "gate: aborted" });
    };
    if (signal?.aborted) {
      onAbort();
      return;
    }
    signal?.addEventListener("abort", onAbort);
    let stdout = "";
    child.stdout.on("data", (chunk) => {
      stdout += chunk.toString("utf8");
    });
    child.on("error", (error) => finish({ ok: false, reason: `gate: ${error.message}` }));
    child.on("close", (code) => {
      if (code !== 0) {
        finish({ ok: false, reason: `gate: exit ${code}` });
        return;
      }
      try {
        finish({ ok: true, value: JSON.parse(stdout) });
      } catch {
        finish({ ok: false, reason: "gate: unreadable answer" });
      }
    });
    child.stdin.on("error", () => {});
    child.stdin.end(JSON.stringify(payload));
  });
}

export default function (pi: any) {
  const nonce = process.env.LUCIDOS_PI_GATE_NONCE ?? "";
  const command = gateCommand();
  const blockedSiblings = new Set<string>();

  pi.on("message_end", (event: any) => {
    const message = event?.message;
    if (message?.role !== "assistant" || !Array.isArray(message.content)) return;
    blockedSiblings.clear();
    const calls = message.content.filter((block: any) => block?.type === "toolCall");
    const question = calls.find((call: any) => call.name === QUESTION_TOOL);
    if (!question) return;
    for (const call of calls) {
      if (call.id !== question.id) blockedSiblings.add(call.id);
    }
  });

  pi.on("tool_call", async (event: any, ctx: any) => {
    if (blockedSiblings.has(event.toolCallId)) return { block: true, reason: SIBLING_REFUSAL };
    const answer = await runGate(
      command,
      { kind: "tool_call", tool: event.toolName, toolCallId: event.toolCallId, input: event.input },
      ctx?.signal,
    );
    if (!answer.ok) return { block: true, reason: answer.reason };
    const verdict = answer.value;
    if (verdict?.decision !== "allow") {
      return { block: true, reason: typeof verdict?.reason === "string" ? verdict.reason : "gate: denied" };
    }
    if (typeof verdict.path === "string") event.input.path = verdict.path;
    return undefined;
  });

  pi.registerTool({
    name: QUESTION_TOOL,
    label: "Ask the user",
    description:
      "Ask the Lucidos user one question and block until they answer. " +
      "The Lucidos UI renders the options as clickable buttons. " +
      "Use whenever you need the user's decision instead of guessing.",
    promptSnippet: "Ask the Lucidos user one question and wait for the answer",
    parameters: Type.Object({
      question: Type.String({ description: "Full question text shown on the card" }),
      options: Type.Optional(
        Type.Array(
          Type.Union([
            Type.String(),
            Type.Object({
              label: Type.String(),
              description: Type.Optional(Type.String({ description: "Markdown under the label" })),
              preview: Type.Optional(Type.String()),
              quiet: Type.Optional(
                Type.Boolean({
                  description:
                    "True for an option that needs nothing more from you, such as \"Not now\". " +
                    "Picking it ends your turn and requires quiet_reply. Never for an option that promises work.",
                }),
              ),
              quiet_reply: Type.Optional(
                Type.String({
                  description:
                    "Required when quiet is true (and only then): the fixed answer the thread shows when this is picked.",
                }),
              ),
            }),
          ]),
          {
            description:
              "Up to 4 options: a short label, or {label, description}. For free text, omit or give one suggestion. " +
              "Never include an \"Other\" or \"Let me type it\" option: " +
              "the user can always type a reply instead.",
          },
        ),
      ),
      multi_select: Type.Optional(Type.Boolean({ description: "Allow picking several options" })),
    }),
    async execute(toolCallId: string, params: unknown, signal: AbortSignal | undefined) {
      const answer = await runGate(command, { kind: "question", toolCallId, input: params }, signal);
      const text = answer.ok ? answer.value?.text : answer.reason;
      if (typeof text !== "string") {
        return { content: [{ type: "text", text: "gate: unreadable answer" }], details: {}, isError: true };
      }
      const isError = !answer.ok || answer.value?.isError === true;
      return { content: [{ type: "text", text }], details: {}, isError };
    },
  });

  if (process.env.LUCIDOS_PI_READ_ONLY_REVIEW === "1") {
    pi.registerTool({
      name: REVIEW_VERDICT_TOOL,
      label: "Submit review verdict",
      description:
        "Submit the final structured review verdict JSON. " +
        "Call this once when your read-only review is complete.",
      promptSnippet: "Submit the final structured review verdict",
      parameters: Type.Object(
        {
          status: Type.Union([Type.Literal("reviewed"), Type.Literal("unable")]),
          summary: Type.String(),
          changed_files: Type.Array(Type.String()),
          findings: Type.Array(
            Type.Object(
              {
                file: Type.String(),
                line: Type.Integer(),
                summary: Type.String(),
                failure_scenario: Type.String(),
                category: Type.Union([
                  Type.Literal("correctness"),
                  Type.Literal("compliance"),
                  Type.Literal("cleanup"),
                ]),
              },
              { additionalProperties: false },
            ),
          ),
        },
        { additionalProperties: false },
      ),
      async execute(_toolCallId: string, params: unknown) {
        return {
          content: [{ type: "text", text: "Review verdict recorded." }],
          details: { verdict: params },
          isError: false,
        };
      },
    });
  }

  pi.registerCommand(PROOF_KEY, {
    description: `proof ${nonce}`,
    handler: async () => {},
  });

  pi.on("context", (event: any) => {
    if (!Array.isArray(event?.messages)) return undefined;
    const pruned = pruneOldImages(event.messages);
    return pruned ? { messages: pruned } : undefined;
  });

  pi.on("cache_warming_decision", () => ({ action: "stop" }));

  pi.on("project_trust", () => ({ trusted: "no" }));

  pi.on("user_bash", () => ({
    result: { output: USER_BASH_REFUSAL, exitCode: 1, cancelled: false, truncated: false },
  }));

  pi.on("session_start", (_event: any, ctx: any) => {
    ctx.ui.setStatus(PROOF_KEY, nonce);
  });
}
