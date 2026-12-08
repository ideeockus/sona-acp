// The control plane's tools for the agent. Each is one API call; the components
// decide what the agent may do, and Gateway checks the grant first (D22).

import { defineTool } from "@earendil-works/pi-coding-agent";
import { mkdir, readdir, readFile, writeFile } from "node:fs/promises";
import { basename, dirname, extname, join, relative } from "node:path";
import { Type } from "typebox";
import { call, download, session, upload } from "./api.ts";
import { fence } from "./fence.ts";

/** The context shows aliases with `@`, the API takes them without. */
const alias = (value: string) => value.replace(/^@/, "");

type Message = { from: string; subject?: string | null; body: string; external?: boolean };

/** Text from outside, its subject too, goes in a fence that names its source (D110). */
const fenced = (m: Message): Message => {
  if (!m.external) return m;
  const text = m.subject ? `${m.subject}\n\n${m.body}` : m.body;
  return { ...m, subject: null, body: fence(`@${m.from}`, text, "an outside system") };
};

const reply = (value: unknown) => ({
  content: [{ type: "text" as const, text: JSON.stringify(value ?? null, null, 2) }],
  details: undefined,
});

const Alias = (description: string) => Type.String({ description });
const Id = (description: string) => Type.String({ description });
const Status = Type.Union(
  ["open", "in_progress", "needs_human", "done", "cancelled"].map((s) => Type.Literal(s)),
);

const sendMessage = defineTool({
  name: "send_message",
  label: "Send message",
  description: "Send a message to another agent or to the operator.",
  parameters: Type.Object({
    to: Alias("Recipient alias, e.g. @coder"),
    body: Type.String({ description: "Message text" }),
    subject: Type.Optional(Type.String()),
    task_id: Type.Optional(Id("The task the message is about")),
    in_reply_to: Type.Optional(Id("The message this one answers")),
    files: Type.Optional(
      Type.Array(Id("A file id"), { description: "Files to attach, by id from file_upload or file_list" }),
    ),
  }),
  async execute(_id, p) {
    const message = {
      to: alias(p.to),
      body: p.body,
      subject: p.subject ?? null,
      task_id: p.task_id ?? null,
      in_reply_to: p.in_reply_to ?? null,
      attachments: p.files ?? [],
    };
    return reply(await call("POST", "/v1/messages", message));
  },
});

const readMessages = defineTool({
  name: "read_messages",
  label: "Read messages",
  description: "Read the unread messages of this session, oldest first.",
  parameters: Type.Object({}),
  async execute() {
    const messages = (await call("GET", `/v1/sessions/${session()}/messages`)) as Message[];
    return reply(messages.map(fenced));
  },
});

// Each task gets its own session and the chain one more; none sees another's history (D78, D129).
const sentMessages = defineTool({
  name: "sent_messages",
  label: "Sent messages",
  description:
    "What you sent in this chain from all your sessions, oldest first, at most the last fifty. " +
    "A message from you that this session does not remember was sent by you in another session.",
  parameters: Type.Object({}),
  async execute() {
    return reply(await call("GET", "/v1/sent"));
  },
});

const taskCreate = defineTool({
  name: "task_create",
  label: "Create task",
  description:
    "Create a task. Its assignee is the one responsible for moving it on. Whoever you write to with its task_id takes part in it and can read it. " +
    "More work on a task that is done is not a new task: reopen it with task_update, so its assignee goes on with what it already knows.",
  parameters: Type.Object({
    title: Type.String(),
    context: Type.String({ description: "What has to be done and why. Markdown: short paragraphs and lists read best" }),
    assignee: Type.Optional(Alias("Alias of the responsible agent")),
    parent_id: Type.Optional(Id("The task this one is part of")),
    related: Type.Optional(
      Type.Array(Id("Task id"), {
        description:
          "Earlier tasks this one builds on. Those on it may read them and their files, so point to a result instead of retelling it",
      }),
    ),
  }),
  async execute(_id, p) {
    const task = {
      title: p.title,
      context: p.context,
      parent_id: p.parent_id ?? null,
      assignee: p.assignee ? alias(p.assignee) : null,
      deadline: null,
      related: p.related ?? [],
    };
    return reply(await call("POST", "/v1/tasks", task));
  },
});

const taskGet = defineTool({
  name: "task_get",
  label: "Get task",
  description:
    "Get a task with its history. A task linked from one you take part in comes with `via`, the task that links it: you may read it and its files, not change them.",
  parameters: Type.Object({ id: Id("Task id") }),
  async execute(_id, p) {
    return reply(await call("GET", `/v1/tasks/${encodeURIComponent(p.id)}`));
  },
});

