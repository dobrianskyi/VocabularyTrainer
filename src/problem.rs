//! Device-local helpers for difficult-word (leech) notes and example overrides.
//! These values deliberately live outside cards/reviews: edits never rewrite
//! review history and remain local rather than being merged by sync.
use anyhow::Result;
use eframe::egui;
use rusqlite::{Connection, OptionalExtension, params};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Details {
    pub example_en: String,
    pub example_ru: String,
    pub association: String,
}

pub fn load(db: &Connection, card: &str) -> Result<Details> {
    Ok(db
        .query_row(
            "SELECT example_en,example_ru,association FROM problem_notes WHERE card=?",
            [card],
            |r| {
                Ok(Details {
                    example_en: r.get(0)?,
                    example_ru: r.get(1)?,
                    association: r.get(2)?,
                })
            },
        )
        .optional()?
        .unwrap_or_default())
}

/// Save an override atomically; blank fields remove the local override while
/// leaving the dictionary/example and all review records untouched.
pub fn save(db: &Connection, card: &str, value: &Details) -> Result<()> {
    let en = value.example_en.trim();
    let ru = value.example_ru.trim();
    let association = value.association.trim();
    anyhow::ensure!(
        en.is_empty() == ru.is_empty(),
        "Enter both example sentences, or leave both empty"
    );
    if en.is_empty() && association.is_empty() {
        db.execute("DELETE FROM problem_notes WHERE card=?", [card])?;
    } else {
        db.execute(
            "INSERT INTO problem_notes(card,example_en,example_ru,association) VALUES(?,?,?,?)
             ON CONFLICT(card) DO UPDATE SET example_en=excluded.example_en,
             example_ru=excluded.example_ru,association=excluded.association",
            params![card, en, ru, association],
        )?;
    }
    Ok(())
}

/// Render the local material alongside a revealed card answer.
pub fn revealed(ui: &mut egui::Ui, db: &Connection, card: &str) -> Result<()> {
    let value = load(db, card)?;
    if !value.example_en.is_empty() {
        ui.add_space(6.);
        ui.label(egui::RichText::new("Your example").strong());
        ui.label(&value.example_en);
        ui.label(&value.example_ru);
    }
    if !value.association.is_empty() {
        ui.add_space(4.);
        ui.label(egui::RichText::new("Your association").strong());
        ui.label(&value.association);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(include_str!("schema.sql")).unwrap();
        db.execute("INSERT INTO cards(id,word,meaning,en,ru,credit,schedule,due) VALUES('c','word','meaning','old','старое','','{}',0)", []).unwrap();
        db
    }
    #[test]
    fn saves_and_clears_local_note_without_touching_card_or_history() {
        let db = db();
        db.execute(
            "INSERT INTO reviews(id,card,rating,reviewed,due,log) VALUES('r','c','Again',1,2,'{}')",
            [],
        )
        .unwrap();
        let note = Details {
            example_en: "I learn.".into(),
            example_ru: "Я учусь.".into(),
            association: "picture".into(),
        };
        save(&db, "c", &note).unwrap();
        assert_eq!(load(&db, "c").unwrap(), note);
        save(&db, "c", &Details::default()).unwrap();
        assert_eq!(load(&db, "c").unwrap(), Details::default());
        let preserved: (String, i64) = db
            .query_row(
                "SELECT en,(SELECT count(*) FROM reviews WHERE card='c') FROM cards WHERE id='c'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(preserved, ("old".into(), 1));
    }
    #[test]
    fn requires_example_translation_pair() {
        let db = db();
        assert!(
            save(
                &db,
                "c",
                &Details {
                    example_en: "only one".into(),
                    ..Default::default()
                }
            )
            .is_err()
        );
    }
}
