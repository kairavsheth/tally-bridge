// Uniform action button: icon + label (+ optional keyboard hint), one size,
// four variants. `collapse` lets the label drop away (icon only, tooltip kept)
// when the surrounding pane is narrow — see the `.btn-collapse` container query
// in style.css.
import type { ComponentChildren } from "preact";
import { Icon, type IconName } from "./Icon";

export function Btn({
  icon,
  children,
  kbd,
  variant = "secondary",
  collapse = false,
  title,
  disabled,
  onClick,
}: {
  icon?: IconName;
  children: ComponentChildren;
  /** Shortcut hint shown as a small key cap (hidden when narrow). */
  kbd?: string;
  variant?: "primary" | "secondary" | "danger" | "danger-solid";
  collapse?: boolean;
  title?: string;
  disabled?: boolean;
  onClick?: () => void;
}) {
  return (
    <button
      type="button"
      class={`btn btn-${variant}${collapse ? " btn-collapse" : ""}`}
      title={title}
      aria-label={typeof children === "string" ? children : title}
      disabled={disabled}
      onClick={onClick}
    >
      {icon && <Icon name={icon} />}
      <span class="btn-label">{children}</span>
      {kbd && <kbd class="btn-kbd">{kbd}</kbd>}
    </button>
  );
}
