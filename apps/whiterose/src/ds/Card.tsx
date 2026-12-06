import type { HTMLAttributes, ReactNode } from "react";
import { cx } from "./cx.ts";
import "./Card.css";

export interface CardProps extends HTMLAttributes<HTMLElement> {
  flush?: boolean;
  sunken?: boolean;
  as?: "section" | "div" | "article";
}

export function Card({ flush, sunken, as: Tag = "section", className, ...rest }: CardProps) {
  return <Tag className={cx("ds-card", flush && "ds-card--flush", sunken && "ds-card--sunken", className)} {...rest} />;
}

export interface CardHeaderProps {
  title: ReactNode;
  subtitle?: ReactNode;
  actions?: ReactNode;
  children?: ReactNode;
  id?: string;
}

export function CardHeader({ title, subtitle, actions, children, id }: CardHeaderProps) {
  return (
    <header className="ds-card__header">
      <div className="ds-card__titles">
        <h2 className="ds-card__title" id={id}>{title}</h2>
        {subtitle ? <span className="ds-card__subtitle">{subtitle}</span> : null}
      </div>
      {children}
      {actions ? <div className="ds-card__actions">{actions}</div> : null}
    </header>
  );
}

export function CardBody({ className, ...rest }: HTMLAttributes<HTMLDivElement>) {
  return <div className={cx("ds-card__body", className)} {...rest} />;
}
