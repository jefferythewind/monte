import type { InputHTMLAttributes, KeyboardEvent, ReactNode } from "react";
import { forwardRef, useId, useState } from "react";
import { useIndicator } from "./motion.ts";
import { cx } from "./cx.ts";
import { Icon, type IconName } from "./Icon.tsx";
import { Kbd } from "./Status.tsx";
import "./Controls.css";

export interface Option<T extends string | number> { value: T; label: ReactNode; title?: string; disabled?: boolean }

/** Arrow keys, Home and End move between the buttons of a group. */
function moveFocus(event: KeyboardEvent<HTMLElement>, selector: string): HTMLElement | null {
  const keys = ["ArrowLeft", "ArrowRight", "Home", "End"];
  if (!keys.includes(event.key)) return null;
  const items = [...event.currentTarget.querySelectorAll<HTMLElement>(selector)].filter(el => !(el as HTMLButtonElement).disabled);
  const at = items.indexOf(document.activeElement as HTMLElement);
  const next = event.key === "Home" ? 0
    : event.key === "End" ? items.length - 1
      : (at + (event.key === "ArrowRight" ? 1 : -1) + items.length) % items.length;
  event.preventDefault();
  items[next]?.focus();
  return items[next] ?? null;
}

/**
 * One choice out of a few, shown as text options (time ranges, filters). A
 * pill slides to the chosen option.
 */
export function Segmented<T extends string | number>({ options, value, onChange, label, pills }: {
  options: Option<T>[];
  value: T;
  onChange: (value: T) => void;
  label: string;
  pills?: boolean;
}) {
  const ref = useIndicator<HTMLDivElement>('[aria-pressed="true"]', value);
  return (
    <div ref={ref} className={cx("ds-segmented", pills && "ds-segmented--pills")} role="group" aria-label={label} onKeyDown={event => moveFocus(event, ".ds-segmented__option")}>
      <span className="ds-segmented__indicator" aria-hidden="true" />
      {options.map(option => (
        <button
          key={String(option.value)}
          type="button"
          className="ds-segmented__option"
          aria-pressed={option.value === value}
          data-tip={option.title}
          disabled={option.disabled}
          onClick={() => onChange(option.value)}
        >
          {option.label}
        </button>
      ))}
    </div>
  );
}

export function FilterPill({ pressed, onClick, children, count, size = "md", title }: {
  pressed: boolean;
  onClick: () => void;
  children: ReactNode;
  count?: ReactNode;
  size?: "sm" | "md";
  title?: string;
}) {
  return (
    <button type="button" className={cx("ds-filter", size === "sm" && "ds-filter--sm")} aria-pressed={pressed} onClick={onClick} data-tip={title}>
      {children}
      {count != null ? <span className="ds-filter__count">{count}</span> : null}
    </button>
  );
}

export interface TabItem<T extends string> { value: T; label: ReactNode; badge?: ReactNode }

/** Section tabs. The underline slides to the chosen tab; arrows move and select. */
export function Tabs<T extends string>({ items, value, onChange, label }: {
  items: TabItem<T>[];
  value: T;
  onChange: (value: T) => void;
  label: string;
}) {
  const ref = useIndicator<HTMLDivElement>('[aria-selected="true"]', value);
  return (
    <div
      ref={ref}
      className="ds-tabs"
      role="tablist"
      aria-label={label}
      onKeyDown={event => {
        const next = moveFocus(event, ".ds-tab");
        const chosen = next?.dataset.value;
        if (chosen) onChange(chosen as T);
      }}
    >
      <span className="ds-tabs__indicator" aria-hidden="true" />
      {items.map(item => (
        <button
          key={item.value}
          type="button"
          role="tab"
          className="ds-tab"
          data-value={item.value}
          aria-selected={item.value === value}
          tabIndex={item.value === value ? 0 : -1}
          onClick={() => onChange(item.value)}
        >
          {item.label}
          {item.badge}
        </button>
      ))}
    </div>
  );
}

export interface SearchFieldProps extends Omit<InputHTMLAttributes<HTMLInputElement>, "onChange"> {
  value: string;
  onChange: (value: string) => void;
  shortcut?: string;
}

export const SearchField = forwardRef<HTMLInputElement, SearchFieldProps>(function SearchField(
  { value, onChange, shortcut, className, ...rest },
  ref,
) {
  return (
    <label className={cx("ds-search", className)}>
      <Icon name="search" size={15} />
      <input ref={ref} type="search" value={value} onChange={event => onChange(event.target.value)} {...rest} />
      {shortcut ? <Kbd>{shortcut}</Kbd> : null}
    </label>
  );
});

