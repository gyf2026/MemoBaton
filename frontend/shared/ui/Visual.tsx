import { icons } from "./icons";

export function Icon({ name, size = 17 }: { name: string; size?: number }) {
  // Only the bundled, static SVG paths are accepted here.
  return (
    <svg
      aria-hidden="true"
      width={size}
      height={size}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.75"
      strokeLinecap="round"
      strokeLinejoin="round"
      dangerouslySetInnerHTML={{ __html: Object.hasOwn(icons, name) ? icons[name] : icons.terminal }}
    />
  );
}
