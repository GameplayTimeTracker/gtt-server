//! The pure part of the user's own stats ([ADR 0048], [ADR 0098]): the overlap rule of [ADR 0010], the input checks of
//! the stats over a range, the edges of their buckets in a time zone ([ADR 0022]), and the split of the sessions per
//! game and bucket. Nothing here reads the database or the clock.
//!
//! - **Overlaps with their source** ([`attribute`]): within one user game, the union of the sessions counts, whatever
//!   their device or source. A stretch covered by several sources goes to one of them: tracked, then manual, then
//!   imported.
//! - **Buckets** ([`Buckets::new`]): day `D` in zone `Z` is `[start(D), start(D + 1))`, with `start(D)` the first
//!   instant whose local date is `D` (jiff's "compatible" rule: local 00:00, the first instant after a gap, the first
//!   of two 00:00s in a fold). A day is 23, 24 or 25 hours long; nothing assumes 86 400 s. A bucket is a run of whole
//!   days, and only its edges are computed. Intervals are half-open.
//! - **The split** ([`Split`]): takes the sessions one by one in the order of their start, so nobody has to hold them
//!   all, and gives the ten games with the most time and the sum of the others.
//! - **Zones** come from jiff's bundled database ([`time_zone`]): the server image has no `/usr/share/zoneinfo`, and
//!   the bundled copy makes the answer the same on every host.
//!
//! [ADR 0010]: ../../../docs/decisions/0010-rankings-count-every-source.md
//! [ADR 0022]: ../../../docs/decisions/0022-time-zones-and-dst-for-stats.md
//! [ADR 0048]: ../../../docs/decisions/0048-the-m6-web-ui-games-sessions-stats-devices-consent.md
//! [ADR 0098]: ../../../docs/decisions/0098-stats-over-long-ranges-buckets-and-the-split-per-game.md

use std::{
    cmp::Reverse,
    collections::{HashMap, hash_map::Entry},
    sync::OnceLock,
};

use jiff::{
    ToSpan,
    civil::{Date, Weekday},
    tz::{TimeZone, TimeZoneDatabase},
};
use protocol::{
    DailyStats, GameSeconds, STATS_MAX_BUCKETS, STATS_MAX_DAYS, STATS_TOP_GAMES, SessionSource,
    StatsBucket, StatsUnit, WeekStart,
};
use uuid::Uuid;

use crate::error::FieldError;

/// Epoch milliseconds.
pub type Millis = i64;

/// The longest zone name accepted. The longest IANA name is 32 characters.
pub const MAX_ZONE_NAME_LEN: usize = 64;

/// One session's interval `[start, end)` and its source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Interval {
    pub start: Millis,
    pub end: Millis,
    pub source: SessionSource,
}

/// Milliseconds by source after the overlap rule.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SourceMillis {
    pub tracked: Millis,
    pub manual: Millis,
    pub imported: Millis,
}

impl SourceMillis {
    pub fn total(&self) -> Millis {
        self.tracked + self.manual + self.imported
    }
}

fn rank(source: SessionSource) -> usize {
    match source {
        SessionSource::Tracked => 0,
        SessionSource::Manual => 1,
        SessionSource::Imported => 2,
    }
}

/// The overlap rule of [ADR 0010] for the intervals of one user game: their union, each stretch attributed to the
/// highest-ranked source that covers it (tracked, manual, imported). Empty or reversed intervals add nothing. A sweep
/// over the sorted ends: `O(n log n)`.
///
/// [ADR 0010]: ../../../docs/decisions/0010-rankings-count-every-source.md
pub fn attribute(intervals: &[Interval]) -> SourceMillis {
    // (time, +1/-1, source rank); at the same instant the ends come first, which changes nothing for the lengths.
    let mut events: Vec<(Millis, i8, usize)> = Vec::with_capacity(intervals.len() * 2);
    for interval in intervals.iter().filter(|i| i.end > i.start) {
        events.push((interval.start, 1, rank(interval.source)));
        events.push((interval.end, -1, rank(interval.source)));
    }
    events.sort_unstable();
    let mut active = [0usize; 3];
    let mut totals = [0 as Millis; 3];
    let mut previous: Option<Millis> = None;
    for (time, delta, source) in events {
        if let Some(previous) = previous
            && let Some(top) = active.iter().position(|&count| count > 0)
        {
            totals[top] += time - previous;
        }
        if delta > 0 {
            active[source] += 1;
        } else {
            active[source] -= 1;
        }
        previous = Some(time);
    }
    SourceMillis {
        tracked: totals[0],
        manual: totals[1],
        imported: totals[2],
    }
}

/// Whole seconds of a millisecond count, rounded down, saturating at `u32::MAX`.
pub fn seconds(ms: Millis) -> u32 {
    u32::try_from(ms.max(0) / 1000).unwrap_or(u32::MAX)
}

