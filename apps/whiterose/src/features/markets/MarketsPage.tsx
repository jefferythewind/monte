// The markets workspace: ladders the operator chooses, arranges and sizes.
// The layout is saved, so the screen comes back the way it was left.

import { useState } from "react";
import {
  Button, EmptyState, IconButton, PageHeader, Popover, SearchField, Stepper, useReorder, useToast,
} from "../../ds/index.ts";
import * as f from "../../lib/format.ts";
import { setPref, state, strategyInstruments, useTopics } from "../../lib/store.ts";
import { LadderCard } from "../books/Ladder.tsx";
import { MarketName, VenueLogo } from "../assets/MarketIdentity.tsx";
import { venueName } from "../../lib/market.ts";
import "./markets.css";

const MIN_LEVELS = 4;
const MAX_LEVELS = 40;

export function addPanels(instruments: string[]): number {
  const existing = new Set(state.prefs.workspace.map(panel => panel.instrument));
  const added = instruments.filter(i => !existing.has(i));
  if (added.length) setPref("workspace", state.prefs.workspace.concat(added.map(instrument => ({ instrument }))));
  return added.length;
}

function Catalog({ onDone }: { onDone: () => void }) {
  useTopics("instruments", "books");
  const toast = useToast();
  const [query, setQuery] = useState("");
  const inWorkspace = new Set(state.prefs.workspace.map(panel => panel.instrument));
  const groups = new Map<string, string[]>();
  for (const instrument of Array.from(state.instruments).sort()) {
    if (query && !instrument.toLowerCase().includes(query.trim().toLowerCase())) continue;
    const { venue } = f.splitInstrument(instrument);
    groups.set(venue, (groups.get(venue) ?? []).concat(instrument));
  }
  const selected = state.prefs.selected ? state.strategies.get(state.prefs.selected) : null;
  return (
    <div className="catalog">
      <SearchField value={query} onChange={setQuery} placeholder="Search markets" aria-label="Search markets" autoFocus />
      {selected ? (
        <button
          type="button"
          className="catalog__preset"
          onClick={() => {
            const count = addPanels(strategyInstruments(selected));
            toast(count ? `Added ${count} market${count === 1 ? "" : "s"}` : "Those markets are already open", "ok", 2000);
            onDone();
          }}
        >
          <b>Markets of {f.strategyName(selected.strategy_id)}</b>
          <span className="muted">Every market it trades or reads as a reference</span>
        </button>
      ) : null}
      <div className="catalog__list">
        {groups.size === 0 ? <p className="catalog__none">No markets match</p> : null}
        {Array.from(groups).map(([venue, instruments]) => (
          <div key={venue} role="group" aria-label={venue}>
            <div className="ds-menu__label catalog__venue"><VenueLogo venue={venue} size={14} />{venueName(venue)}</div>
            {instruments.map(instrument => {
              const added = inWorkspace.has(instrument);
              const book = state.books.get(instrument);
              return (
                <button key={instrument} type="button" className="ds-menu__item" disabled={added} onClick={() => addPanels([instrument])}>
                  <span className="ds-menu__item-text"><MarketName instrument={instrument} size="sm" /></span>
                  <span className="muted">{added ? "Added" : book ? f.price(book.mid) : ""}</span>
                </button>
              );
            })}
          </div>
        ))}
      </div>
    </div>
  );
}

export function MarketsPage() {
  useTopics("books", "prefs", "strategies");
  const [catalogOpen, setCatalogOpen] = useState(false);
  const toast = useToast();
  const panels = state.prefs.workspace;

  const reorder = useReorder<HTMLDivElement>({
    count: panels.length,
    label: index => panels[index]?.instrument ?? "",
    onMove: (from, to) => {
      const next = state.prefs.workspace.slice();
      const [moved] = next.splice(from, 1);
      next.splice(to, 0, moved);
      setPref("workspace", next);
    },
  });

  const addButton = (
    <Button variant="primary" icon="plus" aria-expanded={catalogOpen} onClick={() => setCatalogOpen(!catalogOpen)}>Add market</Button>
  );

  return (
    <div className="page">
      <PageHeader
        title="Markets"
        subtitle={`${panels.length} book${panels.length === 1 ? "" : "s"} · drag a card by its header to reorder`}
        actions={
          <>
            <Stepper label="Levels" value={state.prefs.levels} min={MIN_LEVELS} max={MAX_LEVELS} onChange={value => setPref("levels", value)} />
            {panels.length ? (
              <Button
                variant="ghost"
                onClick={() => {
                  setPref("workspace", []);
                  toast(`Cleared ${panels.length} book${panels.length === 1 ? "" : "s"}`, "info", 2500);
                }}
              >
                Clear
              </Button>
            ) : null}
            <Popover open={catalogOpen} onClose={() => setCatalogOpen(false)} label="Add market" trigger={addButton}>
              <Catalog onDone={() => setCatalogOpen(false)} />
            </Popover>
          </>
        }
      />
      {panels.length === 0 ? (
        <div className="markets-empty">
          <EmptyState
            icon="markets"
            title="Build your market view"
            action={<Button variant="primary" icon="plus" onClick={() => setCatalogOpen(true)}>Add market</Button>}
          >
            Add the books you want to watch. Cards can be reordered by dragging their header, and the layout is kept between sessions.
          </EmptyState>
        </div>
      ) : (
        <div ref={reorder.container} className="ladder-grid markets">
          {panels.map((panel, index) => (
            <div key={panel.instrument} className="markets__slot" data-reorder-item>
              <LadderCard
                instrument={panel.instrument}
                levels={state.prefs.levels}
                reorder={{ handle: reorder.handle(index), grip: reorder.grip(index) }}
                actions={
                  <IconButton
                    icon="close"
                    size="sm"
                    variant="ghost"
                    label={`Remove ${panel.instrument}`}
                    onClick={() => setPref("workspace", panels.filter((_, i) => i !== index))}
                  />
                }
              />
            </div>
          ))}
        </div>
      )}
      <div className="sr-only" aria-live="assertive">{reorder.message}</div>
    </div>
  );
}
