# Perpl closing-order regression

## Cases

These sample tables use `PERPL.MONAUSDP` and two confirmed chain transactions:

| Case | Block / log | Account / order | Filled | Incorrect residual |
| --- | --- | --- | --- | --- |
| bid_close | 87803265 / 86 | 2968 / 263 | 504 | 95 |
| ask_close | 93139230 / 57 | 1701 / 18 | 1743 | 2818 |

Each fill follows a `PositionClosed` log. The full closing order must be removed,
although the trade quantity is smaller than the resting order quantity.

## Sample table provenance

Commit `1c88c335` contains the original sample table before the filter fix. The fixed
files were generated from ClickHouse chain logs with the Perpl writer. Each run
starts from the last snapshot before the test: July 14 at 23:59 UTC, or August 4
at 19:03 UTC. The block ranges are 87803099–87803400 and 93139100–93139300.
The seed snapshots hold older, unrelated stale orders that cross the book.
Replay removes them on the first crossing evidence after the seed (see
"Removal of stale crossing orders" in `docs/architecture/market-update-types.md`),
before either sampled window starts.

Within those blocks, the regenerated data adds 587 `OrderBatchCompleted` records
and six `PositionClosed` records. No existing record is lost. Only two existing
payloads change: the specified fills now have `remainingLotRaw = 0`.

## Expected output

The bid sample table has 533 samples. The closing fill of 504 at 00:00:07 UTC takes
599 from the best bid at 0.022666, 32136 to 31537: the fill and the 95 residual.
The ask sample table has 402 samples. At 19:03:40 UTC the closing fill of 1743
removes the whole 4561 ask at 0.020810, rather than leaving 2818, so the ask
moves to 0.020816 / 173.

Before stale crossing orders were removed, a stale bid at 0.022690 (bid case) or
0.022666 (ask case) sat above every ask, so every sample was crossed and the bid
case showed no BBO change at the fill. Removing them changed only the four book
columns; all timestamps, trade quantities, and trade prices stayed the same.
