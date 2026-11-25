"use strict";

const assert = require("node:assert/strict");
const test = require("node:test");

const {
  MAX_RANGE_DAYS,
  buildCatalogConfigFromEnv,
  buildSegmentDbConfigFromEnv,
  coverageHandler,
  loadCoverageFromDatabase,
  manifestKeyOverlapsRange,
  parseListObjectsXml,
  s3Url,
  scanCatalogRows,
  scanCatalogManifests,
} = require("../lib/coverage-core");

test("builds a virtual-hosted Hetzner S3 config", () => {
  const config = buildCatalogConfigFromEnv({
    MARKET_DATA_S3_ENDPOINT: "https://fsn1.your-objectstorage.com",
    MARKET_DATA_S3_BUCKET: "algo-trading",
    MARKET_DATA_S3_ACCESS_KEY_ID: "key",
    MARKET_DATA_S3_SECRET_ACCESS_KEY: "secret",
    MARKET_DATA_S3_REGION: "fsn1",
  });

  assert.equal(config.endpointUrl, "https://algo-trading.fsn1.your-objectstorage.com");
  assert.equal(config.catalogPrefix, "catalog/v1");
  assert.equal(config.sourceLabel, "algo-trading.fsn1.your-objectstorage.com/catalog/v1");
  assert.equal(
    s3Url(config, "", { "list-type": "2", prefix: "catalog/v1/" }).toString(),
    "https://algo-trading.fsn1.your-objectstorage.com/?list-type=2&prefix=catalog%2Fv1%2F",
  );
});

test("keeps an endpoint that already includes the bucket host", () => {
  const config = buildCatalogConfigFromEnv({
    MARKET_DATA_S3_ENDPOINT: "algo-trading.fsn1.your-objectstorage.com",
    MARKET_DATA_S3_BUCKET: "algo-trading",
    MARKET_DATA_S3_ACCESS_KEY_ID: "key",
    MARKET_DATA_S3_SECRET_ACCESS_KEY: "secret",
  });

  assert.equal(config.endpointUrl, "https://algo-trading.fsn1.your-objectstorage.com");
});

test("builds segment metadata config from the shared dashboard database URL", () => {

  const config = buildSegmentDbConfigFromEnv({
    DATABASE_URL: "postgresql://example",
    MARKET_DATA_SEGMENTS_TABLE: "analytics.market_data_segments",
  });

  assert.equal(config.databaseUrl, "postgresql://example");
  assert.equal(config.tableName, "\"analytics\".\"market_data_segments\"");
  assert.equal(config.sourceLabel, "analytics.market_data_segments metadata catalog");
});

test("requires the shared URL even when legacy sources are configured", () => {
  for (const env of [{}, {
    MARKET_DATA_COVERAGE_SOURCE: "postgres",
    MARKET_DATA_SEGMENTS_DATABASE_URL: "postgresql://segments",
    MARKET_STATS_DATABASE_URL: "postgresql://platform",
    POSTGRES_URL: "postgresql://platform",
  }]) {
    assert.throws(() => buildSegmentDbConfigFromEnv(env), /DATABASE_URL/);
  }
});

test("parses S3 list object XML", () => {
  const parsed = parseListObjectsXml(`
    <ListBucketResult>
      <Contents><Key>catalog/v1/COINBASE/MONUSD/default/2026-06-20/manifest.json</Key></Contents>
      <Contents><Key>catalog/v1/A&amp;B/MON/default/2026-06-20/manifest.json</Key></Contents>
      <NextContinuationToken>token-1</NextContinuationToken>
    </ListBucketResult>
  `);

  assert.deepEqual(parsed.keys, [
    "catalog/v1/COINBASE/MONUSD/default/2026-06-20/manifest.json",
    "catalog/v1/A&B/MON/default/2026-06-20/manifest.json",
  ]);
  assert.equal(parsed.nextContinuationToken, "token-1");
});

test("filters manifest keys by UTC day overlap", () => {
  const startNs = Date.parse("2026-06-20T12:00:00Z") * 1_000_000;
  const endNs = Date.parse("2026-06-21T01:00:00Z") * 1_000_000;

  assert.equal(
    manifestKeyOverlapsRange("catalog/v1/COINBASE/MONUSD/default/2026-06-20/manifest.json", startNs, endNs),
    true,
  );
  assert.equal(
    manifestKeyOverlapsRange("catalog/v1/COINBASE/MONUSD/default/2026-06-21/manifest.json", startNs, endNs),
    true,
  );
  assert.equal(
    manifestKeyOverlapsRange("catalog/v1/COINBASE/MONUSD/default/2026-06-19/manifest.json", startNs, endNs),
    false,
  );
});

test("scans closed catalog segments into coverage response", () => {
  const coverage = scanCatalogManifests({
    sourceLabel: "bucket/catalog/v1",
    startNs: 50,
    endNs: 250,
    generatedAtNs: 300,
    manifests: [
      {
        exchange: "COINBASE",
        instrument: "MONUSD",
        instrument_id: "COINBASE.MONUSD",
        segments: [
          {
            path: "coinbase/events/MON-USD/2026/06/20/100_200.avro",
            source_stream: "events",
            start_ns: 100,
            end_ns: 200,
            closed: true,
            byte_size: 123,
          },
          {
            path: "coinbase/events/MON-USD/2026/06/20/210.avro",
            source_stream: "events",
            start_ns: 210,
            end_ns: null,
            closed: false,
            byte_size: 456,
          },
        ],
      },
    ],
  });

  assert.equal(coverage.market_data_root, "bucket/catalog/v1");
  assert.equal(coverage.exchange_count, 1);
  assert.equal(coverage.instrument_count, 1);
  assert.equal(coverage.file_count, 1);
  assert.equal(coverage.data_size_bytes, 123);
  assert.equal(coverage.covered_ns, 100);
  assert.equal(coverage.coverage_pct, 50);
  assert.equal(coverage.exchanges[0].instruments[0].streams[0].segments[0].file, "coinbase/events/MON-USD/2026/06/20/100_200.avro");
});

