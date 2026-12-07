// A floating panel to compare layout options live (Shift+D, or ?debug in the
// URL). Choices persist, so the one that wins can become the default.

import { useEffect, useState, type ReactNode } from "react";
import { Button, IconButton, Segmented, Switch } from "../ds/index.ts";
import { useTopics } from "../lib/store.ts";
import { REVIEW_KEYS, debugAvailable, design, resetDesign, setDesign, setReview, type Design } from "./design.ts";
import "./debug.css";

function Row({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="debug__row">
      <span className="debug__label">{label}</span>
      {children}
    </div>
  );
}

function useViewportWidth() {
  const [width, setWidth] = useState(window.innerWidth);
  useEffect(() => {
    const onResize = () => setWidth(window.innerWidth);
    window.addEventListener("resize", onResize);
    return () => window.removeEventListener("resize", onResize);
  }, []);
  return width;
}

const REVIEW: [typeof REVIEW_KEYS[number], string][] = [
  ["quietBooks", "1 · Quiet books"],
  ["compactHeader", "3 · Compact header"],
  ["flatBooks", "4 · No nested cards"],
  ["quietControls", "5 · Quiet controls"],
  ["priceChart", "6 · Price chart"],
  ["pulseLabels", "Health labels"],
  ["slimAlerts", "Slim alerts"],
  ["pager", "Strategy pager"],
];

export function DebugPanel() {
  useTopics("prefs");
  const width = useViewportWidth();
  if (!debugAvailable || !design.panel) return null;
  return (
    <aside className="debug" aria-label="Design debug">
      <header className="debug__head">
        <b>Design debug</b>
        <span className="debug__width">{width}px</span>
        <IconButton icon="close" size="sm" variant="ghost" label="Close (Shift+D)" onClick={() => setDesign({ panel: false })} />
      </header>
      <Row label="Navigation">
        <Segmented
          label="Navigation"
          value={design.nav}
          onChange={nav => setDesign({ nav })}
          options={[{ value: "top", label: "Top bar" }, { value: "side", label: "Sidebar" }]}
        />
      </Row>
      <Row label="Key figures">
        <Segmented
          label="Key figures"
          value={design.stats}
          onChange={stats => setDesign({ stats })}
          options={[{ value: "header", label: "Header" }, { value: "card", label: "Card" }, { value: "rail", label: "Panel" }]}
        />
      </Row>
      <Row label="Side panel">
        <Switch checked={design.rail} onChange={rail => setDesign({ rail })}>{design.rail ? "On" : "Off"}</Switch>
      </Row>
      <Row label="Depth bars">
        <Segmented
          label="Depth bars"
          value={design.depth}
          onChange={depth => setDesign({ depth })}
          options={[{ value: "cumulative", label: "Cumulative" }, { value: "level", label: "Per level" }]}
        />
      </Row>
      <Row label="Motion">
        <Switch checked={design.motion} onChange={motion => setDesign({ motion })}>{design.motion ? "On" : "Off"}</Switch>
      </Row>
      <Row label="Markouts">
        <Segmented
          label="Markout charts"
          value={design.markouts}
          onChange={markouts => setDesign({ markouts })}
          options={[{ value: "mosaic", label: "Mosaic" }, { value: "split", label: "Side by side" }, { value: "stacked", label: "Stacked" }]}
        />
      </Row>
      <Row label="Density">
        <Segmented
          label="Density"
          value={design.density}
          onChange={density => setDesign({ density })}
          options={[{ value: "comfortable", label: "Comfortable" }, { value: "compact", label: "Compact" }]}
        />
      </Row>
      <div className="debug__group">
        <span className="debug__group-title">Layout review</span>
        <span className="debug__group-actions">
          <Button size="sm" variant="ghost" onClick={() => setReview(true)}>All on</Button>
          <Button size="sm" variant="ghost" onClick={() => setReview(false)}>All off</Button>
        </span>
      </div>
      {REVIEW.map(([key, label]) => (
        <Row key={key} label={label}>
          <Switch checked={design[key]} onChange={on => setDesign({ [key]: on } as Partial<Design>)}>{design[key] ? "On" : "Off"}</Switch>
        </Row>
      ))}
      <footer className="debug__foot">
        <Button size="sm" variant="ghost" onClick={resetDesign}>Reset to defaults</Button>
      </footer>
    </aside>
  );
}
