import { useEffect, useRef } from "react";
import { ui } from "../../../shared/src/ui.ts";
import { Icon } from "../../../shared/ui/Visual";
import { formatDuration } from "../components/statusHelpers";
import type { MobileAppController, MobileAppSnapshot } from "../state/appController";

export const states = { idle: ui("准备录音", "Ready to record"), recording: ui("正在录音", "Recording"), paused: ui("录音已暂停", "Paused"), interrupted: ui("录音已中断", "Interrupted") };

// Keep one subscription across tabs, even with the panel and floating control hidden.
export function useRecorderUpdates(controller: MobileAppController | null, snapshot: MobileAppSnapshot | null) {
  const { status, queuedClips, retryState } = snapshot?.recorder ?? {};
  // Stop is asynchronous. The host can report idle before publishing the last clip.
  const previous = useRef(status);
  useEffect(() => {
    const stopped = previous.current !== "idle" && status === "idle";
    previous.current = status;
    if (!controller || !stopped) return;
    const timers = [350, 1500, 3500].map((ms) =>
      window.setTimeout(() => void controller.refreshDeviceState(), ms),
    );
    return () => timers.forEach((id) => clearTimeout(id));
  }, [controller, status]);
  const interval =
    (status && status !== "idle") || retryState === ui("正在补传…", "Retrying uploads…")
      ? 1000
      : queuedClips || retryState
        ? 5000
        : 0;
  useEffect(() => {
    if (!controller || !interval) return;
    const id = window.setInterval(() => {
      if (!document.hidden) void controller.refreshDeviceState();
    }, interval);
    return () => clearInterval(id);
  }, [interval, controller]);
}

export function RecorderIndicator({ recorder, open, disabled }: {
  disabled?: boolean;
  recorder: MobileAppSnapshot["recorder"];
  open: () => void;
}) {
  const { status, elapsedSeconds } = recorder;
  if (status === "idle") return null;
  return (
    <button className="recorderBar" disabled={disabled} aria-haspopup="dialog" onClick={open}>
      <Icon name="mic" size={17} />
      {states[status]} · {formatDuration(elapsedSeconds)}
      <Icon name="chevron-right" size={17} />
    </button>
  );
}