test("scans database rows into coverage response", () => {
  const coverage = scanCatalogRows({
    sourceLabel: "market_data_segments metadata catalog",
    startNs: 50,
    endNs: 250,
    generatedAtNs: 300,
    rows: [
      {
        exchange: "coinbase",
        instrument_id: "COINBASE.MONUSD",
        venue_symbol: "MON-USD",
        stream: "events",
        object_key: "market-data/v1/coinbase/events/MON-USD/2026/06/20/100_200.avro",
        segment_start_ns: "100",
        segment_end_ns: "200",
        byte_size: "123",
      },
    ],
  });

  assert.equal(coverage.market_data_root, "market_data_segments metadata catalog");
  assert.equal(coverage.file_count, 1);
  assert.equal(coverage.data_size_bytes, 123);
  assert.equal(coverage.coverage_pct, 50);
  assert.equal(coverage.exchanges[0].name, "COINBASE");
  assert.equal(coverage.exchanges[0].instruments[0].raw_id, "MON-USD");
});

test("loads coverage from database with bounded time predicate", async () => {
  let capturedQuery = "";
  let capturedParams = [];
  const coverage = await loadCoverageFromDatabase({
    tableName: "\"market_data_segments\"",
    sourceLabel: "market_data_segments metadata catalog",
    startNs: 50,
    endNs: 250,
    query: async (queryText, params) => {
      capturedQuery = queryText;
      capturedParams = params;
      return [
        {
          exchange: "COINBASE",
          instrument_id: "COINBASE.MONUSD",
          venue_symbol: "MON-USD",
          stream: "events",
          object_key: "market-data/v1/coinbase/events/MON-USD/2026/06/20/100_200.avro",
          segment_start_ns: "100",
          segment_end_ns: "200",
          byte_size: "123",
        },
      ];
    },
  });

  assert.match(capturedQuery, /FROM "market_data_segments"/);
  assert.match(capturedQuery, /segment_start_ns < \$1/);
  assert.match(capturedQuery, /LIMIT 500001/);
  assert.deepEqual(capturedParams, ["250", "50"]);
  assert.equal(coverage.file_count, 1);
});

test("refuses a range with more segment rows than it loads, rather than cutting it short", async () => {
  const row = {
    exchange: "COINBASE", instrument_id: "COINBASE.MONUSD", venue_symbol: "MON-USD", stream: "events",
    object_key: "k", segment_start_ns: "100", segment_end_ns: "200", byte_size: "1",
  };
  let capturedQuery = "";
  await assert.rejects(loadCoverageFromDatabase({
    tableName: "\"market_data_segments\"", sourceLabel: "segments", startNs: 50, endNs: 250, maxRows: 2,
    query: async (queryText) => { capturedQuery = queryText; return [row, row, row]; },
  }), { statusCode: 400, publicMessage: /too many segments/ });
  assert.match(capturedQuery, /LIMIT 3$/);
});

function fakeResponse() {
  return {
    headers: {},
    setHeader(name, value) { this.headers[name] = value; },
    end(body) { this.body = JSON.parse(body); },
  };
}

async function requestCoverage(url) {
  const res = fakeResponse();
  await coverageHandler({ method: "GET", url, headers: { host: "dashboard.example" } }, res);
  return res;
}

async function withoutDatabaseUrl(run) {
  const saved = process.env.DATABASE_URL;
  delete process.env.DATABASE_URL;
  try {
    return await run();
  } finally {
    if (saved !== undefined) process.env.DATABASE_URL = saved;
  }
}

test("refuses a date range longer than the API serves before querying", async () => {
  // Past the cap the request fails on its range, not on the missing database.
  const res = await withoutDatabaseUrl(() => requestCoverage(
    "/api/coverage?start=2026-01-01T00:00:00Z&end=2026-06-01T00:00:00Z&summary=1"));
  assert.equal(res.statusCode, 400);
  assert.deepEqual(res.body, { error: `Select at most ${MAX_RANGE_DAYS} days.` });

  const before = await withoutDatabaseUrl(() => requestCoverage("/api/coverage?start=1970-01-01"));
  assert.equal(before.statusCode, 400);
});

test("a range the page can pick passes the range check", async () => {
  const start = "2026-01-01T00:00:00Z";
  const end = new Date(Date.parse(start) + MAX_RANGE_DAYS * 86_400_000).toISOString();
  const res = await withoutDatabaseUrl(() => requestCoverage(`/api/coverage?start=${start}&end=${end}`));
  // It gets as far as the database configuration.
  assert.equal(res.statusCode, 500);
});

test("a server error is logged, and the client gets only a generic message", async () => {
  const logged = [];
  const original = console.error;
  console.error = (...args) => logged.push(args);
  try {
    const res = await withoutDatabaseUrl(() => requestCoverage("/api/coverage?start=2026-06-01&end=2026-06-02"));
    assert.equal(res.statusCode, 500);
    assert.deepEqual(res.body, { error: "coverage request failed" });
    assert.equal(logged.length, 1);
    assert.match(String(logged[0][1].message), /DATABASE_URL/);
  } finally {
    console.error = original;
  }
});

test("a client error keeps its message", async () => {
  const res = await requestCoverage("/api/coverage?start=2026-06-02&end=2026-06-01");
  assert.equal(res.statusCode, 400);
  assert.deepEqual(res.body, { error: "start must be before end" });
});
