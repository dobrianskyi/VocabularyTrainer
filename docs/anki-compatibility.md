# Anki compatibility

Reference: stable [Anki 26.09.5](https://github.com/ankitects/anki/tree/26.09.5), commit c2d0ab093763cc00321732deca7725adb645b832, released 2026-12-02. This application implements its own vocabulary and grammar interface; it does not read .apkg collections or claim compatibility with Anki add-ons.

## Scheduling

- Four grades in Anki order, available throughout learning and review. Hard is a successful, difficult recall; Again is a failed recall.
- FSRS-6, desired retention 0.90, maximum review interval 36,500 days. The `fsrs` 7.x Rust crate supports both models; the FSRS-6 model is explicitly selected. Unit tests compare its numerical states and intervals with `fsrs = 6.6.2`, the dependency pinned by Anki 26.09.5.
- Default learning steps 1m / 10m: Again 1m; first-step Hard 330s (displayed as 6m); later Hard repeats 10m; Good advances; Easy graduates immediately. After the last step Good uses the model instead of a fixed 1-day interval.
- Default relearning step 10m: a review lapse enters relearning; Again 10m; Hard 15m; Good graduates with an FSRS interval; Easy graduates directly. Relearning and learning are separate states.
- Review intervals are whole study days. Fuzz bounds and ordering follow Anki's review-state rules. A reproducible per-event seed replaces Anki's per-card PRNG to permit deterministic offline merges; exact random due dates need not match a separate Anki collection. Intraday steps also receive Anki's 0–25% additional delay, capped below five minutes; button labels show the nominal step, as in Anki.
- The day rolls over at 04:00 local time. Learning steps crossing the boundary enter the corresponding study day. Default learn-ahead is 20m, applied only when otherwise finished.
- Learning and relearning remain available after the daily admission limit. Both directions have independent schedules and introductions. Hidden two-miss/frequency mastery gates have been removed.
- Daily limits go up to 9,999, as in Anki. As in Anki's v3 scheduler, new cards also count against the review limit, so the review limit should be about ten times the new-card limit (Anki's defaults are 200 and 20). New cards are introduced by priority, then in the order they were added (Anki's default new-card order), not by frequency rank. Limits gate the queue only: a card already on screen can always be answered.
- Only one direction is studied at a time. Study shows how many reviews are due in the other direction. A word answered today in one direction is buried in the other until the next study day (Anki's "bury new/review siblings"); learning steps are never buried.
- Passing review intervals use Anki's `minimum_review_fuzz_interval` rule: growth guarantees at least the previous interval + 1; a modest predicted decrease keeps the previous interval when it lies inside the fuzz range; a larger decrease is allowed.
- Leeches follow Anki's defaults: a lapse is Again on a review card (not on learning or relearning steps); the 8th lapse, and every 4th after it, shows a leech notice with Edit example / Pause actions. Statistics list all leeches. The default action is "tag only": nothing is paused automatically.
- Personal FSRS weights: refitted at most weekly after 200+ review items and 100 new ones, then kept only if their log loss on the history is lower than the current weights', as Anki does. Memory states are then recomputed from history; due dates are not rescheduled. The switch is device-local (Settings → FSRS).
- Keys as in Anki: Space/Enter shows the answer, 1–4 grade it. Button labels use Anki's units (whole days below a month, then months and years with one decimal) and show the interval before fuzz; the actual due date may differ by Anki's fuzz range, because the fuzz seed includes the answer time to keep offline merges deterministic.
- True Retention counts only answers to review cards, as in Anki; a learning step stretched past 04:00 stays a learning answer. Lapses (Card information, leeches) share one definition: Again on a review card.
- The 04:00 rollover is computed on the local wall clock, so DST change days keep the same boundary; if 04:00 does not exist, the first valid minute after it is used.
- Hints no longer silently alter grades, and hint controls have been removed from answer flows. Existing hinted logs are retained unchanged and interpreted according to their effective historical Hard rating.
- Existing due timestamps are preserved during the one-time memory migration. New scheduling rules apply to subsequent answers. Snapshot format 6 protects the new state from older clients.

## Statistics

The implementation follows the stable source in `rslib/src/stats/graphs/`, including `today.rs`, `buttons.rs`, `retention.rs`, `retrievability.rs` and `card_counts.rs`.

- **Today:** one answer is one review, including every Again and short learning retry. Distinct directional cards, total/failed/correct answers, learning/review/relearning counts, mature recall and recorded duration are separate values. Study time is question plus answer time, capped at 60 seconds per answer.
- **True retention:** qualify Review-kind answers or answers with a previous interval of at least one day. Previous interval ≥21 days is mature; other qualified answers are young. Again fails and Hard/Good/Easy pass. The stable implementation is used, rather than the manual's conflicting claim that only the first daily answer counts. Counts and percentages are shown for today, yesterday, 7/30/365 days and all time.
- **Answer buttons:** Learning/Relearning, Young Review, Mature Review, with all four grades and success rates.
- **Calendar/reviews/time:** count every answer; missing activity days are zero-filled. Review types are assigned from the state before each answer, not from the current state of that card. History range does not alter Today or retention period tables.
- **Future Due:** next 90 study days, overdue reported separately, daily load as the sum of `1 / max(review_interval_days, 1)` (retaining the review interval during relearning) for active studied cards. The cumulative overlay is the current scheduled backlog, not a simulation of later successful re-scheduling.
- **Card counts:** New, Learning, Relearning, Young (<21 days), Mature (≥21 days), Suspended. There are no filtered decks or buried cards in this application; filtered reviews are zero. SM-2 ease statistics do not apply to FSRS.
- **Memory statistics:** intervals and stability in days; difficulty normalized from FSRS 1–10 to 0–100%; current retrievability and its estimated total by card. Current-state distributions are independent of the review-history range.
- **Hourly breakdown:** all answers and success rates, using local clock hours.
- **Added:** only actual recorded creation dates. Introduced is a separate first-answer graph. Directional schedules count as separate cards, as front/back templates do in Anki; a word marked known in Discovery remains a self-assessment, not a passed review or mature card.
- **Card information:** state, due time, repetitions, review lapses, interval, stability, difficulty, retrievability and the last 100 recorded answers with type, grade, interval and measured time.

## Word-level coverage goals

Word coverage is an additional vocabulary goal, separate from Anki card statistics. It uses the entire 20,000-entry frequency list, with one band per Oxford level (A1, A2, B1, B2, C1) and C2 split into 13 parts of about 1,000; names and non-word fragments are excluded from every denominator. Discover walks the bands in order but presents each band's words in a fixed pseudo-random order (FNV hash), moving on after 50 answers in a band (the user can keep sampling any band), so the answers form a random sample per band. Dictionary word pairs are used when a matching context is unavailable; missing definitions remain explicit and can be completed later. Self-reported, queued (new, never reviewed), learning/needs-review, likely remembered, unchecked and excluded categories partition each band. Imported words count rather than disappearing from the denominator.

One spelling counts once across meanings and directions. Independent correct answers on at least two different study days since the latest failure, plus completion of learning, qualify the word for a review-based recall estimate. Hinted answers do not confirm it. Only reviewed meaning/direction pairs count, the weakest one deciding; an unreviewed direction or meaning neither confirms nor zeroes a word. Likely remembered requires confirmation and a stability of at least 21 days or at least 90% predicted recall now, so words do not flip at each due date. Expected recall sums probabilities once per word, separately from self-reported claims. Outside-list words are reported separately and do not alter the band denominators.

The headline vocabulary estimate uses the active direction only. Per band, n = words with a Discover answer or a reviewed card in that direction; k = recall probabilities of reviewed words + spot-check-confirmed answers + other “I know it” answers × (remembered + 4) / (checked + 5) from that band's spot checks (prior 4 of 5). The estimate is band size × k/n with a Wilson 95% interval; bands with fewer than 10 checked words are not extrapolated, only their known words are added, so the total is a lower bound. Spot checks are local to the device and create no card unless a word is not remembered, in which case it becomes a Learn answer with a card. These conservative vocabulary-goal rules do not change the Anki scheduler, review counts, or True Retention definitions.

## Historical limits

Older versions did not record review type, previous interval, creation date, or answer duration. Legacy types are inferred from ordered due-time history and explicitly identified as inferred. No duration or creation date is invented. A precise reconstruction of all historical Anki metrics from that older format is impossible. Original review timestamps, chosen labels, IDs and JSON payloads are retained for audit and sync; effective historical hint grades are normalized on reading. New logs carry all required metadata, including monotonic millisecond ordering for quick successive answers.

## Validation

Numerical parity against Anki's exact FSRS dependency; default learning/relearning transitions; daily limits and learn-ahead ordering; old-log migration; distinct directional scope; retention qualification and maturity; four-button grammar UI; duration capping; rapid-answer order; restart persistence; discovery classification; and offline sync convergence are covered by automated tests. Desktop UI checks run only in isolated Xvfb with sync disabled.
