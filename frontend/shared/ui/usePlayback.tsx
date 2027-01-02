import { ui, english } from "../../shared/src/ui.ts";
import { ApiError } from "@memobaton/shared";
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import type { Session } from "./session";

type Clip = Awaited<ReturnType<Session["client"]["recordingWindow"]>>;
type Player = { request?: AbortController; clip?: Clip; url?: string; stop: () => void };
const active = new WeakMap<Session["client"], Player>();

export function usePlayback(
  s: Session,
  id: number | undefined,
  cue: number,
  inline: boolean,
  error: (e?: unknown) => void,
  segmentId?: number,
) {
  const { client, canPlaySpeech } = s;
  // A segment WAV has its own time origin. Subsequent seeks are relative to that WAV.
  const initialCue = segmentId == null ? cue : 0;
  const audio = useRef<HTMLAudioElement>(null);
  const [loading, busy] = useState(false);
  const [source, show] = useState<{ url: string; clip: Clip; cue: number; autoplay: boolean }>();
  const player = useRef<Player>({ stop });
  const state = player.current;

  function stop() {
    state.request?.abort();
    const element = audio.current;
    if (element) {
      element.pause();
      element.removeAttribute("src");
      element.load();
    }
    if (state.url) URL.revokeObjectURL(state.url);
    state.clip = state.url = state.request = undefined;
    if (active.get(client) === state) active.delete(client);
    show(undefined);
    busy(false);
  }

  async function seek(at: number, autoplay: boolean) {
    if (!canPlaySpeech) return;
    const other = active.get(client);
    // Hand off at most one window. The client verifies recording, principal and session.
    const previous = other?.clip;
    if (other !== state) other?.stop();
    active.set(client, state);
    state.request?.abort();
    audio.current?.pause();
    const ctl = new AbortController();
    state.request = ctl;
    busy(true);
    error();
    try {
      if (segmentId == null && id == null) return;
      const clip = segmentId != null
        ? await client.segmentAudioWindow(segmentId, ctl.signal, at, previous)
        : await client.recordingWindow(id!, ctl.signal, at, previous);
      if (ctl.signal.aborted) return;
      if (state.url && state.clip === clip && audio.current) {
        audio.current.currentTime = Math.max(0, at - clip.start);
        if (autoplay) void audio.current.play().catch(() => {});
      } else {
        if (state.url) URL.revokeObjectURL(state.url);
        state.clip = clip;
        state.url = URL.createObjectURL(clip.blob);
        show({ url: state.url, clip, cue: at, autoplay });
      }
    } catch (e) {
      if (!ctl.signal.aborted) {
        stop();
        error(e);
      }
    } finally {
      if (state.request === ctl) busy(false);
    }
  }

  // Pause before React detaches the audio ref, even when the dialog unmounts.
  useLayoutEffect(() => {
    state.stop = stop;
    const session = client.sessionSignal;
    const unsubscribe = client.onAccessHold((held) => {
      if (held && active.get(client) === state) {
        stop();
        error(new ApiError(403, { code: "forbidden" }));
      }
    });
    session.addEventListener("abort", stop);
    window.addEventListener("pagehide", stop);
    return () => {
      unsubscribe();
      window.removeEventListener("pagehide", stop);
      session.removeEventListener("abort", stop);
      stop();
    };
  }, [client, id, canPlaySpeech, segmentId]);
  useEffect(() => {
    if (inline) void seek(initialCue, true);
    else stop();
  }, [client, id, canPlaySpeech, inline, initialCue, segmentId]);

  const element = source && (
    <>
      <audio
        ref={audio}
        className="recording-audio"
        controls
        autoPlay={source.autoplay}
        preload="metadata"
        src={source.url}
        onLoadedMetadata={({ currentTarget }) => {
          const offset = source.cue - source.clip.start;
          if (offset > 0 && offset < currentTarget.duration) currentTarget.currentTime = offset;
        }}
        onEnded={() => {
          if (source.clip.end < source.clip.duration) void seek(source.clip.end, true);
        }}
        onError={() => {
          stop();
          error(new Error("decode"));
        }}
        aria-label={
          id != null
            ? (english ? `Recording #${id}` : `录音 #${id}`)
            : segmentId != null
              ? (english ? `Segment #${segmentId} audio` : `回听片段 #${segmentId}`)
              : (english ? "Recording playback" : "回听录音")
        }
      />
      {Number.isFinite(source.clip.duration) && (
        <details>
          <summary>{ui("本段从第", "Segment starts at ")} {Math.floor(source.clip.start)} {ui("秒开始 · 跳转录音位置", " s · Seek in recording")}</summary>
          <form
            key={source.url}
            onSubmit={(e) => {
              e.preventDefault();
              void seek(Number(new FormData(e.currentTarget).get("second")), true);
            }}
          >
            <label>
              {ui("录音位置（共", "Recording position (total ")} {Math.ceil(source.clip.duration)} {ui("秒）", " seconds)")}
              <input
                name="second"
                type="number"
                inputMode="numeric"
                required
                min={0}
                max={Math.ceil(source.clip.duration) - 1}
                defaultValue={Math.floor(source.cue)}
              />
            </label>
            <button disabled={loading}>{ui("跳转", "Go")}</button>
          </form>
        </details>
      )}
    </>
  );
  return { element, loading, stop, toggle: () => (source ? stop() : seek(initialCue, inline)) };
}
