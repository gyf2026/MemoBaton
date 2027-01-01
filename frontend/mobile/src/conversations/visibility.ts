import { ui } from "../../../shared/src/ui.ts";
import type { MemoryItem, TodoItem, ProjectRecord } from "../../../shared/src/types.ts";
import { formatLocalTime, sourceLabel } from "../../../shared/ui/domain.ts";

// The dialogue index is project-aware. The unscoped transcript and memory
// feeds have their own policy, reflected by get_transcripts in allowed_tools.
export function visibleData(identity: { allowed_tools: string[]; scopes: string[] }) {
  const tools = new Set(identity.allowed_tools);
  const ai = tools.has("list_agent_conversations") && tools.has("list_project_history");
  const todo = tools.has("list_todos");
  const segment = tools.has("get_transcripts");
  const memory = tools.has("search_memories") || (segment && ai);
  return { ai, todo, segment, memory };
}

type FeedTime = Pick<MemoryItem, "source" | "time" | "kind" | "covers_from" | "created_at">;
function local(instant?: string | null) {
  if (!instant || !Number.isFinite(Date.parse(instant))) return "";
  return formatLocalTime(instant);
}
export function resultTime(item: FeedTime) {
  const event = local(item.covers_from);
  const created = local(item.created_at) || local(item.time);
  const labels = [sourceLabel(item.source)];
  if (item.kind === "segment") {
    const recorded = local(item.time) || created;
    if (recorded) labels.push(ui("录音 ", "Recording ") + recorded);
  } else {
    if (event) labels.push(ui("发生 ", "Occurred ") + event);
    if (created && created !== event)
      labels.push((event || item.kind === "scene" ? ui("整理 ", "Organized ") : ui("记录 ", "Recorded ")) + created);
  }
  return labels.filter(Boolean).join(" · ");
}

export function todoCaption(
  task: Pick<TodoItem, "title" | "due" | "project_id">,
  projects: ReadonlyMap<string, string>,
) {
  return [task.title, task.project_id ? projects.get(task.project_id) : ui("无项目", "No project"), local(task.due)]
    .filter(Boolean)
    .join(" · ");
}

export function hiddenCaptions(tasks: TodoItem[], projects: Pick<ProjectRecord, "id" | "display_name">[]) {
  const names = new Map(projects.map((p) => [p.id, p.display_name]));
  const captions = new Map(projects.map((p) => ["project:" + p.id, p.display_name]));
  for (const task of tasks) captions.set("task:" + task.id, todoCaption(task, names));
  return captions;
}

export function canEditProject(scopes: readonly string[], _id?: string) {
  return scopes.includes("owner") || scopes.includes("project:write");
}
