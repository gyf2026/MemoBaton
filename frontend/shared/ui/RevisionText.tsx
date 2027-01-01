import { Fragment, useMemo } from "react";
import { computeRevisionDiff } from "@memobaton/shared";

export type RevisionMode = "revision" | "clean" | "raw";

export function RevisionText({
  raw,
  revised,
  mode,
  className,
}: {
  raw: string;
  revised?: string | null;
  mode: RevisionMode;
  className?: string;
}) {
  const ops = useMemo(() => {
    if (!revised || mode !== "revision") return null;
    return computeRevisionDiff(raw, revised);
  }, [raw, revised, mode]);

  if (!revised || mode === "raw") {
    return <p className={className}>{raw}</p>;
  }
  if (mode === "clean") {
    return <p className={className}>{revised}</p>;
  }

  if (!ops || !ops.some((op) => op.kind !== "equal")) {
    return <p className={className}>{revised}</p>;
  }

  const classes = className ? `${className} revision-text` : "revision-text";
  return (
    <p className={classes}>
      {ops.map((op, index) => {
        if (op.kind === "del") {
          return (
            <del key={index} className="rev-del">
              {op.text}
            </del>
          );
        }
        if (op.kind === "ins") {
          return (
            <ins key={index} className="rev-ins">
              {op.text}
            </ins>
          );
        }
        return <Fragment key={index}>{op.text}</Fragment>;
      })}
    </p>
  );
}
