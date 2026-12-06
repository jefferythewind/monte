// Hash routes, so the console works from any static host and inside a
// desktop shell: #/overview, #/strategy/<id>, #/markets.

import { useSyncExternalStore } from "react";

export type Route =
  | { page: "overview" }
  | { page: "markets" }
  | { page: "strategy"; id: string };

export function parseRoute(hash: string): Route {
  const parts = hash.replace(/^#\/?/, "").split("/");
  if (parts[0] === "markets") return { page: "markets" };
  if (parts[0] === "strategy" && parts[1]) return { page: "strategy", id: decodeURIComponent(parts.slice(1).join("/")) };
  return { page: "overview" };
}

export function routeHref(route: Route): string {
  return route.page === "strategy" ? `#/strategy/${encodeURIComponent(route.id)}` : `#/${route.page}`;
}

export function navigate(route: Route) {
  const href = routeHref(route);
  if (window.location.hash !== href) window.location.hash = href;
}

function subscribe(listener: () => void) {
  window.addEventListener("hashchange", listener);
  return () => window.removeEventListener("hashchange", listener);
}

export function useRoute(): Route {
  const hash = useSyncExternalStore(subscribe, () => window.location.hash);
  return parseRoute(hash);
}
