use super::*;

const T0: Timestamp = 1_000 * SECOND;

fn refuse_at(backoff: &mut Backoff, kind: RequestKind, now: Timestamp) -> &'static str {
    match backoff.refuse(kind, now) {
        Refusal::AlreadyWaiting => "already waiting",
        Refusal::Wait => "wait",
        Refusal::Stop => "stop",
    }
}

/// Each refusal after the last wait ended waits twice as long, and one more
/// after the last step stops the strategy.
#[test]
fn refusals_wait_on_their_schedule_then_stop() {
    for kind in [RequestKind::Submit, RequestKind::Cancel] {
        let mut backoff = Backoff::default();
        let mut now = T0;
        for &wait_ns in kind.schedule() {
            assert_eq!(refuse_at(&mut backoff, kind, now), "wait", "{kind:?}");
            assert_eq!(backoff.until, Some(now + wait_ns), "{kind:?}");
            now += wait_ns;
        }
        assert_eq!(refuse_at(&mut backoff, kind, now), "stop", "{kind:?}");
        // Stopped, its requests keep the last wait between attempts.
        assert_eq!(backoff.until, Some(now + kind.schedule()[4]), "{kind:?}");
    }
}

/// A burst of requests is refused in one go: the refusals that arrive while
/// the backoff already waits answer requests sent before it began.
#[test]
fn refusals_while_waiting_do_not_count() {
    let mut backoff = Backoff::default();
    assert_eq!(refuse_at(&mut backoff, RequestKind::Submit, T0), "wait");
    for offset in [0, 8 * MS, 64 * MS, SECOND - 1] {
        assert_eq!(
            refuse_at(&mut backoff, RequestKind::Submit, T0 + offset),
            "already waiting"
        );
    }
    assert_eq!(backoff.steps, 1);
    assert_eq!(backoff.until, Some(T0 + SECOND));
}

/// A venue that refuses nothing for twice the last wait starts over.
#[test]
fn a_quiet_venue_starts_over_at_the_first_step() {
    let mut backoff = Backoff::default();
    refuse_at(&mut backoff, RequestKind::Submit, T0);
    refuse_at(&mut backoff, RequestKind::Submit, T0 + SECOND);
    assert_eq!(backoff.last_wait_ns, 2 * SECOND);
    // Refused again just before 4 s of quiet: the next step.
    refuse_at(&mut backoff, RequestKind::Submit, T0 + 5 * SECOND - 1);
    assert_eq!(backoff.last_wait_ns, 4 * SECOND);
    // 8 s of quiet after a 4 s wait: back to 1 s.
    let last = T0 + 5 * SECOND - 1;
    refuse_at(&mut backoff, RequestKind::Submit, last + 8 * SECOND);
    assert_eq!(backoff.last_wait_ns, SECOND);
    assert_eq!(backoff.steps, 1);
}

#[test]
fn venues_are_named_by_their_prefix() {
    assert_eq!(venue_of(&"HELLOTRADE.BTCUSDCP".into()), "HELLOTRADE");
    assert_eq!(venue_of(&"KURU2.CBBTCUSDC".into()), "KURU2");
}
