/** /read and Ctrl-R: pass the current branch to the Rust reader. */
import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { chmodSync, mkdirSync, statSync, unlinkSync, writeFileSync } from "node:fs";
import { createServer, type Server } from "node:net";
import { homedir } from "node:os";
import { join } from "node:path";
import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";

type Result = { code: number | null; stdout: string; stderr: string; missing?: boolean };
const BIN = join(homedir(), ".local", "bin");
const QUESTION_INSTRUCTION = "Put questions that need the user's answer under a `## Questions` heading as a numbered list; give suggested answers as nested `- ` items. Answers the user gives through Limpid arrive complete; only pull the Limpid page if they are unclear.";

let feedbackServer: Server | undefined;
let feedbackSock: string | undefined;
const PIPE_PREFIX = "\\\\.\\pipe\\";

function feedbackDirectory(): string {
	if (process.env.XDG_RUNTIME_DIR) return join(process.env.XDG_RUNTIME_DIR, "limpid");
	return join(homedir(), ".cache", "limpid", "run");
}

function bindFeedback(pi: ExtensionAPI, ctx: ExtensionContext): void {
	feedbackServer?.close();
	feedbackServer = undefined;
	if (feedbackSock) {
		try { unlinkSync(feedbackSock); } catch { /* already gone */ }
		feedbackSock = undefined;
	}
	const session = ctx.sessionManager.getSessionId();
	const digest = createHash("sha256").update(session).digest("hex").slice(0, 16);
	const server = createServer(connection => {
		let buffer = "";
		connection.setEncoding("utf8");
		connection.on("data", chunk => {
			buffer += chunk;
			const newline = buffer.indexOf("\n");
			if (newline < 0) return;
			const line = buffer.slice(0, newline);
			connection.end('{"ok":true}\n');
			try {
				const signal = JSON.parse(line);
				void pi.sendMessage(
					{customType: "limpid-feedback", content: signal.message, display: true},
					ctx.isIdle() ? {triggerTurn: true} : {deliverAs: "followUp"},
				);
			} catch { /* ignore malformed frames */ }
		});
	});
	server.on("error", () => {});
	if (process.platform === "win32") {
		const pipe = `${PIPE_PREFIX}limpid-pi-${digest}`;
		server.listen(pipe);
		server.unref();
		feedbackServer = server;
		feedbackSock = pipe;
		publishSession(ctx);
		return;
	}
	const directory = feedbackDirectory();
	mkdirSync(directory, { recursive: true, mode: 0o700 });
	const socketPath = join(directory, `${digest}.sock`);
	try { unlinkSync(socketPath); } catch { /* stale or absent */ }
	server.listen(socketPath, () => {
		try { chmodSync(socketPath, 0o600); } catch { /* best effort */ }
	});
	server.unref();
	feedbackServer = server;
	feedbackSock = socketPath;
	publishSession(ctx);
}

// Inside herdr-app, Alt-R finds this terminal's session here.
function publishSession(ctx: ExtensionContext): void {
	const terminal = process.env.HC_TERMINAL_ID;
	if (!terminal) return;
	try {
		const directory = join(homedir(), ".cache", "limpid", "herdr");
		mkdirSync(directory, { recursive: true });
		writeFileSync(join(directory, `${terminal}.session`), JSON.stringify({
			agent: "pi",
			session_id: ctx.sessionManager.getSessionId(),
			transcript: ctx.sessionManager.getSessionFile?.(),
		}));
	} catch { /* best effort */ }
}

function releaseFeedback(): void {
	feedbackServer?.close();
	feedbackServer = undefined;
	if (feedbackSock) {
		try { unlinkSync(feedbackSock); } catch { /* already gone */ }
		feedbackSock = undefined;
	}
}

function run(command: string, args: string[], input = ""): Promise<Result> {
	return new Promise(resolve => {
		let stdout = "";
		let stderr = "";
		const child = spawn(command, args, { stdio: ["pipe", "pipe", "pipe"] });
		const timer = setTimeout(() => child.kill("SIGKILL"), 30_000);
		child.stdout.on("data", chunk => (stdout += chunk));
		child.stderr.on("data", chunk => (stderr += chunk));
		child.on("error", () => {
			clearTimeout(timer);
			resolve({ code: null, stdout, stderr, missing: true });
		});
		child.on("close", code => {
			clearTimeout(timer);
			resolve({ code, stdout, stderr });
		});
		child.stdin.on("error", () => {});
		child.stdin.end(input);
	});
}

