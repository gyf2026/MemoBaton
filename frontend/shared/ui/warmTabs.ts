import { useEffect } from "react";
import { activityQuery } from "./Activity";
import { loadCommitmentReviews, loadRecentFocus } from "./Agenda";
import { conversationQueries } from "./Conversations";
import { sections } from "./sections";
import type { Session } from "./session";

// Wait until visible subscribers have started. Only prime list prefixes and
// badges, never mount offscreen pages, dialogs, media or detail readers.
export function useWarmTabs(s: Session, homeActivity: boolean, restricted = false) {
  useEffect(() => {
    const store = s.remoteSnapshots;
    if (!store || restricted) return;
    const timer = setTimeout(() => {
      const tools = s.allowedTools;
      if (s.canReadTodos) {
        store.prefetch(JSON.stringify(["todos", undefined]), a => s.client.listTodos({}, a));
        if (s.canListTokens) {
          store.prefetch("recent-focus", a => loadRecentFocus(s, a));
          store.prefetch("commitment-reviews", a => loadCommitmentReviews(s, a));
        }
      }
      if (tools.has("list_project_history")) store.prefetch("projects", a => s.client.listProjects({}, a));
      for (const home of [false, true]) {
        if (s.canReadChats) {
          const q = conversationQueries(s, home);
          for (const key of ["independent", "groups"] as const) {
            store.prefetch(key + ":" + q.scope, async signal => {
              const page = await q[key](signal);
              return { depth: 1, items: page.items, next: page.has_more ? page.next_cursor : null };
            });
          }
        }
        if (s.canReadActivity && (!home || homeActivity)) {
          const load = activityQuery(s, home, !home);
          store.prefetch("activity:" + sections[home ? "today" : "audio"][0],
            async signal => ({ depth: 1, ...await load(signal) }));
        }
      }
      if (s.canListTokens && s.canReadSegments) {
        store.prefetch("voiceprint", a => s.client.getVoiceprintStatus(a));
        if (s.mobile) store.prefetch("failures", a => s.client.getTranscriptionFailures(a));
      }
    }, 800);
    return () => clearTimeout(timer);
  }, [s, homeActivity, restricted]);
}