export function Stepper({ label, value, min, max, onChange }: {
  label: string;
  value: number;
  min: number;
  max: number;
  onChange: (value: number) => void;
}) {
  // The number can be typed too: it is applied when it is a whole number in range.
  const [draft, setDraft] = useState<string | null>(null);
  const commit = (text: string) => {
    const number = Math.round(Number(text));
    if (text.trim() !== "" && Number.isFinite(number)) onChange(Math.min(max, Math.max(min, number)));
    setDraft(null);
  };
  return (
    <div className="ds-stepper" role="group" aria-label={label}>
      <span className="ds-stepper__label">{label}</span>
      <button type="button" aria-label={`Fewer ${label.toLowerCase()}`} disabled={value <= min} onClick={() => onChange(Math.max(min, value - 1))}>
        <Icon name="minus" size={12} />
      </button>
      <input
        type="text"
        inputMode="numeric"
        aria-label={label}
        value={draft ?? String(value)}
        size={Math.max(2, String(max).length)}
        onChange={event => setDraft(event.target.value.replace(/[^0-9]/g, ""))}
        onBlur={event => commit(event.target.value)}
        onKeyDown={event => {
          if (event.key === "Enter") commit(event.currentTarget.value);
          else if (event.key === "Escape") setDraft(null);
          else if (event.key === "ArrowUp" || event.key === "ArrowDown") {
            event.preventDefault();
            onChange(Math.min(max, Math.max(min, value + (event.key === "ArrowUp" ? 1 : -1))));
          }
        }}
      />
      <button type="button" aria-label={`More ${label.toLowerCase()}`} disabled={value >= max} onClick={() => onChange(Math.min(max, value + 1))}>
        <Icon name="plus" size={12} />
      </button>
    </div>
  );
}

export function Switch({ checked, onChange, children }: { checked: boolean; onChange: (checked: boolean) => void; children: ReactNode }) {
  return (
    <label className="ds-switch">
      <input type="checkbox" role="switch" checked={checked} onChange={event => onChange(event.target.checked)} />
      {children}
    </label>
  );
}

/** A share of a limit, 0 to 1, with an optional mark (another limit) on the track. */
export function Meter({ value, mark, tone, label }: {
  value: number | null;
  mark?: number | null;
  tone?: "warning" | "critical" | "ok" | "";
  label: string;
}) {
  const share = value == null ? 0 : Math.min(1, Math.max(0, value));
  return (
    <div
      className={cx("ds-meter", tone && `ds-meter--${tone}`)}
      role="meter"
      aria-label={label}
      aria-valuemin={0}
      aria-valuemax={1}
      aria-valuenow={share}
      data-tip={label}
    >
      <span className="ds-meter__fill" style={{ width: `${(share * 100).toFixed(1)}%` }} />
      {mark != null && Number.isFinite(mark) ? <span className="ds-meter__mark" style={{ left: `${Math.min(100, mark * 100).toFixed(1)}%` }} /> : null}
    </div>
  );
}

/** A labelled input; `error` marks it invalid and says why under it. */
export const TextField = forwardRef<HTMLInputElement, InputHTMLAttributes<HTMLInputElement> & { label: ReactNode; error?: ReactNode }>(
  function TextField({ label, className, error, ...rest }, ref) {
    const errorId = useId();
    return (
      <label className={cx("ds-field", error ? "ds-field--invalid" : null, className)}>
        {label}
        <input ref={ref} aria-invalid={error ? true : undefined} aria-describedby={error ? errorId : undefined} {...rest} />
        {error ? <span className="ds-field__error" id={errorId}>{error}</span> : null}
      </label>
    );
  },
);

export function Notice({ tone = "info", icon, children }: { tone?: "info" | "warning" | "critical"; icon?: IconName; children: ReactNode }) {
  return (
    <div className={cx("ds-notice", tone !== "info" && `ds-notice--${tone}`)} role={tone === "info" ? "note" : "alert"}>
      <Icon name={icon ?? (tone === "info" ? "info" : tone === "warning" ? "alert" : "critical")} size={16} />
      <div>{children}</div>
    </div>
  );
}

export function EmptyState({ icon, title, children, action }: { icon?: IconName; title: ReactNode; children?: ReactNode; action?: ReactNode }) {
  return (
    <div className="ds-empty">
      {icon ? <div className="ds-empty__icon"><Icon name={icon} size={20} /></div> : null}
      <div className="ds-empty__title">{title}</div>
      {children ? <div className="ds-empty__text">{children}</div> : null}
      {action ? <div className="ds-empty__action">{action}</div> : null}
    </div>
  );
}
