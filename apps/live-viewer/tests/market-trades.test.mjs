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
const trade = overrides => ({side: 'sell', price: 10, quantity: 250, count: 2, last_trade_unix_ms: 10_000, ...overrides});
const rows = html => html.match(/<tr class="(?:ask|bid|emptied)-row">[\s\S]*?<\/tr>/g);
const rowAt = (html, price) => rows(html).find(row => row.includes(`number-int">${price}<`));

test('a trade shows at its price, colored by its aggressor, fading from its last trade', () => {
  const context = page();
  const html = context.renderBookRows(book([trade(), trade({side: 'buy', price: 12, quantity: 0.5, count: 1})]), new Map());
  assert.match(html, /<th class="trades"[^>]*>Trades<\/th>/);
  const [ask12, ask11, bid10, bid9] = rows(html);
  assert.match(ask12, /trade-qty trade-buy" style="animation-delay:-0ms" title="1 buy">0\.5</);
  assert.match(bid10, /trade-qty trade-sell[^>]*title="2 sells">.*250/);
  assert.doesNotMatch(ask11 + bid9, /trade-qty/);
  context.now = 11_500;
  assert.match(context.renderBookRows(book([trade()]), new Map()), /animation-delay:-1500ms/);
  context.now = 13_000;
  assert.doesNotMatch(context.renderBookRows(book([trade()]), new Map()), /trade-qty/);
});

test('a buy at an offer that is now a bid shows on the bid, beside any sells there', () => {
  const context = page();
  const html = context.renderBookRows(book([trade({side: 'buy', count: 1, quantity: 3}), trade({last_trade_unix_ms: 9_000})]), new Map());
  assert.equal(rows(html).length, 4);
  assert.match(rowAt(html, 10), /^<tr class="bid-row">.*trade-stack.*trade-buy[^>]*title="1 buy">3<.*trade-sell[^>]*animation-delay:-1000ms[^>]*>250</s);
});

test('a trade at a level the book no longer has keeps a row on neither side', () => {
  const context = page();
  const at = price => context.renderBookRows(book([trade({price})]), new Map());
  // Inside the spread, below the mid.
  let html = at(10.25);
  assert.match(rowAt(html, 10), /emptied-row.*number-frac">25<.*trade-sell[^>]*>250</s);
  assert.match(rowAt(html, 10), /width:0%/);
  assert.match(html, /mid-row[\s\S]*number-frac">25<[\s\S]*number-int">10</);
  // Inside the spread, above the mid, and between two shown asks.
  assert.match(at(10.75), /number-int">11<[\s\S]*emptied-row[\s\S]*number-frac">75<[\s\S]*mid-row/);
  assert.match(at(11.5), /number-int">12<[\s\S]*emptied-row[\s\S]*number-int">11<[\s\S]*mid-row/);
  context.now = 13_000;
  assert.doesNotMatch(at(10.25), /emptied-row/);
});

test('an empty row counts toward the levels shown, pushing out the worst level', () => {
  const context = page();
  context.maxLevels = 2;
  const html = context.renderBookRows(book([trade({price: 10.25}), trade({side: 'buy', price: 11.5})]), new Map());
  assert.equal(rows(html).length, 4);
  // The ask at 12 and the bid at 9 make way for the empty rows.
  assert.doesNotMatch(html, /number-int">(12|9)</);
  assert.equal(rows(html).filter(row => row.startsWith('<tr class="emptied-row">')).length, 2);
});

test('a trade past the worst bid or ask shown does not display', () => {
  const context = page();
  for (const price of [8, 13]) {
    const html = context.renderBookRows(book([trade({price})]), new Map());
    assert.equal(rows(html).length, 4, String(price));
    assert.doesNotMatch(html, /trade-qty|emptied-row/, String(price));
  }
  context.maxLevels = 1;
  assert.doesNotMatch(context.renderBookRows(book([trade({price: 9})]), new Map()), /trade-qty|number-int">9</);
  // With one side empty, a trade past the side that is shown does not display either.
  const asksOnly = {asks: [{price: 11, quantity: 100}], bids: [], trades: [trade()]};
  context.maxLevels = 15;
  assert.doesNotMatch(context.renderBookRows(asksOnly, new Map()), /trade-qty/);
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
  for (const bad of [{quantity: 0}, {quantity: NaN}, {quantity: -1}, {last_trade_unix_ms: 'x'}, {last_trade_unix_ms: 1}, {side: 'bid'}, {price: 'x'}]) {
    assert.equal(context.tradeLevelsForBook(book([trade(bad)])).size, 0, JSON.stringify(bad));
  }
  context.books.set('TEST.USD', book([trade()]));
  assert.equal(context.hasFadingTrades(), true);
  context.now = 13_000;
  assert.equal(context.hasFadingTrades(), false);
});
