use super::*;
use algo_mm_engine::BookSnapshot;
use algo_mm_feed::MultiLevelBookUpdate;

const INSTRUMENT: &str = "COINBASE.MONUSD";

fn snapshot(instrument: &str, bids: &[(f64, f64)], asks: &[(f64, f64)]) -> MarketDataUpdate {
    let levels = |levels: &[(f64, f64)]| {
        levels
            .iter()
            .map(|&(price, quantity)| FeedBookLevel::aggregate(price, quantity))
            .collect::<Vec<_>>()
    };
    MarketDataUpdate::book_snapshot(BookSnapshot::new(1, instrument, levels(bids), levels(asks)))
}

/// Level changes as the venue sends them: the quantity after, nothing else.
fn level_changes(instrument: &str, changes: &[(Side, f64, f64)]) -> MarketDataUpdate {
    MarketDataUpdate::multi_level_book_update(
        instrument,
        MultiLevelBookUpdate::new(
            2,
            changes
                .iter()
                .map(|&(side, price, size)| BookUpdate::new(2, side, price, 0.0, size))
                .collect::<Vec<_>>(),
        ),
    )
}

fn filled(book: &mut LevelChangeBook, mut update: MarketDataUpdate) -> Vec<BookUpdate> {
    book.fill(&mut update);
    update
        .as_multi_level_book_update()
        .expect("level changes")
        .updates
        .clone()
}

fn seeded_book() -> LevelChangeBook {
    let mut book = LevelChangeBook::default();
    // Out of book order, as a venue may send them. Best bid 100, next 99;
    // best ask 101, next 102.
    book.fill(&mut snapshot(
        INSTRUMENT,
        &[(99.0, 2.0), (100.0, 1.0)],
        &[(102.0, 4.0), (101.0, 3.0)],
    ));
    book
}

#[test]
fn fills_the_quantity_before_and_level_index_of_each_change() {
    let mut book = seeded_book();
    // Resize an existing bid level, insert a new top bid, and remove the
    // second ask level.
    let updates = filled(
        &mut book,
        level_changes(
            INSTRUMENT,
            &[
                (Side::Buy, 99.0, 5.0),
                (Side::Buy, 100.5, 7.0),
                (Side::Sell, 102.0, 0.0),
            ],
        ),
    );

    let fields = |update: &BookUpdate| {
        (
            update.side,
            update.price,
            update.qty_before,
            update.qty_after,
            update.level,
        )
    };
    assert_eq!(fields(&updates[0]), (Side::Buy, 99.0, 2.0, 5.0, Some(1)));
    assert_eq!(fields(&updates[1]), (Side::Buy, 100.5, 0.0, 7.0, Some(0)));
    // A removal reports the level the price held before it went.
    assert_eq!(fields(&updates[2]), (Side::Sell, 102.0, 4.0, 0.0, Some(1)));
}

#[test]
fn later_changes_see_the_earlier_ones_in_the_same_update() {
    let mut book = seeded_book();
    let updates = filled(
        &mut book,
        level_changes(
            INSTRUMENT,
            &[(Side::Buy, 100.0, 6.0), (Side::Buy, 100.0, 0.0)],
        ),
    );
    assert_eq!((updates[0].qty_before, updates[0].qty_after), (1.0, 6.0));
    assert_eq!((updates[1].qty_before, updates[1].qty_after), (6.0, 0.0));
    assert_eq!(updates[1].level, Some(0));
}

#[test]
fn removing_an_absent_level_reports_no_level() {
    let mut book = seeded_book();
    let updates = filled(
        &mut book,
        level_changes(INSTRUMENT, &[(Side::Sell, 105.0, 0.0)]),
    );
    assert_eq!((updates[0].qty_before, updates[0].qty_after), (0.0, 0.0));
    assert_eq!(updates[0].level, None);
}

#[test]
fn a_snapshot_replaces_the_book_and_sums_a_price_listed_twice() {
    let mut book = seeded_book();
    book.fill(&mut snapshot(
        INSTRUMENT,
        &[(98.0, 1.0), (98.0, 2.5)],
        &[(103.0, 1.0)],
    ));
    let updates = filled(
        &mut book,
        level_changes(
            INSTRUMENT,
            &[(Side::Buy, 98.0, 4.0), (Side::Buy, 100.0, 1.0)],
        ),
    );
    assert_eq!((updates[0].qty_before, updates[0].level), (3.5, Some(0)));
    // The old snapshot's 100 bid is gone, so it comes back as a new level.
    assert_eq!((updates[1].qty_before, updates[1].level), (0.0, Some(0)));
}

#[test]
fn keeps_one_book_per_instrument() {
    let mut book = seeded_book();
    book.fill(&mut snapshot("BINANCE.MONUSDTP", &[(50.0, 9.0)], &[]));
    let updates = filled(
        &mut book,
        level_changes(INSTRUMENT, &[(Side::Buy, 100.0, 2.0)]),
    );
    assert_eq!(updates[0].qty_before, 1.0);
    let updates = filled(
        &mut book,
        level_changes("BINANCE.MONUSDTP", &[(Side::Buy, 50.0, 8.0)]),
    );
    assert_eq!(updates[0].qty_before, 9.0);
}

#[test]
fn leaves_order_by_order_venues_as_they_are() {
    let mut book = LevelChangeBook::default();
    book.fill(&mut snapshot("KURU.MONUSDC", &[(1.0, 5.0)], &[]));
    let change = BookUpdate::new(2, Side::Buy, 1.0, 5.0, 3.0).with_level(4);
    let mut update = MarketDataUpdate::multi_level_book_update(
        "KURU.MONUSDC",
        MultiLevelBookUpdate::new(2, vec![change.clone()]),
    );
    book.fill(&mut update);
    assert_eq!(
        update.as_multi_level_book_update().unwrap().updates,
        vec![change]
    );
    assert!(book.books.is_empty());
}
