# Android library exchange

Each device is configured with an SMB2/3 share (Settings → Sync, e.g. `//192.168.1.10/share`). Clients use anonymous access to `VocabularyTrainer/library.json` on that share. Each device practises from its own SQLite database. A clean installation pulls the entire snapshot on first sync. RivPlayer is needed only on the computer that imports the original words.

## Share address and library identity

The address is device-private: the desktop stores it as `host/share` in `sync-share.txt` next to `trainer.sqlite3` and never puts it into the exchange file. A fresh installation starts with sync off until an address is entered. An installation upgraded from a version with the built-in address keeps `//192.168.31.44/share` once, if its database shows an earlier sync; afterwards only the setting counts. An empty address turns sync off. `VT_SYNC_SHARE=host/share` overrides the setting for one run, `VT_SYNC_DISABLED` turns sync off, and `VT_SYNC_TEST_FOLDER=vt-sync-test-…` redirects to a disposable folder (falling back to the former address when no share is configured, so test runs in a fresh data directory keep working).

The snapshot has an optional `library` string. The first publication without one generates it; readers that do not know it ignore it. A device remembers the id it synced with (device-private `android_sync.library`). If the file on the share carries another id, sync stops with an error before merging anything. The only exception is a file that continues the device's own history (newer generation, every earlier writer still present): an older client dropped the id and a later device minted a new one, so the device adopts the new id. A file without an id is accepted and gets the device's id on the next publication. Moving to another address does not reset the binding: a share holding a different library is refused.

## Recovery when the share goes back in time

If the file on the share is older than the device's last agreed snapshot (lower generation, same generation with another revision, a rewritten revision, missing records or lower view/attempt counters, or earlier writers missing from a file with this library's id), it cannot serve as the common baseline. The device then keeps everything it agreed before, merges the share's rows as a fork without a common baseline (union of rows and review IDs, the larger counter instead of a sum, timelines with reviews on both sides replayed from the start) and publishes the result with a higher generation and all earlier writers carried forward, so the other devices continue normally. Nothing is deleted.

If the file is missing altogether, an automatic sync only reports it: an empty share may also be someone else's share at the same address. The explicit Sync command in the menu republishes the device's library there (same library id, generation continues).

A malformed `library.json` (bad JSON, unknown version, missing tables or fields, wrong types) is rejected before anything is migrated or merged; the local library is untouched.

The UTF-8 JSON object contains `format: "VocabularyTrainer"`, `version` (1–6), a positive increasing integer `generation`, a unique `revision`, the previous revision in `parent` (null for the first), `writers` and `tables`. Each table is an array of named rows with SQLite column types, in row order. The desktop schema is in src/schema.sql and its migrations in Library::open. The exchange includes the migrated study_settings columns new_limit, recall_goal and date-scoped daily bonuses. Version 5 introduced date-scoped bonuses. Current clients publish version 7, including the selected frequency goal. The allowed table list is in src/sync.rs. Timestamps in due/reviewed/last_seen are Unix seconds in UTC. Keep card and event IDs intact. FSRS states and review logs are JSON strings inside the rows. Word reviews accept Again/Hard/Good/Easy and the older Russian labels. Grammar reviews use the English labels. A grammar log can contain a topic and skill_signal for a first attempt. A retry still has its own review ID. Interval fuzz is deterministic per review, so grading and sync replay agree on every device.

Discovery uses version 2. Both clients read existing version 1 snapshots and continue publishing version 1 while there are no discovery decisions or reverse Study records. Version 2 adds discovery_answers. The existing presentation_settings.reverse preference controls all three study modes. A decision is keyed by headword and translation direction, with the frequency rank and first UTC timestamp. Concurrent decisions retain the earliest timestamp and favour adding the word to Study. Clients requiring version 1 reject a version 2 library before applying changes.

Version 3 adds reverse_study, reverse_reviews and reverse_round_plan. A single card ID links both schedules. Earlier releases recorded a single unlabelled timeline. It continues on the Russian-to-English side with its original dates and counters. English-to-Russian begins untested. Views, ratings and plans for that side trigger version 3 publication. Earlier snapshots are upgraded in memory. A directional schedule is a separate card for introduction and review statistics. Current scheduling semantics are defined by version 6 below; version 7 adds the frequency goal.

Version 4 adds fsrs_weights with the personalized FSRS-7 model shared by all devices. Schedules now store FSRS-7 memory (stability, difficulty, fast stability) instead of the older state object; version 3 snapshots are upgraded in memory by replaying each timeline once, so due dates shift a little a single time. Devices publish version 3 while no weights were ever optimized and switch to version 4 with the first optimization. The optimizer runs in the background once enough history accumulated (at least 200 training samples and 100 new target reviews since the previous run). Weight rows carry their optimization time and the number of reviews they were trained on; concurrent optimizations keep the whole row trained on more reviews (the optimization time only breaks ties, then the server copy), so a device with a fast clock cannot override a better model and every device schedules under one shared model.


## Version 6: Anki-compatible scheduling and review statistics

Version 6 retains the existing tables and immutable review IDs. Schedules add `scheduler_version: 2`, `relearning`, `interval_secs`, `review_days`, and optional `created_at`. Current clients use the FSRS-6 parameterization from stable Anki 26.09.5; the Rust crate remains capable of reading historical FSRS-7 snapshots. Incompatible old weights are retained on the wire, but are not used for FSRS-6 scheduling. The next optimizer run produces FSRS-6 weights.

