import { spawn } from "node:child_process";
import { Type } from "typebox";

const PROOF_KEY = "lucidos-gate";
const QUESTION_TOOL = "ask_user_question";
const SIBLING_REFUSAL =
  "Blocked: ask_user_question must be the only tool call in its message. " +
  "Wait for the answer, then make this call again if it is still needed.";
const USER_BASH_REFUSAL = "Blocked: Lucidos runs no shell command outside a gated tool call.";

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
                    "Picking it ends your turn. Never for an option that promises work.",
                }),
              ),
              quiet_reply: Type.Optional(
                Type.String({
                  description: "Quiet options only: the fixed answer the thread shows when this is picked.",
                }),
              ),
            }),
          ]),
          {
            description:
              "2-4 answers: a short label, or {label, description}. Omit for free text. " +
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

  pi.registerCommand(PROOF_KEY, {
    description: `proof ${nonce}`,
    handler: async () => {},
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