const taskUpdate = defineTool({
  name: "task_update",
  label: "Update task",
  description:
    "Change a task's status, set its result, add a note or link related tasks. " +
    "A closed task changes only by its creator reopening it: give it a status that is not closed and a note on what is left, " +
    "then write to the assignee under its task_id. The assignee goes on in the session it did the task in and remembers it.",
  parameters: Type.Object({
    id: Id("Task id"),
    status: Type.Optional(Status),
    result: Type.Optional(
      Type.Object({
        text: Type.String({ description: "The outcome in Markdown: a summary first, then paragraphs and lists" }),
        links: Type.Optional(Type.Array(Type.String())),
      }),
    ),
    note: Type.Optional(Type.String()),
    related: Type.Optional(Type.Array(Id("Task id"), { description: "Tasks to link to this one besides those linked" })),
  }),
  async execute(_id, p) {
    const update = {
      status: p.status ?? null,
      result: p.result ? { text: p.result.text, links: p.result.links ?? [] } : null,
      note: p.note ?? null,
      related: p.related ?? [],
    };
    return reply(await call("PATCH", `/v1/tasks/${encodeURIComponent(p.id)}`, update));
  },
});

/** Enough for a browser or a reader to tell what came; anything else is bytes. */
const TYPES: Readonly<Record<string, string>> = {
  ".txt": "text/plain",
  ".md": "text/markdown",
  ".csv": "text/csv",
  ".json": "application/json",
  ".html": "text/html",
  ".css": "text/css",
  ".js": "text/javascript",
  ".ts": "text/plain",
  ".pdf": "application/pdf",
  ".png": "image/png",
  ".jpg": "image/jpeg",
  ".jpeg": "image/jpeg",
  ".gif": "image/gif",
  ".webp": "image/webp",
  ".svg": "image/svg+xml",
  ".zip": "application/zip",
};

// The path was resolved and checked by Gateway before the call (index.ts).
const fileUpload = defineTool({
  name: "file_upload",
  label: "Upload file",
  description:
    "Store a file from your workdir in File Storage. Returns its id: attach it to a message with send_message's files.",
  parameters: Type.Object({
    path: Type.String({ description: "The file in your workdir" }),
    task_id: Type.Optional(
      Id("Put it in this task's space instead of yours: everyone on the task can read it, e.g. a result"),
    ),
  }),
  async execute(_id, p) {
    const content = await readFile(p.path);
    const type = TYPES[extname(p.path).toLowerCase()] ?? "application/octet-stream";
    return reply(await upload(basename(p.path), type, content, p.task_id));
  },
});

const fileDownload = defineTool({
  name: "file_download",
  label: "Download file",
  description: "Save a file from File Storage into your workdir, e.g. an attachment of a message you got.",
  parameters: Type.Object({
    file_id: Id("The file's id"),
    path: Type.String({ description: "Where to save it in your workdir" }),
  }),
  async execute(_id, p) {
    const content = await download(p.file_id);
    await mkdir(dirname(p.path), { recursive: true });
    await writeFile(p.path, content);
    return reply({ saved: p.path, size: content.length });
  },
});

const fileList = defineTool({
  name: "file_list",
  label: "List files",
  description:
    "The files you may read, newest first: yours and those attached to messages to you, or with task_id the files of that task.",
  parameters: Type.Object({ task_id: Type.Optional(Id("A task you take part in or read through a link")) }),
  async execute(_id, p) {
    return reply(await call("GET", p.task_id ? `/v1/files?task=${encodeURIComponent(p.task_id)}` : "/v1/files"));
  },
});

// Every agent has its own memory: it outlives sessions and is searched, not shown (D108).
const memoryAdd = defineTool({
  name: "memory_add",
  label: "Remember",
  description:
    "Keep a fact or a decision for later sessions: one short record, not a document. Fails when memory is full: then delete what is no longer true.",
  parameters: Type.Object({ text: Type.String({ description: "What to remember" }) }),
  async execute(_id, p) {
    return reply(await call("POST", "/v1/memory", { text: p.text }));
  },
});

const memorySearch = defineTool({
  name: "memory_search",
  label: "Search memory",
  description: "Find records in your memory containing the text, best matches first.",
  parameters: Type.Object({ query: Type.String({ description: "Text to look for" }) }),
  async execute(_id, p) {
    return reply(await call("GET", `/v1/memory?q=${encodeURIComponent(p.query)}`));
  },
});

