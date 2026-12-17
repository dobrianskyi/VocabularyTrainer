//! The read-only dictionary database built by scripts/build-dictionary-db.py:
//! meanings, pronunciation, the frequency list, verb forms, Russian lemmas and
//! authored examples. RivPlayer ships the same file. The app carries it
//! gzip-packed and unpacks it once per version into its data folder; it is
//! reference data, separate from the synced trainer.sqlite3.
use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags};
use std::{
    collections::HashMap,
    io::Read,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

#[cfg(not(test))]
static PACKED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/dictionary.sqlite3.gz"));
#[cfg(not(test))]
const VERSION: &str = include_str!(concat!(env!("OUT_DIR"), "/dictionary.sqlite3.gz.version"));
/// Tests use a small fixed set of authored examples (tests/fixtures).
#[cfg(test)]
static PACKED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/test-dictionary.sqlite3.gz"));
#[cfg(test)]
const VERSION: &str = include_str!(concat!(env!("OUT_DIR"), "/test-dictionary.sqlite3.gz.version"));

static FOLDER: OnceLock<PathBuf> = OnceLock::new();

/// Keep the unpacked dictionary in the app's data folder. Without a folder
/// (unit tests) it is opened in memory.
#[cfg_attr(test, allow(dead_code))]
pub fn use_folder(dir: &Path) {
    let _ = FOLDER.set(dir.to_owned());
}

fn unpacked() -> Result<&'static [u8]> {
    static BYTES: OnceLock<&'static [u8]> = OnceLock::new();
    if let Some(bytes) = BYTES.get() {
        return Ok(bytes);
    }
    let mut data = Vec::new();
    flate2::read::GzDecoder::new(PACKED).read_to_end(&mut data)?;
    Ok(BYTES.get_or_init(|| Box::leak(data.into_boxed_slice())))
}

/// A new read-only connection to the dictionary.
pub fn open() -> Result<Connection> {
    let Some(dir) = FOLDER.get() else {
        let mut db = Connection::open_in_memory()?;
        db.deserialize_bytes(rusqlite::MAIN_DB, unpacked()?)?;
        return Ok(db);
    };
    let path = dir.join(format!("dictionary-{}.sqlite3", VERSION.trim()));
    if !path.is_file() {
        std::fs::create_dir_all(dir)?;
        let mut data = Vec::new();
        flate2::read::GzDecoder::new(PACKED).read_to_end(&mut data)?;
        let partial = path.with_extension("partial");
        std::fs::write(&partial, data).context("Cannot unpack the dictionary")?;
        std::fs::rename(&partial, &path)?;
        // Older versions are no longer used.
        for entry in std::fs::read_dir(dir)?.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with("dictionary-") && entry.path() != path {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    Ok(Connection::open_with_flags(
        &path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?)
}

/// A whole table as tab-separated lines, read once and kept for the run.
/// The parsers of the former TSV assets read these lines unchanged.
pub fn text(table: &'static str) -> &'static str {
    static CACHE: OnceLock<Mutex<HashMap<&'static str, &'static str>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    if let Some(text) = cache.lock().unwrap().get(table) {
        return text;
    }
    let sql = match table {
        "frequency" => "SELECT word FROM frequency ORDER BY rank",
        "frequency_levels" => "SELECT level FROM frequency ORDER BY rank",
        "frequency_aliases" => "SELECT form||char(9)||base FROM frequency_aliases ORDER BY form",
        "glosses" => "SELECT word||char(9)||pos||char(9)||meaning||char(9)||en||char(9)||ru FROM glosses ORDER BY id",
        "verb_forms" => "SELECT verb||char(9)||past||char(9)||participle||char(9)||third||char(9)||ing||char(9)||note FROM verb_forms ORDER BY id",
        "ru_lemmas" => "SELECT form||char(9)||lemma FROM ru_lemmas ORDER BY form,lemma",
        "pronunciation" => "SELECT word||char(9)||ipa||CASE WHEN ru<>'' THEN ' · '||ru ELSE '' END FROM pronunciation ORDER BY word",
        "senses" => "SELECT word||char(9)||pos||char(9)||meaning||char(9)||ipa FROM senses ORDER BY id",
        "forms" => "SELECT form||char(9)||lemma FROM forms ORDER BY form",
        _ => panic!("unknown dictionary table {table}"),
    };
    let db = open().expect("dictionary database");
    let mut lines = String::new();
    let mut stmt = db.prepare(sql).expect("dictionary query");
    let mut rows = stmt.query([]).expect("dictionary query");
    while let Some(row) = rows.next().expect("dictionary row") {
        lines.push_str(row.get_ref(0).expect("text").as_str().expect("UTF-8"));
        lines.push('\n');
    }
    let text: &'static str = Box::leak(lines.into_boxed_str());
    cache.lock().unwrap().insert(table, text);
    text
}
