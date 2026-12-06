# Whiterose

Operator console for live strategies. It reads the same backend as the
LiveViewer (`crates/live_viewer`) and answers one question first: does
anything need my attention right now?

- **Overview.** Fleet totals (net PnL, strategies needing attention, valid
  feeds, fills, volume), then alerts, then every strategy. Health filters
  narrow the table.
- **Alerts.** Every firing condition, worst and oldest first: telemetry lost
  or delayed, an invalid feed (crossed, gapped, stale), drawdown near the
  reduce or shutdown limit, Reduce or Stopped mode, an invalid PnL mark, and
  a burst of log errors (five in a minute; single rejects are routine for a
  quoting strategy and only count in the table and the log). The rules are in
  `src/lib/health.ts`.
- **Strategies table** with four column views (Overview, Risk, Execution,
  Markouts), sortable, with a five-minute PnL trend per row.
- **Strategy page**, one per strategy, opened from the table, the sidebar
  or the command menu. Its **books** come first: its
  orders on each price as `remaining / filled`, fills fading out where they
  happened, market trades, and its fair value against the midpoint. This is
  what to read before changing anything. When it trades some markets and
  only reads others, the books can put the traded one first, wide and with
  every column, and the references lean beside it; or show them all evenly.
- Under the books: status and run time, six key figures with trend lines,
  and sections for Performance (PnL against its high
  water mark, with drawdown shaded, and cumulative markouts), Orders (open
  orders, recent fills, actors, wallet), Log and Controls.
- **Markets workspace.** Ladders chosen from a catalog, reordered by
  dragging their header (or from the keyboard: focus the grip, `Space`,
  arrows, `Space` to drop, `Esc` to undo), kept between sessions.
- **Top bar** with pages, a strategy switcher, fleet health counts that
  stay in view on every page, connection and control state.
- **Side panel** on a strategy page, full height, resizable by its left
  edge and foldable to a strip of icons: alerts, risk against the limits,
  mode, position by market and our latest fills. Resting on a folded icon
  previews its section. With controls on, it has a hold-to-stop button.
- **Command menu** (`⌘K` or `/`) to jump to any strategy, market, section or
  view.

Markouts here are marked to each strategy's PnL mark, as the strategy reports
them. They are for watching a run, not for comparing strategies: those
comparisons use the microprice markout mark (see `docs/glossary.md`).

## Run

Needs Node 22.18 or newer. Install once:

```sh
cd apps/whiterose && npm install
```

Against the synthetic backend, no server access needed:

```sh
npm run mock      # synthetic backend on :8787
npm run dev       # console on http://127.0.0.1:8790
```

Against production, through the LiveViewer tunnel (stop the mock first):

```sh
ssh -N -L 8787:127.0.0.1:8787 prod
npm run dev
```

The dev server forwards the API paths (`/events`, `/state.json`,
`/strategy-log`, `/strategy-history`, `/strategy-control`) to the backend, so
the browser uses one origin. `npm run build` writes a static bundle to
`dist/`; `npm run preview` serves it with the same forwarding.

| Variable | Default | Meaning |
| --- | --- | --- |
| `WHITEROSE_BACKEND` | `http://127.0.0.1:8787` | LiveViewer backend the API paths go to |
| `WHITEROSE_PORT` | `8790` | Port the console is served on |
| `WHITEROSE_CONTROLS` | off | `1` shows working strategy controls |
| `WHITEROSE_BACKEND_URL` | empty | Call the backend directly instead of through the dev server, e.g. from a desktop shell |

Controls are off unless `WHITEROSE_CONTROLS=1`. With them on, every mode
change and limit change asks for confirmation in a dialog. Stopping from the
side panel and resetting the high water mark are confirmed by holding the
button down instead (from the keyboard they open the dialog). A backend
started with `--read-only` still refuses them all. The setting is read
when the console is built or served.

## Keyboard