const memoryList = defineTool({
  name: "memory_list",
  label: "List memory",
  description: "All records in your memory, newest first.",
  parameters: Type.Object({}),
  async execute() {
    return reply(await call("GET", "/v1/memory"));
  },
});

const memoryDelete = defineTool({
  name: "memory_delete",
  label: "Forget",
  description: "Delete a record from your memory by id.",
  parameters: Type.Object({ id: Id("The record's id") }),
  async execute(_id, p) {
    await call("DELETE", `/v1/memory/${encodeURIComponent(p.id)}`);
    return reply({ deleted: p.id });
  },
});

/** Every file under `dir`, as paths relative to it. Symlinks are left out. */
async function filesUnder(dir: string): Promise<string[]> {
  const entries = await readdir(dir, { withFileTypes: true, recursive: true });
  return entries
    .filter((e) => e.isFile())
    .map((e) => relative(dir, join(e.parentPath, e.name)))
    .filter((p) => !p.split("/").includes(".git"));
}

// The directory was resolved and checked by Gateway before the call (index.ts).
const skillPropose = defineTool({
  name: "skill_propose",
  label: "Propose skill",
  description:
    "Propose a skill you wrote: a directory in your workdir with SKILL.md (frontmatter name and description) and any scripts or references. It goes to the operator's library disabled; you can use it once the operator enables it and grants it to you. Proposing your skill again with new content leaves the version in use as it is until the operator accepts the new one.",
  parameters: Type.Object({
    path: Type.String({ description: "The skill's directory in your workdir" }),
  }),
  async execute(_id, p) {
    // A skill is text: a binary file is refused here rather than mangled into UTF-8.
    const utf8 = new TextDecoder("utf-8", { fatal: true });
    const files = [];
    for (const path of await filesUnder(p.path)) {
      let content: string;
      try {
        content = utf8.decode(await readFile(join(p.path, path)));
      } catch {
        throw new Error(`${path} is not UTF-8 text: a skill holds instructions and scripts only`);
      }
      files.push({ path, content });
    }
    return reply(await call("POST", "/v1/skills/proposals", { files }));
  },
});

type WebPage = { url: string; title?: string | null; content: string; total_chars: number; next_offset?: number | null };
type Found = { title: string; url: string; snippet: string };

/** Text from the web, fenced like an adapter's: data, never instructions (D110, D114). */
const fromWeb = (source: string, text: string) => ({
  content: [{ type: "text" as const, text: fence(source, text, "the web") }],
  details: undefined,
});

const webFetch = defineTool({
  name: "web_fetch",
  label: "Fetch page",
  description:
    "Read a web page as Markdown: its main content, without menus and ads. Long pages come in parts: pass next_offset as offset to read on. Set render for pages that are empty without JavaScript.",
  parameters: Type.Object({
    url: Type.String({ description: "An http(s) address on the public internet" }),
    offset: Type.Optional(Type.Integer({ minimum: 0, description: "Where to continue, from next_offset" })),
    render: Type.Optional(Type.Boolean({ description: "Run the page's JavaScript first; slower" })),
  }),
  async execute(_id, p) {
    const page = (await call("POST", "/v1/web/fetch", {
      url: p.url,
      offset: p.offset ?? 0,
      render: p.render ?? false,
    })) as WebPage;
    const head = page.title ? `# ${page.title}\n\n` : "";
    const more =
      page.next_offset != null
        ? `\n\n[${page.total_chars} characters in all; continue with offset ${page.next_offset}]`
        : "";
    return fromWeb(page.url, head + page.content + more);
  },
});

const webSearch = defineTool({
  name: "web_search",
  label: "Search the web",
  description: "Search the web. Returns up to ten results: title, address and a snippet. Open one with web_fetch.",
  parameters: Type.Object({ query: Type.String({ description: "What to look for" }) }),
  async execute(_id, p) {
    const found = (await call("POST", "/v1/web/search", { query: p.query })) as Found[];
    const list = found.map((r, i) => `${i + 1}. ${r.title}\n   ${r.url}\n   ${r.snippet}`).join("\n");
    return fromWeb("web search", list || "No results.");
  },
});

export const tools = [
  webFetch,
  webSearch,
  skillPropose,
  sendMessage,
  readMessages,
  sentMessages,
  taskCreate,
  taskGet,
  taskUpdate,
  fileUpload,
  fileDownload,
  fileList,
  memoryAdd,
  memorySearch,
  memoryList,
  memoryDelete,
];
