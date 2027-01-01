import { ui } from "../../shared/src/ui.ts";
import { ApiError } from "@memobaton/shared";
import { useAction } from "./hooks";
import type { Session } from "./session";

export function RecognitionRetry({ s, id, changed }: { s: Session; id: number; changed: () => void }) {
  const action = useAction();
  return (
    <div className="retry-recognition">
      <button
        className="link"
        disabled={action.busy}
        onClick={() =>
          void action.run(async () => {
            try {
              const response = await s.client.retryTranscription(id);
              if (!response.queued) return ui("未重新入队，请刷新后核对录音及处理状态。", "Not queued. Refresh to check recording status.");
              changed();
            } catch (error) {
              if (error instanceof ApiError && error.status === 409)
                return ui("录音已修订或状态已变化，未覆盖已有内容。请刷新后核对。", "Recording or status changed. Existing content kept. Refresh to review.");
              throw error;
            }
          })
        }
      >
        {action.busy ? ui("正在提交…", "Submitting…") : ui("重试", "Retry")}
      </button>
      <output>{action.message}</output>
    </div>
  );
}