/// Parses a civil date in the exact form `YYYY-MM-DD`: no time, no offset, no sign, no other year width.
pub fn parse_date(text: &str) -> Result<Date, FieldError> {
    let bytes = text.as_bytes();
    let shape_ok = bytes.len() == 10
        && bytes.iter().enumerate().all(|(i, &b)| match i {
            4 | 7 => b == b'-',
            _ => b.is_ascii_digit(),
        });
    if !shape_ok {
        return Err(FieldError::InvalidBody);
    }
    let number = |range: std::ops::Range<usize>| {
        text[range]
            .parse::<i16>()
            .map_err(|_| FieldError::InvalidBody)
    };
    let year = number(0..4)?;
    let month = i8::try_from(number(5..7)?).map_err(|_| FieldError::InvalidBody)?;
    let day = i8::try_from(number(8..10)?).map_err(|_| FieldError::InvalidBody)?;
    Date::new(year, month, day).map_err(|_| FieldError::InvalidBody)
}

/// Formats a date as `YYYY-MM-DD`.
pub fn format_date(date: Date) -> String {
    format!("{:04}-{:02}-{:02}", date.year(), date.month(), date.day())
}

fn database() -> &'static TimeZoneDatabase {
    static DATABASE: OnceLock<TimeZoneDatabase> = OnceLock::new();
    DATABASE.get_or_init(TimeZoneDatabase::bundled)
}

/// A zone name from the browser, looked up in the bundled database. The character check runs first, so nothing that
/// looks like a path, a POSIX TZ string or a fixed offset reaches the lookup. `UTC` is allowed.
pub fn time_zone(name: &str) -> Result<TimeZone, FieldError> {
    let chars_ok = (1..=MAX_ZONE_NAME_LEN).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'-' | b'/'))
        && !name.contains("..")
        && !name.starts_with('/');
    if !chars_ok {
        return Err(FieldError::TimeZoneUnknown);
    }
    let zone = database()
        .get(name)
        .map_err(|_| FieldError::TimeZoneUnknown)?;
    if zone.is_unknown() {
        return Err(FieldError::TimeZoneUnknown);
    }
    Ok(zone)
}

