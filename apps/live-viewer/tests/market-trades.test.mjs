import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';
import test from 'node:test';

const source = readFileSync(new URL('../../../crates/live_viewer/src/ui/viewer.js', import.meta.url), 'utf8');
function page() {
  const context = vm.createContext({strategies: new Map(), books: new Map(), escapeHtml: String,
    now: 10_000, currentViewerUnixMs() { return context.now; }, maxLevels: 15, serverBookDepth: 50});
  for (const [start, end] of [
    ['function canonicalInstrument(', 'function applySnapshot('],
    ['function renderOrderTotals(', 'const ORDER_STATE_ORDER'],
    ['const ORDER_STATE_ORDER', 'function formatPrice('],
    ['function formatPrice(', 'function initialMaxLevels('],
  ]) vm.runInContext(source.slice(source.indexOf(start), source.indexOf(end)), context);
  return context;
}
const book = trades => ({
  asks: [{price: 11, quantity: 100}, {price: 12, quantity: 50}],
  bids: [{price: 10, quantity: 100}, {price: 9, quantity: 50}],
  trades,
});
const trade = overrides => ({side: 'buy', price: 10, quantity: 250, count: 2, last_trade_unix_ms: 10_000, ...overrides});
const rows = html => html.match(/<tr class="(?:ask|bid)-row">[\s\S]*?<\/tr>/g);

test('a trade shows on the side and price it traded at, fading from its last trade', () => {
  const context = page();
  const html = context.renderBookRows(book([trade(), trade({side: 'sell', price: 12, quantity: 0.5, count: 1})]), new Map());
  assert.match(html, /<th class="trades"[^>]*>Trades<\/th>/);
  const [ask12, ask11, bid10, bid9] = rows(html);
  assert.match(ask12, /trade-qty" style="animation-delay:-0ms" title="1 trade">0\.5</);
  assert.match(bid10, /trade-qty[^>]*title="2 trades">.*250/);
  assert.doesNotMatch(ask11 + bid9, /trade-qty/);
  // The bid at 10 and an ask at 10 are separate levels.
  assert.equal(context.tradeLevelsForBook(book([trade()])).has('sell|10'), false);
  context.now = 11_500;
  assert.match(context.renderBookRows(book([trade()]), new Map()), /animation-delay:-1500ms/);
  context.now = 13_000;
  assert.doesNotMatch(context.renderBookRows(book([trade()]), new Map()), /trade-qty/);
});

test('a trade keeps a row for a level the book no longer has', () => {
  const context = page();
  const html = context.renderBookRows(book([trade({side: 'sell', price: 10.5})]), new Map());
  const ask = rows(html).find(row => /trade-qty/.test(row));
  assert.match(ask, /ask-row/);
  assert.match(ask, /number-int">10<.*number-frac">5<.*trade-qty[^>]*>250</s);
  assert.match(ask, /width:0%/);
  context.now = 13_000;
  assert.doesNotMatch(context.renderBookRows(book([trade({side: 'sell', price: 10.5})]), new Map()), /number-frac">5</);
});

test('the trades column sits before orders, so it stays put when orders come and go, and the mid row spans every column', () => {
  const context = page();
  const orders = new Map([['buy|10', {...context.emptyOrderLevel(), quantity: 5, count: 1,
    states: {...context.emptyOrderLevel().states, resting: {quantity: 5, filledQuantity: 0, count: 1}}}]]);
  const html = context.renderBookRows(book([trade()]), orders);
  assert.match(html, /<th class="trades"[^>]*>Trades<\/th><th class="orders">Orders<\/th>/);
  assert.match(html, /colspan="5"/);
  assert.match(rows(html)[2], /class="trades">.*250.*<\/td>\s*<td class="orders">.*5/s);
  assert.match(context.renderBookRows(book([]), new Map()), /colspan="4"/);
});

test('missing, stale, or invalid trades are ignored', () => {
  const context = page();
  assert.equal(context.tradeLevelsForBook({}).size, 0);
  for (const bad of [{quantity: 0}, {quantity: NaN}, {quantity: -1}, {last_trade_unix_ms: 'x'}, {last_trade_unix_ms: 1}]) {
    assert.equal(context.tradeLevelsForBook(book([trade(bad)])).size, 0, JSON.stringify(bad));
  }
  context.books.set('TEST.USD', book([trade()]));
  assert.equal(context.hasFadingTrades(), true);
  context.now = 13_000;
  assert.equal(context.hasFadingTrades(), false);
});
