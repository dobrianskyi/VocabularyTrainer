CREATE TABLE IF NOT EXISTS cards(
                id TEXT PRIMARY KEY, word TEXT NOT NULL, meaning TEXT NOT NULL,
                rank INTEGER, priority INTEGER NOT NULL DEFAULT 0, en TEXT NOT NULL,
                ru TEXT NOT NULL, credit TEXT NOT NULL, schedule TEXT NOT NULL,
                due INTEGER NOT NULL, reviews INTEGER NOT NULL DEFAULT 0,
                UNIQUE(word,meaning));
CREATE TABLE IF NOT EXISTS contexts(card TEXT REFERENCES cards, sentence TEXT,
                PRIMARY KEY(card,sentence));
-- Device-local leech aids; intentionally excluded from the sync format.
CREATE TABLE IF NOT EXISTS problem_notes(
    card TEXT PRIMARY KEY, example_en TEXT NOT NULL DEFAULT '',
    example_ru TEXT NOT NULL DEFAULT '', association TEXT NOT NULL DEFAULT ''
);
CREATE TABLE IF NOT EXISTS reviews(id TEXT PRIMARY KEY, card TEXT REFERENCES cards,
                rating TEXT NOT NULL, reviewed INTEGER NOT NULL, due INTEGER NOT NULL, log TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS lesson_examples(
    card TEXT NOT NULL REFERENCES cards, en TEXT NOT NULL, ru TEXT NOT NULL,
    credit TEXT NOT NULL, PRIMARY KEY(card,en));
CREATE TABLE IF NOT EXISTS video_translations(
    sentence TEXT PRIMARY KEY, ru TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS study_settings (
    id INTEGER PRIMARY KEY CHECK(id=1), daily_limit INTEGER NOT NULL CHECK(daily_limit BETWEEN 1 AND 9999),
    daily_bonus INTEGER NOT NULL DEFAULT 0, new_bonus INTEGER NOT NULL DEFAULT 0,
    bonus_day TEXT NOT NULL DEFAULT '',
    learn_ahead INTEGER NOT NULL DEFAULT 0 CHECK(learn_ahead IN (0,120,300,1200)));
INSERT OR IGNORE INTO study_settings(id,daily_limit) VALUES(1,200);
CREATE INDEX IF NOT EXISTS reviews_by_date ON reviews(reviewed);
CREATE TABLE IF NOT EXISTS dictionary_entries (
    word TEXT NOT NULL, meaning TEXT NOT NULL, pos TEXT NOT NULL,
    ipa TEXT NOT NULL, en TEXT NOT NULL, ru TEXT NOT NULL DEFAULT '',
    PRIMARY KEY(word,meaning));
CREATE TABLE IF NOT EXISTS study_views(card TEXT PRIMARY KEY REFERENCES cards, total INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS reviews_by_card_time ON reviews(card,reviewed);
CREATE TABLE IF NOT EXISTS round_plan (
    day TEXT NOT NULL, card TEXT NOT NULL REFERENCES cards, initial_reviews INTEGER NOT NULL,
    PRIMARY KEY(day,card));
CREATE TABLE IF NOT EXISTS grammar_practice (
    prompt TEXT PRIMARY KEY, attempts INTEGER NOT NULL, last_seen INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS grammar_skill (
    tense TEXT PRIMARY KEY, difficulty REAL NOT NULL
);
CREATE TABLE IF NOT EXISTS presentation_settings (
    id INTEGER PRIMARY KEY CHECK(id=1), reverse INTEGER NOT NULL DEFAULT 0,
    frequency_goal INTEGER NOT NULL DEFAULT 1000 CHECK(frequency_goal IN (1000,2000,3000,4000,5000,6000,7000,8000,9000,10000,11000,12000,13000,14000,15000,16000,17000,18000,19000,20000))
);
INSERT OR IGNORE INTO presentation_settings(id) VALUES(1);

CREATE TABLE IF NOT EXISTS grammar_schedule (
    prompt TEXT PRIMARY KEY REFERENCES grammar_practice(prompt),
    schedule TEXT NOT NULL, due INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS grammar_reviews (
    id TEXT PRIMARY KEY, prompt TEXT NOT NULL REFERENCES grammar_practice(prompt),
    rating TEXT NOT NULL, reviewed INTEGER NOT NULL, due INTEGER NOT NULL, log TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS discovery_answers (
    word TEXT NOT NULL, reverse INTEGER NOT NULL CHECK(reverse IN (0,1)),
    learn INTEGER NOT NULL CHECK(learn IN (0,1)), rank INTEGER NOT NULL CHECK(rank BETWEEN 1 AND 20000),
    checked_at INTEGER NOT NULL, PRIMARY KEY(word, reverse)
);
-- Device-local spot checks of "I know it" answers (not synchronized): the
-- latest result per word and direction calibrates the vocabulary estimate.
-- A failed check also turns the Discover answer into "learn", which syncs.
CREATE TABLE IF NOT EXISTS known_checks (
    word TEXT NOT NULL, reverse INTEGER NOT NULL CHECK(reverse IN (0,1)),
    remembered INTEGER NOT NULL CHECK(remembered IN (0,1)),
    checked_at INTEGER NOT NULL, PRIMARY KEY(word, reverse)
);
-- Untagged historical ratings and their exact FSRS state stay on the original side.
CREATE TABLE IF NOT EXISTS reverse_study(
    card TEXT PRIMARY KEY REFERENCES cards, schedule TEXT, due INTEGER NOT NULL DEFAULT 0,
    reviews INTEGER NOT NULL DEFAULT 0, views INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS reverse_reviews(
    id TEXT PRIMARY KEY, card TEXT NOT NULL REFERENCES reverse_study(card),
    rating TEXT NOT NULL, reviewed INTEGER NOT NULL, due INTEGER NOT NULL, log TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS reverse_reviews_by_card_time ON reverse_reviews(card,reviewed);
CREATE INDEX IF NOT EXISTS reverse_reviews_by_date ON reverse_reviews(reviewed);
CREATE TABLE IF NOT EXISTS reverse_round_plan(
    day TEXT NOT NULL, card TEXT NOT NULL REFERENCES cards, initial_reviews INTEGER NOT NULL,
    PRIMARY KEY(day,card)
);
-- Personalized FSRS weights shared through the sync file. An empty table
-- means Anki's FSRS-6 defaults.
CREATE TABLE IF NOT EXISTS fsrs_weights(
    id INTEGER PRIMARY KEY CHECK(id=1), params TEXT NOT NULL,
    updated_at INTEGER NOT NULL, reviews INTEGER NOT NULL
);
-- Device-local FSRS options (not synchronized): whether to use personal
-- weights and when the optimizer last ran, also when it kept the old weights.
CREATE TABLE IF NOT EXISTS fsrs_options(
    id INTEGER PRIMARY KEY CHECK(id=1), personalize INTEGER NOT NULL DEFAULT 1,
    attempted_at INTEGER NOT NULL DEFAULT 0, attempted_items INTEGER NOT NULL DEFAULT 0,
    result TEXT NOT NULL DEFAULT ''
);
INSERT OR IGNORE INTO fsrs_options(id) VALUES(1);
CREATE VIEW IF NOT EXISTS word_history AS
    SELECT 0 AS reverse,rowid AS seq,* FROM reviews UNION ALL
    SELECT 1,rowid,* FROM reverse_reviews;
CREATE VIEW IF NOT EXISTS active_word_history AS
    SELECT h.* FROM word_history h JOIN presentation_settings s ON s.reverse=h.reverse;
CREATE VIEW IF NOT EXISTS study_cards AS
    SELECT c.rowid AS seq,c.id,c.word,c.meaning,c.en,c.ru,c.credit,c.priority,c.rank,s.reverse,
        CASE WHEN s.reverse THEN coalesce(b.due,0) ELSE c.due END AS due,
        CASE WHEN s.reverse THEN coalesce(b.reviews,0) ELSE c.reviews END AS reviews,
        CASE WHEN s.reverse THEN coalesce(b.views,0) ELSE coalesce(v.total,0) END AS views,
        CASE WHEN s.reverse THEN c.reviews ELSE coalesce(b.reviews,0) END AS other_reviews,
        CASE WHEN s.reverse THEN c.due ELSE b.due END AS other_due
    FROM cards c CROSS JOIN presentation_settings s
    LEFT JOIN reverse_study b ON b.card=c.id LEFT JOIN study_views v ON v.card=c.id;
CREATE VIEW IF NOT EXISTS active_round_plan AS
    SELECT p.rowid AS seq,p.* FROM round_plan p JOIN presentation_settings s ON s.reverse=0 UNION ALL
    SELECT p.rowid,p.* FROM reverse_round_plan p JOIN presentation_settings s ON s.reverse=1;
-- Recent mix of sentence types shown on word cards (local to this device):
-- decaying counts that let the next card bring the type seen least lately.
CREATE TABLE IF NOT EXISTS example_mix (
    kind TEXT PRIMARY KEY CHECK(kind IN ('statement','negative','question')),
    weight REAL NOT NULL DEFAULT 0
);
-- How many times each card moved to another example (local): it walks the
-- examples of the chosen sentence type in turn.
CREATE TABLE IF NOT EXISTS example_turns (
    card TEXT PRIMARY KEY,
    turn INTEGER NOT NULL DEFAULT 0
);
-- Settings of this device only (text size, daily goal); not synced.
CREATE TABLE IF NOT EXISTS local_settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
