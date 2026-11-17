import type { ComponentChildren } from "preact";

/**
 * The one page-header pattern every screen uses: title, an optional muted
 * subtitle, and right-aligned actions (primary action, mode switch, next-step
 * link). Replaces the per-screen `<h2 class="screen-title">`.
 */
export function PageHeader({
  title,
  subtitle,
  children,
}: {
  title: string;
  subtitle?: ComponentChildren;
  children?: ComponentChildren;
}) {
  return (
    <header class="page-head">
      <div class="page-head-text">
        <h2>{title}</h2>
        {subtitle && <p class="page-head-sub">{subtitle}</p>}
      </div>
      {children && <div class="page-head-actions">{children}</div>}
    </header>
  );
}