New review logs record the chosen grade, `review_kind` (learning/review/relearning), previous and next interval in seconds, `reviewed_ms`, the study day, and optional `duration_ms` (capped at 60 seconds). Nothing silently maps a new grade to Hard. Legacy hinted passes are interpreted as Hard for statistics and replay, matching the scheduler that actually processed them. Legacy payloads are never rewritten.

Study days start at 04:00 local time. Each directional introduction spends one new-card admission, even if it is answered Again. Every answer increments the statistical total; continuing learning/relearning steps does not spend another admission. These steps remain available after the review limit. Default steps are 1m/10m for learning and 10m for relearning, with a 20-minute learn-ahead window when otherwise finished. Review intervals are rounded and fuzzed in whole study days.

Versions 1–5 are upgraded in memory. Existing due dates are preserved while memory states are migrated. Version 6 readers reject unknown future versions; older readers reject version 6 instead of silently discarding the new state. Update both desktop and Android clients together. Offline forks replay in time/millisecond/ID order and retain all original event IDs and logs.

## Reading and writing

1. A device creates its own persistent random ID and keeps its last agreed snapshot and pending publication locally. These are device-private. Keep the static grammar corpus, dictionaries and fonts in the app package. Only user data goes into the exchange file.
2. Read the whole file, check its format and references, then merge it with local changes since the common snapshot. An empty installation adopts the server's settings and library. Keep newly imported cards, video lines, saved examples and the union of review IDs. Preserve the existing FSRS state on handoff. For independent reviews of the same card, replay their merged history from the common state in time/ID order. Merge counter increments, group a sentence with its translation, and apply local edits to fields that changed locally. V1 has no delete operation.
3. Store the merged local rows, server baseline and pending publication in one SQLite transaction. Carry all entries of writers forward and set writers[device_id] to the new revision. Publish only if the merged snapshot differs from the server.
4. Open VocabularyTrainer/sync.lock over SMB with FILE_OPEN_IF, read access and ShareAccess=0. Hold that handle while rereading library.json and comparing its revision with parent. If it differs, release the handle, reread and merge again. Under the lock, write a unique temporary file in the same folder, verify the bytes, then atomically rename it over library.json with replacement enabled. Close the handle. The lock file stays on disk. SMB releases the handle when a connection closes.
5. After success, commit the published snapshot as the local baseline. If the connection failed after rename, writers[device_id] on the next read identifies the acknowledged pending snapshot, including after intervening publications. Preserve local changes when the share is unavailable, corrupt or older than the local baseline.

Desktop sync runs at startup, after changes, periodically while open and on exit if work is pending. The exit sync runs on a worker thread and the window waits at most 4 seconds; an abandoned sync is safe because every local write is one SQLite transaction and an unacknowledged upload is recognised by `writers` on the next start. The menu action and the desktop command vocabulary-trainer --sync use the same protocol.

The download and the merge happen without a database write lock; the local tables are only rewritten in a short IMMEDIATE transaction, and only if `PRAGMA data_version` shows no other connection committed meanwhile (otherwise the merge is recomputed, the third attempt merges under the lock).

Known limit: the file only grows and is downloaded completely on every sync (every 60 seconds while open). Shrinking it would need a protocol change: a cheap change check before downloading (e.g. a small `revision` file next to `library.json`, or comparing SMB size/mtime), tombstones for deleted records, and compaction of old review logs into a baseline that all writers acknowledged. An unfinished screen or round is device-local. Scheduled cards, completed reviews, daily plans and drill progress travel with the library.

Format 7 adds `presentation_settings.frequency_goal` (1,000, 2,000, 3,000, 4,000 or 5,000 positions). Earlier snapshots upgrade with a target of 1,000. Version 7 is always published so older readers cannot silently discard this goal; both devices need the updated application. Review schedules are unchanged.

Grammar direction separation uses existing string keys: English-to-Russian prompts and skill topics have the `en-ru::` prefix; Russian-to-English keeps existing keys. New review logs explicitly record `reverse`. No history is relabelled or deleted; older unsplit events remain under their original keys and are not treated as independently verified directional recall in the new mastery report. The schema and wire version stay at 7. Update both clients to use these keys consistently. Rehearsal-only drills do not write reviews or scheduling state.

## Version 8: extended frequency positions

Version 8 supports discovery ranks up to 10,000 and the regrouped frequency list. When upgrading older snapshots, known word ranks are mapped to the new list; card IDs, review events and schedules remain unchanged. Verb-form decisions remain stored under their original word and count toward their recognised headword in coverage. Version 8 is always published, so both desktop and Android must be updated before they can sync; older clients reject the new format instead of modifying it. Authored examples are bundled with each application, and examples saved on cards are included in `lesson_examples` as before. Existing manually authored content is retained.

## Version 9: expanded frequency list

Version 9 supports the expanded frequency list and discovery ranks through 11,000. Desktop and Android must both be updated before syncing. Older snapshots retain card IDs, meanings, review history and schedules; stored frequency ranks are recalculated for the current list during migration.

## Version 10: Learn Ahead

Update both clients before syncing. Earlier snapshots and device baselines migrate with strict timing (0 seconds). The shared study setting accepts 0, 120, 300 or 1200 seconds. This migration does not recalculate review schedules.

## 20,000-word list (2026-12-17)

Discover answers may now carry ranks up to 20,000 and the frequency goal goes up to 20,000. Older clients reject such records, so update the desktop and Android apps together. Opening the library once rewrites the ranks of saved cards and answers for the new list order.