| Keys | Action |
| --- | --- |
| `⌘K`, `/` | Command menu |
| `J` / `K` | Overview: move through strategies. Strategy page: next / previous strategy |
| `Enter` | Overview: open the selected strategy |
| `1`–`4` | Overview: table column view |
| `[` / `]` | Strategy page: previous / next section |
| `P` | Strategy page: fold or open the side panel |
| `←` / `→` on the panel edge | Resize the side panel (`Shift` for bigger steps, `Enter` resets) |
| `G` | Switch between Overview and Markets |
| `Shift`+`D` | Design debug panel (also `?debug` in the URL) |
| `Esc` | Close menus and dialogs; on a strategy page, back to Overview |

## Layout

| Path | Role |
| --- | --- |
| `src/ds/` | Design system: `tokens.css` and the components built on it |
| `src/lib/api.ts` | The only module that talks to the backend |
| `src/lib/store.ts` | State, preferences, derived values and redraw scheduling |
| `src/lib/health.ts` | Alert rules and telemetry ages (pure, tested) |
| `src/lib/format.ts` | Number, time and label formatting (pure, tested) |
| `src/features/` | One folder per screen area: overview, strategy, books, markets, assets |
| `src/lib/market.ts` | Instrument names split into venue, base, quote and kind (pure, tested) |
| `src/app/design.ts` | Layout and motion options the debug panel switches live |
| `src/app/` | Shell, routes, keyboard, command menu, confirmed controls |
| `mock/backend.mjs` | Synthetic backend for development |

### Design system

Tokens come in three layers. Primitives (`--gray-800`, `--lavender-500`,
`--space-4`) are the raw palette and scales. Semantic tokens
(`--color-surface`, `--color-pos`, `--color-bid`, `--chart-1`) say what a
value means, and the light and dark themes redefine only these. Each
component declares its own tokens at the top of its CSS (`--button-bg`,
`--card-pad`) from semantic ones, so it can be restyled in one place.

Asset and venue logos come from `@web3icons/react`, imported one by one in
`src/features/assets/MarketIdentity.tsx`; anything without a logo gets a
monogram. Add a new asset or venue there.

The design debug panel switches layout options live (top bar or sidebar
navigation, where the key figures sit, the side panel, depth bars, motion, chart layout, density) so they can
be compared on real data. The defaults in `src/app/design.ts` are the
current choices.

Its "Layout review" group switches proposed changes on and off one by one
(quieter books, a compact header, no nested cards,
quiet controls, a price chart with our fills, health labels, slim alerts,
a strategy pager). Their styles live together in `src/app/review.css`, so
an option that is kept moves into its component and the rest is deleted.

### Motion and interaction

Motion is fast and quiet, and it tells the operator something: what moved,
where it went, that a press registered. The rules, all in `src/ds/`:

- Durations and curves are tokens (`--duration-*`, `--ease-*` in
  `tokens.css`): 70–300 ms, a strong ease-out for nearly everything, no
  bounce. Exits are faster than entries.
- Anything moving is moved with `transform` or `opacity`, so a change made
  mid-animation picks up from where it is. Tab underlines and segmented
  pills slide between options (`motion.ts`).
- Keyboard changes are instant; the user is already looking at the result.
  Every animation has a `prefers-reduced-motion` path.
- Hover styles apply only to fine pointers; buttons give slightly when
  pressed; touch targets are at least 44 px.
- Labels show in one tooltip (`data-tip` on any element, `Tooltip.tsx`):
  after a short rest, at once for the next neighbour, kept inside the
  viewport, never on touch. Do not use `title`.
- Live data never changes the height of the page. Lists that grow and
  shrink with the market get a fixed height (`FeedList`, `DataTable`'s
  `height`); alerts on a strategy sit in one slot of fixed height. New
  rows are tinted briefly (`useArrivals`). Ladders do not animate rows:
  their depth bars glide and changed sizes flash, which is enough at that
  update rate.
- Destructive actions without a dialog use `HoldButton`; panel edges use
  `ResizeHandle`; reorderable grids use `useReorder`.

Feature code composes components from `src/ds/index.ts` and does not style
raw elements itself. A new pattern used in more than one place becomes a
component there first.

The mock repeats the backend's JSON shapes by hand. When `crates/live_viewer`
changes what it sends, update the mock and `src/lib/types.ts` too.

## Test

```sh
npm test            # unit tests of the alert rules and formatting
npm run typecheck
```
