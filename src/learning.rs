use crate::library::Entry;

/// Default Anki ordering: due intraday learning first, then due review cards,
/// then new cards. Learning/relearning does not consume admission limits.
/// Only when otherwise finished, collapse learning steps up to 20 minutes ahead.
/// As with Anki's "bury siblings", a word answered today in the other
/// direction waits until tomorrow (learning steps are never buried).
pub fn queue(cards: &[Entry], now: i64, remaining: usize, new_remaining: usize) -> Vec<&Entry> {
    let today = chrono::DateTime::from_timestamp(now, 0)
        .map_or(i64::MIN, crate::library::day_start);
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
            .filter(|e| e.reviews > 0 && e.step < 2 && e.due > now && e.due <= now + 1200)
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
    fn imported_word_is_not_gated_by_frequency() {
        let mut rare = card("subtitle", 0, 0, 0);
        rare.rank = Some(9500);
        let mut unranked = card("unranked", 0, 0, 0);
        unranked.rank = None;
        let cards = [rare, unranked];
        let ids: Vec<_> = queue(&cards, 0, 10, 10).iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, ["subtitle", "unranked"]);
    }
    #[test]
    fn new_cards_follow_priority_then_the_time_they_were_added() {
        let mut cards: Vec<_> = [("video-later", None, 30), ("discover", Some(5), 20),
            ("video-first", None, 10), ("discover-late", Some(1), 40)]
            .into_iter()
            .map(|(id, rank, added)| {
                let mut e = card(id, 0, 0, 0);
                e.rank = rank;
                e.added = added;
                e
            })
            .collect();
        cards[3].priority = 1;
        let ids: Vec<_> = queue(&cards, 100, 50, 50).iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, ["discover-late", "video-first", "discover", "video-later"]);
        let ids: Vec<_> = queue(&cards, 100, 50, 2).iter().map(|e| e.id.as_str()).collect();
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
        assert_eq!(queue(&cards[..1], 0, 0, 0)[0].id, "waiting");
        assert!(queue(&[card("too-far", 1201, 1, 0)], 0, 0, 0).is_empty());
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
        let ids: Vec<_> = queue(&cards, now, 50, 50).iter().map(|e| e.id.as_str()).collect();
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
        let queued = queue(&rows, chrono::Utc::now().timestamp(), 0, 0);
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
