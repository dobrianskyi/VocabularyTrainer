use crate::library::Entry;
use anyhow::Result;
use rusqlite::Connection;
use std::collections::HashSet;

#[derive(Default)]
pub struct LearningDay {
    pub goal: usize,
    pub recovered: HashSet<String>,
    pub later: HashSet<String>,
    pub unfamiliar_today: usize,
    pub known: HashSet<String>,
    pub pending: usize,
    pub confirmed: HashSet<String>,
    pub next_band: Option<usize>,
    /// Cards whose latest review in the active direction was Again.
    /// They failed today (or earlier without a later pass) and must be
    /// repeated today until Good/Hard/Easy, ignoring the FSRS due time.
    pub retry: HashSet<String>,
}

impl LearningDay {
    pub fn load(db: &Connection, cards: &[Entry]) -> Result<Self> {
        let mut day = Self {
            goal: db.query_row(
                "SELECT recall_goal FROM study_settings WHERE id=1",
                [],
                |r| r.get::<_, u32>(0),
            )? as usize,
            ..Self::default()
        };
        let mut stmt = db.prepare("
            SELECT c.word, r.rating, p.rating,
                   date(p.reviewed,'unixepoch','localtime') < date(r.reviewed,'unixepoch','localtime'),
                   coalesce(json_extract(r.log,'$.hint_used'),0)
            FROM active_word_history r JOIN cards c ON c.id=r.card
            LEFT JOIN active_word_history p ON p.seq=(
                SELECT x.seq FROM active_word_history x WHERE x.card=r.card AND (x.reviewed,x.seq)<(r.reviewed,r.seq)
                ORDER BY x.reviewed DESC,x.seq DESC LIMIT 1)
            WHERE r.reviewed >= unixepoch('now','localtime','start of day','utc')
              AND r.reviewed < unixepoch('now','localtime','start of day','+1 day','utc')
            ORDER BY r.reviewed,r.seq")?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let word: String = r.get(0)?;
            let rating: String = r.get(1)?;
            if matches!(rating.as_str(), "Ещё раз" | "Again") {
                continue;
            }
            match r.get::<_, Option<String>>(2)?.as_deref() {
                // A recall after a miss counts even when the learner retries
                // immediately instead of waiting for the scheduled retry.
                Some("Ещё раз" | "Again") => {
                    day.recovered.insert(word);
                }
                Some(previous)
                    if !matches!(previous, "Ещё раз" | "Again") && r.get::<_, bool>(3)? =>
                {
                    day.later.insert(word);
                }
                None if matches!(rating.as_str(), "Легко" | "Easy") && !r.get::<_, bool>(4)? =>
                {
                    day.known.insert(word);
                }
                _ => {}
            }
        }
        day.unfamiliar_today=db.query_row("SELECT count(DISTINCT c.word) FROM cards c JOIN word_history r ON r.card=c.id
            WHERE r.rating IN ('Ещё раз','Again') AND r.reviewed>=unixepoch('now','localtime','start of day','utc')
            AND (SELECT min(reviewed) FROM word_history WHERE card=c.id)>=unixepoch('now','localtime','start of day','utc')",[],|r|r.get::<_,u32>(0))? as usize;
        day.pending = cards
            .iter()
            .filter(|e| {
                e.last_failed
                    && e.priority >= 0
                    && !e.ru.is_empty()
                    && !day.recovered.contains(&e.word)
            })
            .map(|e| &e.word)
            .collect::<HashSet<_>>()
            .len();
        day.confirmed=db.prepare("SELECT r.card FROM active_word_history r WHERE r.rating NOT IN ('Ещё раз','Again')
            AND r.reviewed>coalesce((SELECT max(x.reviewed) FROM active_word_history x WHERE x.card=r.card AND x.rating IN ('Ещё раз','Again')),-1)
            GROUP BY r.card HAVING count(DISTINCT date(r.reviewed,'unixepoch','localtime'))>=2")?
            .query_map([],|r|r.get(0))?.collect::<rusqlite::Result<_>>()?;
        // Cards whose latest review in the active direction was Again still
        // need a same-day pass. They rejoin the queue at once, without
        // waiting for the short FSRS interval to expire.
        day.retry=db.prepare("SELECT r.card FROM active_word_history r WHERE r.rating IN ('Ещё раз','Again')
            AND NOT EXISTS(SELECT 1 FROM active_word_history x WHERE x.card=r.card AND (x.reviewed,x.seq)>(r.reviewed,r.seq))")?
            .query_map([],|r|r.get(0))?.collect::<rusqlite::Result<_>>()?;
        // An immediately familiar word can advance the frequency path. A later
        // miss revokes that shortcut until recall is confirmed on separate days.
        let familiar:HashSet<String>=db.prepare("SELECT c.id FROM cards c
            WHERE (SELECT rating IN ('Легко','Easy') AND coalesce(json_extract(log,'$.hint_used'),0)=0 FROM active_word_history WHERE card=c.id ORDER BY reviewed,seq LIMIT 1)
            AND NOT EXISTS(SELECT 1 FROM active_word_history WHERE card=c.id AND rating IN ('Ещё раз','Again'))")?
            .query_map([],|r|r.get(0))?.collect::<rusqlite::Result<_>>()?;
        day.next_band = cards
            .iter()
            .filter(|e| {
                e.priority == 0
                    && !e.ru.is_empty()
                    && !day.confirmed.contains(&e.id)
                    && !familiar.contains(&e.id)
            })
            .map(|e| crate::study::band_index(e.rank))
            .min();
        Ok(day)
    }

    pub fn queue<'a>(
        &self,
        cards: &'a [Entry],
        now: i64,
        remaining: usize,
        new_remaining: usize,
        done: u32,
    ) -> Vec<&'a Entry> {
        // A failed card rejoins today at once: the queue bypasses its FSRS
        // due time until a pass (Hard/Good/Easy) graduates it again.
        let retrying = |e: &&Entry| {
            self.retry.contains(&e.id) && e.priority >= 0 && !e.ru.is_empty()
        };
        if remaining == 0 {
            // The daily limit never blocks finishing what was failed.
            return cards.iter().filter(retrying).collect();
        }
        let due = cards
            .iter()
            .filter(|e| e.priority >= 0 && !e.ru.is_empty() && e.due <= now);
        let budget = 2usize
            .saturating_sub(self.unfamiliar_today)
            .min(new_remaining)
            .min(remaining);
        // rows() orders by manual priority, then ascending frequency rank.
        // Choose the lowest band with an available unseen card even while a
        // familiar lower-band card is waiting for its spaced review.
        let mut fresh = due
            .clone()
            .filter(|e| e.reviews == 0 && e.other_reviews == 0)
            .take(budget)
            .peekable();
        let mut reviews = due
            .clone()
            .filter(|e| e.last_failed)
            .chain(due.filter(|e| (e.reviews > 0 || e.other_reviews > 0) && !e.last_failed));
        let mut queue = Vec::new();
        let mut slots = fresh.clone().count();
        while queue.len() < remaining {
            let discovery_turn =
                (done as usize + queue.len()) % 3 == 0 || remaining - queue.len() <= slots;
            let next = if slots > 0 && discovery_turn {
                fresh.next()
            } else if let Some(e) = reviews.next() {
                Some(e)
            } else {
                fresh.next()
            };
            let Some(e) = next else { break };
            if e.reviews == 0 && e.other_reviews == 0 {
                slots -= 1;
            }
            queue.push(e);
        }
        // Failed cards accumulate at the end of today's queue behind the
        // spaced reviews, so the learner drills them after the rest.
        let queued: std::collections::HashSet<&str> =
            queue.iter().map(|q| q.id.as_str()).collect();
        for e in cards
            .iter()
            .filter(|e| retrying(e) && !queued.contains(e.id.as_str()))
        {
            queue.push(e);
        }
        queue
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::Library;
    use rusqlite::params;

    #[test]
    fn discovery_survives_thirty_familiar_reviews_and_stops_at_two_misses() {
        let mut cards = Vec::new();
        for i in 0..32 {
            cards.push(Entry {
                id: i.to_string(),
                ru: "prompt".into(),
                reviews: if i < 30 { 1 } else { 0 },
                ..Default::default()
            });
        }
        let mut day = LearningDay::default();
        assert_eq!(day.queue(&cards, 0, 50, 50, 0)[0].reviews, 0);
        assert_eq!(
            day.queue(&cards, 0, 2, 50, 48)
                .iter()
                .filter(|e| e.reviews == 0)
                .count(),
            2
        );
        day.unfamiliar_today = 2;
        assert!(
            day.queue(&cards, 0, 50, 50, 0)
                .iter()
                .all(|e| e.reviews > 0)
        );
    }
    #[test]
    fn again_retries_rejoin_today_without_spending_daily_limit() -> Result<()> {
        let root = std::env::temp_dir().join(format!("vt-retry-{}", std::process::id()));
        let lib = Library::open(&root)?;
        lib.db
            .execute("UPDATE study_settings SET daily_limit=1,new_limit=50", [])?;
        for word in ["alpha", "beta"] {
            lib.save(&Entry {
                word: word.into(),
                meaning: "test".into(),
                en: "en".into(),
                ru: "ru".into(),
                ..Default::default()
            })?;
            lib.db
                .execute("UPDATE cards SET due=0 WHERE word=?", [word])?;
        }
        let now = chrono::Utc::now().timestamp();
        let cards = lib.rows()?;
        let day = LearningDay::load(&lib.db, &cards)?;
        assert!(day.retry.is_empty());
        // Pass one card to exhaust the daily limit.
        let second = cards.iter().find(|e| e.word == "beta").unwrap();
        lib.grade(second, crate::library::Rating::Good, false)?;
        assert_eq!(lib.daily_progress()?.1, 1);
        // Failing stays free even at the limit ...
        let first = cards.iter().find(|e| e.word == "alpha").unwrap();
        lib.grade(first, crate::library::Rating::Again, false)?;
        assert_eq!(lib.daily_progress()?.1, 1);
        let cards = lib.rows()?;
        let day = LearningDay::load(&lib.db, &cards)?;
        assert!(day.retry.contains(&first.id));
        assert!(day.recovered.is_empty());
        // ... and the missed card stays queued although its FSRS due lies in
        // the future, even with no remaining budget.
        assert!(
            day.queue(&cards, now, 0, 0, 1)
                .iter()
                .any(|e| e.word == "alpha")
        );
        let queued: Vec<_> = day
            .queue(&cards, now, 50, 50, 1)
            .into_iter()
            .map(|e| e.word.clone())
            .collect();
        assert_eq!(queued.last().unwrap(), "alpha");
        // Resolving the miss may exceed the limit by that finishing pass.
        let failed = cards.iter().find(|e| e.word == "alpha").unwrap();
        lib.grade(failed, crate::library::Rating::Good, false)?;
        assert_eq!(lib.daily_progress()?.1, 2);
        let day = LearningDay::load(&lib.db, &lib.rows()?)?;
        assert!(day.retry.is_empty());
        assert_eq!(day.recovered.len(), 1);
        drop(lib);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn familiar_words_advance_the_path_and_retries_count() -> Result<()> {
        let root = std::env::temp_dir().join(format!("vt-path-{}", std::process::id()));
        let lib = Library::open(&root)?;
        for (word, rank) in [("green", 1), ("blue", 1001), ("priority", 4001)] {
            lib.save(&Entry {
                word: word.into(),
                meaning: "test".into(),
                en: "en".into(),
                ru: "ru".into(),
                ..Default::default()
            })?;
            lib.db.execute(
                "UPDATE cards SET rank=?, priority=(word='priority'), due=0 WHERE word=?",
                params![rank, word],
            )?;
        }
        let cards = lib.rows()?;
        let day = LearningDay::load(&lib.db, &cards)?;
        assert_eq!(day.next_band, Some(0));
        let now = chrono::Utc::now().timestamp();
        let names = day
            .queue(&cards, now, 50, 50, 0)
            .into_iter()
            .map(|e| e.word.as_str())
            .collect::<Vec<_>>();
        assert_eq!(names, ["priority", "green"]);
        let green = cards.iter().find(|e| e.word == "green").unwrap();
        lib.grade(green, crate::library::Rating::Easy, false)?;
        let day = LearningDay::load(&lib.db, &lib.rows()?)?;
        assert_eq!(day.next_band, Some(1));
        assert!(day.known.contains("green"));
        assert!(day.recovered.is_empty());
        // Exercise the same-day goal independently of wall-clock minute boundaries.
        let time = lib.db.query_row(
            "SELECT unixepoch('now','localtime','start of day','utc')+3600",
            [],
            |r| r.get::<_, i64>(0),
        )?;
        lib.db.execute(
            "UPDATE reviews SET reviewed=?,due=? WHERE card=?",
            params![time, time + 60, green.id],
        )?;
        for (n, rating, at) in [
            (1, "Ещё раз", 120),
            (2, "Good", 181),
            (3, "Ещё раз", 240),
            (4, "Good", 301),
        ] {
            lib.db.execute(
                "INSERT INTO reviews VALUES(?,?,?,?,?, '{}')",
                params![n.to_string(), green.id, rating, time + at, time + at + 60],
            )?;
        }
        let day = LearningDay::load(&lib.db, &lib.rows()?)?;
        assert_eq!(day.next_band, Some(0));
        assert_eq!(day.recovered.len(), 1);
        assert!(day.confirmed.is_empty());
        drop(lib);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