async function command(name: string, args: string[], input = ""): Promise<Result> {
	let result = await run(name, args, input);
	if (result.missing) result = await run(join(BIN, name), args, input);
	return result;
}

// Inside herdr-app, open the page in the limpid mod beside this terminal's
// pane, or hand it to the one already open there.
async function openInHerdr(path: string): Promise<boolean> {
	const terminal = process.env.HC_TERMINAL_ID;
	if (!terminal || process.env.LIMPID_HERDR === "0") return false;
	const directory = join(homedir(), ".cache", "limpid", "herdr");
	mkdirSync(directory, { recursive: true });
	writeFileSync(join(directory, `${terminal}.json`), JSON.stringify({ page: path }));
	try {
		if (Date.now() - statSync(join(directory, `${terminal}.alive`)).mtimeMs < 25_000) return true;
	} catch { /* no pane yet */ }
	const listed = await command("herdr-app", ["ls"]);
	if (listed.code !== 0) return false;
	let pane: string | undefined;
	try {
		for (const space of JSON.parse(listed.stdout).spaces ?? []) {
			for (const tab of space.tabs ?? []) {
				for (const entry of tab.terminals ?? []) {
					if (entry.terminal === terminal) pane = entry.pane;
				}
			}
		}
	} catch { return false; }
	if (!pane) return false;
	const args = { direction: "right", pane, mod: "limpid", props: { page: path, agent: terminal } };
	const split = await command("herdr-app", ["do", "pane.split", JSON.stringify(args)]);
	if (split.code !== 0) return false;
	await command("herdr-app", ["do", "pane.go", JSON.stringify({ direction: "right" })]);
	return true;
}

async function openTurns(pi: ExtensionAPI, spec: string, ctx: ExtensionContext): Promise<void> {
	const model = ctx.model?.name ?? ctx.model?.id;
	const input = JSON.stringify({
		model,
		session_id: ctx.sessionManager.getSessionId(),
		branch: ctx.sessionManager.getBranch(),
		feedback_sock: feedbackSock,
	});
	const page = await command("limpid-core", ["pi", spec], input);
	if (page.code !== 0) {
		process.stderr.write(`limpid: ${page.stderr.trim().split("\n")[0] || "could not render the turn"}\n`);
		return;
	}
	const path = page.stdout.trim();
	const inHerdr = await openInHerdr(path);
	const opened = inHerdr ? { code: 0, stdout: "", stderr: "" } : await command("limpid", ["--source-backed", path]);
	if (opened.code !== 0) {
		process.stderr.write(`limpid: ${opened.stderr.trim().split("\n")[0] || "could not open the page"}\n`);
		return;
	}
	const note = `The user opened Limpid page ${path}. Answers and comments arrive complete; only run \`limpid-core feedback ${path}\` if something is unclear.`;
	void pi.sendMessage(
		{customType: "limpid-open", content: note, display: false},
		{triggerTurn: false},
	);
}

export default function readExtension(pi: ExtensionAPI) {
	pi.on("before_agent_start", event => {
		if (!event.systemPromptOptions.promptGuidelines.includes(QUESTION_INSTRUCTION)) {
			event.systemPromptOptions.promptGuidelines.push(QUESTION_INSTRUCTION);
		}
	});
	pi.on("session_start", (_event, ctx) => bindFeedback(pi, ctx));
	pi.on("session_shutdown", () => releaseFeedback());
	pi.registerCommand("read", {
		description: "Open a response, or a Rust-style range of turns, in the Limpid viewer",
		handler: async (args, ctx) => {
			try { await ctx.waitForIdle(); } catch { /* not streaming */ }
			await openTurns(pi, args.trim() || "0", ctx);
		},
	});
	pi.registerShortcut("ctrl+r", {
		description: "Open the latest response in the Limpid viewer",
		handler: ctx => openTurns(pi, "0", ctx),
	});
}
