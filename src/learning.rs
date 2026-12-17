use crate::library::Entry;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RepeatFilter {
    #[default]
    All,
    Again,
    AgainHard,
    NewFirstRatedToday,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewEvent {
    pub id: String,
    pub reverse: bool,
    pub at: i64,
    pub rating: String,
}

/// One no-stats pass per card/direction matching the selected filter.
/// History includes old events so "new, first rated today" is unambiguous.
pub fn replay_filtered(
    events: &[ReviewEvent],
    now: i64,
    filter: RepeatFilter,
) -> std::collections::VecDeque<(String, bool)> {
    use std::collections::{BTreeMap, HashSet};
    let start =
        chrono::DateTime::from_timestamp(now, 0).map_or(i64::MIN, crate::library::day_start);
    let mut first: BTreeMap<(&str, bool), i64> = BTreeMap::new();
    for e in events {
        first
            .entry((&e.id, e.reverse))
            .and_modify(|t| *t = (*t).min(e.at))
            .or_insert(e.at);
    }
    let mut latest: BTreeMap<(String, bool), i64> = BTreeMap::new();
    let mut include = HashSet::new();
    for e in events.iter().filter(|e| (start..=now).contains(&e.at)) {
        let key = (e.id.clone(), e.reverse);
        latest
            .entry(key.clone())
            .and_modify(|t| *t = (*t).max(e.at))
            .or_insert(e.at);
        let rating = e.rating.eq_ignore_ascii_case("again") || e.rating == "Ещё раз";
        let hard = e.rating.eq_ignore_ascii_case("hard") || e.rating == "С трудом";
        let first_today = first.get(&(e.id.as_str(), e.reverse)) == Some(&e.at);
        let matches = match filter {
            RepeatFilter::All => true,
            RepeatFilter::Again => rating,
            RepeatFilter::AgainHard => rating || hard,
            RepeatFilter::NewFirstRatedToday => first_today,
        };
        if matches {
            include.insert(key);
        }
    }
    let mut selected: Vec<_> = include
        .into_iter()
        .filter_map(|key| latest.get(&key).map(|at| (*at, key.0, key.1)))
        .collect();
    selected.sort();
    selected
        .into_iter()
        .map(|(_, id, reverse)| (id, reverse))
        .collect()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StudySummary {
    pub new_done: u32,
    pub new_limit: u32,
    pub learning_due: usize,
    pub learning_total: usize,
    pub review_done: u32,
    pub review_limit: u32,
    pub review_due: usize,
}

pub fn study_summary(
    cards: &[Entry],
    now: i64,
    new_done: u32,
    new_limit: u32,
    review_done: u32,
    review_limit: u32,
) -> StudySummary {
    let learning_total = cards
        .iter()
        .filter(|e| e.priority >= 0 && e.reviews > 0 && e.step < 2)
        .count();
    let learning_due = cards
        .iter()
        .filter(|e| e.priority >= 0 && e.reviews > 0 && e.step < 2 && e.due <= now)
        .count();
    let review_due = cards
        .iter()
        .filter(|e| e.priority >= 0 && e.reviews > 0 && e.step >= 2 && e.due <= now)
        .count();
    StudySummary {
        new_done,
        new_limit,
        learning_due,
        learning_total,
        review_done,
        review_limit,
        review_due,
    }
}

/// Counts review cards scheduled inside the target study day. Learning steps
/// and new cards are intentionally excluded from this FSRS workload estimate.
pub fn forecast_reviews(cards: &[Entry], now: i64, days: i64) -> usize {
    let date = crate::library::study_day(chrono::DateTime::from_timestamp(now, 0).unwrap());
    let target = date + chrono::Duration::days(days);
    let start = crate::library::rollover(target);
    let end = crate::library::rollover(target + chrono::Duration::days(1));
    cards
        .iter()
        .filter(|e| {
            e.priority >= 0 && e.reviews > 0 && e.step >= 2 && (start..end).contains(&e.due)
        })
        .count()
}

/// One pass per answered card and direction, independent of admission budgets.
pub fn replay(cards: &[Entry], now: i64) -> std::collections::VecDeque<(String, bool)> {
    let start = crate::library::day_start(chrono::DateTime::from_timestamp(now, 0).unwrap());
    let mut answers = Vec::new();
    for e in cards {
        for (at, reverse) in [
            (e.last_review, e.reverse),
            (e.other_last_review, !e.reverse),
        ] {
            if let Some(t) = at
                && (start..=now).contains(&t)
            {
                answers.push((t, e.id.clone(), reverse));
            }
        }
    }
    answers.sort();
    answers
        .into_iter()
        .map(|(_, id, reverse)| (id, reverse))
        .collect()
}

/// Default Anki ordering: due intraday learning first, then due review cards,
/// then new cards. Learning/relearning does not consume admission limits.
/// Only when otherwise finished, collapse learning steps up to 20 minutes ahead.
/// As with Anki's "bury siblings", a word answered today in the other
/// direction waits until tomorrow (learning steps are never buried).
#[cfg(test)]
pub fn queue(cards: &[Entry], now: i64, remaining: usize, new_remaining: usize) -> Vec<&Entry> {
    queue_with_ahead(cards, now, remaining, new_remaining, 0)
}

pub fn queue_with_ahead(
    cards: &[Entry],
    now: i64,
    remaining: usize,
    new_remaining: usize,
    ahead: i64,
) -> Vec<&Entry> {
    let today =
        chrono::DateTime::from_timestamp(now, 0).map_or(i64::MIN, crate::library::day_start);
    let eligible = move |e: &&Entry| {
        e.priority >= 0
            && !e.ru.is_empty()
            && (e.step < 2 && e.reviews > 0 || e.other_last_review.is_none_or(|t| t < today))
    };
    let mut learning: Vec<_> = cards
        .iter()
        .filter(eligible)
        .filter(|e| e.reviews > 0 && e.step < 2 && e.due <= now)
        .collect();
    learning.sort_by_key(|e| (e.due, e.last_review));
    let mut reviews: Vec<_> = cards
        .iter()
        .filter(eligible)
        .filter(|e| e.reviews > 0 && e.step >= 2 && e.due <= now)
        .collect();
    reviews.sort_by_key(|e| (-e.priority, e.due));
    let mut queue = learning;
    queue.extend(reviews.into_iter().take(remaining));
    let used_reviews = queue.iter().filter(|e| e.step >= 2).count();
    // As in Anki, new cards come by priority, then in the order they were
    // added; frequency rank does not hold back words from other sources.
    let mut new: Vec<_> = cards
        .iter()
        .filter(eligible)
        .filter(|e| e.reviews == 0 && e.due <= now)
        .collect();
    new.sort_by_key(|e| (-e.priority, e.added));
    queue.extend(
        new.into_iter()
            .take(new_remaining.min(remaining.saturating_sub(used_reviews))),
    );
    if queue.is_empty() {
        let mut ahead: Vec<_> = cards
            .iter()
            .filter(eligible)
            .filter(|e| {
                ahead > 0 && e.reviews > 0 && e.step < 2 && e.due > now && e.due <= now + ahead
            })
            .collect();
        ahead.sort_by_key(|e| (e.due, e.last_review));
        queue.extend(ahead.into_iter().take(1));
    }
    queue
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::{Library, Rating};
    fn card(id: &str, due: i64, reviews: i64, step: u8) -> Entry {
        Entry {
            id: id.into(),
            due,
            reviews,
            step,
            ru: "prompt".into(),
            ..Default::default()
        }
    }
    #[test]
    fn replay_filters_are_today_scoped_directional_and_new_means_first_ever() {
        let now = 1_800_000_000;
        let start = crate::library::day_start(chrono::DateTime::from_timestamp(now, 0).unwrap());
        let events = vec![
            ReviewEvent {
                id: "old-new".into(),
                reverse: false,
                at: start - 1,
                rating: "Good".into(),
            },
            ReviewEvent {
                id: "old-new".into(),
                reverse: false,
                at: start + 1,
                rating: "Again".into(),
            },
            ReviewEvent {
                id: "first-today".into(),
                reverse: true,
                at: start + 2,
                rating: "С трудом".into(),
            },
            ReviewEvent {
                id: "good-today".into(),
                reverse: false,
                at: start + 3,
                rating: "Good".into(),
            },
            ReviewEvent {
                id: "yesterday".into(),
                reverse: false,
                at: start - 2,
                rating: "Again".into(),
            },
        ];
        let collect = |filter| {
            replay_filtered(&events, now, filter)
                .into_iter()
                .collect::<Vec<_>>()
        };
        assert_eq!(collect(RepeatFilter::All).len(), 3);
        assert_eq!(collect(RepeatFilter::Again), [("old-new".into(), false)]);
        assert_eq!(
            collect(RepeatFilter::AgainHard),
            [("old-new".into(), false), ("first-today".into(), true)]
        );
        assert_eq!(
            collect(RepeatFilter::NewFirstRatedToday),
            [("first-today".into(), true), ("good-today".into(), false)]
        );
    }

    #[test]
    fn study_summary_and_forecasts_separate_learning_reviews_and_new() {
        let now = 1_800_000_000;
        let mut learning_due = card("learning-due", now - 30, 2, 1);
        learning_due.due = now - 30;
        let learning_future = card("learning-future", now + 60, 2, 0);
        let review_today = card("review-today", now, 2, 2);
        let review_tomorrow = card("review-tomorrow", now + 86400, 2, 2);
        let new = card("new", now, 0, 0);
        let cards = [
            learning_due,
            learning_future,
            review_today,
            review_tomorrow,
            new,
        ];
        let summary = study_summary(&cards, now, 2, 5, 4, 200);
        assert_eq!((summary.new_done, summary.new_limit), (2, 5));
        assert_eq!((summary.learning_due, summary.learning_total), (1, 2));
        assert_eq!((summary.review_done, summary.review_due), (4, 1));
        assert_eq!(forecast_reviews(&cards, now, 1), 1);
    }
    #[test]
    fn replay_includes_bonus_batches_and_both_directions_without_admission_filters() {
        let now = 1_800_000_000;
        let start = crate::library::day_start(chrono::DateTime::from_timestamp(now, 0).unwrap());
        let mut rows: Vec<_> = (0..18)
            .map(|i| {
                let mut e = card(&i.to_string(), now + 86400, 3, 2);
                e.last_review = Some(start + i);
                e
            })
            .collect();
        rows[0].other_last_review = Some(start - 1);
        rows[1].other_last_review = Some(now);
        let pass = replay(&rows, now);
        assert_eq!(pass.len(), 19);
        assert_eq!(pass.front().unwrap().0, "0");
        assert_eq!(pass.back(), Some(&("1".into(), !rows[1].reverse)));
    }

    #[test]
    fn imported_word_is_not_gated_by_frequency() {
        let mut rare = card("subtitle", 0, 0, 0);
        rare.rank = Some(9500);
        let mut unranked = card("unranked", 0, 0, 0);
        unranked.rank = None;
        let cards = [rare, unranked];
        let ids: Vec<_> = queue(&cards, 0, 10, 10)
            .iter()
            .map(|e| e.id.as_str())
            .collect();
        assert_eq!(ids, ["subtitle", "unranked"]);
    }
    #[test]
    fn new_cards_follow_priority_then_the_time_they_were_added() {
        let mut cards: Vec<_> = [
            ("video-later", None, 30),
            ("discover", Some(5), 20),
            ("video-first", None, 10),
            ("discover-late", Some(1), 40),
        ]
        .into_iter()
        .map(|(id, rank, added)| {
            let mut e = card(id, 0, 0, 0);
            e.rank = rank;
            e.added = added;
            e
        })
        .collect();
        cards[3].priority = 1;
        let ids: Vec<_> = queue(&cards, 100, 50, 50)
            .iter()
            .map(|e| e.id.as_str())
            .collect();
        assert_eq!(
            ids,
            ["discover-late", "video-first", "discover", "video-later"]
        );
        let ids: Vec<_> = queue(&cards, 100, 50, 2)
            .iter()
            .map(|e| e.id.as_str())
            .collect();
        assert_eq!(ids, ["discover-late", "video-first"]);
    }
    #[test]
    fn due_learning_precedes_reviews_and_new_and_ignores_limit() {
        let cards = [
            card("new", 0, 0, 0),
            card("review", 0, 1, 2),
            card("learning", 0, 1, 1),
        ];
        let ids = |limit, new| {
            queue(&cards, 0, limit, new)
                .iter()
                .map(|e| e.id.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(10, 10), ["learning", "review", "new"]);
        assert_eq!(ids(1, 10), ["learning", "review"]);
        assert_eq!(ids(0, 0), ["learning"]);
    }
    #[test]
    fn future_learning_waits_until_due_when_other_cards_are_available() {
        let cards = [
            card("waiting", 600, 1, 0),
            card("due", 0, 1, 2),
            card("new", 0, 0, 0),
        ];
        assert_eq!(
            queue(&cards, 0, 50, 50)
                .iter()
                .map(|e| e.id.as_str())
                .collect::<Vec<_>>(),
            ["due", "new"]
        );
        assert!(
            queue(&cards[..1], 0, 0, 0).is_empty(),
            "Learn Ahead defaults to strict/off"
        );
        assert_eq!(queue_with_ahead(&cards[..1], 0, 0, 0, 600)[0].id, "waiting");
        assert!(queue_with_ahead(&[card("too-far", 1201, 1, 0)], 0, 0, 0, 1200).is_empty());
    }
    #[test]
    fn learn_ahead_never_repeats_review_cards_early_or_paused_cards() {
        let mut cards = [
            card("future-review", 600, 1, 2),
            card("paused", 60, 1, 0),
            card("no-prompt", 60, 1, 0),
        ];
        cards[1].priority = -1;
        cards[2].ru.clear();
        assert!(queue(&cards, 0, 50, 50).is_empty());
    }
    #[test]
    fn no_hidden_two_miss_quota_and_reverse_is_a_new_card() {
        let cards: Vec<_> = (0..5).map(|i| card(&i.to_string(), 0, 0, 0)).collect();
        assert_eq!(queue(&cards, 0, 50, 5).len(), 5);
        assert_eq!(queue(&cards, 0, 50, 2).len(), 2);
        let mut reverse = card("reverse", 0, 0, 0);
        reverse.other_reviews = 10;
        reverse.reverse = true;
        assert_eq!(queue(&[reverse], 0, 50, 5).len(), 1);
    }
    #[test]
    fn other_direction_answered_today_is_buried_but_learning_is_not() {
        let now = chrono::Utc::now().timestamp();
        let mut review = card("review", 0, 3, 2);
        review.other_last_review = Some(now - 1);
        let mut new = card("new", 0, 0, 0);
        new.other_last_review = Some(now - 1);
        let mut learning = card("learning", 0, 1, 0);
        learning.other_last_review = Some(now - 1);
        let mut yesterday = card("yesterday", 0, 3, 2);
        yesterday.other_last_review = Some(now - 3 * 86400);
        let cards = [review, new, learning, yesterday];
        let ids: Vec<_> = queue(&cards, now, 50, 50)
            .iter()
            .map(|e| e.id.as_str())
            .collect();
        assert_eq!(ids, ["learning", "yesterday"]);
    }
    #[test]
    fn new_card_spends_one_admission_and_learning_passes_stay_available() -> anyhow::Result<()> {
        let root = std::env::temp_dir().join(format!("vt-anki-queue-{}", std::process::id()));
        let lib = Library::open(&root)?;
        lib.db
            .execute("UPDATE study_settings SET daily_limit=1,new_limit=50", [])?;
        for word in ["alpha", "beta"] {
            lib.save(&Entry {
                word: word.into(),
                meaning: "test".into(),
                en: "prompt".into(),
                ru: "prompt".into(),
                ..Default::default()
            })?;
        }
        let first = lib.rows()?.remove(0);
        lib.grade(&first, Rating::Again, false)?;
        assert_eq!(lib.daily_progress()?.1, 1);
        assert_eq!(lib.review_budget()?.1, 1);
        let rows = lib.rows()?;
        let queued = queue_with_ahead(&rows, chrono::Utc::now().timestamp(), 0, 0, 1200);
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].id, first.id);
        lib.grade(queued[0], Rating::Good, false)?;
        assert_eq!(lib.daily_progress()?.1, 2);
        assert_eq!(lib.review_budget()?.1, 1);
        drop(lib);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
