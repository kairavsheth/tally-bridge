import type { ComponentChildren } from "preact";
import { useEffect, useRef } from "preact/hooks";
import { PageHeader } from "./PageHeader";

/** Placeholder layout for a screen whose feature is planned but not built. */
export function ParkedScreen({
  title,
  summary,
  children,
}: {
  title: string;
  summary: ComponentChildren;
  children?: ComponentChildren;
}) {
  const ref = useRef<HTMLElement>(null);
  // Keyboard flow: every screen focuses something on mount.
  useEffect(() => ref.current?.focus(), []);
  return (
    <section class="parked-screen" tabIndex={-1} ref={ref}>
      <PageHeader title={title}>
        <span class="pill pill-parked">Parked</span>
      </PageHeader>
      <div class="parked-card">
        <p>{summary}</p>
        {children}
      </div>
    </section>
  );
}