/// Why [`Buckets::new`] refused a range: the field and its code.
pub type RangeError = (&'static str, FieldError);

/// The buckets of a range of local days ([ADR 0098] § 2): in order, without a gap, the first and the last one cut to
/// the range.
///
/// [ADR 0098]: ../../../docs/decisions/0098-stats-over-long-ranges-buckets-and-the-split-per-game.md
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Buckets {
    unit: StatsUnit,
    /// The first and the last day of each bucket. Never empty.
    days: Vec<(Date, Date)>,
    /// The start of each bucket and the end of the last one: bucket `i` is `[edges[i], edges[i + 1])`. A bucket is
    /// empty when its only day does not exist in the zone (`Pacific/Apia` had no 2011-12-30).
    edges: Vec<Millis>,
}

impl Buckets {
    /// Cuts `from` to `to`, both included, into buckets of `unit`. `validation.out_of_range` is on `from` when it is
    /// after `to`, on `to` for more than [`STATS_MAX_DAYS`] days, and on `unit` for more than [`STATS_MAX_BUCKETS`]
    /// buckets. `week_start` matters for [`StatsUnit::Week`] only.
    pub fn new(
        from: Date,
        to: Date,
        unit: StatsUnit,
        week_start: WeekStart,
        zone: &TimeZone,
    ) -> Result<Self, RangeError> {
        const TO: RangeError = ("to", FieldError::OutOfRange);
        if from > to {
            return Err(("from", FieldError::OutOfRange));
        }
        // Whole days between two dates; `until` counts in days unless it is asked for more.
        let days_after_first = from.until(to).map_err(|_| TO)?.get_days();
        if i64::from(days_after_first) >= i64::from(STATS_MAX_DAYS) {
            return Err(TO);
        }
        let start_of = |date: Date| {
            date.to_zoned_datetime(zone.clone())
                .map(|start| start.timestamp().as_millisecond())
                .map_err(|_| TO)
        };

        let mut days = Vec::new();
        let mut edges = Vec::new();
        let mut first = from;
        loop {
            if days.len() == STATS_MAX_BUCKETS as usize {
                return Err(("unit", FieldError::OutOfRange));
            }
            let last = last_day_of_unit(first, unit, week_start).min(to);
            days.push((first, last));
            edges.push(start_of(first)?);
            // The end of the calendar has no next day.
            let next = last.tomorrow().map_err(|_| TO)?;
            if last == to {
                edges.push(start_of(next)?);
                return Ok(Self { unit, days, edges });
            }
            first = next;
        }
    }

    /// The first instant of the range.
    pub fn start(&self) -> Millis {
        self.edges[0]
    }

    /// The first instant after the range.
    pub fn end(&self) -> Millis {
        self.edges[self.days.len()]
    }
}

/// The last day of the day, week or month that `date` is in.
fn last_day_of_unit(date: Date, unit: StatsUnit, week_start: WeekStart) -> Date {
    match unit {
        StatsUnit::Day => date,
        StatsUnit::Week => {
            let week_start = match week_start {
                WeekStart::Monday => Weekday::Monday,
                WeekStart::Sunday => Weekday::Sunday,
                WeekStart::Saturday => Weekday::Saturday,
            };
            date.saturating_add((6 - date.weekday().since(week_start)).days())
        }
        StatsUnit::Month => date.last_of_month(),
    }
}

/// The time of one game in a [`Split`].
#[derive(Debug)]
struct GamePlay {
    /// The end of the time that already counted. A later session counts only from here, which makes the sum the union
    /// of the game's sessions.
    counted_until: Millis,
    total: Millis,
    /// The buckets with time, in order: at most one entry per bucket, and none for the empty ones.
    buckets: Vec<(usize, Millis)>,
}

/// Splits sessions per game and bucket while they are read, in milliseconds. It holds one number per game and bucket
/// with play, however many sessions there are.
#[derive(Debug)]
pub struct Split {
    buckets: Buckets,
    games: HashMap<Uuid, GamePlay>,
}

impl Split {
    pub fn new(buckets: Buckets) -> Self {
        Self {
            buckets,
            games: HashMap::new(),
        }
    }

    /// Adds the session `[start, end)`. The sessions of one game must come **in the order of their start**: then the
    /// part of a session that its game has not counted yet is what lies after the latest end so far, so overlapping
    /// time counts once ([ADR 0010]). Parts outside the range add nothing.
    ///
    /// [ADR 0010]: ../../../docs/decisions/0010-rankings-count-every-source.md
    pub fn add(&mut self, user_game: Uuid, start: Millis, end: Millis) {
        let start = start.max(self.buckets.start());
        let end = end.min(self.buckets.end());
        if end <= start {
            return;
        }
        let play = match self.games.entry(user_game) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => entry.insert(GamePlay {
                counted_until: start,
                total: 0,
                buckets: Vec::new(),
            }),
        };
        let mut start = start.max(play.counted_until);
        if end <= start {
            return;
        }
        play.counted_until = end;
        play.total += end - start;
        // The bucket that `start` is in: the last one that starts at or before it, which skips empty buckets.
        let edges = &self.buckets.edges;
        let mut bucket = edges.partition_point(|&edge| edge <= start) - 1;
        while start < end {
            let part = end.min(edges[bucket + 1]) - start;
            if part > 0 {
                match play.buckets.last_mut() {
                    Some((last, sum)) if *last == bucket => *sum += part,
                    _ => play.buckets.push((bucket, part)),
                }
                start += part;
            }
            bucket += 1;
        }
    }

    /// The answer of `GET /api/v1/stats/daily`: ranks the games by their milliseconds (a tie goes to the smaller ID),
    /// sums those after the first [`STATS_TOP_GAMES`], and rounds each number down to seconds once.
    pub fn finish(self) -> DailyStats {
        // Every entry has time: `add` makes none for a session without time in the range.
        let mut games: Vec<(Uuid, GamePlay)> = self.games.into_iter().collect();
        games.sort_unstable_by_key(|(id, play)| (Reverse(play.total), *id));
        let others = games.split_off(games.len().min(STATS_TOP_GAMES as usize));

        let mut values = vec![vec![0 as Millis; games.len()]; self.buckets.days.len()];
        for (column, (_, play)) in games.iter().enumerate() {
            for &(bucket, ms) in &play.buckets {
                values[bucket][column] = ms;
            }
        }
        let mut other = vec![0 as Millis; self.buckets.days.len()];
        for (_, play) in &others {
            for &(bucket, ms) in &play.buckets {
                other[bucket] += ms;
            }
        }

        DailyStats {
            unit: self.buckets.unit,
            games: games
                .iter()
                .map(|(id, play)| GameSeconds {
                    user_game_id: *id,
                    seconds: seconds(play.total),
                })
                .collect(),
            other_games: u32::try_from(others.len()).unwrap_or(u32::MAX),
            buckets: self
                .buckets
                .days
                .iter()
                .zip(values)
                .zip(other)
                .map(|((&(from, to), values), other)| StatsBucket {
                    from: format_date(from),
                    to: format_date(to),
                    values: values.into_iter().map(seconds).collect(),
                    other: seconds(other),
                })
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const H: Millis = 3_600_000;

    fn i(start: Millis, end: Millis, source: SessionSource) -> Interval {
        Interval { start, end, source }
    }

    use SessionSource::{Imported, Manual, Tracked};

    #[test]
    fn overlaps_count_once_and_go_to_the_best_source() {
        assert_eq!(attribute(&[]), SourceMillis::default());
        // Tracked 0–10, manual 5–15, imported 12–20 and 30–40.
        let totals = attribute(&[
            i(0, 10, Tracked),
            i(5, 15, Manual),
            i(12, 20, Imported),
            i(30, 40, Imported),
        ]);
        assert_eq!(
            totals,
            SourceMillis {
                tracked: 10,
                manual: 5,
                imported: 15
            }
        );
        // Imported over tracked: tracked wins the shared part.
        let totals = attribute(&[i(0, 10, Imported), i(2, 4, Tracked)]);
        assert_eq!(
            totals,
            SourceMillis {
                tracked: 2,
                manual: 0,
                imported: 8
            }
        );
        // Touching intervals, empty and reversed ones.
        let totals = attribute(&[
            i(0, 5, Tracked),
            i(5, 10, Tracked),
            i(7, 7, Manual),
            i(9, 3, Manual),
        ]);
        assert_eq!(
            totals,
            SourceMillis {
                tracked: 10,
                manual: 0,
                imported: 0
            }
        );
    }

    /// The union of intervals `[start, end)`, as sorted intervals that do not touch.
    fn union(intervals: impl IntoIterator<Item = (Millis, Millis)>) -> Vec<(Millis, Millis)> {
        let mut sorted: Vec<(Millis, Millis)> =
            intervals.into_iter().filter(|(s, e)| e > s).collect();
        sorted.sort_unstable();
        let mut merged: Vec<(Millis, Millis)> = Vec::with_capacity(sorted.len());
        for (start, end) in sorted {
            match merged.last_mut() {
                Some(last) if start <= last.1 => last.1 = last.1.max(end),
                _ => merged.push((start, end)),
            }
        }
        merged
    }

    /// A small deterministic generator: no extra crate for the property tests.
    struct Lcg(u64);

    impl Lcg {
        fn next(&mut self, below: u64) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (self.0 >> 33) % below
        }
    }

    #[test]
    fn the_overlap_rule_holds_for_random_intervals() {
        let mut rng = Lcg(7);
        for _ in 0..500 {
            let count = rng.next(12) as usize;
            let intervals: Vec<Interval> = (0..count)
                .map(|_| {
                    let start = rng.next(200) as Millis;
                    let source = [Tracked, Manual, Imported][rng.next(3) as usize];
                    i(start, start + rng.next(60) as Millis, source)
                })
                .collect();
            // Brute force on a grid of 1 ms cells: the best source of each covered cell.
            let mut expected = [0 as Millis; 3];
            for cell in 0..300 {
                let best = intervals
                    .iter()
                    .filter(|iv| iv.start <= cell && cell < iv.end)
                    .map(|iv| rank(iv.source))
                    .min();
                if let Some(best) = best {
                    expected[best] += 1;
                }
            }
            let totals = attribute(&intervals);
            assert_eq!(
                [totals.tracked, totals.manual, totals.imported],
                expected,
                "{intervals:?}"
            );
            // The total is the length of the union.
            let union_len: Millis = union(intervals.iter().map(|iv| (iv.start, iv.end)))
                .iter()
                .map(|(s, e)| e - s)
                .sum();
            assert_eq!(totals.total(), union_len);
            // Duplicates change nothing.
            let doubled: Vec<Interval> =
                intervals.iter().chain(intervals.iter()).copied().collect();
            assert_eq!(attribute(&doubled), totals);
        }
    }

    #[test]
    fn the_union_merges_overlapping_and_touching_intervals() {
        assert_eq!(
            union([(5, 10), (0, 3), (3, 4), (8, 12), (20, 20), (15, 14)]),
            [(0, 4), (5, 12)]
        );
        assert!(union([]).is_empty());
        assert_eq!(seconds(1999), 1);
        assert_eq!(seconds(-5), 0);
    }

    #[test]
    fn dates_and_zones_are_checked() {
        assert_eq!(format_date(parse_date("2026-03-29").unwrap()), "2026-03-29");
        for bad in [
            "2026-3-29",
            "2026-02-30",
            "26-03-29",
            "2026-03-29T00:00",
            "+2026-03-29",
            "2026/03/29",
            "",
        ] {
            assert_eq!(parse_date(bad), Err(FieldError::InvalidBody), "{bad}");
        }
        assert!(time_zone("Europe/Budapest").is_ok());
        assert!(time_zone("UTC").is_ok());
        assert!(time_zone("America/Argentina/Buenos_Aires").is_ok());
        for bad in [
            "",
            "Europe/Nowhere",
            "../etc/passwd",
            "/etc/localtime",
            "EST5EDT,M3.2.0,M11.1.0",
            "+02:00",
            &"A".repeat(65),
        ] {
            assert_eq!(
                time_zone(bad).err(),
                Some(FieldError::TimeZoneUnknown),
                "{bad}"
            );
        }
    }

    use StatsUnit::{Day, Month, Week};

    fn date(text: &str) -> Date {
        parse_date(text).unwrap()
    }

    /// The buckets of a range in a zone. Weeks start on Monday.
    fn buckets(zone: &str, from: &str, to: &str, unit: StatsUnit) -> Buckets {
        Buckets::new(
            date(from),
            date(to),
            unit,
            WeekStart::Monday,
            &time_zone(zone).unwrap(),
        )
        .unwrap()
    }

    /// The lengths of the buckets.
    fn lengths(buckets: &Buckets) -> Vec<Millis> {
        buckets.edges.windows(2).map(|w| w[1] - w[0]).collect()
    }

    /// The first and last days of the buckets, as `from..to`.
    fn spans(buckets: &Buckets) -> Vec<String> {
        buckets
            .days
            .iter()
            .map(|&(from, to)| format!("{}..{}", format_date(from), format_date(to)))
            .collect()
    }

    fn at(zone: &str, day: &str, hour: i8, minute: i8) -> Millis {
        date(day)
            .at(hour, minute, 0, 0)
            .to_zoned_datetime(time_zone(zone).unwrap())
            .unwrap()
            .timestamp()
            .as_millisecond()
    }

    fn game(n: u8) -> Uuid {
        Uuid::from_bytes([n; 16])
    }

    /// The answer for these sessions, given in the order of their start.
    fn split(buckets: Buckets, sessions: &[(Uuid, Millis, Millis)]) -> DailyStats {
        let mut split = Split::new(buckets);
        for &(game, start, end) in sessions {
            split.add(game, start, end);
        }
        split.finish()
    }

    /// The seconds per bucket of one game's sessions.
    fn one_game(buckets: Buckets, sessions: &[(Millis, Millis)]) -> Vec<u32> {
        let sessions: Vec<_> = sessions.iter().map(|&(s, e)| (game(1), s, e)).collect();
        let answer = split(buckets, &sessions);
        assert_eq!(answer.other_games, 0);
        answer
            .buckets
            .iter()
            .map(|b| b.values.first().copied().unwrap_or(0))
            .collect()
    }

    const HOUR: u32 = 3600;

    #[test]
    fn days_are_as_long_as_the_zone_makes_them() {
        const BUDAPEST: &str = "Europe/Budapest";
        let march = buckets(BUDAPEST, "2026-03-28", "2026-03-30", Day);
        assert_eq!(lengths(&march), [24 * H, 23 * H, 24 * H]);
        let october = buckets(BUDAPEST, "2026-10-24", "2026-10-26", Day);
        assert_eq!(lengths(&october), [24 * H, 25 * H, 24 * H]);
        // The whole range, and 01:00 to 04:00 local over the March change: two real hours.
        let whole = [(october.start(), october.end())];
        assert_eq!(one_game(october, &whole), [24 * HOUR, 25 * HOUR, 24 * HOUR]);
        let session = (
            at(BUDAPEST, "2026-03-29", 1, 0),
            at(BUDAPEST, "2026-03-29", 4, 0),
        );
        assert_eq!(one_game(march, &[session]), [0, 2 * HOUR, 0]);
        // Lord Howe changes by 30 minutes.
        let lord_howe = buckets("Australia/Lord_Howe", "2026-04-05", "2026-04-05", Day);
        assert_eq!(lengths(&lord_howe), [24 * H + H / 2]);
        // Weeks and months have the change in them.
        let week = buckets(BUDAPEST, "2026-03-23", "2026-03-29", Week);
        assert_eq!(lengths(&week), [7 * 24 * H - H]);
        let month = buckets(BUDAPEST, "2026-10-01", "2026-10-31", Month);
        assert_eq!(lengths(&month), [31 * 24 * H + H]);
    }

    #[test]
    fn a_day_without_midnight_starts_after_the_gap() {
        // Santiago jumps from 24:00 on 2026-09-05 to 01:00 on 2026-09-06.
        const SANTIAGO: &str = "America/Santiago";
        let days = buckets(SANTIAGO, "2026-09-05", "2026-09-07", Day);
        assert_eq!(lengths(&days), [24 * H, 23 * H, 24 * H]);
        assert_eq!(days.edges[1], at(SANTIAGO, "2026-09-06", 1, 0));
        // 23:00 to 02:00 local is two real hours, one on each side; nothing is lost in the gap.
        let session = (
            at(SANTIAGO, "2026-09-05", 23, 0),
            at(SANTIAGO, "2026-09-06", 2, 0),
        );
        assert_eq!(one_game(days, &[session]), [HOUR, HOUR, 0]);
        // In April, 24:00 goes back to 23:00: a day of 25 hours.
        let april = buckets(SANTIAGO, "2026-04-04", "2026-04-05", Day);
        assert_eq!(lengths(&april), [25 * H, 24 * H]);
    }

    #[test]
    fn a_day_that_the_zone_skipped_is_an_empty_bucket() {
        // Samoa crossed the date line: after 2011-12-29 came 2011-12-31.
        const APIA: &str = "Pacific/Apia";
        let days = buckets(APIA, "2011-12-29", "2011-12-31", Day);
        assert_eq!(lengths(&days), [24 * H, 0, 24 * H]);
        let whole = (days.start() - H, days.end() + H);
        assert_eq!(one_game(days, &[whole]), [24 * HOUR, 0, 24 * HOUR]);
        // Alone, it is a range without time.
        let day = buckets(APIA, "2011-12-30", "2011-12-30", Day);
        let answer = split(day, &[(game(1), whole.0, whole.1)]);
        assert!(answer.games.is_empty());
        assert_eq!(answer.buckets.len(), 1);
    }

    #[test]
    fn weeks_follow_their_first_day_and_the_ends_are_cut() {
        let week = |from: &str, to: &str, start| {
            spans(&Buckets::new(date(from), date(to), Week, start, &TimeZone::UTC).unwrap())
        };
        // 2026-12-16 is a Wednesday.
        assert_eq!(
            week("2026-12-16", "2026-12-29", WeekStart::Monday),
            [
                "2026-12-16..2026-12-20",
                "2026-12-21..2026-12-27",
                "2026-12-28..2026-12-29"
            ]
        );
        assert_eq!(
            week("2026-12-16", "2026-12-29", WeekStart::Sunday),
            [
                "2026-12-16..2026-12-19",
                "2026-12-20..2026-12-26",
                "2026-12-27..2026-12-29"
            ]
        );
        assert_eq!(
            week("2026-12-16", "2026-12-29", WeekStart::Saturday),
            [
                "2026-12-16..2026-12-18",
                "2026-12-19..2026-12-25",
                "2026-12-26..2026-12-29"
            ]
        );
        // A first bucket of one day, a whole week, and a range inside one week.
        assert_eq!(
            week("2026-12-20", "2026-12-27", WeekStart::Monday),
            ["2026-12-20..2026-12-20", "2026-12-21..2026-12-27"]
        );
        assert_eq!(
            week("2026-12-22", "2026-12-23", WeekStart::Monday),
            ["2026-12-22..2026-12-23"]
        );
    }

    #[test]
    fn months_are_calendar_months_and_the_ends_are_cut() {
        assert_eq!(
            spans(&buckets("UTC", "2023-12-31", "2024-03-01", Month)),
            [
                "2023-12-31..2023-12-31",
                "2024-01-01..2024-01-31",
                "2024-02-01..2024-02-29",
                "2024-03-01..2024-03-01"
            ]
        );
        // The week start changes nothing for the other units.
        for unit in [Day, Month] {
            let of = |start| {
                Buckets::new(
                    date("2026-01-05"),
                    date("2026-03-05"),
                    unit,
                    start,
                    &TimeZone::UTC,
                )
            };
            assert_eq!(of(WeekStart::Monday), of(WeekStart::Saturday));
        }
    }

    #[test]
    fn the_limits_name_their_field() {
        let of = |from: Date, to: Date, unit| {
            Buckets::new(from, to, unit, WeekStart::Monday, &TimeZone::UTC).map(|b| b.days.len())
        };
        let from = date("2006-12-20");
        let days = |n: i64| from.checked_add(n.days()).unwrap();
        // 7320 days fit in months; one more does not, whatever the unit.
        assert_eq!(of(from, days(7319), Month), Ok(242));
        for unit in [Day, Week, Month] {
            assert_eq!(
                of(from, days(7320), unit),
                Err(("to", FieldError::OutOfRange))
            );
        }
        // 400 buckets fit; one more is the unit's fault. The 20th is a Wednesday: 5 days, then whole weeks.
        assert_eq!(of(from, days(399), Day), Ok(400));
        assert_eq!(
            of(from, days(400), Day),
            Err(("unit", FieldError::OutOfRange))
        );
        assert_eq!(of(from, days(5 + 399 * 7 - 1), Week), Ok(400));
        assert_eq!(
            of(from, days(5 + 399 * 7), Week),
            Err(("unit", FieldError::OutOfRange))
        );
        assert_eq!(of(from, from, Day), Ok(1));
        assert_eq!(
            of(days(1), from, Day),
            Err(("from", FieldError::OutOfRange))
        );
        // The ends of the calendar are refused, not a panic.
        let (start, end) = (date("0000-01-01"), date("9999-12-31"));
        for unit in [Day, Week, Month] {
            assert_eq!(of(end, end, unit), Err(("to", FieldError::OutOfRange)));
            assert_eq!(of(start, end, unit), Err(("to", FieldError::OutOfRange)));
            assert_eq!(of(start, start, unit), Ok(1));
        }
    }

    #[test]
    fn a_session_is_split_at_the_edges() {
        let days = || buckets("UTC", "2026-12-17", "2026-12-19", Day);
        let first = days().start();
        let session = (first + 22 * H, first + 27 * H);
        assert_eq!(one_game(days(), &[session]), [2 * HOUR, 3 * HOUR, 0]);
        // An end exactly at an edge adds nothing after it, and parts outside the range are dropped.
        let session = (first - 4 * H, first + 24 * H);
        assert_eq!(one_game(days(), &[session]), [24 * HOUR, 0, 0]);
        let session = (first + 70 * H, first + 80 * H);
        assert_eq!(one_game(days(), &[session]), [0, 0, 2 * HOUR]);
        assert!(
            split(days(), &[(game(1), first - 2 * H, first)])
                .games
                .is_empty()
        );
        let last = days().end();
        assert!(split(days(), &[(game(1), last, last + H)]).games.is_empty());
    }

    #[test]
    fn overlaps_count_once_across_the_edges() {
        let days = || buckets("UTC", "2026-12-17", "2026-12-19", Day);
        let first = days().start();
        // One long session from before the range, one inside it, one that reaches further, a repeated one.
        let sessions = [
            (first - 5 * H, first + 30 * H),
            (first + 2 * H, first + 4 * H),
            (first + 23 * H, first + 40 * H),
            (first + 23 * H, first + 40 * H),
            (first + 47 * H, first + 49 * H),
        ];
        assert_eq!(one_game(days(), &sessions), [24 * HOUR, 17 * HOUR, HOUR]);
        // Two games at the same time both count.
        let both = split(
            days(),
            &[(game(1), first, first + H), (game(2), first, first + H)],
        );
        assert_eq!(both.buckets[0].values, [HOUR, HOUR]);
    }

    #[test]
    fn the_ranking_follows_the_milliseconds_and_ties_go_to_the_smaller_id() {
        let day = || buckets("UTC", "2026-12-17", "2026-12-17", Day);
        let start = day().start();
        let answer = split(
            day(),
            &[
                (game(9), start, start + 5_000),
                (game(3), start, start + 5_000),
                // The same whole seconds, but longer.
                (game(12), start, start + 5_999),
                // Less than a second still counts as a game.
                (game(1), start, start + 1),
            ],
        );
        let games: Vec<_> = answer
            .games
            .iter()
            .map(|g| (g.user_game_id, g.seconds))
            .collect();
        assert_eq!(
            games,
            [(game(12), 5), (game(3), 5), (game(9), 5), (game(1), 0)]
        );
        assert_eq!(answer.buckets[0].values, [5, 5, 5, 0]);
        assert_eq!(answer.other_games, 0);
    }

    #[test]
    fn games_after_the_tenth_are_one_number() {
        let days = || buckets("UTC", "2026-12-17", "2026-12-18", Day);
        let start = days().start();
        // Games 1 to 13; game n has n × 1.6 s on the first day. The three with the least are the others.
        let sessions: Vec<_> = (1..=13)
            .map(|n| (game(n), start, start + Millis::from(n) * 1600))
            .collect();
        let answer = split(days(), &sessions);
        let ids: Vec<_> = answer.games.iter().map(|g| g.user_game_id).collect();
        assert_eq!(ids, (4..=13).rev().map(game).collect::<Vec<_>>());
        assert_eq!(answer.other_games, 3);
        // 1.6 + 3.2 + 4.8 = 9.6 s, rounded down once; rounding each game first would give 8.
        assert_eq!(answer.buckets[0].other, 9);
        assert_eq!(answer.buckets[1].other, 0);
        assert_eq!(answer.buckets[1].values, [0; 10]);
        // Exactly ten games: no others.
        let answer = split(days(), &sessions[..10]);
        assert_eq!((answer.games.len(), answer.other_games), (10, 0));
        assert_eq!(answer.buckets[0].other, 0);
        // The tie at the tenth place goes to the smaller ID.
        let tied: Vec<_> = (1..=12).map(|n| (game(n), start, start + H)).collect();
        let answer = split(days(), &tied);
        assert_eq!(answer.games.last().unwrap().user_game_id, game(10));
        assert_eq!(answer.buckets[0].other, 2 * HOUR);
    }

    #[test]
    fn numbers_saturate() {
        assert_eq!(seconds(Millis::from(u32::MAX) * 1000 + 999), u32::MAX);
        assert_eq!(seconds(Millis::MAX), u32::MAX);
        assert_eq!(seconds(-5), 0);
        assert_eq!(seconds(1999), 1);
    }

    /// Checks what the doc comment of [`DailyStats`] promises.
    fn check_invariants(answer: &DailyStats, from: Date, to: Date) {
        assert!((1..=STATS_MAX_BUCKETS as usize).contains(&answer.buckets.len()));
        assert!(answer.games.len() <= STATS_TOP_GAMES as usize);
        let mut next = from;
        for bucket in &answer.buckets {
            assert_eq!(bucket.from, format_date(next));
            assert!(bucket.from <= bucket.to);
            assert_eq!(bucket.values.len(), answer.games.len());
            next = date(&bucket.to).tomorrow().unwrap();
        }
        assert_eq!(next, to.tomorrow().unwrap());
        if answer.games.len() < STATS_TOP_GAMES as usize {
            assert_eq!(answer.other_games, 0);
        }
        if answer.other_games == 0 {
            assert!(answer.buckets.iter().all(|b| b.other == 0));
        }
        for (column, game) in answer.games.iter().enumerate() {
            let sum: u32 = answer.buckets.iter().map(|b| b.values[column]).sum();
            assert!(sum <= game.seconds);
            assert!(game.seconds - sum < answer.buckets.len() as u32);
        }
    }

    #[test]
    fn random_sessions_match_a_brute_force_split_per_day() {
        const ZONES: [&str; 5] = [
            "Europe/Budapest",
            "America/Santiago",
            "Australia/Lord_Howe",
            "Pacific/Apia",
            "UTC",
        ];
        let mut rng = Lcg(98);
        for round in 0..300 {
            let zone_name = ZONES[rng.next(5) as usize];
            let zone = time_zone(zone_name).unwrap();
            let unit = [Day, Week, Month][rng.next(3) as usize];
            let week_start =
                [WeekStart::Monday, WeekStart::Sunday, WeekStart::Saturday][rng.next(3) as usize];
            // From late 2010: the ranges cross DST changes and Samoa's skipped day.
            let from = date("2010-12-01")
                .checked_add((rng.next(500) as i64).days())
                .unwrap();
            let to = from.checked_add((rng.next(120) as i64).days()).unwrap();
            let buckets = Buckets::new(from, to, unit, week_start, &zone).unwrap();

            let span = (buckets.end() - buckets.start()).max(H) as u64;
            let games = 1 + rng.next(16) as u8;
            let mut sessions: Vec<(Uuid, Millis, Millis)> = (0..rng.next(150))
                .map(|_| {
                    let start = buckets.start() - 24 * H + rng.next(span + 48 * H as u64) as Millis;
                    // Mostly hours, sometimes days.
                    let longest = if rng.next(5) == 0 { 7 * 24 * H } else { 5 * H };
                    let end = start + 1 + rng.next(longest as u64) as Millis;
                    (game(1 + rng.next(games.into()) as u8), start, end)
                })
                .collect();
            sessions.sort_unstable_by_key(|&(_, start, _)| start);

            // Brute force: the union of each game, cut by each day alone, then summed by the bucket of the day.
            let bucket_of = |day: Date| {
                buckets
                    .days
                    .iter()
                    .position(|&(from, to)| from <= day && day <= to)
                    .unwrap()
            };
            let mut expected: HashMap<Uuid, Vec<Millis>> = HashMap::new();
            for n in 1..=games {
                let merged = union(
                    sessions
                        .iter()
                        .filter(|s| s.0 == game(n))
                        .map(|s| (s.1, s.2)),
                );
                let mut sums = vec![0; buckets.days.len()];
                let mut day = from;
                while day <= to {
                    let start = day.to_zoned_datetime(zone.clone()).unwrap();
                    let end = day.tomorrow().unwrap().to_zoned_datetime(zone.clone());
                    let start = start.timestamp().as_millisecond();
                    let end = end.unwrap().timestamp().as_millisecond();
                    for &(s, e) in &merged {
                        sums[bucket_of(day)] += (e.min(end) - s.max(start)).max(0);
                    }
                    day = day.tomorrow().unwrap();
                }
                if sums.iter().sum::<Millis>() > 0 {
                    expected.insert(game(n), sums);
                }
            }
            let mut ranked: Vec<(Uuid, Millis)> = expected
                .iter()
                .map(|(&id, sums)| (id, sums.iter().sum()))
                .collect();
            ranked.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));

            let context = format!("round {round}: {zone_name} {unit:?} {from}..{to}");
            let answer = split(buckets, &sessions);
            check_invariants(&answer, from, to);
            let (top, others) = ranked.split_at(ranked.len().min(10));
            assert_eq!(
                answer
                    .games
                    .iter()
                    .map(|g| (g.user_game_id, g.seconds))
                    .collect::<Vec<_>>(),
                top.iter()
                    .map(|&(id, ms)| (id, seconds(ms)))
                    .collect::<Vec<_>>(),
                "{context}"
            );
            assert_eq!(answer.other_games as usize, others.len(), "{context}");
            for (i, bucket) in answer.buckets.iter().enumerate() {
                let values: Vec<u32> = top.iter().map(|(id, _)| seconds(expected[id][i])).collect();
                assert_eq!(bucket.values, values, "{context}, bucket {i}");
                let other = others.iter().map(|(id, _)| expected[id][i]).sum();
                assert_eq!(bucket.other, seconds(other), "{context}, bucket {i}");
            }
        }
    }

    #[test]
    fn twenty_years_of_dense_sessions_take_bounded_time() {
        // 500 000 sessions of 3000 games: one every 21 minutes for 20 years, often overlapping.
        let months = buckets("Europe/Budapest", "2006-12-20", "2026-12-20", Month);
        let (start, end) = (months.start(), months.end());
        let step = (end - start) / 500_000;
        let begin = std::time::Instant::now();
        let mut split = Split::new(months);
        let mut rng = Lcg(5);
        for i in 0..500_000 {
            let game = Uuid::from_u128(rng.next(3000).into());
            let at = start + i * step;
            split.add(game, at, at + 1 + rng.next(3 * H as u64) as Millis);
        }
        // Memory: at most one entry per game and bucket, not per session.
        let buckets = split.buckets.days.len();
        assert_eq!(split.games.len(), 3000);
        assert!(split.games.values().all(|g| g.buckets.len() <= buckets));
        let answer = split.finish();
        assert_eq!(answer.other_games, 2990);
        check_invariants(&answer, date("2006-12-20"), date("2026-12-20"));
        // About 0.1 s without optimization on a desktop; the limit is for a slow CI runner.
        let took = begin.elapsed();
        assert!(took < std::time::Duration::from_secs(10), "{took:?}");
    }
}
