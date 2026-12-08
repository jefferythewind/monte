import type { ButtonHTMLAttributes, ReactNode } from "react";
import { forwardRef } from "react";
import { cx } from "./cx.ts";
import { Icon, type IconName } from "./Icon.tsx";
import { keysForAria } from "./Status.tsx";
import "./Button.css";

export interface ButtonProps extends ButtonHTMLAttributes<HTMLButtonElement> {
  variant?: "primary" | "secondary" | "ghost" | "danger";
  size?: "sm" | "md" | "lg";
  icon?: IconName;
  iconRight?: IconName;
  children?: ReactNode;
}

export const Button = forwardRef<HTMLButtonElement, ButtonProps>(function Button(
  { variant = "secondary", size = "md", icon, iconRight, className, children, type = "button", ...rest },
  ref,
) {
  return (
    <button
      ref={ref}
      type={type}
      className={cx("ds-button", `ds-button--${variant}`, `ds-button--${size}`, (iconRight === "chevronRight" || iconRight === "chevronLeft") && "ds-button--morph", className)}
      {...rest}
    >
      {icon ? <Icon name={icon} size={size === "sm" ? 15 : 17} /> : null}
      {children}
      {iconRight ? <Icon name={iconRight} size={size === "sm" ? 15 : 17} /> : null}
    </button>
  );
});

export interface IconButtonProps extends ButtonHTMLAttributes<HTMLButtonElement> {
  icon: IconName;
  label: string;
  variant?: "secondary" | "ghost";
  size?: "sm" | "md" | "lg";
  /** A chevron that turns into an arrow on hover: for buttons that go somewhere. */
  morph?: boolean;
  /** The keyboard shortcut for the same action, shown in the tooltip ("k", "g o"). */
  shortcut?: string;
}

/** A round button with only an icon; `label` is its accessible name and tooltip. */
export const IconButton = forwardRef<HTMLButtonElement, IconButtonProps>(function IconButton(
  { icon, label, variant = "secondary", size = "md", morph, shortcut, className, type = "button", ...rest },
  ref,
) {
  return (
    <button
      ref={ref}
      type={type}
      aria-label={label}
      data-tip={label}
      data-kbd={shortcut}
      aria-keyshortcuts={shortcut ? keysForAria(shortcut) : undefined}
      className={cx("ds-button", "ds-button--icon", `ds-button--${variant}`, `ds-button--${size}`, morph && "ds-button--morph", className)}
      {...rest}
    >
      <Icon name={icon} size={size === "sm" ? 15 : 17} />
    </button>
  );
});
