import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';
import test from 'node:test';
const source = readFileSync(new URL('../../../crates/live_viewer/src/ui/strategy_filters.js', import.meta.url), 'utf8');
function filters(search = '') {
  const window = {location: {search, href: `http://localhost/viewer${search}`}, history: {replaceState(_, __, url) {window.location.href = String(url); window.location.search = url.search;}}};
  vm.runInNewContext(source, {window, URL, URLSearchParams});
  const filter = Object.create(window.StrategyFilters.prototype);
  filter.readUrl();
  filter.render = () => {};
  filter.onChange = () => {};
  filter.items = [
    {telemetry: ['Online'], state: ['Normal'], instrument: ['VENUE.A', 'VENUE.B']},
    {telemetry: ['Online'], state: ['Reduce'], instrument: ['VENUE.B']},
    {telemetry: ['Offline'], state: ['Normal'], instrument: ['VENUE.C']},
  ];
  return {filter, window};
}
test('default, repeated selections, and explicit empty selection differ', () => {
  const {filter} = filters('?telemetry=Online&telemetry=Offline&instrument=VENUE.B');
  assert.equal(filter.items.filter(item => filter.matches(item)).length, 2);
  filter.selected.telemetry = new Set();
  assert.equal(filter.items.filter(item => filter.matches(item)).length, 0);
  assert.equal(filters().filter.items.filter(item => filters().filter.matches(item)).length, 3);
  assert.equal(filters('?state=').filter.selected.state.size, 0);
});
test('counts use other filters and count each strategy once', () => {
  const {filter} = filters('?telemetry=Online&state=Normal');
  assert.deepEqual(Array.from(filter.options('state'), x => [x.value, x.count]), [['Normal', 1], ['Reduce', 1]]);
  assert.deepEqual(Array.from(filter.options('instrument'), x => [x.value, x.count]), [['VENUE.A', 1], ['VENUE.B', 1], ['VENUE.C', 0]]);
});
test('URL round trip preserves none, repeated values and unrelated parameters', () => {
  const {filter, window} = filters('?log=example&levels=8');
  filter.selected.telemetry = new Set(['Online', 'Stale']);
  filter.selected.state = new Set();
  filter.changed();
  let params = new URL(window.location.href).searchParams;
  assert.deepEqual(params.getAll('telemetry'), ['Online', 'Stale']);
  assert.equal(params.get('state'), '');
  assert.equal(params.get('log'), 'example');
  filter.readUrl();
  assert.equal(filter.selected.state.size, 0);
  for (const key of ['telemetry', 'state', 'instrument']) filter.selected[key] = null;
  filter.changed();
  params = new URL(window.location.href).searchParams;
  assert.equal(params.has('telemetry'), false);
  assert.equal(params.has('state'), false);
  assert.equal(params.get('levels'), '8');
});
